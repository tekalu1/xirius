//! One controller thread per local instance (PRJ-030).
//!
//! SDK objects are constructed inside the thread and never leave it. Requests and
//! replies contain only owned, Send data. Dropping a ticket abandons its result;
//! it never joins or attempts to terminate third-party code. The audio lease is
//! returned through a preallocated single-item queue before the plugin is freed.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::{AudioPart, Caption, Editor, Gesture, Module, ParamInfo, ParamSender, Placement};
use crate::{Plugin, PluginState};

const QUEUED: usize = 64;
const MAX_OWNERS: usize = 256;

#[derive(Default)]
struct Owners(Vec<(PathBuf, [u8; 16], Weak<RetireState>)>);
static OWNERS: Mutex<Owners> = Mutex::new(Owners(Vec::new()));

impl Owners {
    fn reserve(&mut self, open: &Open) -> Result<Retirement, String> {
        self.0.retain(|(_, _, state)| {
            state
                .upgrade()
                .is_some_and(|s| !s.finished.load(Ordering::Acquire))
        });
        if self.0.iter().any(|(path, class, state)| {
            path == &open.bundle
                && class == &open.class
                && state
                    .upgrade()
                    .is_some_and(|s| s.unresponsive.load(Ordering::Acquire))
        }) {
            return Err("応答しない所有者を隔離しています。同じプラグインをローカルで作り直せません。別プロセスで開くか、アプリを再起動してください".into());
        }
        if self.0.len() >= MAX_OWNERS {
            return Err("ローカルのプラグイン所有者が上限に達しました。片付けを待つか、別プロセスで開いてください".into());
        }
        let retirement = Retirement(Arc::new(RetireState::default()));
        self.0.push((
            open.bundle.clone(),
            open.class,
            Arc::downgrade(&retirement.0),
        ));
        Ok(retirement)
    }
}

/// No SDK objects, module handles or thread-affine guards may be put here.
pub struct Open {
    pub bundle: PathBuf,
    pub class: [u8; 16],
    pub state: Option<PluginState>,
    pub params: Vec<(String, f64)>,
    /// Compatibility information supplied by the host, never inferred from STA.
    pub requires_process_main: bool,
    pub sample_rate: f64,
    pub max_block: usize,
    pub offline: bool,
}

pub struct Opened {
    pub controller: Controller,
    pub audio: AudioLease,
    pub params: Vec<ParamInfo>,
    pub note_names: Vec<(u8, String)>,
    pub sender: ParamSender,
    pub retirement: Retirement,
}

#[derive(Clone)]
pub struct Retirement(Arc<RetireState>);

#[derive(Default)]
struct RetireState {
    finished: AtomicBool,
    audio_returned: AtomicBool,
    unresponsive: AtomicBool,
}

impl Retirement {
    pub fn finished(&self) -> bool {
        self.0.finished.load(Ordering::Acquire)
    }

    /// The audio lease has left RT and was queued back to its original owner.
    /// A blocked SDK call may still retain that owner and all its SDK resources;
    /// it cannot keep another song's output waiting after the old output stops.
    pub fn audio_returned(&self) -> bool {
        self.0.audio_returned.load(Ordering::Acquire)
    }
}

struct Finished(Retirement);

impl Drop for Finished {
    fn drop(&mut self) {
        self.0.0.finished.store(true, Ordering::Release);
    }
}

/// Each request has its own reply channel. A late reply cannot satisfy a newer
/// capture or a request to another instance with the same song plugin id.
pub struct Ticket<T> {
    owner: Option<Retirement>,
    reply: Receiver<Result<T, String>>,
    abandoned: Arc<AtomicBool>,
    consumed: Cell<bool>,
}

impl<T> Ticket<T> {
    /// Nonblocking, including while initialize/getState/editor/terminate hangs.
    pub fn poll(&self) -> Option<Result<T, String>> {
        if self.consumed.get() {
            return None;
        }
        if self.abandoned.load(Ordering::Acquire) {
            self.consumed.set(true);
            return Some(Err("プラグインへの要求を中止しました".into()));
        }
        let result = match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("プラグインの所有スレッドが停止しました".into()))
            }
        };
        self.consumed.set(result.is_some());
        result
    }

    pub fn cancel(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    /// A deadline expired, rather than an ordinary user cancellation. Retain the
    /// blocked instance on its owner and refuse another local instance of it.
    pub fn quarantine(&self) {
        if let Some(owner) = &self.owner {
            owner.0.unresponsive.store(true, Ordering::Release);
        }
        self.cancel();
    }
}

