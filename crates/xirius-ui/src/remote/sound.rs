//! The sound's own threads (ENG-082): on the host, the heard audio read, encoded and sent; on
//! the near side, the packets taken as they arrive and the output topped up. Neither waits
//! for the screen's thread, so a screen held up (a heavy song, a busy PC) leaves the sound
//! playing on. The screen's thread only starts and stops them and reads what they publish.
//!
//! These are ordinary threads: they lock and allocate. The audio callbacks they feed stay as
//! they are (no lock, no allocation): the port is a queue the callback reads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xirius_remote::proto;
use xirius_session::output::{Output, OutputMode};
use xirius_session::remote_audio::{self, Bitrate, Heard, Stats};

use super::host::TapSlot;
use super::wire::{SoundIn, SoundOut};

/// How often the near side tops its output up when no packet comes: well inside the 20 ms
/// it keeps queued ([`remote_audio::play::LEAD_MS`]).
const NEAR_EVERY: Duration = Duration::from_millis(2);
/// How often the host reads its heard audio: a quarter of a packet.
const HOST_EVERY: Duration = Duration::from_millis(5);

/// What the screen's thread and a sound thread share: memory only, each holds it for a copy.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // design-lint: allow(ui-blocking-io) ENG-082: memory only, held by either side for a copy; never across I/O or the audio callback.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a sound thread and the screen's thread share of its running.
#[derive(Default)]
struct Beat {
    stop: AtomicBool,
    /// The most a round of the thread's loop ran past its plan since the tests last looked,
    /// in microseconds: how long the machine held the thread up.
    #[cfg(test)]
    late_us: std::sync::atomic::AtomicU64,
    /// Of those rounds, the most its wait ran past the wait planned, in microseconds.
    #[cfg(test)]
    overslept_us: std::sync::atomic::AtomicU64,
    /// Of those rounds, the most time spent outside the wait (the work), in microseconds.
    #[cfg(test)]
    worked_us: std::sync::atomic::AtomicU64,
}

impl Beat {
    fn going(&self) -> bool {
        !self.stop.load(Ordering::Acquire)
    }

    /// A round of the loop: `worked` outside its wait, `slept` in the wait, of which `planned`
    /// was meant.
    fn round(&self, worked: Duration, slept: Duration, planned: Duration) {
        #[cfg(test)]
        {
            let us = |d: Duration| d.as_micros() as u64;
            let late = (worked + slept).saturating_sub(planned);
            self.late_us.fetch_max(us(late), Ordering::AcqRel);
            let overslept = slept.saturating_sub(planned);
            self.overslept_us.fetch_max(us(overslept), Ordering::AcqRel);
            self.worked_us.fetch_max(us(worked), Ordering::AcqRel);
        }
        #[cfg(not(test))]
        let _ = (worked, slept, planned);
    }
}

/// How long the machine held a sound thread up at most since the tests last looked
/// ([`Late::total`]), and of that, the longest wait past its plan and the longest work of a
/// round (each the most of any round, not of the same one).
#[cfg(test)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Late {
    pub(crate) total: Duration,
    pub(crate) overslept: Duration,
    pub(crate) worked: Duration,
}

#[cfg(test)]
impl std::fmt::Debug for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} (overslept {:?}, worked {:?})",
            self.total, self.overslept, self.worked
        )
    }
}

/// A thread that stops when this is dropped, and is gone by the time the drop returns. It
/// runs above the ordinary threads (below the audio callback), so a busy machine holds it up
/// less.
struct Running {
    beat: Arc<Beat>,
    thread: Option<JoinHandle<()>>,
    /// Held by the thread while it runs: the tests see it gone.
    #[cfg(test)]
    alive: std::sync::Weak<()>,
}

