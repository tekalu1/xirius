//! UI-288: file writes leave the window thread; only their completed session comes back.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use xirius_core::error::{CmdError, CmdResult, ErrorCode, PluginStateFailure};
use xirius_core::session::{RunOptions, RunResult, SaveProgress, Session};

use crate::studio::{FileRequest, Geometry, Rect, Studio};
use crate::toast::{Answer, Toast};

/// What cannot be done while another PC's song is operated (UI-391).
const NOT_SAVED_HERE: &str = "この PC には保存できません";

#[derive(Clone, Debug)]
pub(crate) enum Leave {
    File(FileRequest, PathBuf),
    New,
    Sample,
    Close,
    Dawproject(PathBuf),
    Version(String),
    /// Another PC takes the song over (PRJ-036).
    Elsewhere(crate::elsewhere::Going),
}

pub(crate) struct Saving {
    pub(crate) device_entry: Option<Geometry>,
    pub(crate) palette_query: Option<&'static str>,
    operation: Option<&'static str>,
    mcp: Option<McpSave>,
    command: Option<SaveCommand>,
    work: Work,
    pub since: Instant,
    pub progress: Arc<SaveProgress>,
    pub target: Option<PathBuf>,
    pub(crate) leaving: Option<Leave>,
    after_open: Option<crate::opening::Opening>,
    draft: Option<PathBuf>,
    pub(crate) close_when_done: bool,
    /// The person said the song's unwritten changes may be lost (UI-282: 「保存せずに進む」 on
    /// a song whose record could not be written): writes that fail again do not stop the close.
    lose_unwritten: bool,
    stop_take: bool,
    record_error: Option<String>,
    /// The pointer is over 「中止 Esc」 (it lights as on the opening card).
    pub(crate) cancel_hover: bool,
    /// The keys and the roll still held when the veil comes are let go then, as a save lets
    /// them go when it starts: a release after the veil does not reach them (PLG-021).
    let_go_at_veil: bool,
    /// The plugins it went on without, said once it is written (PRJ-035).
    left: crate::left_out::Left,
    /// State collection alone cannot clear a failure before its writes finish.
    captured_states: bool,
    explicit_retry: bool,
    /// A save started before a newer failure cannot acknowledge that failure.
    retry_generation: u64,
    graph_retry: Option<xirius_session::host::GraphRetry>,
}

struct McpSave {
    job: xirius_mcp::Job,
    result: Option<RunResult>,
    before: crate::ai::Before,
    /// The screen tells what came of it (the AI's row and pop-over). A look answered while
    /// the person works is not told (MCP-009).
    told: bool,
}
type SaveCommand = (
    String,
    serde_json::Map<String, serde_json::Value>,
    RunOptions,
    bool,
);
impl McpSave {
    fn command(&self) -> Option<SaveCommand> {
        self.result.is_none().then(|| {
            (
                self.job.command.clone(),
                self.job.raw.clone(),
                self.job.opts.clone(),
                self.job.save,
            )
        })
    }
}

enum Work {
    States(Box<xirius_session::plugins::StatePull>),
    Writing(JoinHandle<(Session, CmdResult<Option<RunResult>>)>),
}

impl Saving {
    /// The plug-ins it still waits for, while it asks them for their states.
    #[cfg(test)]
    pub(crate) fn awaited(&self) -> Option<Vec<xirius_core::id::PluginId>> {
        match &self.work {
            Work::States(pull) => Some(pull.unanswered()),
            Work::Writing(_) => None,
        }
    }

    // An edit or look lends the session to its owner. Even after 200 ms
    // the window must replay a press, motion and release together (#278).
    pub(crate) fn borrows_session(&self) -> bool {
        !self.close_when_done
            && !self.explicit_retry
            && self.leaving.is_none()
            && self.target.is_none()
            && (self.mcp.is_some()
                || self
                    .command
                    .as_ref()
                    .is_some_and(|c| c.0 == "browser.preset.list"))
    }

    pub fn defers_input(&self) -> bool {
        self.target.is_none() && self.leaving.is_none() && !self.veil()
    }
    pub fn veil(&self) -> bool {
        !self.borrows_session()
            && crate::wait::now().saturating_duration_since(self.since)
                >= crate::wait::OVERLAY_AFTER
    }
    /// Only a look at the song (MCP-009): the session is with the worker, and nothing of the
    /// song is written, now or once it is back.
    fn only_looks(&self) -> bool {
        let command = self
            .mcp
            .as_ref()
            .map(|m| m.job.command.as_str())
            .or(self.command.as_ref().map(|c| c.0.as_str()));
        command.is_some_and(crate::ai::looks_only)
            && self.mcp.as_ref().is_none_or(|m| m.result.is_none())
            && self.target.is_none()
            && self.leaving.is_none()
            && self.after_open.is_none()
    }
    /// 「中止」: until the plug-ins have said their state nothing is written, so any save the
    /// person asked for, and a close, can still be called off; 「別名で保存」 while it writes too.
    pub fn cancellable(&self) -> bool {
        (self.target.is_some() || matches!(self.work, Work::States(_)))
            && !matches!(self.leaving, Some(Leave::Elsewhere(_)))
            && self.mcp.is_none()
            && self.command.is_none()
    }
    /// 「別名で保存」 by hand: it copies the song, and shows how far it is.
    pub fn copies(&self) -> bool {
        self.target.is_some() && self.mcp.is_none() && self.command.is_none()
    }
    pub fn label(&self) -> &'static str {
        if let Some(label) = self.operation {
            label
        } else if self.copies() {
            "別名で保存しています"
        } else {
            "保存しています"
        }
    }
}

pub fn failure_text(error: &CmdError) -> String {
    if let Some(reason) = error.save_reason {
        return format!("保存できません（{}）", plugin_failure_reason(reason));
    }
    use std::io::ErrorKind::*;
    match error.io_kind {
        Some(StorageFull | QuotaExceeded) => "ディスクの空きが足りないため保存できません".into(),
        Some(PermissionDenied | ReadOnlyFilesystem) => {
            "このフォルダーには書き込めないため保存できません".into()
        }
        Some(NotFound) => "保存先のフォルダーが見つからないため保存できません".into(),
        _ => error.os_message.as_ref().map_or_else(
            || "保存できません".into(),
            |os| format!("保存できません（{os}）"),
        ),
    }
}

/// Something was tried on the disk and failed (a full disk, a plugin's state not taken), as
/// against a save refused before anything was written (a permission, an answer awaited).
fn tried_to_write(error: &CmdError) -> bool {
    matches!(error.code, ErrorCode::Io | ErrorCode::Corrupt)
        || error.io_kind.is_some()
        || error.save_reason.is_some()
}

fn plugin_failure_reason(reason: PluginStateFailure) -> &'static str {
    match reason {
        PluginStateFailure::Timeout => {
            "プラグインの状態取得が時間内に完了しません。未保存の変更が残っています"
        }
        PluginStateFailure::Capture => {
            "プラグインの状態を取得できません。未保存の変更が残っています"
        }
        PluginStateFailure::Transfer => {
            "プラグインの状態を引き継げません。未保存の変更が残っています"
        }
        PluginStateFailure::EditPending => ARA_LATE_LEAVING,
    }
}

/// A plain save whose ARA plugin's edit had not come.
pub(crate) const ARA_LATE: &str =
    "プラグインの編集がまだ届いていないため、届いた分で保存しました。届くと未保存に戻ります";
/// Leaving the song while an ARA plugin's edit had not come.
pub(crate) const ARA_LATE_LEAVING: &str =
    "プラグインの編集が届きません。未保存の変更が残っています";

/// The person's documents.
fn documents() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join("Documents"))
}

/// What the folder the song in `song` is in is called on another PC's screen: 「ドキュメント」 as
/// the system calls the documents, any other by its last name alone, never by its path. `None`
/// for one without a name.
pub(crate) fn folder_shown(song: &std::path::Path) -> Option<String> {
    let folder = song.parent()?;
    if documents().is_some_and(|d| d == folder) {
        let name = if cfg!(target_os = "macos") {
            "書類"
        } else {
            "ドキュメント"
        };
        return Some(name.into());
    }
    folder.file_name().map(|n| n.to_string_lossy().into_owned())
}

impl Studio {
    /// Whether the song is being written, or changed on its worker. `saving` alone says only
    /// that the session is away: an AI's look at the song takes it as well.
    pub(crate) fn writing_song(&self) -> bool {
        self.saving.as_ref().is_some_and(|s| !s.only_looks())
    }