impl<T> Drop for Ticket<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

type Job = Box<dyn FnOnce(&mut Instance) + Send>;

#[derive(Clone)]
pub struct Controller {
    retirement: Retirement,
    commands: SyncSender<Job>,
}

/// The processor borrows this part. Returning it performs no allocation or lock.
/// The engine must retire its plan off RT before dropping the processor's other
/// buffers. This lease alone is not permission to destroy a plan on RT.
pub struct AudioLease {
    part: Option<AudioPart>,
    returned: rtrb::Producer<AudioPart>,
    // This reference drops before _lifetime. The owner therefore still holds
    // RetireState when RT drops this reference (no last-Arc deallocation on RT).
    retirement: Retirement,
    // Fields drop in declaration order: the producer must be gone before this
    // token. The owner retains the consumer until it is the token's sole owner,
    // so neither the ring nor this Arc can be finally freed by an RT lease drop.
    _lifetime: Arc<()>,
    prepared: (f64, usize, bool, u32),
}

impl AudioLease {
    pub fn prepared(&self, rate: f64, block: usize, offline: bool) -> Result<u32, crate::Error> {
        let (r, b, o, latency) = self.prepared;
        if (rate, block, offline) == (r, b, o) {
            Ok(latency)
        } else {
            Err(crate::error(
                "the owner's prepared audio setup does not match",
            ))
        }
    }
    pub fn name(&self) -> &str {
        self.part
            .as_ref()
            .expect("audio lease returned only on drop")
            .name()
    }

    /// Only the RT processing API crosses the owner boundary. In particular the
    /// caller cannot reconfigure, deactivate or extract the underlying AudioPart.
    pub fn process_with(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        notes: &[crate::Note],
        controls: &[crate::Control],
    ) {
        self.part
            .as_mut()
            .expect("audio lease returned only on drop")
            .process_with(left, right, notes, controls);
    }
}

impl Drop for AudioLease {
    fn drop(&mut self) {
        if let Some(part) = self.part.take() {
            match self.returned.push(part) {
                Ok(()) => self
                    .retirement
                    .0
                    .audio_returned
                    .store(true, Ordering::Release),
                Err(rtrb::PushError::Full(part)) => {
                    // One part and one reserved slot: unreachable in normal operation.
                    // Never release SDK objects or acknowledge retirement on RT here.
                    std::mem::forget(part);
                }
            }
        }
    }
}

pub struct Edits {
    pub serial: u64,
    pub gestures: Vec<Gesture>,
    pub restart_flags: i32,
    pub note_names: Vec<(u8, String)>,
    pub editor_visible: bool,
    pub editor_origin: Option<(i32, i32)>,
    pub editor_actions: Vec<crate::EditorAction>,
    pub play_requests: u32,
    pub latency: u32,
}

struct Instance {
    serial: u64,
    // Drop the editor before the plugin, on this thread.
    editor: Option<Editor>,
    plugin: Plugin,
}

struct ReturnGuard {
    returning: rtrb::Consumer<AudioPart>,
    received: bool,
    lifetime: Arc<()>,
}

impl ReturnGuard {
    fn ready(&self) -> bool {
        self.received && Arc::strong_count(&self.lifetime) == 1
    }

    fn poll(&mut self) {
        if let Ok(part) = self.returning.pop() {
            drop(part);
            self.received = true;
        }
    }
}