#[cfg(test)]
thread_local! {
    /// Sound threads started from this thread: a test's own, whatever runs beside it.
    static STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many sound threads this thread has started.
#[cfg(test)]
pub(crate) fn started() -> usize {
    STARTED.with(std::cell::Cell::get)
}

impl Running {
    fn spawn(name: &str, f: impl FnOnce(&Beat) + Send + 'static) -> Running {
        #[cfg(test)]
        STARTED.with(|n| n.set(n.get() + 1));
        let beat = Arc::new(Beat::default());
        let on = beat.clone();
        let token = Arc::new(());
        #[cfg(test)]
        let alive = Arc::downgrade(&token);
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _token = token;
                let _raised = xirius_engine::rt::FeedThread::join();
                f(&on);
            })
            .ok();
        Running {
            beat,
            thread,
            #[cfg(test)]
            alive,
        }
    }
}

#[cfg(test)]
impl Running {
    /// How long the machine held the thread up at most since the last call.
    fn take_late(&self) -> Late {
        let take =
            |at: &std::sync::atomic::AtomicU64| Duration::from_micros(at.swap(0, Ordering::AcqRel));
        Late {
            total: take(&self.beat.late_us),
            overslept: take(&self.beat.overslept_us),
            worked: take(&self.beat.worked_us),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.beat.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            // design-lint: allow(ui-blocking-io) ENG-082: the thread looks at the flag every few milliseconds; the output it closes was closed on this thread before.
            let _ = thread.join();
        }
    }
}

/// What the near side's sound thread publishes, and what it is told.
#[derive(Default)]
struct NearShared {
    mode: OutputMode,
    max_ms: i64,
    heard: Option<Heard>,
    stats: Option<Stats>,
    starved: u64,
}

/// The host's sound on this device's output, on a thread of its own.
pub(crate) struct NearSound {
    shared: Arc<Mutex<NearShared>>,
    _running: Running,
}

impl NearSound {
    /// Starts taking the sound from `input`. Nothing is opened until the first packet: a
    /// host that never plays opens no output here.
    pub(crate) fn start(input: Box<dyn SoundIn>, mode: OutputMode, max_ms: i64) -> NearSound {
        let shared = Arc::new(Mutex::new(NearShared {
            mode,
            max_ms,
            ..NearShared::default()
        }));
        let on = shared.clone();
        let running = Running::spawn("remote sound in", move |beat| near_run(input, &on, beat));
        NearSound {
            shared,
            _running: running,
        }
    }

    /// The output and the buffer's limit by the path, as they are now.
    pub(crate) fn set(&self, mode: OutputMode, max_ms: i64) {
        let mut s = lock(&self.shared);
        s.mode = mode;
        s.max_ms = max_ms;
    }

    /// The host's transport at the sound leaving this device's output; None before any.
    pub(crate) fn heard(&self) -> Option<Heard> {
        lock(&self.shared).heard
    }

    pub(crate) fn stats(&self) -> Option<Stats> {
        lock(&self.shared).stats
    }

    /// Frames the output found nothing queued for, since it opened: gaps in the sound.
    #[cfg(test)]
    pub(crate) fn starved(&self) -> u64 {
        lock(&self.shared).starved
    }

    #[cfg(test)]
    pub(crate) fn alive(&self) -> std::sync::Weak<()> {
        self._running.alive.clone()
    }

    /// How long the machine held the thread up at most since the last call.
    #[cfg(test)]
    pub(crate) fn take_late(&self) -> Late {
        self._running.take_late()
    }
}

struct Opened {
    player: remote_audio::Player,
    // Kept for as long as the player feeds it; closed on this thread.
    _output: Output,
}

fn open(mode: OutputMode) -> Result<Opened, String> {
    let (audio, control) = remote_audio::play::engine()?;
    let player = remote_audio::Player::new(control.audition())?;
    let output = Output::start(mode, audio)?.ok_or("オーディオ出力がありません")?;
    Ok(Opened {
        player,
        _output: output,
    })
}