    #[cfg(test)]
    pub(crate) fn wait_for_save(&mut self) {
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while self.saving.is_some() && Instant::now() < deadline {
            self.poll_saving();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(self.saving.is_none(), "save timed out");
    }
    pub(crate) fn save_failed(&mut self, error: &CmdError) {
        let first = self.keep.failed.is_none();
        if let Some(reason) = error.save_reason {
            self.keep.plugin_state_failed = true;
            self.keep.plugin_state_reason = Some(reason);
            self.keep.plugin_failure_generation += 1;
        }
        let mut text = failure_text(error);
        if self.keep.plugin_state_failed
            && error.save_reason.is_none()
            && let Some(reason) = self.keep.plugin_state_reason
        {
            // A later disk failure must not replace the still-unsaved plugin reason.
            text = format!("{}。{text}", plugin_failure_reason(reason));
        }
        self.keep.failed = Some(text.clone());
        if first {
            self.toast = Some(Toast {
                alert: true,
                button: Some(("別名で保存…".into(), Answer::SaveAs)),
                also: Some(("もう一度".into(), Answer::SaveAgain)),
                ..Toast::plain(text)
            });
        } else if let Some(toast) = &mut self.toast
            && toast
                .also
                .as_ref()
                .is_some_and(|(_, answer)| *answer == Answer::SaveAgain)
        {
            toast.text = text;
        }
    }

    pub(crate) fn plugin_save_failed(&mut self, reason: PluginStateFailure) {
        self.save_failed(&CmdError::io(plugin_failure_reason(reason)).with_save_reason(reason));
        self.error = Some(plugin_failure_reason(reason).into());
    }

    pub(crate) fn save_succeeded(&mut self) {
        if self.keep.plugin_state_failed {
            return;
        }
        self.keep.failed = None;
        self.keep.plugin_state_reason = None;
        if self.toast.as_ref().is_some_and(|t| {
            t.also
                .as_ref()
                .is_some_and(|(_, a)| *a == Answer::SaveAgain)
        }) {
            self.toast = None;
        }
    }

    /// When it was said that a song of another PC cannot be saved on this one, while that is
    /// still said.
    fn refused_save(&self) -> Option<std::time::Instant> {
        let said = format!("{}{NOT_SAVED_HERE}", crate::remote::link::OPERATING);
        let toast = self.toast.as_ref().filter(|t| t.alert && t.text == said);
        toast.map(|t| t.since)
    }

    /// The host's song was saved there as asked from here: a save refused before that was
    /// asked for is said no more, as it would look as if this one was not done. Anything else
    /// said stays, a save refused since too.
    pub(crate) fn far_saved(&mut self) {
        let before = self.remote.refused_before.take();
        if before.is_some() && before == self.refused_save() {
            self.toast = None;
        }
    }

    pub fn start_save(&mut self) -> bool {
        if self.input_blocked() {
            return false;
        }
        self.remote.refused_before = self.refused_save();
        // A host's song is saved there.
        if self.far_command("project.save", serde_json::Map::new()) {
            return true;
        }
        // A device's knob still turning is saved with the song (M-par-1).
        self.device_sweep_end();
        if self.song.dir().is_none() {
            self.ask_file(FileRequest::SaveAs);
            return true;
        }
        self.keep.flash_until = xirius_core::store::now_ms() + crate::keep::FLASH_MS;
        self.launch_save(None, None);
        true
    }

    /// A person asks for a file or a folder: the system's window opens for it. What cannot be
    /// done with it is refused here, before anything is chosen: a file of this PC in another
    /// PC's song (UI-391), or one of this PC's songs while the start screen shows another PC's.
    pub(crate) fn ask_file(&mut self, request: FileRequest) {
        use crate::home::Button;
        use crate::remote::more::near::NO_FILES;
        let off = match &request {
            FileRequest::Open => self.home_takes_no(Button::Open),
            FileRequest::OpenDawproject => self.home_takes_no(Button::Dawproject),
            _ => false,
        };
        if off {
            return;
        }
        if self.song.shadow().is_some() {
            match &request {
                FileRequest::Open | FileRequest::OpenDawproject | FileRequest::OpenVersion(_) => {
                    self.far_refuses(crate::opening::NOT_HERE);
                    return;
                }
                FileRequest::SaveAs
                | FileRequest::ExportDawproject
                | FileRequest::PresetSave(_) => {
                    self.far_refuses(NOT_SAVED_HERE);
                    return;
                }
                FileRequest::PresetOpen(id)
                | FileRequest::Sample(id, _)
                | FileRequest::PadSamples(id, _)
                | FileRequest::BrowseSamples(id, _) => {
                    // Said in the device's own window when it was asked there (UI-353).
                    if self.instruments.detached.contains(id) {
                        self.error_on(*id, NO_FILES.into());
                    } else {
                        self.warn(NO_FILES.into(), None);
                    }
                    return;
                }
                FileRequest::Audio | FileRequest::Locate(_) | FileRequest::LocateFolder => {
                    self.warn(NO_FILES.into(), None);
                    return;
                }
                // Settings of this PC.
                FileRequest::Place | FileRequest::MediaFolder => {}
            }
        }
        self.file_request = Some(request);
    }

    /// The folder dialog's answer. Immediate setup helpers use finish_file_request.
    pub fn start_file_request(&mut self, request: FileRequest, path: &std::path::Path) {
        if self.opening.is_some()
            && matches!(
                request,
                FileRequest::Open | FileRequest::OpenVersion(_) | FileRequest::OpenDawproject
            )
        {
            self.request_open_file(request, path);
            return;
        }
        if self.input_blocked() {
            if request == FileRequest::SaveAs {
                self.save_as_dropped();
            }
            return;
        }
        if request == FileRequest::SaveAs {
            self.save_as_to(path);
        } else if matches!(
            request,
            FileRequest::Open | FileRequest::OpenVersion(_) | FileRequest::OpenDawproject
        ) {
            self.start_leaving(Leave::File(request, path.to_path_buf()));
        } else {
            self.finish_file_request(request, path);
        }
    }

    /// Where 「名前を付けて保存」 starts: beside the song, or beside the song saved last, or
    /// in the person's documents. A song saved from another PC goes there with no window.
    pub(crate) fn save_place(&self) -> std::path::PathBuf {
        self.song
            .dir()
            .and_then(|d| d.parent().map(std::path::Path::to_path_buf))
            .or_else(|| {
                self.keep
                    .listed()
                    .iter()
                    .find(|r| !r.draft)
                    .and_then(|r| r.dir.parent().map(std::path::Path::to_path_buf))
            })
            .or_else(documents)
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    }

    /// A song never saved, saved as another PC asked (UI-391): in [`Studio::save_place`] under
    /// its name, numbered when that is taken (nothing is written over), and no window opens.
    pub(crate) fn save_asked_remotely(&mut self) {
        let path = self.remote_save_path();
        if self.remote.operated() {
            self.remote.first_save = Some(path.clone());
        }
        self.save_as_to(&path);
    }

    /// 「名前を付けて保存」 put the song in `target`, however it was asked (the window, an AI,
    /// another PC): its player reads its files there, the draft it was kept in goes, and it is
    /// one of the recent songs.
    pub(crate) fn saved_in_place(&mut self, target: &std::path::Path, draft: Option<PathBuf>) {
        self.transport.relocate(self.song.dir());
        if let Some(draft) = draft {
            self.delete_old_draft(&draft);
        }
        self.keep.remember(
            target,
            &self.project().name,
            false,
            xirius_core::store::now_ms(),
        );
        self.keep.flash_until = 0;
        // The PC that asked is told where (UI-391).
        self.remote.saved = self.remote.first_save.take().filter(|p| p == target);
    }

    /// Where a song never saved goes when another PC saves it: [`Studio::save_place`], under
    /// its name, numbered when that is taken.
    pub(crate) fn remote_save_path(&self) -> std::path::PathBuf {
        let name = xirius_session::export::sanitize(&self.project().name);
        xirius_session::export::free_path(&self.save_place().join(name), &[])
    }

    /// 「名前を付けて保存」 to `path`, then what waited for it.
    fn save_as_to(&mut self, path: &std::path::Path) {
        if self.transport.take.is_some() {
            self.error = Some("録音中は名前を付けて保存できません".into());
            self.save_as_dropped();
            return;
        }
        self.launch_save(Some(path.to_path_buf()), None);
        // PRJ-033: 「保存…」 of a new song goes on to what waited once it is saved.
        if let Some(after) = self.save_as_after.take()
            && let Some(save) = self.saving.as_mut()
        {
            match after {
                crate::unsaved::After::Close => save.close_when_done = true,
                crate::unsaved::After::Open(mut open) => {
                    open.asked = true;
                    save.after_open = Some(*open);
                }
                // The host's question is answered there, never kept here (UI-391).
                crate::unsaved::After::Remote { .. } => {}
            }
        }
    }

    pub(crate) fn start_leaving(&mut self, leave: Leave) {
        self.start_leaving_with(leave, true);
    }

    /// `pull`: the plugins' state is taken first. A close right after a save that took it
    /// does not take it again.
    fn start_leaving_with(&mut self, leave: Leave, pull: bool) {
        // A copy or paste of inserts waiting for its plug-ins belongs to this song (MIX-045).
        self.inserts_wait_flush();
        // A device's knob still turning belongs to the song being left (M-par-1); not while
        // a save, an open or a question holds the song (low 17).
        if !self.input_blocked() {
            self.device_sweep_end();
        }
        match &leave {
            Leave::File(request, path) => {
                self.request_open_file(request.clone(), path);
                return;
            }
            Leave::New => {
                self.request_open(crate::opening::Request::New);
                return;
            }
            Leave::Sample => {
                self.request_open(crate::opening::Request::Sample);
                return;
            }
            Leave::Close | Leave::Dawproject(_) | Leave::Version(_) | Leave::Elsewhere(_) => {}
        }
        // The person here closes while another PC operates this one (UI-391): the song comes
        // back first, as with 「ここで操作する」. This PC's own work still holds the close.
        if matches!(leave, Leave::Close) && !self.work_holds_input() {
            self.take_back_to_close();
        }
        if self.input_blocked() {
            return;
        }
        if self.transport.take.is_some() {
            self.warn(
                "録音テイクの配置が終わっていないため、まだ閉じられません".into(),
                None,
            );
            if matches!(leave, Leave::Close) {
                self.drop_update_install(
                    "録音テイクの配置が終わっていないため、更新を取りやめました".into(),
                );
            }
            return;
        }
        // A song whose record could not be written (UI-288) loses its edits when it closes:
        // only the person can say so, and an update waits for the answer (UI-282). One with
        // changes to save is asked about as any other: 「保存」 tries again (PRJ-033).
        if self.unwritten() && matches!(leave, Leave::Close) && self.save_ask().is_none() {
            self.ask_unsaved(crate::unsaved::Pending::CloseUnwritten);
            return;
        }
        if pull && self.transport.has_player() {
            self.launch_save(None, Some(leave));
            return;
        }
        if matches!(leave, Leave::Close)
            && let Some(new_song) = self.save_ask()
        {
            self.ask_save(crate::unsaved::After::Close, new_song, Default::default());
            return;
        }
        self.keep_leaving();
        if !self.song.writes_pending() && self.save_test_delay.is_zero() {
            self.finish_leaving(leave);
            return;
        }
        self.launch_save_with_capture(None, Some(leave), pull, None, None);
    }

    /// The song's last write to the disk failed, and none has succeeded since.
    pub(crate) fn unwritten(&self) -> bool {
        self.keep.failed.is_some() && !self.keep.plugin_state_failed
    }

    fn finish_leaving(&mut self, leave: Leave) {
        self.leaving_ready = true;
        match leave {
            Leave::File(request, path) => self.finish_file_request(request, &path),
            Leave::New => self.new_song(),
            Leave::Sample => self.open_sample(),
            Leave::Close => self.window_ask = Some(crate::context::key_more::WindowAsk::Quit),
            // Ends in [`Studio::song_let_go`].
            Leave::Elsewhere(_) => {}
            Leave::Dawproject(path) => {
                self.dawproject_export_ready(&path);
            }
            Leave::Version(name) => {
                // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
                self.command(|song| song.save_version(&name));
            }
        }
        if !matches!(
            self.window_ask,
            Some(crate::context::key_more::WindowAsk::Quit)
        ) {
            self.leaving_ready = false;
        }
    }

    /// The song is let go of to another PC, its plug-ins' states in it first.
    pub(crate) fn launch_handing(&mut self, going: crate::elsewhere::Going) {
        self.launch_save_with_capture(None, Some(Leave::Elsewhere(going)), true, None, None);
    }

    fn launch_save(&mut self, target: Option<PathBuf>, leaving: Option<Leave>) {
        self.launch_save_with_capture(target, leaving, true, None, None);
    }

    pub(crate) fn save_before_open(&mut self, mut open: crate::opening::Opening) {
        open.asked = true;
        self.launch_save(None, None);
        // Refused (another PC's song is shown: UI-391), it said why and nothing is saved.
        if let Some(save) = &mut self.saving {
            save.after_open = Some(open);
        }
    }

    /// 「保存…」 of a new song ended without a place to save: what waited is called off.
    pub(crate) fn save_as_dropped(&mut self) {
        match self.save_as_after.take() {
            Some(crate::unsaved::After::Close) => {
                self.drop_update_install("更新を取りやめました".into())
            }
            Some(crate::unsaved::After::Open(open)) => self.abandon_state_open(*open),
            Some(crate::unsaved::After::Remote { .. }) | None => {}
        }
    }

    pub(crate) fn save_before_close(&mut self) {
        self.launch_save(None, None);
        if let Some(save) = &mut self.saving {
            save.close_when_done = true;
        }
    }

    pub(crate) fn save_for_mcp(&mut self, job: xirius_mcp::Job, result: Option<RunResult>) {
        let target = result
            .is_none()
            .then(|| {
                self.song
                    .session()
                    .save_request(&job.command, &job.raw)
                    .flatten()
            })
            .flatten();
        let before = self.ai_before();
        self.launch_save_with_capture(
            target,
            None,
            true,
            Some(McpSave {
                job,
                result,
                before,
                told: true,
            }),
            None,
        );
    }

    pub(crate) fn save_command_on_worker(
        &mut self,
        name: &str,
        raw: serde_json::Map<String, serde_json::Value>,
    ) {
        if self.far_command(name, raw.clone()) {
            return;
        }
        let target = self.song.session().save_request(name, &raw).flatten();
        self.launch_save_with_capture(
            target,
            None,
            true,
            None,
            Some((name.into(), raw, RunOptions::human(), false)),
        );
    }

    pub(crate) fn start_draft_record(&mut self, path: PathBuf) {
        let close_when_done = self.keep.save_started();
        self.leaving_ready = false;
        if close_when_done {
            self.window_ask = None;
        }
        let command = (
            "@keep-draft".into(),
            serde_json::json!({"path":path})
                .as_object()
                .unwrap()
                .clone(),
            RunOptions::human(),
            false,
        );
        let progress = Arc::new(SaveProgress::default());
        let work =
            Work::Writing(self.save_worker(None, None, progress.clone(), Some(command.clone())));
        // Keeping a draft does not cancel a gesture, release held notes, close
        // the current popover, or claim the user's song has been saved.
        self.saving = Some(Saving {
            device_entry: None,
            palette_query: None,
            operation: Some("保存しています"),
            mcp: None,
            command: Some(command),
            work,
            since: crate::wait::now(),
            progress,
            target: None,
            leaving: None,
            after_open: None,
            draft: None,
            close_when_done,
            lose_unwritten: false,
            stop_take: false,
            record_error: None,
            cancel_hover: false,
            let_go_at_veil: false,
            left: Default::default(),
            captured_states: false,
            explicit_retry: false,
            graph_retry: None,
            retry_generation: self.keep.plugin_failure_generation,
        });
    }

    pub(crate) fn io_command_on_worker(
        &mut self,
        name: &str,
        raw: serde_json::Map<String, serde_json::Value>,
    ) {
        if self.far_command(name, raw.clone()) {
            return;
        }
        let mut raw = raw;
        if matches!(name, "mix.preview.base" | "mix.preview.draft") {
            if self.transport.recording || self.transport.take.is_some() {
                self.error = Some("録音中は試聴できません".into());
                return;
            }
            self.browser.playing = None;
            crate::audition::stop();
            self.transport.suspend_for_export();
            let output = match self.transport.mode {
                xirius_session::output::OutputMode::Device => "device",
                xirius_session::output::OutputMode::Silent { .. } => "silent",
                xirius_session::output::OutputMode::None => "none",
            };
            raw.insert("output".into(), output.into());
        }
        if name == "browser.preset.list" {
            self.background_io_on_worker(name, raw);
            return;
        }
        if let Some(error) = self.io_device_change_error(name, &raw) {
            self.error = Some(error);
            return;
        }
        if let Some(ui) = &mut self.settings {
            ui.toast = None;
        }
        self.begin_sample_intake(name, &raw);
        let popup = self.popup.take();
        let capture = self
            .song
            .session()
            .execution_targets(name, &raw)
            .iter()
            .any(|(name, _)| crate::io_command::captures(name));
        self.launch_save_with_capture(
            None,
            None,
            capture,
            None,
            Some((name.into(), raw, RunOptions::human(), false)),
        );
        if let Some(save) = &mut self.saving {
            save.operation = Some(crate::io_command::label(name));
        }
        self.popup = popup;
    }

    /// The screen's own `plugin.rescan` on the song's owner (PLG-021). Only the session goes
    /// to the worker: nothing on the screen is closed or cleared for it, as nothing is saved.
    /// Only if it outlasts the veil do the keys and the roll let go, as for a save.
    pub(crate) fn rescan_on_worker(&mut self, raw: serde_json::Map<String, serde_json::Value>) {
        self.background_io_on_worker("plugin.rescan", raw);
    }

    fn background_io_on_worker(
        &mut self,
        name: &str,
        raw: serde_json::Map<String, serde_json::Value>,
    ) {
        let command: SaveCommand = (name.into(), raw, RunOptions::human(), false);
        self.quiet_on_worker(command, None);
        if let Some(save) = &mut self.saving {
            save.operation = Some(crate::io_command::label(name));
        }
    }

    /// A look from outside on the song's owner while the person works (MCP-009): as quiet as
    /// the screen's own rescan, and its answer goes to the AI alone, not to the screen.
    pub(crate) fn read_on_worker(&mut self, mut job: xirius_mcp::Job) {
        // A look is never saved with the song.
        job.save = false;
        let mcp = McpSave {
            job,
            result: None,
            before: None,
            told: false,
        };
        let command = mcp.command().expect("a look has no result yet");
        self.quiet_on_worker(command, Some(mcp));
    }

    /// Only the session goes to the worker: nothing on the screen is closed or cleared for it,
    /// as nothing is saved. Only an explicit rescan can bring up a veil and release input.
    fn quiet_on_worker(&mut self, command: SaveCommand, mcp: Option<McpSave>) {
        let progress = Arc::new(SaveProgress::default());
        let work =
            Work::Writing(self.save_worker(None, None, progress.clone(), Some(command.clone())));
        let command = mcp.is_none().then_some(command);
        self.saving = Some(Saving {
            device_entry: None,
            palette_query: None,
            operation: None,
            mcp,
            command,
            work,
            since: crate::wait::now(),
            progress,
            target: None,
            leaving: None,
            after_open: None,
            draft: None,
            close_when_done: false,
            lose_unwritten: false,
            stop_take: false,
            record_error: None,
            cancel_hover: false,
            let_go_at_veil: true,
            left: Default::default(),
            captured_states: false,
            explicit_retry: false,
            graph_retry: None,
            retry_generation: self.keep.plugin_failure_generation,
        });
    }

    pub(crate) fn io_command_for_mcp(&mut self, job: xirius_mcp::Job) {
        // Another PC's song is shown (UI-391): nothing of it is here to run the command on.
        // The AI is told why; the screen is told nothing.
        if self.song.shadow().is_some() {
            let why = if crate::ai::looks_only(&job.command) {
                crate::ai::FAR_LOOK
            } else {
                crate::ai::FAR_EDIT
            };
            job.answer(Err(CmdError::conflict(why)));
            return;
        }
        if let Some(error) = self.io_device_change_error(&job.command, &job.raw) {
            job.answer(Err(CmdError::conflict(error)));
            return;
        }
        if let Some(ui) = &mut self.settings {
            ui.toast = None;
        }
        let name = job.command.clone();
        let before = self.ai_before();
        // Only an explicit save writes the song file (AI-038): the plugins' state is taken
        // first for it and for what writes their state elsewhere.
        let capture = self
            .song
            .session()
            .execution_targets(&name, &job.raw)
            .iter()
            .any(|(name, _)| crate::io_command::captures(name));
        self.launch_save_with_capture(
            None,
            None,
            capture,
            Some(McpSave {
                job,
                result: None,
                before,
                told: true,
            }),
            None,
        );
        if let Some(save) = &mut self.saving {
            save.operation = Some(crate::io_command::label(&name));
        }
    }

    pub(crate) fn export_with_plugin_states(&mut self, path: PathBuf) {
        self.launch_save(None, Some(Leave::Dawproject(path)));
    }

    pub(crate) fn version_with_plugin_states(&mut self, name: String) {
        if self.transport.is_windowed() {
            self.save_command_on_worker(
                "version.save",
                serde_json::json!({"name":name})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            return;
        }
        if self.transport.has_player() {
            self.launch_save(None, Some(Leave::Version(name)));
        } else {
            // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
            self.command(|song| song.save_version(&name));
            if self.error.is_none()
                && let Some(popup) = &mut self.popup
            {
                popup.naming = None;
            }
        }
    }

    pub(crate) fn close_without_plugin_state(&mut self, lose_unwritten: bool) {
        self.leaving_ready = true;
        self.keep_leaving();
        self.launch_save_with_capture(None, Some(Leave::Close), false, None, None);
        if let Some(save) = &mut self.saving {
            save.lose_unwritten = lose_unwritten;
        }
    }

    fn launch_save_with_capture(
        &mut self,
        target: Option<PathBuf>,
        leaving: Option<Leave>,
        capture: bool,
        mcp: Option<McpSave>,
        command: Option<SaveCommand>,
    ) {
        if self.far_refuses(NOT_SAVED_HERE) {
            if let Some(save) = mcp {
                save.job
                    .answer(Err(CmdError::conflict("ほかの PC の曲を操作しています")));
            }
            return;
        }
        // A device's knob still turning is saved with the song, Save As too (N-par-1).
        self.device_sweep_end();
        if matches!(leaving, Some(Leave::Close)) {
            self.keep.close_retries += 1;
        }
        let close_when_done = self.keep.save_started();
        self.leaving_ready = false;
        if close_when_done {
            self.window_ask = None;
        }
        if mcp.is_none() {
            self.popup = None;
            self.palette = None;
            self.roll.cancel();
            self.pc_keys_release();
            self.sound_roll_audition();
        }
        self.clear_error();
        let draft = self
            .song
            .is_draft()
            .then(|| self.song.record_dir())
            .flatten();
        let progress = Arc::new(SaveProgress::default());
        progress.simulate_slow_disk(self.save_test_delay);
        let retry_command = command
            .clone()
            .or_else(|| mcp.as_ref().and_then(McpSave::command));
        let explicit_retry = if let Some((name, raw, _, _)) = &retry_command {
            self.song
                .session()
                .execution_targets(name, raw)
                .iter()
                .any(|(name, _)| {
                    matches!(
                        name.as_str(),
                        "project.save" | "project.save-as" | "version.save"
                    )
                })
        } else {
            mcp.is_none() && leaving.is_none()
        };
        let fresh_ara = explicit_retry
            || matches!(leaving, Some(Leave::Dawproject(_) | Leave::Version(_)))
            || retry_command.as_ref().is_some_and(|(name, raw, _, _)| {
                self.song
                    .session()
                    .execution_targets(name, raw)
                    .iter()
                    .any(|(name, _)| crate::io_command::exports_audio(name))
            });
        let pull = capture
            .then(|| {
                self.transport.host_mut().map(|host| {
                    if fresh_ara {
                        host.begin_fresh_pull_states()
                    } else {
                        host.begin_pull_states()
                    }
                })
            })
            .flatten();
        let work = if let Some(pull) = pull {
            Work::States(Box::new(pull))
        } else {
            Work::Writing(
                self.save_worker(
                    target.clone(),
                    leaving.clone(),
                    progress.clone(),
                    command
                        .clone()
                        .or_else(|| mcp.as_ref().and_then(McpSave::command)),
                ),
            )
        };
        self.saving = Some(Saving {
            device_entry: None,
            palette_query: None,
            operation: None,
            mcp,
            command,
            work,
            since: crate::wait::now(),
            progress,
            target,
            leaving,
            after_open: None,
            draft,
            close_when_done,
            lose_unwritten: false,
            stop_take: false,
            record_error: None,
            cancel_hover: false,
            let_go_at_veil: false,
            left: Default::default(),
            captured_states: false,
            explicit_retry,
            graph_retry: self.transport.host().and_then(|h| h.failed_graph_retry()),
            retry_generation: self.keep.plugin_failure_generation,
        });
    }

    fn save_worker(
        &mut self,
        worker_target: Option<PathBuf>,
        leaving: Option<Leave>,
        worker_progress: Arc<SaveProgress>,
        command: Option<SaveCommand>,
    ) -> JoinHandle<(Session, CmdResult<Option<RunResult>>)> {
        let places_barrier = command
            .as_ref()
            .filter(|(name, raw, _, _)| {
                self.song
                    .session()
                    .execution_targets(name, raw)
                    .iter()
                    .any(|(name, _)| {
                        xirius_session::places::NAMES.contains(&name.as_str())
                            || name == "browser.preset.favourite"
                    })
            })
            .map(|_| self.song.places_path());
        let mut session = self.song.take_session_for_save();
        // The session may write in the song's test folder after the song is dropped.
        #[cfg(test)]
        let using = crate::shot::Using::new(self.song.test_folder());
        let delay = self.save_test_delay;
        #[cfg(test)]
        let failing = self.save_test_failure;
        #[cfg(not(test))]
        let failing = false;
        std::thread::spawn(move || {
            #[cfg(test)]
            let _using = using;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(file) = &places_barrier {
                    crate::browser_prefs_save::wait_accepted(file);
                }
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                if failing {
                    Err(CmdError::io("保存できません"))
                } else if let Some((command, args, opts, _)) = command {
                    if command == "@keep-draft" {
                        #[cfg(any(test, feature = "loading-probe"))]
                        xirius_core::io_test::before(
                            "draft_create",
                            std::path::Path::new(args["path"].as_str().unwrap_or_default()),
                        )?;
                        return session
                            .keep_as_draft(std::path::Path::new(
                                args["path"].as_str().unwrap_or_default(),
                            ))
                            .map(|_| None);
                    }
                    xirius_mcp::persist::run_and_persist(&mut session, &command, &args, &opts)
                        .map(Some)
                } else if let Some(Leave::Elsewhere(going)) = &leaving {
                    going.let_go(&mut session).map(|()| None)
                } else if leaving.is_some() {
                    session.flush_writes();
                    Ok(None)
                } else if let Some(target) = worker_target {
                    session
                        .save_as_cancellable(&target, worker_progress)
                        .map(|_| None)
                } else {
                    session.save_collecting().map(|_| None)
                }
            }))
            .unwrap_or_else(|_| Err(CmdError::io("保存できません")));
            (session, result)
        })
    }

    pub(crate) fn poll_saving(&mut self) -> bool {
        let changed = self.poll_saving_work() || self.poll_waiting_ai();
        if let Some((told, saved)) = self.keep.left_told.take() {
            match &mut self.toast {
                // A mix written says so, with its buttons, and this after it.
                Some(toast) if !saved && !toast.alert => {
                    toast.text = format!("{}。{told}", toast.text);
                }
                toast => {
                    *toast = Some(Toast {
                        info: true,
                        ..Toast::plain(told)
                    });
                }
            }
        }
        changed
    }

    fn poll_saving_work(&mut self) -> bool {
        if let Some(save) = self
            .saving
            .as_mut()
            .filter(|s| s.let_go_at_veil && s.veil())
        {
            save.let_go_at_veil = false;
            self.roll.cancel();
            self.pc_keys_release();
            self.sound_roll_audition();
        }
        let Some(save) = self.saving.as_mut() else {
            return false;
        };
        if let Work::States(pull) = &mut save.work {
            if save.progress.cancelled() {
                pull.cancel();
                self.fail_macro("マクロの操作を中止しました".into());
                let save = self.saving.take().unwrap();
                if let Some(open) = save.after_open {
                    self.abandon_state_open(open);
                }
                if let Some(mcp) = save.mcp {
                    mcp.job
                        .answer(Err(CmdError::conflict("保存を中止しました")));
                }
                self.drop_update_install("保存を中止したため、更新を取りやめました".into());
                return true;
            }
            pull.reconcile(&self.song.project());
            let waited = crate::wait::now().saturating_duration_since(save.since);
            // Out of `saving` meanwhile: the wait looks at the rest of the window.
            let mut save = self.saving.take().unwrap();
            let Work::States(pull) = &mut save.work else {
                unreachable!()
            };
            if self.states_awaited(pull, waited) {
                self.saving = Some(save);
                return true;
            }
            // The ARA plugins' archives come over the frames, never waited for here (PLG-036).
            // One late is left out of the save, which the song goes back to unsaved for when it
            // comes; a song being left says so before it goes.
            let ara_late = self.transport.host().is_some_and(|h| h.take_ara_arrived());
            if ara_late && waited < xirius_session::ara::STORE_WAIT {
                self.saving = Some(save);
                return true;
            }
            // PRJ-035: the song is saved whatever the plugins answer. The ones that fail or are
            // late keep the state the song has for them, and the person is told which.
            let mut left = self.settle_states(pull, waited);
            left.ara = ara_late;
            let retry_source = self.auto_heard(&self.project());
            let writes_song = save.explicit_retry
                && save
                    .command
                    .clone()
                    .or_else(|| save.mcp.as_ref().and_then(McpSave::command))
                    .is_none_or(|(name, ..)| {
                        matches!(
                            self.song.registry().canonical(&name),
                            "project.save" | "project.save-as"
                        )
                    });
            let collected = self.transport.host_mut().map(|host| {
                let session = self.song.session_mut();
                let human = xirius_core::session::RunOptions::human();
                // A song being left takes its plugins' states at the cursor: the capture the
                // close itself made is not an edit, and a step added now would mark the song
                // unsaved again and re-arm the capture (UI-354).
                if save.leaving.is_some() {
                    xirius_session::host::collect_pulled_in_place(session, host, pull)
                } else if writes_song {
                    xirius_session::host::collect_pulled_for_save(session, host, pull, &human)
                } else {
                    xirius_session::host::collect_pulled_states(session, host, pull, &human)
                }
            });
            if let Some(collected) = &collected {
                left.taken(pull, collected, waited);
            }
            // PRJ-033: an unsaved song asks before it closes, its plugins' state now in hand. So
            // does one whose plugin may hold an edit it could not say.
            if matches!(save.leaving, Some(Leave::Close))
                && let Some(new_song) = self
                    .save_ask()
                    .or_else(|| left.may_hold_edits().then(|| self.song.dir().is_none()))
            {
                self.ask_save(crate::unsaved::After::Close, new_song, left);
                return true;
            }
            // PRJ-036: another PC gets the song with every edit in it, or does not get it yet.
            if let Some(Leave::Elsewhere(going)) = &save.leaving
                && left.may_hold_edits()
            {
                let going = going.clone();
                if matches!(&collected, Some(Ok(c)) if c.changed) {
                    self.after_edit();
                }
                self.song_held(&going, &left);
                if save.close_when_done {
                    self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
                }
                return true;
            }
            save.left = left;
            save.captured_states = save.left.is_empty();
            if save.captured_states
                && save.retry_generation == self.keep.plugin_failure_generation
                && let Some(retry) = &save.graph_retry
            {
                let captured = self.project();
                if let Some(current) = self.transport.host_mut().and_then(|host| {
                    host.reconcile_graph_retry_after_capture(retry, &retry_source, &captured)
                }) {
                    save.graph_retry = Some(current);
                }
            }
            save.work = Work::Writing(
                self.save_worker(
                    save.target.clone(),
                    save.leaving.clone(),
                    save.progress.clone(),
                    save.command
                        .clone()
                        .or_else(|| save.mcp.as_ref().and_then(McpSave::command)),
                ),
            );
            self.saving = Some(save);
            return true;
        }
        let Work::Writing(worker) = &save.work else {
            unreachable!()
        };
        if !worker.is_finished() {
            return false;
        }
        let mut save = self.saving.take().unwrap();
        let Work::Writing(worker) = save.work else {
            unreachable!()
        };
        // design-lint: allow(ui-blocking-io) PRJ-031: worker.is_finished was observed above; this only claims a finished result.
        let (session, result) = worker.join().expect("save worker catches panics");
        // A look from outside beside the person or another PC (MCP-009, ARC-063): its answer is
        // the AI's alone. Neither the saved mark, nor a notice, nor an update waiting is touched
        // by it, answered or refused; only what failed to be written is said, as for any work.
        let look = save.operation.is_none()
            && save.command.is_none()
            && save.mcp.as_ref().is_some_and(|m| !m.told);
        let operation_command = save.operation.and_then(|_| {
            save.command
                .clone()
                .or_else(|| save.mcp.as_ref().and_then(McpSave::command))
        });
        let committed = result.as_ref().is_ok_and(|r| {
            r.as_ref()
                .is_none_or(|r| !r.dry_run && r.decision.is_none())
        });
        // An AI's 「名前を付けて保存」, or another PC's first save, went by its command.
        let saved_by_command = committed
            && operation_command.as_ref().is_some_and(|(name, ..)| {
                self.song.registry().canonical(name) == "project.save-as"
            });
        let saved_as = (save.target.is_some() && committed) || saved_by_command;
        self.song.finish_session_save(session, saved_as);
        if let Some(Leave::Elsewhere(going)) = &save.leaving {
            let going = going.clone();
            // What could not be written on the way is in the draft, or the song is still here.
            let _ = self.song.take_write_failures();
            self.song_let_go(going, result.map(|_| ()));
            if save.close_when_done {
                self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
            }
            return true;
        }
        if save.stop_take && self.transport.take.is_some() {
            self.finish_take();
        }
        let failures = self.song.take_write_failures();
        if save.explicit_retry
            && committed
            && failures.is_empty()
            && save.retry_generation == self.keep.plugin_failure_generation
        {
            if !save.captured_states {
                // The song is saved, with the states it has: nothing is said to have failed.
                self.keep.plugin_state_failed = false;
                self.keep.plugin_state_reason = None;
                self.save_succeeded();
            } else if let Some(retry) = save.graph_retry {
                let saved = self.auto_heard(&self.project());
                if self
                    .transport
                    .host_mut()
                    .is_some_and(|h| h.retry_failed_graph_after_save(retry.clone(), &saved))
                {
                    self.keep.graph_retry = Some((retry, save.retry_generation));
                }
            } else if self.keep.graph_retry.is_none()
                && self.transport.host().is_none_or(|h| !h.has_failed_graph())
            {
                self.keep.plugin_state_failed = false;
                self.keep.plugin_state_reason = None;
                self.save_succeeded();
            }
        }
        if let Err(error) = &result
            && !look
        {
            self.fail_macro(error.to_string());
        }
        if let Some(error) = failures.first() {
            self.fail_macro(error.to_string());
        }
        if save.close_when_done || save.after_open.is_some() {
            // The person just asked for this save: its failure is said, however often it was.
            if !failures.is_empty() || result.is_err() {
                self.keep.failed = None;
            }
        }
        for failure in &failures {
            self.save_failed(failure);
        }
        let left_told = (committed && failures.is_empty() && !look)
            .then(|| {
                let saved = operation_command
                    .as_ref()
                    .or(save.command.as_ref())
                    .is_none_or(|(name, ..)| {
                        self.song
                            .registry()
                            .canonical(name)
                            .starts_with("project.save")
                    })
                    && !matches!(save.leaving, Some(Leave::Dawproject(_) | Leave::Version(_)));
                save.left.told(saved).map(|told| (told, saved))
            })
            .flatten();
        let asked_by_ai = save.mcp.is_some();
        if let Some(mcp) = save.mcp.take() {
            let reply = match (&result, failures.first()) {
                (Err(error), _) | (_, Some(error)) => Err(error.clone()),
                (Ok(result), None) => Ok(result
                    .clone()
                    .or(mcp.result)
                    .map(|mut result| {
                        if let Some((told, saved)) = &left_told
                            && let Some(event) = save.left.event(*saved)
                        {
                            result.message = format!("{}。{told}", result.message);
                            result.events.push(event);
                        }
                        result
                    })
                    .expect("MCP save returns its command result")),
            };
            if mcp.told {
                self.ai_complete(&mcp.job.command, &reply, mcp.before);
            }
            mcp.job.answer(reply);
        }
        // 「保存」 before leaving the song: the song goes, and with it what there is to say.
        let left_by_save = save.close_when_done || save.after_open.is_some();
        if !left_by_save {
            self.keep.left_told = left_told;
        }
        if look {
            // A close that waited for the look goes on, as after any work (UI-282).
            if save.close_when_done {
                self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
            }
            if let Some(error) = save.record_error {
                self.error = Some(error);
            }
            return true;
        }
        if let Some((name, raw, _, _)) = operation_command {
            if let Some(command) = save.palette_query {
                self.finish_palette_query(
                    command,
                    result
                        .map(|r| r.expect("query result").data)
                        .map_err(|e| e.to_string()),
                );
                return true;
            }
            if name == "@keep-draft" {
                match result {
                    Ok(_) => {
                        self.song.mark_draft(true);
                        self.save_succeeded();
                        if let Some(dir) = self.song.record_dir() {
                            self.keep.remember(
                                &dir,
                                &self.project().name,
                                true,
                                xirius_core::store::now_ms(),
                            );
                        }
                    }
                    Err(e) => self.save_failed(&e),
                }
                if save.close_when_done {
                    self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
                }
                return true;
            }
            match result {
                Ok(Some(result)) => {
                    if saved_by_command && let Some(dir) = self.song.record_dir() {
                        if failures.is_empty() {
                            self.save_succeeded();
                        }
                        self.saved_in_place(&dir, save.draft.take());
                    }
                    let start_samples = self.finish_sample_intake(&name, &result.data);
                    self.io_command_finished(&name, &raw, &result);
                    if start_samples {
                        self.prepare_song();
                    }
                    if let Some(g) = save.device_entry {
                        self.start_audio(&g);
                    }
                }
                Err(error) => {
                    if name.starts_with("history.") {
                        self.view_read.history_points = None;
                    }
                    // The screen's own scan says it where scans fail, and only there.
                    if name == "plugin.rescan" && self.scan_sent().is_some() {
                        self.scan_not_started(error.to_string());
                        return true;
                    }
                    if !self.fail_sample_intake(&name, error.to_string()) {
                        self.error = Some(error.to_string());
                    }
                    if let Some(ui) = &mut self.settings {
                        ui.tell(error.to_string(), None);
                    }
                }
                Ok(None) => {}
            }
            if save.close_when_done {
                self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
            }
            if let Some(error) = save.record_error {
                self.error = Some(error);
            }
            return true;
        }
        let result = result.map(|_| ());
        if let Some(open) = save.after_open.take() {
            if result.is_ok() && failures.is_empty() {
                self.opening = Some(open);
            } else {
                self.abandon_state_open(open);
            }
        }
        match result {
            Err(error) if error.io_kind == Some(std::io::ErrorKind::Interrupted) => {
                // The save was cancelled: the close is not going on, so the update is not
                // waiting for it any more (UI-282).
                self.drop_update_install("保存を中止したため、更新を取りやめました".into());
            }
            // The AI's save refused before anything was written (its permission, an answer
            // awaited, the song busy): the AI is told why, and the screen's save is as it was.
            // A write tried and failed is said as for any save. A close that waited for it goes
            // on, as after a look (UI-282).
            Err(error) if asked_by_ai && !tried_to_write(&error) => {
                if save.close_when_done {
                    self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
                }
            }
            Err(error) => {
                self.save_failed(&error);
                // UI-282: the close was stopped, so nothing is put in later.
                self.drop_update_install(format!(
                    "保存できなかったため、更新を取りやめました: {error}"
                ));
            }
            Ok(()) => {
                if let Some(leave) = save.leaving {
                    if !failures.is_empty() && !save.lose_unwritten {
                        self.drop_update_install(
                            "保存できなかったため、更新を取りやめました".into(),
                        );
                        return true;
                    }
                    self.finish_leaving(leave);
                } else {
                    if failures.is_empty() {
                        self.save_succeeded();
                    }
                    if saved_as && let Some(target) = save.target {
                        self.saved_in_place(&target, save.draft);
                    }
                    self.after_edit();
                    if saved_as {
                        self.keep.flash_until = 0;
                    }
                    if save.close_when_done && failures.is_empty() {
                        // The save took the plugins' state just now (PRJ-033).
                        self.start_leaving_with(Leave::Close, false);
                    }
                }
            }
        }
        if let Some(error) = save.record_error {
            self.error = Some(error);
        }
        true
    }

    /// The actual Session may be on a file worker; recording control still owns
    /// its running host. Only placing the closed take needs that Session back.
    pub(crate) fn poll_saving_transport(&mut self) {
        if let Some(at) = self.transport.poll() {
            self.playhead = at;
        }
        if self.transport.recording {
            let input_lost = self.transport.input_lost();
            let output_lost = self.transport.is_lost();
            let due = self.transport.readings().record_due;
            if input_lost.is_some() || output_lost || due {
                self.stop_record_during_save();
                if let Some(save) = &mut self.saving {
                    save.record_error = input_lost.or_else(|| {
                        output_lost.then(|| "オーディオ出力が停止したため録音を止めました".into())
                    });
                }
            }
        }
    }

    fn stop_record_during_save(&mut self) {
        if let Some(host) = self.transport.host_mut() {
            host.record_stop();
        }
        self.transport.pause();
        self.transport.finishing_take = true;
        if let Some(save) = &mut self.saving {
            save.stop_take = true;
        }
    }

    pub(crate) fn saving_key(&mut self, key: &str) -> bool {
        let Some(save) = &self.saving else {
            return false;
        };
        if key == "escape" && save.cancellable() {
            save.progress.cancel();
        }
        if key == "space" {
            if save.operation.is_some() && self.transport.take.is_none() {
                return true;
            }
            if self.transport.take.is_some() {
                self.stop_record_during_save();
            } else {
                self.toggle_play();
            }
        }
        true
    }

    /// The pointer moved over the save's veil: true when 「中止 Esc」 lit or went out.
    pub(crate) fn save_hover(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        let Some(save) = self.saving.as_mut() else {
            return false;
        };
        let hot = save.cancellable() && crate::wait::save_cancel_rect(g).contains(x, y);
        let changed = save.cancel_hover != hot;
        save.cancel_hover = hot;
        changed
    }

    pub(crate) fn saving_press(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        let Some(save) = &self.saving else {
            return false;
        };
        if save.veil() && save.cancellable() && crate::wait::save_cancel_rect(g).contains(x, y) {
            save.progress.cancel();
        }
        true
    }

    /// May the window close now? Once nothing holds it, the installer an update waits for is
    /// checked once more, while the window is still there (UI-282); it is started only by
    /// [`Studio::commit_close`], right before the window goes.
    pub(crate) fn request_close(&mut self) -> bool {
        self.song.cancel_waiting_ai();
        self.close_ready() && self.prepare_install()
    }

    fn close_ready(&mut self) -> bool {
        // A copy or paste of inserts waiting for its plug-ins goes in before anything asks
        // whether to save (MIX-045).
        self.inserts_wait_flush();
        if self.unsaved.is_some() {
            return false;
        }
        // A placeholder Session can retain the old Arc and path during Save As.
        // Always wait for the actual job before consulting any cached close state.
        if let Some(save) = &mut self.saving {
            save.close_when_done = true;
            return false;
        }
        if self.prefs_closing {
            return false;
        }
        if let Some(file) = self.browser.prefs_file.as_deref() {
            match crate::browser_prefs_save::status(file) {
                None => {
                    self.prefs_closing = true;
                    return false;
                }
                Some(Err(e)) => {
                    self.drop_update_install(format!("更新を取りやめました: {e}"));
                    self.error = Some(e);
                    return false;
                }
                Some(Ok(())) => {}
            }
        }
        if self.open_closing.is_some() {
            return self.request_recent_close();
        }
        if let Some(open) = &mut self.opening {
            open.confirm_close = true;
            return false;
        }
        if self.leaving_ready {
            return self.request_recent_close();
        }
        if self.saving.is_none() {
            if self.keep.close_retries >= CLOSE_RETRIES {
                // The saves a close can make have a limit: the last one stands and the
                // window goes, even if the next capture would answer differently (UI-354).
                self.finish_leaving(Leave::Close);
            } else {
                self.start_leaving(Leave::Close);
            }
        } else if let Some(save) = &mut self.saving {
            save.close_when_done = true;
        }
        self.leaving_ready && self.request_recent_close()
    }
}