impl Drop for ReturnGuard {
    fn drop(&mut self) {
        // Also runs during a Rust unwind in a command. Keep the plugin's owning
        // reference alive until the audio half returns. No other thread joins us.
        while !self.ready() {
            self.poll();
            if !self.ready() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

impl Controller {
    /// Runs host-side state codecs and SDK calls on this instance's owner. The
    /// closure and its result are Send; the borrowed Plugin never leaves here.
    pub fn on_owner<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Plugin) -> Result<T, String> + Send + 'static,
    ) -> Result<Ticket<T>, String> {
        self.ask(move |instance| work(&mut instance.plugin))
    }
    /// The sequence is assigned when the owner executes the job, not when a
    /// caller enqueues it. Cloned controllers therefore share actual SDK order.
    pub fn on_owner_versioned<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Plugin, u64) -> Result<T, String> + Send + 'static,
    ) -> Result<Ticket<T>, String> {
        self.ask(move |instance| work(&mut instance.plugin, instance.serial))
    }
    /// Starts the owner and returns immediately. Thread creation is the only
    /// synchronous fallible work; DLL loading and initial getState happen there.
    pub fn open(open: Open) -> Result<Ticket<Opened>, String> {
        let retirement = OWNERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(&open)?;
        let (reply, mut ticket) = reply();
        ticket.owner = Some(retirement.clone());
        let cancelled = ticket.abandoned.clone();
        std::thread::Builder::new()
            .name("vst3-owner".into())
            .spawn(move || {
                let finished = Finished(retirement);
                let apartment = match Apartment::new() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                if open.requires_process_main {
                    let _ = reply.send(Err(
                        "主スレッドが必要なプラグインです。別プロセスで開く設定を選んでください"
                            .into(),
                    ));
                    return;
                }
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let (rate, block, offline) = (open.sample_rate, open.max_block, open.offline);
                let identity = format!(
                    "vst3:{}",
                    open.class
                        .iter()
                        .map(|b| format!("{b:02X}"))
                        .collect::<String>()
                );
                let context = crate::crash_context::enter(&identity);
                let plugin = load(open);
                let mut instance = match plugin {
                    Ok(plugin) => Instance {
                        serial: 0,
                        editor: None,
                        plugin,
                    },
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                let mut part = match instance.plugin.audio() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = reply.send(Err(e.to_string()));
                        return;
                    }
                };
                let latency = match part.prepare(rate, block, offline) {
                    Ok(latency) => latency,
                    Err(e) => {
                        let _ = reply.send(Err(e.to_string()));
                        return;
                    }
                };
                let (commands, incoming) = mpsc::sync_channel(QUEUED);
                let (returned, returning) = rtrb::RingBuffer::new(1);
                // Declared after instance: unwinding returns audio before
                // dropping the last controller-side SDK reference.
                let mut returning = ReturnGuard {
                    returning,
                    received: false,
                    lifetime: Arc::new(()),
                };
                let opened = Opened {
                    controller: Controller {
                        commands,
                        retirement: finished.0.clone(),
                    },
                    params: instance.plugin.params(),
                    note_names: instance.plugin.note_names(),
                    sender: instance.plugin.param_sender(),
                    retirement: finished.0.clone(),
                    audio: AudioLease {
                        part: Some(part),
                        returned,
                        retirement: finished.0.clone(),
                        _lifetime: returning.lifetime.clone(),
                        prepared: (rate, block, offline, latency),
                    },
                };
                // Even a ticket abandoned during load returns its audio through
                // the same queue; final release never happens in the receiver.
                finished.0.0.unresponsive.store(false, Ordering::Release);
                let _ = reply.send(Ok(opened));
                drop(reply);
                drop(context);
                let mut disconnected = false;
                loop {
                    returning.poll();
                    // Bound the work per turn so hidden HWNDs and OLE keep
                    // receiving messages even with a full command queue.
                    for _ in 0..8 {
                        match incoming.try_recv() {
                            Ok(job) => {
                                let _context = crate::crash_context::enter(&identity);
                                job(&mut instance);
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                disconnected = true;
                                instance.editor = None;
                                break;
                            }
                        }
                    }
                    pump_plugin_messages();
                    if disconnected && returning.ready() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                drop(instance);
                drop(apartment);
            })
            .map_err(|e| format!("プラグインの所有スレッドを開始できません: {e}"))?;
        Ok(ticket)
    }

    fn ask<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Instance) -> Result<T, String> + Send + 'static,
    ) -> Result<Ticket<T>, String> {
        let (reply, mut ticket) = reply();
        ticket.owner = Some(self.retirement.clone());
        let abandoned = ticket.abandoned.clone();
        let owner = self.retirement.clone();
        self.commands
            .try_send(Box::new(move |instance| {
                if !abandoned.load(Ordering::Acquire) {
                    instance.serial = instance
                        .serial
                        .checked_add(1)
                        .expect("owner job sequence exhausted");
                    let result = f(instance);
                    // Liveness recovered; the abandoned value is still discarded.
                    // A permanently stopped call never reaches this boundary.
                    owner.0.unresponsive.store(false, Ordering::Release);
                    if !abandoned.load(Ordering::Acquire) {
                        let _ = reply.send(result);
                    }
                }
            }))
            .map_err(|_| "プラグインが応答しないか要求が満杯です".to_string())?;
        Ok(ticket)
    }

    pub fn quarantine(&self) {
        self.retirement
            .0
            .unresponsive
            .store(true, Ordering::Release);
    }

    pub fn capture(&self) -> Result<Ticket<PluginState>, String> {
        self.ask(|i| i.plugin.get_state().map_err(|e| e.to_string()))
    }

    pub fn apply(
        &self,
        state: Option<PluginState>,
        params: Vec<(u32, f64)>,
    ) -> Result<Ticket<()>, String> {
        self.ask(move |i| {
            if let Some(state) = state {
                i.plugin.set_state(&state).map_err(|e| e.to_string())?;
            }
            for (id, value) in params {
                if !i.plugin.set_param(id, value.clamp(0.0, 1.0)) {
                    return Err(format!("パラメーター {id} を変更できません"));
                }
            }
            Ok(())
        })
    }

    pub fn edits(&self) -> Result<Ticket<Edits>, String> {
        self.ask(|i| {
            i.plugin.follow_processor();
            Ok(Edits {
                serial: i.serial,
                gestures: i.plugin.handler().take_gestures(),
                restart_flags: i.plugin.handler().take_restart_flags(),
                note_names: i.plugin.note_names(),
                editor_visible: i.editor.as_ref().is_some_and(Editor::is_visible),
                editor_origin: i.editor.as_ref().map(Editor::origin).or_else(|| {
                    i.plugin
                        .shared()
                        .editor_position
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .saved
                }),
                editor_actions: i.plugin.take_editor_actions(),
                play_requests: i.editor.as_ref().map_or(0, Editor::take_play_requests),
                latency: i.plugin.latency(),
            })
        })
    }

    pub fn editor(&self, title: String, mut place: Placement) -> Result<Ticket<()>, String> {
        // A cross-thread owner HWND can make a hung plugin wait on GPUI. Each
        // instance has an independent top-level frame on its owner thread.
        place.owner = None;
        self.ask(move |i| {
            if let Some(editor) = &i.editor {
                editor.raise();
            } else {
                i.editor = Some(
                    i.plugin
                        .open_editor_at(&title, place)
                        .map_err(|e| e.to_string())?,
                );
            }
            Ok(())
        })
    }

    pub fn close_editor(&self) -> Result<Ticket<()>, String> {
        self.ask(|i| {
            i.editor = None;
            Ok(())
        })
    }

    /// Raise only an existing visible editor, on its owning GUI thread.
    pub fn raise_editor(&self) -> Result<Ticket<()>, String> {
        self.ask(|i| {
            if let Some(editor) = &i.editor
                && editor.is_visible()
            {
                editor.raise();
            }
            Ok(())
        })
    }

    pub fn editor_area(&self, area: crate::EditorArea) -> Result<Ticket<()>, String> {
        self.ask(move |i| {
            i.plugin.set_editor_area(area);
            Ok(())
        })
    }

    pub fn editor_bar(&self, bar: crate::EditorBar) -> Result<Ticket<()>, String> {
        self.ask(move |i| {
            i.plugin.set_editor_bar(bar);
            if let Some(editor) = &i.editor {
                editor.refresh_bar();
            }
            Ok(())
        })
    }

    pub fn caption(&self, caption: Caption) -> Result<Ticket<()>, String> {
        self.ask(move |i| {
            if let Some(editor) = &i.editor {
                editor.set_caption(caption);
            }
            Ok(())
        })
    }
}