fn near_run(mut input: Box<dyn SoundIn>, shared: &Mutex<NearShared>, beat: &Beat) {
    let mut opened: Option<Opened> = None;
    // No output could be opened: the sound is lost to this device, and not tried again.
    let mut failed = false;
    while beat.going() {
        let began = Instant::now();
        let mut packet = input.next(NEAR_EVERY);
        let slept = began.elapsed();
        let (mode, max_ms) = {
            let s = lock(shared);
            (s.mode, s.max_ms)
        };
        while let Some(p) = packet.take() {
            if opened.is_none() && !failed && mode != OutputMode::None {
                opened = open(mode).ok();
                failed = opened.is_none();
            }
            if let Some(o) = &mut opened {
                o.player.set_max_ms(max_ms);
                o.player.push(&p);
            }
            packet = input.next(Duration::ZERO);
        }
        if let Some(o) = &mut opened {
            o.player.pump();
            let mut s = lock(shared);
            s.heard = o.player.heard();
            s.stats = Some(o.player.stats());
            s.starved = o.player.starved();
        }
        beat.round(began.elapsed().saturating_sub(slept), slept, NEAR_EVERY);
    }
}

/// The host's heard audio, read, encoded and sent on a thread of its own while the other
/// device uses the song.
pub(crate) struct HostSound {
    relayed: Arc<AtomicBool>,
    sending: Arc<AtomicBool>,
    _running: Running,
}

impl HostSound {
    /// Reads each player's heard audio as `slot` is handed it, and sends it to `out`.
    pub(crate) fn start(slot: TapSlot, out: Arc<dyn SoundOut>, relayed: bool) -> HostSound {
        let flag = Arc::new(AtomicBool::new(relayed));
        let sending = Arc::new(AtomicBool::new(false));
        let (r, s) = (flag.clone(), sending.clone());
        let running = Running::spawn("remote sound out", move |beat| {
            host_run(&slot, &*out, &r, &s, beat);
        });
        HostSound {
            relayed: flag,
            sending,
            _running: running,
        }
    }

    /// The path goes through a relay (a lower bit rate) or not.
    pub(crate) fn set_relayed(&self, relayed: bool) {
        self.relayed.store(relayed, Ordering::Release);
    }

    /// Whether a player's sound is being sent: the position goes with it then.
    pub(crate) fn sending(&self) -> bool {
        self.sending.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn alive(&self) -> std::sync::Weak<()> {
        self._running.alive.clone()
    }

    /// How long the machine held the thread up at most since the last call.
    #[cfg(test)]
    pub(crate) fn take_late(&self) -> Late {
        self._running.take_late()
    }
}

pub(crate) fn bitrate(relayed: bool) -> Bitrate {
    if relayed {
        Bitrate::Kbps96
    } else {
        Bitrate::Kbps160
    }
}

fn host_run(
    slot: &TapSlot,
    out: &dyn SoundOut,
    relayed: &AtomicBool,
    sending: &AtomicBool,
    beat: &Beat,
) {
    let mut sender: Option<(xirius_engine::tap::HeardTap, remote_audio::Sender)> = None;
    while beat.going() {
        let began = Instant::now();
        let fresh = lock(slot).take();
        if let Some((tap, rate)) = fresh {
            // A new player: its sound from the start, the old one's let go.
            sender = remote_audio::Sender::new(rate).ok().map(|s| (tap, s));
            sending.store(sender.is_some(), Ordering::Release);
        }
        if let Some((tap, s)) = &mut sender {
            let wanted = bitrate(relayed.load(Ordering::Acquire));
            if s.bitrate() != wanted {
                s.set_bitrate(wanted);
            }
            s.pump(tap, &mut |packet| {
                let mut d = Vec::with_capacity(packet.len() + 1);
                d.push(proto::Datagram::Sound as u8);
                d.extend_from_slice(packet);
                out.send(d);
            });
        }
        let worked = began.elapsed();
        // design-lint: allow(ui-blocking-io) ENG-082: the host's sound thread, not the screen's.
        std::thread::sleep(HOST_EVERY);
        beat.round(worked, began.elapsed().saturating_sub(worked), HOST_EVERY);
    }
}