/// Saves one close can make: a plugin whose capture answers differently every pull must not
/// keep a close re-saving forever. The limit counts real saves of the same close (UI-354).
const CLOSE_RETRIES: u8 = 4;

pub(crate) fn card(g: &Geometry, progress: bool) -> Rect {
    let height = if progress { 108.0 } else { 84.0 };
    Rect::new(
        (g.size.0 - 280.0) / 2.0,
        (g.size.1 - height) / 2.0,
        280.0,
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keep::SaveMark;
    use crate::song::Song;
    use std::time::Duration;

    #[test]
    fn connected_mcp_save_as_waits_for_worker_io_and_returns_the_original_command_result() {
        use std::sync::mpsc;
        use xirius_mcp::Host;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("copy");
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("original")).unwrap();
        s.transport.bind_window();
        let release = crate::browser_io_tests::Release::new();
        let gate = release.0.clone();
        let watch = target.clone();
        let once = std::sync::atomic::AtomicBool::new(false);
        let (tx, entered) = mpsc::channel();
        let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "write"
                && path.starts_with(&watch)
                && !once.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                tx.send(std::thread::current().id()).unwrap();
                let held = gate.0.lock().unwrap();
                drop(gate.1.wait_while(held, |done| !*done).unwrap());
            }
            Ok(())
        }));
        let (bridge, mut jobs) = xirius_mcp::bridge(xirius_session::commands::shared_registry());
        let path = target.clone();
        let call = std::thread::spawn(move || {
            bridge.run(
                "project.save-as",
                serde_json::json!({"path":path}).as_object().unwrap(),
                &RunOptions::human(),
                true,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let job = loop {
            if let Ok(job) = jobs.try_recv() {
                break job;
            }
            assert!(Instant::now() < deadline, "MCP job watchdog");
            std::thread::yield_now();
        };
        s.ai_job(job);
        assert_ne!(
            entered.recv_timeout(Duration::from_secs(20)).unwrap(),
            std::thread::current().id()
        );
        assert!(!call.is_finished());
        assert!(s.input_blocked());
        assert!(!s.poll_saving(), "a held disk operation is only polled");
        release.release();
        s.wait_for_save();
        let result = call.join().unwrap().unwrap();
        assert_eq!(result.command, "project.save-as");
        assert!(!result.dry_run && result.decision.is_none());
        assert_eq!(s.song.dir().as_deref(), Some(target.as_path()));
        assert!(target.join("project.json").exists());
        assert!(s.transport.host().is_none());
    }

    fn finish(s: &mut Studio) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while s.saving.is_some() && Instant::now() < deadline {
            s.poll_saving();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.saving.is_none());
    }

    /// A studio with a key of the PC keyboard held, whose rescan looks in no folder.
    fn held_while_rescanning(root: &std::path::Path, delay: Duration) -> Studio {
        let mut s = Studio::new(Song::sample_with(xirius_plugins::ScanOptions {
            dirs: Vec::new(),
            cache: root.join("catalog.json"),
            ..xirius_plugins::ScanOptions::default()
        }));
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        assert!(s.start_midi());
        assert!(s.pc_key_down("a", false));
        assert_eq!(s.pc_keys.down.len(), 1);
        s.save_test_delay = delay;
        s.rescan_on_worker(serde_json::Map::new());
        s
    }

    #[test]
    fn a_rescan_that_outlasts_the_veil_lets_the_held_keys_go() {
        let root = tempfile::tempdir().unwrap();
        let mut s = held_while_rescanning(root.path(), Duration::from_millis(600));
        s.poll_saving();
        assert_eq!(s.pc_keys.down.len(), 1, "a short rescan disturbs nothing");
        // After the veil, a release no longer reaches the key: the key lets go then.
        while !s.saving.as_ref().unwrap().veil() {
            std::thread::sleep(Duration::from_millis(5));
        }
        s.poll_saving();
        assert!(s.saving.is_some());
        assert!(s.pc_keys.down.is_empty());
        assert!(s.roll.audition.is_none());
        finish(&mut s);
        assert!(s.error.is_none(), "{:?}", s.error);
    }

    #[test]
    fn a_rescan_done_before_the_veil_keeps_the_held_keys() {
        // The veil is a matter of the waits' clock: held where the rescan began, a runner that
        // is slow to finish it cannot carry it past the veil.
        let _still = crate::wait::TestClock::stopped();
        let root = tempfile::tempdir().unwrap();
        let mut s = held_while_rescanning(root.path(), Duration::ZERO);
        finish(&mut s);
        assert_eq!(s.pc_keys.down.len(), 1);
        assert!(s.pc_key_up("a"));
        assert!(s.pc_keys.down.is_empty());
    }

    #[test]
    fn ui_288_failure_reasons_keep_only_the_os_reason_and_no_path_context() {
        use std::io::ErrorKind::*;
        for (kinds, text) in [
            (
                vec![StorageFull, QuotaExceeded],
                "ディスクの空きが足りないため保存できません",
            ),
            (
                vec![PermissionDenied, ReadOnlyFilesystem],
                "このフォルダーには書き込めないため保存できません",
            ),
            (
                vec![NotFound],
                "保存先のフォルダーが見つからないため保存できません",
            ),
        ] {
            for kind in kinds {
                let mut error = CmdError::from(std::io::Error::from(kind));
                error.message = "C:/private/song/project.json".into();
                assert_eq!(failure_text(&error), text);
            }
        }
        let mut error = CmdError::from(std::io::Error::new(Other, "OS reason"));
        error.message = "C:/private/song: OS reason".into();
        assert_eq!(failure_text(&error), "保存できません（OS reason）");
        let private = "C:/private/song/project.json: external plugin failure";
        assert_eq!(failure_text(&CmdError::io(private)), "保存できません");
        for reason in [
            PluginStateFailure::Timeout,
            PluginStateFailure::Capture,
            PluginStateFailure::Transfer,
            PluginStateFailure::EditPending,
        ] {
            let error = CmdError::io(private)
                .with_save_reason(reason)
                .with_context(private);
            assert!(error.io_kind.is_none() && error.os_message.is_none());
            assert_eq!(
                failure_text(&error),
                format!("保存できません（{}）", plugin_failure_reason(reason))
            );
            assert!(!failure_text(&error).contains("private"));
        }
    }

    #[test]
    fn ui_288_ctrl_s_flashes_at_least_450_ms_and_short_saves_have_no_toast_or_veil() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        let g = s.geometry(1440.0, 820.0);
        let before = xirius_core::store::now_ms();
        s.key(&g, "s", true, false);
        assert_eq!(s.save_mark(), SaveMark::Saving);
        assert!(!s.saving.as_ref().unwrap().veil());
        let until = s.keep.flash_until;
        assert!(until >= before + 450);
        finish(&mut s);
        assert_eq!(s.keep.mark(&s.song, until - 1), SaveMark::Saving);
        assert_eq!(s.keep.mark(&s.song, until), SaveMark::Saved);
        assert!(s.toast.is_none());
    }

    #[test]
    fn ui_288_failure_is_shown_once_dismissal_keeps_mark_and_retry_recovers() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        let error = CmdError::from(std::io::Error::from(std::io::ErrorKind::StorageFull));
        s.save_failed(&error);
        let since = s.toast.as_ref().unwrap().since;
        s.save_failed(&error);
        assert_eq!(s.toast.as_ref().unwrap().since, since);
        let g = s.geometry(1440.0, 820.0);
        s.press(
            &g,
            crate::studio::Hit::Toast(crate::toast::ToastPart::Close),
        );
        s.save_failed(&error);
        assert!(s.toast.is_none());
        assert_eq!(s.save_mark(), SaveMark::Failed);
        s.save_succeeded();
        s.save_failed(&error);
        s.toast_button(Some(&g), true);
        finish(&mut s);
        assert!(s.keep.failed.is_none());
        assert!(s.toast.is_none());
    }

    #[test]
    fn ui_288_save_as_can_be_cancelled_and_blocks_edits_but_accepts_space() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("copy");
        let mut s = Studio::new(Song::empty());
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        s.save_test_delay = Duration::from_millis(250);
        let original = s.project();
        s.start_file_request(FileRequest::SaveAs, &target);
        assert!(!s.run_command("track.add.audio", serde_json::json!({"name":"blocked"})));
        assert!(s.saving_key("space"));
        assert!(s.transport.playing);
        s.saving_key("space");
        assert!(!s.transport.playing);
        assert_eq!(*s.project(), *original);
        s.saving_key("escape");
        finish(&mut s);
        assert!(!target.exists());
        assert_eq!(*s.project(), *original);
        assert!(s.song.dir().is_none());
    }

    #[test]
    fn ui_288_a_close_keeps_the_window_until_the_history_writer_has_finished() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        s.song.simulate_slow_disk(Duration::from_millis(350));
        s.run_command("track.add.audio", serde_json::json!({"name":"pending"}));
        assert!(!s.request_close());
        // 「保存しない」: the draft's steps are still written before the window goes (PRJ-033).
        let start = Instant::now();
        s.answer_save(crate::unsaved::Choice::Discard);
        assert!(start.elapsed() < Duration::from_millis(200));
        std::thread::sleep(Duration::from_millis(220));
        assert!(s.saving.as_ref().unwrap().veil());
        assert_eq!(s.saving.as_ref().unwrap().label(), "保存しています");
        finish(&mut s);
        assert!(s.leaving_ready);
        assert!(s.request_close());
    }

    #[test]
    fn ui_288_stopping_a_recording_during_save_keeps_the_take_in_the_restored_session() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::sample();
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        s.song.save_as(&root.path().join("song")).unwrap();
        let track = s
            .project()
            .tracks
            .values()
            .find(|track| track.kind == xirius_core::model::TrackKind::Audio)
            .unwrap()
            .id;
        s.song.toggle_arm(track).unwrap();
        let before = s.project().tracks[&track].clips.len();
        s.toggle_record();
        assert!(s.transport.take.is_some(), "{:?}", s.error);
        // A moving playhead confirms the silent output processed a recording block.
        let host = s.transport.host_mut().unwrap();
        let first_frame = host.status().frame;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = host.poll();
            if status.playing && status.frame > first_frame {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the silent output did not record a block"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        s.save_test_delay = Duration::from_millis(250);
        s.start_save();
        s.saving_key("space");
        assert!(!s.transport.recording);
        assert!(
            s.transport.take.is_some(),
            "the take waits for its real session"
        );
        s.wait_for_save();
        assert!(s.transport.take.is_none());
        assert_eq!(
            s.project().tracks[&track].clips.len(),
            before + 1,
            "{:?}",
            s.error
        );
        s.transport.reset();
    }

    #[test]
    fn ui_288_a_failure_polled_before_the_rest_of_an_autosave_batch_is_not_cleared() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("song");
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&dir).unwrap();
        s.song.simulate_slow_disk(Duration::from_millis(100));
        std::fs::create_dir(dir.join("history/1.json")).unwrap();
        s.run_command("track.add.audio", serde_json::json!({"name":"first"}));
        s.run_command("track.add.audio", serde_json::json!({"name":"second"}));
        let now = xirius_core::store::now_ms() + 31_000;
        s.keep_beat(now);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen_early = false;
        while s.song.writes_pending() && Instant::now() < deadline {
            s.keep_beat(now + 1);
            seen_early |= s.keep.failed.is_some() && s.song.writes_pending();
            std::thread::sleep(Duration::from_millis(5));
        }
        s.keep_beat(now + 2);
        assert!(seen_early);
        assert_eq!(s.save_mark(), SaveMark::Failed);
    }

    /// UI-282: when the close is stopped because the song could not be saved, the update that
    /// was waiting for the end of the window is dropped; it must not install hours later.
    #[test]
    fn ui_282_a_stopped_close_drops_the_waiting_install() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        s.save_test_delay = Duration::from_millis(20);
        s.save_test_failure = true;
        s.update.pending = Some(xirius_session::update::Install {
            program: root.path().join("setup.exe"),
            args: vec!["/S".into(), "/XRUN".into()],
        });
        assert!(!s.request_close());
        finish(&mut s);
        assert!(!s.leaving_ready, "the window stays");
        assert!(s.update.pending.is_none(), "nothing is installed later");
    }

    /// UI-282: cancelling a 「別名で保存」 (the only save that can be cancelled) also drops the
    /// waiting install; the window stays, and nothing is put in later.
    #[test]
    fn ui_282_cancelling_save_as_drops_the_waiting_install() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        s.save_test_delay = Duration::from_millis(25);
        s.update.pending = Some(xirius_session::update::Install {
            program: root.path().join("setup.exe"),
            args: vec!["/S".into(), "/XRUN".into()],
        });
        s.start_file_request(FileRequest::SaveAs, &root.path().join("copy"));
        s.saving_key("escape");
        finish(&mut s);
        assert!(!s.leaving_ready);
        assert!(s.update.pending.is_none(), "nothing is installed later");
    }

    #[test]
    fn cancel_on_the_save_veil_lights_under_the_pointer_as_on_the_opening_card() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(Song::empty());
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        s.save_test_delay = Duration::from_millis(25);
        let g = s.geometry(1280.0, 720.0);
        s.start_file_request(FileRequest::SaveAs, &root.path().join("copy"));
        assert!(s.saving.as_ref().is_some_and(Saving::cancellable));
        let r = crate::wait::save_cancel_rect(&g);
        let hot = |s: &Studio| s.saving.as_ref().is_some_and(|x| x.cancel_hover);
        assert!(s.save_hover(&g, r.x + 1.0, r.y + 1.0));
        assert!(hot(&s));
        assert!(!s.save_hover(&g, r.x + 2.0, r.y + 2.0), "still over it");
        assert!(s.save_hover(&g, 0.0, 0.0));
        assert!(!hot(&s));
        finish(&mut s);
    }
}

#[cfg(test)]
#[path = "saving_ara_tests.rs"]
mod ara_tests;