fn reply<T>() -> (SyncSender<Result<T, String>>, Ticket<T>) {
    let (sender, reply) = mpsc::sync_channel(1);
    (
        sender,
        Ticket {
            owner: None,
            reply,
            abandoned: Arc::new(AtomicBool::new(false)),
            consumed: Cell::new(false),
        },
    )
}

fn load(open: Open) -> Result<Plugin, String> {
    let module = Arc::new(Module::load(&open.bundle).map_err(|e| e.to_string())?);
    let class = module
        .classes()
        .into_iter()
        .find(|c| c.cid == open.class)
        .ok_or_else(|| "プラグインのクラスが見つかりません".to_string())?;
    let plugin = Plugin::new(module, &class).map_err(|e| e.to_string())?;
    if let Some(state) = open.state {
        plugin.set_state(&state).map_err(|e| e.to_string())?;
    }
    let params = plugin.params();
    for (key, value) in open.params {
        let id = key
            .parse::<u32>()
            .ok()
            .filter(|id| params.iter().any(|p| p.id == *id))
            .or_else(|| {
                params
                    .iter()
                    .find(|p| p.title.eq_ignore_ascii_case(&key))
                    .map(|p| p.id)
            })
            .ok_or_else(|| format!("パラメーター {key} が見つかりません"))?;
        plugin.set_param(id, value.clamp(0.0, 1.0));
    }
    plugin.handler().take_gestures();
    plugin.handler().take_restart_flags();
    Ok(plugin)
}

