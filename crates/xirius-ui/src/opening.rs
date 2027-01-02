//! PRJ-029: one nonblocking replacement boundary for the window and its MCP connection.
use crate::elsewhere::Ahead;
use crate::studio::{FileRequest, Geometry, Studio};
use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};
use xirius_core::CmdError;
use xirius_core::session::opening::{OpenId, OpenJob, OpenRequest, OpenStatus, PreparedOpen};

thread_local! { static CACHED_PAINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
/// While the old song is only a preview, painting may consult existing caches
/// but must not revalidate files or request fresh directory/peak reads.
pub(crate) struct PaintScope(bool);
impl PaintScope {
    pub(crate) fn enter(active: bool) -> Self {
        let old = CACHED_PAINT.get();
        CACHED_PAINT.set(old || active);
        Self(old)
    }
}
impl Drop for PaintScope {
    fn drop(&mut self) {
        CACHED_PAINT.set(self.0);
    }
}
pub(crate) fn cached_paint() -> bool {
    CACHED_PAINT.get()
}

pub const TITLE: &str = "曲を開いています";
/// What cannot be done while another PC's song is operated (UI-391).
pub(crate) const NOT_HERE: &str = "この PC の曲は開けません";
pub const CANCELLING: &str = "中止しています";
pub const ADOPTING: &str = "開いています";
pub const BUSY: &str = "読み込み中は別の曲を開けません";
pub const CLOSE: &str = "中止して閉じますか";

pub(crate) enum Request {
    File(FileRequest, PathBuf),
    New,
    Sample,
    Core(OpenRequest),
}

type AfterOpen = Box<dyn FnOnce(&mut Studio)>;

pub(crate) struct Opening {
    command: Option<PreparedOpen>,
    replace: bool,
    pub job: Option<OpenJob>,
    /// What comes ahead of reading the song: another PC may have it open (PRJ-036).
    pub(crate) ahead: Ahead,
    id: OpenId,
    pending: Option<OpenRequest>,
    pull: Option<xirius_session::plugins::StatePull>,
    pub(crate) after: Option<AfterOpen>,
    pub since: Instant,
    pub status: OpenStatus,
    pub cancelled: bool,
    pub adopting: bool,
    pub confirm_close: bool,
    pub close_focus: bool,
    pub full_name: bool,
    pub name_focus: bool,
    pub cancel_hover: bool,
    last_display: Instant,
    last_spoken: Instant,
    pub announcement: String,
    sample: bool,
    /// The empty song is for the start screen (「閉じる」): no sound is started for it.
    pub(crate) to_home: bool,
    /// The person has answered 「変更を保存しますか」 for this open (PRJ-033).
    pub(crate) asked: bool,
    closing: Result<Option<xirius_session::cleanup::Closed>, String>,
    mcp: Option<xirius_mcp::Job>,
}

#[cfg(test)]
impl Opening {
    /// The plug-ins it still waits for, while it asks them for their states.
    pub(crate) fn awaited(&self) -> Option<Vec<xirius_core::id::PluginId>> {
        self.pull.as_ref().map(|pull| pull.unanswered())
    }
}

pub(crate) struct CloseJob {
    rx: std::sync::mpsc::Receiver<Result<usize, String>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl CloseJob {
    pub(crate) fn wait(self, within: Duration) -> usize {
        // design-lint: allow(ui-blocking-io) PRJ-031: worker-only helper; UI callers submit/poll and never call this boundary directly.
        let n = match self.rx.recv_timeout(within) {
            Ok(Ok(n)) => n,
            _ => 0,
        };
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        n
    }
}

impl Opening {
    /// The plugins' states it asked for are in, and the song is not being read yet.
    #[cfg(test)]
    pub(crate) fn states_ready(&self) -> bool {
        self.job.is_none() && self.pull.as_ref().is_some_and(|p| p.ready())
    }

    pub fn close_title(&self) -> &'static str {
        if self.adopting {
            "閉じますか"
        } else {
            CLOSE
        }
    }

    pub fn close_action(&self) -> &'static str {
        if self.adopting {
            "閉じる"
        } else {
            "中止して閉じる"
        }
    }
    pub fn visible(&self, now: Instant) -> bool {
        self.confirm_close
            || now.saturating_duration_since(self.since) >= crate::wait::OVERLAY_AFTER
    }
    pub fn title(&self) -> &'static str {
        if self.cancelled {
            CANCELLING
        } else if self.adopting {
            ADOPTING
        } else {
            TITLE
        }
    }
    pub fn can_cancel(&self) -> bool {
        !self.cancelled && !self.adopting
    }
    pub fn state(&self) -> &'static str {
        if self.cancelled {
            return "読み込み";
        }
        match self.status.stage {
            "writer" => "保存待ち",
            "lock" => "ロック待ち",
            _ => "読み込み",
        }
    }
    pub fn detail(&self) -> String {
        if let Some((pc, rest)) = self.ahead.line().filter(|_| !self.cancelled) {
            return format!("{pc}{rest}");
        }
        if self.status.reads == 0
            && !self.cancelled
            && matches!(self.status.stage, "writer" | "lock")
        {
            return self.state().into();
        }
        format!("{} {} ファイル", self.state(), count(self.status.reads))
    }
    /// The folder of the song it opens, until it is read.
    pub(crate) fn dir(&self) -> Option<&Path> {
        match &self.pending {
            Some(OpenRequest::Song(path) | OpenRequest::TakeOver { path, .. }) => Some(path),
            _ => None,
        }
    }

    /// The person agreed: the song is taken from the PC that has it (PRJ-036).
    pub(crate) fn take_over(&mut self) {
        if let Ahead::Agreed(mark) = &self.ahead
            && let Some(path) = self.dir().map(Path::to_path_buf)
        {
            self.pending = Some(OpenRequest::TakeOver {
                path,
                opening: mark.opening.clone(),
            });
        }
    }

    /// `ahead` as the card says it, with the song's `name` under it.
    pub(crate) fn show_ahead(&mut self, ahead: Ahead, name: PathBuf) {
        self.ahead = ahead;
        self.status.current = name;
        let said = self.detail();
        if self.can_cancel() && self.announcement != said {
            self.announcement = said;
        }
    }

    /// The song open here was let go of already (PRJ-036): the start screen's empty one takes
    /// its place, and nothing is asked or taken of it.
    pub(crate) fn song_gone(&mut self) {
        self.asked = true;
        self.to_home = true;
        if let Some(pull) = self.pull.take() {
            pull.cancel();
        }
    }

    fn update(&mut self, now: Instant, reduced: bool) {
        if self.cancelled {
            return;
        }
        let Some(latest) = self.job.as_ref().and_then(|job| job.progress.latest()) else {
            return;
        };
        self.display(latest, now, reduced);
    }
    fn display(&mut self, latest: OpenStatus, now: Instant, reduced: bool) {
        if self.cancelled {
            return;
        }
        let stage_changed = state_of(&latest) != state_of(&self.status);
        let interval = Duration::from_millis(if reduced { 1000 } else { 250 });
        if stage_changed || now.saturating_duration_since(self.last_display) >= interval {
            self.status = latest;
            self.last_display = now;
        }
        if stage_changed
            || now.saturating_duration_since(self.last_spoken) >= Duration::from_secs(5)
        {
            self.announcement = self.detail();
            self.last_spoken = now;
        }
    }
}
fn state_of(s: &OpenStatus) -> &str {
    match s.stage {
        "writer" => "save",
        "lock" => "lock",
        _ => "read",
    }
}
pub fn count(n: u64) -> String {
    let s = n.to_string();
    s.chars()
        .enumerate()
        .flat_map(|(i, c)| {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                vec![',', c]
            } else {
                vec![c]
            }
        })
        .collect()
}
fn empty() -> xirius_core::model::Project {
    xirius_core::model::Project::new(crate::song::EMPTY_NAME)
}
impl Studio {
    #[cfg(test)]
    pub(crate) fn wait_for_open_for_test(&mut self) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.opening.is_some() {
            assert!(Instant::now() < end);
            self.poll_opening();
            std::thread::yield_now();
        }
        self.keep.settle_recent();
        self.keep.poll_recent();
    }

    pub(crate) fn input_blocked(&self) -> bool {
        self.paints_from_caches()
            // Another device operates this one (ARC-063): its edits come in, this screen's do
            // not. The song is this PC's own all the while, and is painted as it is.
            || self.remote.operated()
    }

    /// Whether the song on screen is only a preview, so that painting asks for nothing new
    /// ([`PaintScope`]): this PC's own work holds it, or a song of the PC this one operates
    /// is on its way to replace it (UI-391).
    pub(crate) fn paints_from_caches(&self) -> bool {
        self.work_holds_input() || self.remote_opening_holds()
    }

    /// Whether this PC's own work on the song holds the input (opening, saving, preparing):
    /// the top bar says 「保存中」 meanwhile. Another PC operating this one is not such work.
    pub(crate) fn work_holds_input(&self) -> bool {
        self.opening.is_some()
            || self.transport.finishing_take
            || self.saving.is_some()
            || self.sound_preparing()
            || self.unsaved.is_some()
            || self.update.preparing()
            || self.update.launched()
            || self.inserts_wait.is_some()
    }
    /// Whether something short holds the window's input, and whether what comes meanwhile
    /// waits for it (`Some(true)`) or goes (`Some(false)`): a save until its veil (PRJ-031), a
    /// copy or a paste of inserts asking its plug-ins all the while (MIX-045).
    pub(crate) fn input_hold(&self) -> Option<bool> {
        match &self.saving {
            Some(save) => Some(save.defers_input()),
            None => self.inserts_wait.is_some().then_some(true),
        }
    }
    pub(crate) fn request_open_file(&mut self, request: FileRequest, path: &Path) -> bool {
        self.request_open(Request::File(request, path.to_path_buf()))
    }
    pub(crate) fn request_open(&mut self, request: Request) -> bool {
        if self.far_refuses(NOT_HERE) {
            return false;
        }
        if self.sound_preparing() || self.unsaved.is_some() {
            return false;
        }
        if self.opening.is_some() {
            self.warn(BUSY.into(), None);
            return false;
        }
        if self.saving.is_some()
            || self.transport.take.is_some()
            || self.export.running()
            || self.dawproject.is_some()
        {
            self.warn("録音・保存・書き出しの途中は曲を開けません".into(), None);
            return false;
        }
        let replace = !matches!(&request, Request::Core(OpenRequest::CopyVersion { .. }));
        // A command (the AI's, a script's) asks nobody: of a song another PC has open, it is
        // told that PC's name.
        let asks = !matches!(&request, Request::Core(_));
        let (request, sample) = match request {
            Request::File(FileRequest::OpenVersion(id), destination) => {
                (OpenRequest::Version { id, destination }, false)
            }
            Request::File(FileRequest::OpenDawproject, path) => {
                let media = crate::dawproject_ui::media_dir(self.os_files, &path);
                (OpenRequest::Dawproject { path, media }, false)
            }
            Request::File(_, path) => {
                if xirius_core::dawproject::is_dawproject(&path) {
                    let media = crate::dawproject_ui::media_dir(self.os_files, &path);
                    (OpenRequest::Dawproject { path, media }, false)
                } else {
                    (OpenRequest::Song(path), false)
                }
            }
            Request::New => (OpenRequest::Build(empty), false),
            Request::Sample => (OpenRequest::Build(crate::song::Song::sample_project), true),
            Request::Core(request) => (request, false),
        };
        let closing = if replace { self.closing() } else { Ok(None) };
        if let Err(e) = &closing {
            self.warn(e.clone(), None);
            return false;
        }
        self.popup = None;
        self.palette = None;
        self.clear_error();
        let ahead = if asks {
            Ahead::of(&request, self)
        } else {
            Ahead::Clear
        };
        let looks = matches!(ahead, Ahead::Looking(_));
        self.song.cancel_waiting_ai();
        self.open_generation += 1;
        let id = OpenId {
            job: self.open_generation,
            generation: self.open_generation,
        };
        let now = crate::wait::now();
        self.opening = Some(Opening {
            command: None,
            replace,
            job: None,
            id,
            ahead,
            pending: Some(request),
            pull: None,
            after: None,
            since: now,
            status: OpenStatus::default(),
            cancelled: false,
            adopting: false,
            confirm_close: false,
            close_focus: false,
            full_name: false,
            name_focus: false,
            cancel_hover: false,
            last_display: now,
            last_spoken: now,
            announcement: TITLE.into(),
            sample,
            to_home: false,
            asked: false,
            closing,
            mcp: None,
        });
        if !looks {
            self.leave_for_open();
        }
        true
    }

    /// The open goes on: the song open here begins to be left, or only copied from.
    pub(crate) fn leave_for_open(&mut self) {
        let Some(mut open) = self.opening.take() else {
            return;
        };
        // A device's knob still turning belongs to the song being left, on every way out
        // (N-par-1); not when the open is refused, nor when a version's copy leaves it open.
        if open.replace {
            self.device_sweep_end();
            // Not every way out passes the keeping (closing to the start screen does not).
            self.keep.abandon = self.empty_draft();
        }
        if let Some(path) = open.dir() {
            self.stop_tidy(path);
        }
        self.transport.pause();
        self.pc_keys_release();
        self.roll.cancel();
        self.sound_roll_audition();
        self.preparing = None;
        // Both remote and local owner requests return identified value receipts;
        // state collection never enters an SDK on the window thread.
        // Writer flush and candidate construction belong to OpenJob.
        // A version command copies an existing snapshot; it must not turn live
        // plugin state into new edits on the song that remains open.
        if open.replace {
            open.pull = self.transport.host_mut().map(|h| h.begin_pull_states());
        }
        // The plug-ins are waited for from now.
        open.since = crate::wait::now();
        open.status.stage = "writer";
        self.opening = Some(open);
    }
    pub(crate) fn after_open(&mut self, after: impl FnOnce(&mut Studio) + 'static) {
        self.opening.as_mut().expect("an open request").after = Some(Box::new(after));
    }

    pub(crate) fn cancel_opening(&mut self) {
        if let Some(open) = &mut self.opening
            && open.can_cancel()
            && open.job.as_ref().is_none_or(|j| j.cancel())
        {
            open.cancelled = true;
            open.announcement = CANCELLING.into();
            self.open_generation += 1;
            self.fail_macro("マクロの操作を中止しました".into());
        }
    }
    /// 「戻る」 to the question whether to close while a song opens: the window stays, and an
    /// update that waited for the close is called off (UI-282).
    pub(crate) fn keep_open_window(&mut self) {
        if let Some(open) = &mut self.opening {
            open.confirm_close = false;
        }
        self.drop_update_install("更新を取りやめました".into());
    }
    pub(crate) fn opening_key(&mut self, key: &str) -> bool {
        let Some(open) = &mut self.opening else {
            // A song of the PC this one operates: the host takes no 中止, the keys wait.
            return self.remote_opening_holds();
        };
        if open.confirm_close {
            match key {
                "escape" => self.keep_open_window(),
                "tab" | "left" | "right" => open.close_focus = !open.close_focus,
                "enter" if open.close_focus => self.accept_open_close(),
                "enter" => self.keep_open_window(),
                _ => {}
            }
        } else if key == "escape" {
            self.cancel_opening();
        } else if key == "tab" {
            open.name_focus = !open.name_focus;
        } else if key == "enter" && !open.name_focus {
            self.cancel_opening();
        }
        true
    }
    pub(crate) fn accept_open_close(&mut self) {
        // Disconnecting the receivers delegates both sessions' destruction to
        // the owner worker. No join or session Drop occurs on the window thread.
        if let Some(open) = self.opening.take() {
            use std::sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            };
            // Not what the next start opens (the start screen shows, UI-350): `app.recent`
            // reports it as `open`, the screen the window closed on.
            let last = match self.song.record_dir() {
                Some(dir) => crate::keep::LastOpen::Song(dir),
                None if self.song.is_sample() => crate::keep::LastOpen::Sample,
                None => crate::keep::LastOpen::Empty,
            };
            self.keep.closed_with(&last);
            let root = self.keep.root().map(Path::to_path_buf);
            let later = self.os_files.then(crate::notice::later_path);
            let done = if let Some(job) = &open.job {
                if !open.adopting {
                    job.cancel();
                }
                job.finished.clone()
            } else {
                let session = self.song.take_session_for_save();
                let done = Arc::new(AtomicBool::new(false));
                let ended = done.clone();
                std::thread::spawn(move || {
                    drop(session);
                    ended.store(true, Ordering::Release);
                });
                done
            };
            let closing = open.closing;
            drop(open.job);
            let stop = Arc::new(AtomicBool::new(false));
            let halted = stop.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            // No Studio/Window is captured. A close keeps the previous last-open
            // record and records deferred cleanup before waiting for owner retirement.
            std::thread::spawn(move || {
                if root.is_some()
                    && let (Some(later), Ok(Some(closed))) = (&later, &closing)
                {
                    let _ = crate::notice::leave_later(later, &[closed.dir().to_path_buf()]);
                }
                while !done.load(Ordering::Acquire) && !halted.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let result = if done.load(Ordering::Acquire) && !halted.load(Ordering::Acquire) {
                    let _apartment = xirius_session::os::apartment();
                    closing.and_then(|closed| {
                        closed.map_or(Ok(0), |c| {
                            c.run(&halted)
                                .map(|out| out.data["moved"].as_array().map_or(0, Vec::len))
                                .map_err(|e| e.to_string())
                        })
                    })
                } else {
                    Ok(0)
                };
                let _ = tx.send(result);
            });
            self.open_closing = Some(CloseJob { rx, stop });
            self.song.session_mut().fail_closed();
        }
        self.open_generation += 1;
        self.leaving_ready = true;
        self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
    }
    /// Only called after the real window has gone, sharing its existing shutdown budget.
    #[cfg(test)]
    pub(crate) fn wait_open_close(&mut self, within: Duration) -> usize {
        let Some(close) = self.open_closing.take() else {
            return 0;
        };
        close.wait(within)
    }

    pub(crate) fn opening_press(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        let Some(open) = &self.opening else {
            return self.remote_opening_holds();
        };
        if open.confirm_close {
            let (back, close) = crate::opening_view::close_buttons(g);
            if back.contains(x, y) {
                self.keep_open_window();
            } else if close.contains(x, y) {
                self.accept_open_close();
            }
        } else if open.visible(crate::wait::now())
            && open.can_cancel()
            && crate::opening_view::cancel_rect(g).contains(x, y)
        {
            self.cancel_opening();
        }
        true
    }
    pub(crate) fn poll_opening(&mut self) -> bool {
        let Some(open) = &mut self.opening else {
            return false;
        };
        if open.pending.is_some() {
            if open.cancelled {
                let mut open = self.opening.take().unwrap();
                if let Some(pull) = open.pull.take() {
                    pull.cancel();
                }
                let error: CmdError = std::io::Error::from(std::io::ErrorKind::Interrupted).into();
                if let Some(command) = open.command.take() {
                    let _ = command.fail(self.song.session_mut(), error.clone());
                }
                if let Some(job) = open.mcp.take() {
                    job.answer(Err(error));
                }
                return true;
            }
            // PRJ-036: before anything of the song open here is touched.
            if self.poll_look() {
                return true;
            }
            let open = self.opening.as_mut().unwrap();
            // PRJ-035: the plugins that fail or are late keep the state the song has for them;
            // the wait is over the frames, never inside a callback.
            let mut left = crate::left_out::Left::default();
            if let Some(mut pull) = open.pull.take() {
                let waited = crate::wait::now().saturating_duration_since(open.since);
                pull.reconcile(&self.song.project());
                // The ARA plugins' archives come over the frames too (PLG-036).
                let mut ara_late = false;
                let waiting = self.states_awaited(&mut pull, waited) || {
                    ara_late = self.transport.host().is_some_and(|h| h.take_ara_arrived());
                    ara_late && waited < xirius_session::ara::STORE_WAIT
                };
                if waiting {
                    self.opening.as_mut().unwrap().pull = Some(pull);
                    return true;
                }
                left = self.settle_states(&pull, waited);
                left.ara = ara_late;
                // At the cursor, as a close takes them (UI-354): a step of this capture's own
                // is no edit to ask about.
                if let Some(host) = self.transport.host_mut() {
                    let taken = xirius_session::host::collect_pulled_in_place(
                        self.song.session_mut(),
                        host,
                        &pull,
                    );
                    left.taken(&pull, &taken, waited);
                }
            }
            // PRJ-033: the person says whether an unsaved song is saved before another takes
            // its place; a script's open (MCP, AI) never asks. A plugin that may hold an edit it
            // could not say is asked about too.
            let open = self.opening.as_ref().unwrap();
            let may_ask =
                open.replace && !open.asked && open.mcp.is_none() && open.command.is_none();
            if may_ask
                && let Some(new_song) = self
                    .save_ask()
                    .or_else(|| left.may_hold_edits().then(|| self.song.dir().is_none()))
            {
                let open = self.opening.take().unwrap();
                self.ask_save(crate::unsaved::After::Open(Box::new(open)), new_song, left);
                return true;
            }
            // The PC that has the song is asked last: nothing here can call the open off by now
            // but the person.
            if self.poll_ask() {
                return true;
            }
            let open = self.opening.as_mut().unwrap();
            let session = self.song.take_session_for_save();
            let started = if let Some(command) = &open.command {
                open.pending.take();
                OpenJob::start_prepared(session, command.clone(), open.id)
            } else {
                let request = open.pending.take().unwrap();
                // A song kept by the person starts from what was last saved (PRJ-032); a draft
                // has nothing saved to start from and goes on where it was.
                let from_saved = matches!(&request,
                    OpenRequest::Song(path) | OpenRequest::TakeOver { path, .. }
                    if !self.keep.is_draft_dir(path));
                if from_saved {
                    OpenJob::start_from_saved(session, request, open.id)
                } else {
                    OpenJob::start(session, request, open.id)
                }
            };
            match started {
                Ok(job) => open.job = Some(job),
                Err(e) => {
                    self.song.finish_session_save(*e.session, false);
                    self.open_preflight_failed(e.error.into());
                    return true;
                }
            }
        }
        let open = self.opening.as_mut().unwrap();
        open.update(crate::wait::now(), self.ai.motion.reduced);
        let job = open.job.as_ref().unwrap();
        if let Ok(ready) = job.try_ready() {
            let valid = ready.id == open.id
                && ready.id.generation == self.open_generation
                && !open.cancelled;
            // Commit is offered only after the visible controls no longer promise
            // cancellation. Worker publication/notification/Drop may take time.
            if valid {
                open.adopting = true;
                open.announcement = ADOPTING.into();
            }
            job.decide(ready.id, valid);
        }
        let result = match job.try_finish() {
            Err(TryRecvError::Empty) => return true,
            other => other,
        };
        let mut open = self.opening.take().unwrap();
        let mut command_result = None;
        let result = match result {
            Err(_) => {
                self.song.session_mut().fail_closed();
                Err(CmdError::io("曲の読み込みとの接続が切れました"))
            }
            Ok(mut outcome) => {
                command_result = outcome.command_result.take();
                let valid = outcome.id == open.id
                    && outcome.id.generation == self.open_generation
                    && !open.cancelled;
                if outcome.result.is_ok() && !valid {
                    // A stale successful payload must never be installed or dropped here.
                    std::thread::spawn(move || drop(outcome));
                    self.song.session_mut().fail_closed();
                    Err(CmdError::conflict("古い読み込みの結果を破棄しました"))
                } else {
                    let result = outcome.result;
                    self.song.finish_session_save(outcome.session, false);
                    if result.is_ok() && open.replace {
                        let draft = self
                            .song
                            .record_dir()
                            .is_some_and(|dir| self.keep.is_draft_dir(&dir));
                        self.song.opened(open.sample, draft);
                        self.skip_preparation_once |= open.to_home;
                        self.open_adopted(std::mem::replace(&mut open.closing, Ok(None)));
                        if let Some(skipped) = outcome.skipped {
                            self.dawproject_skipped(skipped);
                        }
                    }
                    result
                }
            }
        };
        if let Err(error) = &result
            && error.io_kind != Some(std::io::ErrorKind::Interrupted)
        {
            self.warn(format!("曲を開けません（{error}）"), None);
        }
        if result.is_ok()
            && let Some(after) = open.after.take()
        {
            after(self);
        }
        if result.is_ok() && open.replace {
            self.drop_closed_notice();
            self.tell_arrival();
        }
        if let Some(job) = open.mcp.take() {
            job.answer(result.and_then(|()| {
                command_result
                    .unwrap_or_else(|| Err(CmdError::io("読み込みの応答を受け取れませんでした")))
            }));
        }
        true
    }
    fn open_adopted(&mut self, closing: Result<Option<xirius_session::cleanup::Closed>, String>) {
        // The regular logical switch is shared with setup helpers. Recent-list
        // filesystem work is deferred separately, never part of this callback.
        self.song_replaced_with(closing, true);
    }
    pub(crate) fn open_command(&mut self, command: &str, args: serde_json::Value) -> bool {
        if self.input_blocked() {
            self.warn(BUSY.into(), None);
            return false;
        }
        self.device_sweep_end();
        let Some(raw) = args.as_object() else {
            return false;
        };
        match self.song.session_mut().prepare_open(
            command,
            raw,
            &xirius_core::session::RunOptions::human(),
        ) {
            Ok(Ok(request)) => self.request_prepared(request),
            Ok(Err(_)) => true,
            Err(e) => {
                self.warn(e.to_string(), None);
                false
            }
        }
    }
    pub(crate) fn open_mcp(&mut self, job: xirius_mcp::Job) {
        match self
            .song
            .session_mut()
            .prepare_open(&job.command, &job.raw, &job.opts)
        {
            Ok(Ok(mut request)) => {
                request.persist_after(job.save);
                if self.request_prepared(request) {
                    self.opening.as_mut().unwrap().mcp = Some(job);
                } else {
                    job.answer(Err(CmdError::conflict(BUSY)));
                }
            }
            Ok(Err(reply)) => job.answer(Ok(reply)),
            Err(e) => job.answer(Err(e)),
        }
    }

    fn request_prepared(&mut self, prepared: PreparedOpen) -> bool {
        if self.request_open(Request::Core(prepared.request.clone())) {
            self.opening.as_mut().unwrap().command = Some(prepared);
            true
        } else {
            let _ = prepared.fail(self.song.session_mut(), CmdError::conflict(BUSY));
            false
        }
    }
    /// 「保存しない」: the open goes on; the changes stay in the song's draft (PRJ-033).
    pub(crate) fn open_without_saving(&mut self, mut open: Opening) {
        open.asked = true;
        self.opening = Some(open);
    }

    pub(crate) fn abandon_state_open(&mut self, mut open: Opening) {
        // The song stays open: its draft is the person's again.
        self.keep.trash = None;
        let error: CmdError = std::io::Error::from(std::io::ErrorKind::Interrupted).into();
        if let Some(command) = open.command.take() {
            let _ = command.fail(self.song.session_mut(), error.clone());
        }
        if let Some(job) = open.mcp.take() {
            job.answer(Err(error));
        }
    }

    /// The song cannot be opened, and nothing of the one open here was touched: `why` is said.
    pub(crate) fn open_not_begun(&mut self, why: &str) {
        if let Some(open) = self.opening.take() {
            self.abandon_state_open(open);
        }
        self.warn(why.into(), None);
    }

    fn open_preflight_failed(&mut self, error: CmdError) {
        self.keep.trash = None;
        if let Some(mut open) = self.opening.take() {
            if let Some(pull) = open.pull.take() {
                pull.cancel();
            }
            if let Some(command) = open.command.take() {
                let _ = command.fail(self.song.session_mut(), error.clone());
            }
            if let Some(job) = open.mcp.take() {
                job.answer(Err(error.clone()));
            }
        }
        self.warn(error.to_string(), None);
    }
}
#[cfg(test)]
mod tests;