/// OLE is initialized before loading any DLL, and released after all SDK objects.
/// The marker prevents moving the guard to another thread.
pub struct Apartment(std::marker::PhantomData<*const ()>);

impl Apartment {
    /// Initializes the current GUI thread before it loads any external plug-in code.
    pub fn new() -> Result<Self, String> {
        #[cfg(windows)]
        {
            // SAFETY: initializes this thread; Drop balances each successful call.
            let result =
                unsafe { windows_sys::Win32::System::Ole::OleInitialize(std::ptr::null()) };
            if result < 0 {
                return Err(format!("プラグインの OLE を初期化できません: {result:#x}"));
            }
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: balances the successful initialization on this same thread.
        unsafe {
            windows_sys::Win32::System::Ole::OleUninitialize()
        };
    }
}

/// Dispatch a bounded batch of hidden-window and timer messages on a dedicated
/// plugin owner thread. Never call this from an audio callback or the DAW UI.
pub fn pump_plugin_messages() {
    #[cfg(windows)]
    // SAFETY: drains only the calling owner thread's messages, including hidden
    // windows and thread timers; no GPUI windows are dispatched here.
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let mut message = std::mem::zeroed();
        for _ in 0..64 {
            if PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                break;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_reservations_bound_active_and_retiring_resources_and_reject_quarantined_classes() {
        let open = |class| Open {
            bundle: PathBuf::from("fixture.vst3"),
            class: [class; 16],
            state: None,
            params: Vec::new(),
            requires_process_main: false,
            sample_rate: 48_000.0,
            max_block: 512,
            offline: false,
        };
        let mut registry = Owners::default();
        let mut held = Vec::new();
        for _ in 0..MAX_OWNERS {
            held.push(registry.reserve(&open(1)).unwrap());
        }
        assert!(registry.reserve(&open(2)).err().unwrap().contains("上限"));
        held[0].0.finished.store(true, Ordering::Release);
        let other = registry.reserve(&open(2)).unwrap();
        other.0.unresponsive.store(true, Ordering::Release);
        held[1].0.finished.store(true, Ordering::Release);
        assert!(
            registry
                .reserve(&open(2))
                .err()
                .unwrap()
                .contains("別プロセス")
        );
        assert!(
            registry.reserve(&open(3)).is_ok(),
            "a different class still uses the freed slot"
        );
        other.0.finished.store(true, Ordering::Release);
        assert!(
            registry.reserve(&open(2)).is_ok(),
            "fully retired SDK resources no longer prevent opening"
        );
    }

    #[test]
    fn receipt_of_audio_alone_does_not_allow_the_owner_to_destroy_the_return_ring() {
        let (producer, returning) = rtrb::RingBuffer::new(1);
        // Model receipt before the lease's fields finish dropping.
        let owner = ReturnGuard {
            returning,
            received: true,
            lifetime: Arc::new(()),
        };
        let lease_lifetime = owner.lifetime.clone();
        assert!(!owner.ready());
        drop(producer);
        assert!(
            !owner.ready(),
            "the lease has not acknowledged producer destruction"
        );
        drop(lease_lifetime);
        assert!(owner.ready());
    }
}
