//! Keeping the song while it is edited (PRJ-001, PRJ-009, PRJ-010).
//!
//! Every edit is written to the song's folder's history, one step at a time
//! (`Session::push_step`): that is the draft, for a crash and the version list. Only an
//! explicit save writes the song's file (PRJ-032), so the top bar's mark says whether the
//! song is where it was last saved (PRJ-033):
//!
//! - **保存中** while an explicit save runs and for [`FLASH_MS`] after it;
//! - **保存済み** when the history is at the saved step and no plugin state, ARA or built-in
//!   preset differs from the save (undoing back to it counts);
//! - **未保存** otherwise, and for an edited song that has no place of its own yet;
//! - no mark for a new song nothing has been done to;
//! - **保存できません** after a failed write, until a save succeeds (UI-288).
//!
//! A song nobody has saved yet gets a *draft* folder of the app's own at its first edit
//! (see `Session::keep_as_draft`), so a crash does not lose it. The folders and the list of
//! recent songs live under [`root`]; with no root (a test) nothing is written. The list is the
//! one `song.recent` reads ([`RecentList`]), with what the window closed on, which the next
//! start opens (UI-261).
//!
//! The automatic save point (`Session::autosave_if_due`, every 30 s) is made from the
//! idle poll, not while a take is being recorded or an export is written: both keep the
//! processor busy and the take is not in the song yet. It holds what the plug-ins hold
//! then: they are asked first, and the point waits for their answers (`draft_states`,
//! PRJ-034).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use xirius_core::model::Project;
pub use xirius_session::recent::{LastOpen, RECENT_MAX, RecentList, RecentSong, root};

use crate::song::Song;
use crate::studio::Studio;

/// How long 保存中 stays after a save, long enough to be seen (mock § 06).
pub const FLASH_MS: u64 = 450;
type RecentReplies =
    std::cell::RefCell<Vec<std::sync::mpsc::Receiver<crate::recent_worker::Completion>>>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMark {
    Saved,
    Unsaved,
    Saving,
    Failed,
    /// A new song nothing has been done to: no mark (PRJ-033).
    Hidden,
}

#[derive(Debug, Default)]
pub struct Keep {
    owner: Option<Arc<crate::recent_worker::Owner>>,
    refresh: RecentReplies,
    applied_revision: u64,
    save_generation: u64,
    recent_close_save_generation: u64,
    /// Saves the current close has started; the cap keeps a volatile capture from re-saving
    /// forever (UI-354).
    pub(crate) close_retries: u8,
    closing_recent: Option<std::time::Instant>,
    recent_close_ready: bool,
    recent_close_project: Option<Arc<Project>>,
    recent_close_open: Option<LastOpen>,
    recent_error: std::cell::RefCell<Option<String>>,
    root: Option<PathBuf>,
    /// The song as the last look saw it, to tell an edit.
    seen: Option<Arc<Project>>,
    pub(crate) flash_until: u64,
    /// What went wrong the last time the record was written.
    pub failed: Option<String>,
    /// A new mix could not take a plugin's state over (`Transfer`): a save that takes it, or
    /// the mix made again, clears it. It holds back no save and no close (PRJ-035).
    pub(crate) plugin_state_failed: bool,
    pub(crate) plugin_state_reason: Option<xirius_core::error::PluginStateFailure>,
    pub(crate) plugin_failure_generation: u64,
    pub(crate) graph_retry: Option<(xirius_session::host::GraphRetry, u64)>,
    /// The plugins that ran a save's whole wait out: the next save waits less for them
    /// (PRJ-035). One that answers in time is waited for as any other again.
    pub(crate) slow_plugins: std::collections::HashSet<xirius_core::id::PluginId>,
    /// What the save just done says of the plugins it went on without, and whether it was the
    /// song's own save.
    pub(crate) left_told: Option<(String, bool)>,
    /// Automatic save points made, for the tests.
    pub autosaves: u32,
    auto_pending: bool,
    auto_failed: bool,
    serial: u32,
    /// The recent songs as the last [`Keep::sync`] read them: what the entrance lists, not
    /// read again each frame (UI-261).
    listed: Vec<RecentSong>,
    /// An empty draft the song being left kept: removed once the song is really gone, not
    /// before (an open can still fail and leave the song where it was).
    pub(crate) abandon: Option<PathBuf>,
    /// The draft of a new song the person said not to save (「保存しない」, PRJ-033): moved to
    /// the system's trash once the song is really gone, as the empty draft above.
    pub(crate) trash: Option<PathBuf>,
    /// Where a test's trash goes (a test never uses the system's).
    #[cfg(test)]
    pub(crate) test_bin: Option<PathBuf>,
}

impl Keep {
    #[cfg(all(test, windows))]
    pub(crate) fn save_generation(&self) -> u64 {
        self.save_generation
    }
    /// Keeps under `root`.
    pub fn at(root: PathBuf) -> Keep {
        Keep {
            owner: Some(crate::recent_worker::Owner::at(&root)),
            root: Some(root),
            ..Keep::default()
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn mark(&self, song: &Song, now: u64) -> SaveMark {
        if let Some(shadow) = song.shadow() {
            // Another PC's song: it is kept and saved there, and its mark is that PC's, with
            // what waits for its answer.
            use xirius_remote::proto::SaveState;
            return match shadow.save_state() {
                SaveState::Hidden => SaveMark::Hidden,
                SaveState::Unsaved => SaveMark::Unsaved,
                SaveState::Saving => SaveMark::Saving,
                SaveState::Saved => SaveMark::Saved,
                SaveState::Failed => SaveMark::Failed,
            };
        }
        if self.failed.is_some() || self.plugin_state_failed {
            return SaveMark::Failed;
        }
        // Only an explicit save writes the song's file (PRJ-032): the history and its draft
        // are not a save, so the mark follows the saved step, not the writer (PRJ-033).
        if song.dir().is_none() {
            // A song with no place of its own yet: nothing done, or undone back to empty, is
            // nothing to show, as leaving it asks nothing (`save_ask`).
            let empty = song.steps() == 0 || bare_project(&song.project());
            return if empty && !song.plugin_edits_need_save() {
                SaveMark::Hidden
            } else {
                SaveMark::Unsaved
            };
        }
        if song.unsaved() {
            SaveMark::Unsaved
        } else if now < self.flash_until {
            SaveMark::Saving
        } else {
            SaveMark::Saved
        }
    }

    /// The song was opened or made new: what it is now is not an edit.
    pub fn sync(&mut self, project: &Arc<Project>) {
        self.graph_retry = None;
        self.plugin_state_failed = false;
        self.plugin_state_reason = None;
        self.close_retries = 0;
        self.seen = Some(project.clone());
        self.flash_until = 0;
        self.failed = None;
        self.queue_recent(crate::recent_worker::Update::Refresh);
    }

    pub(crate) fn sync_open(&mut self, project: &Arc<Project>, dir: Option<PathBuf>, draft: bool) {
        self.graph_retry = None;
        self.plugin_state_failed = false;
        self.plugin_state_reason = None;
        self.seen = Some(project.clone());
        self.flash_until = 0;
        self.failed = None;
        if let Some(dir) = dir {
            self.remember(&dir, &project.name, draft, xirius_core::store::now_ms());
        } else {
            self.queue_recent(crate::recent_worker::Update::Refresh);
        }
    }

    pub(crate) fn poll_recent(&mut self) -> bool {
        let mut changed = false;
        #[cfg(test)]
        let root = self.root.clone();
        self.refresh.get_mut().retain(|rx| {
            loop {
                match rx.try_recv() {
                    Ok(completion) => {
                        if completion.revision < self.applied_revision {
                            continue;
                        }
                        self.applied_revision = completion.revision;
                        changed = true;
                        match completion.result {
                            Ok(songs) => {
                                self.listed = songs;
                                self.recent_error.take();
                            }
                            Err(error) => {
                                self.recent_error.replace(Some(error));
                            }
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        #[cfg(test)]
                        if let Some(root) = &root {
                            let _ = xirius_core::io_test::before(
                                "recent_poll_empty",
                                &root.join("recent.json"),
                            );
                        }
                        return true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return false,
                }
            }
        });
        changed
    }

    fn queue_recent(&self, update: crate::recent_worker::Update) {
        if let Some(owner) = &self.owner {
            self.refresh.borrow_mut().push(owner.submit(update));
        }
    }

    #[cfg(test)]
    pub(crate) fn settle_recent(&self) {
        if let Some(owner) = &self.owner {
            owner.settle();
        }
    }

    #[cfg(test)]
    pub(crate) fn settled_recent(&self) -> Vec<RecentSong> {
        self.settle_recent();
        self.recent()
    }

    #[cfg(test)]
    pub(crate) fn settled_last_open(&self) -> Option<LastOpen> {
        self.settle_recent();
        self.last_open()
    }

    pub(crate) fn save_started(&mut self) -> bool {
        self.save_generation += 1;
        let closing = self.closing_recent.take().is_some();
        self.recent_close_ready = false;
        self.recent_close_project = None;
        self.recent_close_open = None;
        closing
    }

    /// The close the recent list was told of stopped and the window stays (UI-282): the next
    /// close tells it again.
    pub(crate) fn close_called_off(&mut self) {
        self.closing_recent = None;
        self.recent_close_ready = false;
        self.recent_close_project = None;
        self.recent_close_open = None;
        self.close_retries = 0;
    }

    pub(crate) fn recent_close_since(&self) -> Option<std::time::Instant> {
        self.closing_recent
    }

    /// The recent songs as the last [`Keep::sync`] read them.
    pub fn listed(&self) -> &[RecentSong] {
        &self.listed
    }

    /// Notes that the project is not the one last seen. True once per edit.
    fn changed(&mut self, project: &Arc<Project>) -> bool {
        match &self.seen {
            Some(s) if Arc::ptr_eq(s, project) => false,
            Some(_) => {
                self.seen = Some(project.clone());
                true
            }
            None => {
                self.seen = Some(project.clone());
                false
            }
        }
    }

    fn drafts(&self) -> Option<PathBuf> {
        self.root.as_ref().map(|r| r.join("drafts"))
    }

    /// Is `dir` one of the app's own draft folders?
    pub fn is_draft_dir(&self, dir: &Path) -> bool {
        use std::path::Component;
        // Below `drafts` and never `drafts` itself; a `..` or `.` is never taken at its word.
        self.drafts().is_some_and(|d| {
            dir.starts_with(&d)
                && dir.components().count() > d.components().count()
                && dir
                    .components()
                    .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
        })
    }

    fn new_draft_dir(&mut self, now: u64) -> Option<PathBuf> {
        self.serial += 1;
        let dir = self
            .drafts()?
            .join(format!("{now}-{}-{}", std::process::id(), self.serial));
        Some(dir)
    }

    // ------------------------------------------------------------- recents

    fn list(&self) -> Option<RecentList> {
        self.root.as_deref().map(RecentList::in_dir)
    }

    /// The songs remembered, newest first. A folder that is gone is left out.
    pub fn recent(&self) -> Vec<RecentSong> {
        self.list().map(|l| l.songs()).unwrap_or_default()
    }

    /// Puts the song in `dir` first in the list.
    pub fn remember(&self, dir: &Path, name: &str, draft: bool, now: u64) {
        self.queue_recent(crate::recent_worker::Update::Remember(
            dir.to_path_buf(),
            name.to_string(),
            draft,
            now,
        ));
    }

    /// Takes the song in `dir` out of the list.
    pub fn forget(&self, dir: &Path) {
        self.queue_recent(crate::recent_worker::Update::Forget(dir.to_path_buf()));
    }

    /// The window closed on `open`: the next start opens it.
    pub fn closed_with(&self, open: &LastOpen) {
        self.queue_recent(crate::recent_worker::Update::Closed(open.clone()));
    }

    /// What the start opens: with no root (a test), the song the studio was made with.
    pub fn last_open(&self) -> Option<LastOpen> {
        self.list().map(|l| l.last_open())
    }

    /// Deletes a draft folder the song has left (saved elsewhere). Refuses any folder
    /// that is not one of the app's own drafts.
    pub fn delete_draft(&self, dir: &Path) {
        if self.is_draft_dir(dir) {
            // design-lint: allow(ui-blocking-io) PRJ-031: non-window adapter only; window path uses error/cache/worker without disk access.
            let _ = std::fs::remove_dir_all(dir);
            self.forget(dir);
        }
    }
}

impl Studio {
    /// Auxiliary metadata gets at most two seconds; failure never vetoes a close.
    pub(crate) fn request_recent_close(&mut self) -> bool {
        if self.saving.is_some() {
            return false;
        }
        let same = self.keep.recent_close_save_generation == self.keep.save_generation
            && self.keep.recent_close_open.as_ref() == Some(&self.open_now())
            && self
                .keep
                .recent_close_project
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, &self.project()));
        if self.keep.owner.is_none() || (self.keep.recent_close_ready && same) {
            return true;
        }
        if !same {
            self.keep.closing_recent = None;
            self.keep.recent_close_ready = false;
        }
        if self.keep.closing_recent.is_none() {
            self.keep.recent_close_save_generation = self.keep.save_generation;
            self.keep.recent_close_project = Some(self.project());
            self.keep.recent_close_open = Some(self.open_now());
            self.window_ask = None;
            if self.open_closing.is_none() {
                self.keep_leaving();
                self.keep.closed_with(&self.open_now());
            }
            self.keep
                .queue_recent(crate::recent_worker::Update::Refresh);
            self.keep.closing_recent = Some(std::time::Instant::now());
        }
        false
    }

    pub(crate) fn poll_recent_close(&mut self) -> bool {
        if self.saving.is_some() || self.keep.recent_close_ready {
            return false;
        }
        let Some(since) = self.keep.closing_recent else {
            return false;
        };
        if self.keep.recent_close_save_generation != self.keep.save_generation {
            return false;
        }
        let result = match self.keep.owner.as_ref().and_then(|o| o.status()) {
            Some(result) => result,
            None if since.elapsed() >= crate::recent_worker::CLOSE_WAIT => {
                Err("recent list update unfinished at shutdown deadline".into())
            }
            None => return false,
        };
        if let Err(error) = result {
            crate::ancillary_io::log!("recent list close: {error}");
        }
        // Keep the original deadline for last-window fallback; do not start another wait.
        self.keep.recent_close_ready = true;
        self.window_ask = Some(crate::context::key_more::WindowAsk::Quit);
        true
    }

    pub(crate) fn poll_recent_keep(&mut self) -> bool {
        let changed = self.keep.poll_recent();
        let error = self.keep.recent_error.take();
        if let Some(error) = error {
            if self.keep.closing_recent.is_some() {
                crate::ancillary_io::log!("recent list close: {error}");
                return true;
            }
            self.warn(
                format!("最近の曲と復旧の一覧を記録できません（{error}）"),
                None,
            );
            return true;
        }
        changed
    }
    /// The mark the top bar shows.
    pub fn save_mark(&self) -> SaveMark {
        if self.unsaved.is_none() && self.work_holds_input() {
            return SaveMark::Saving;
        }
        self.keep.mark(&self.song, xirius_core::store::now_ms())
    }

    /// Starts keeping under `keep`: the start screen shows (UI-350), and no song opens by
    /// itself. One a crash interrupted comes back whole once it is opened (PRJ-012). Called by
    /// the app only; a test names its own folder.
    pub fn start_keeping(&mut self, keep: Keep) {
        self.keep = keep;
        self.keep.sync_open(&self.song.project(), None, false);
        self.home = Some(crate::home::Home::default());
        self.poll_io();
    }

    /// The sample song in place of this one (the entrance's list).
    pub fn open_sample(&mut self) {
        self.request_open(crate::opening::Request::Sample);
    }

    #[cfg(test)]
    pub fn open_sample_sync(&mut self) {
        self.keep_leaving();
        let closing = self.closing();
        self.song = Song::sample_after(&self.song);
        self.clear_error();
        self.song_replaced(closing);
    }

    /// What the window has, for the next start.
    fn open_now(&self) -> LastOpen {
        if self.empty_draft().is_some() || self.keep.trash.is_some() {
            // The draft is let go with the song: nothing is left for the next start to open.
            return LastOpen::Empty;
        }
        match self.song.record_dir() {
            Some(dir) => LastOpen::Song(dir),
            None if self.song.is_sample() && self.song.steps() == 0 => LastOpen::Sample,
            None => LastOpen::Empty,
        }
    }

    /// The song was edited: a never-saved song gets its draft folder, and the mark flashes.
    pub(crate) fn keep_edit(&mut self, now: u64) {
        // A host's song is kept there: no draft of the copy here.
        if self.song.shadow().is_some() {
            return;
        }
        if self
            .keep
            .seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, &self.song.project()))
            && self
                .keep
                .seen
                .as_ref()
                .is_none_or(|seen| !only_states_captured(seen, &self.song.project()))
        {
            // An edit after the song was let go of: it is no longer the empty one. A change
            // only in the plugins' captured state and parameters is the close's own capture,
            // not an edit made in the window (UI-354).
            self.keep.abandon = None;
            self.keep.trash = None;
            if self.keep.closing_recent.is_some() || self.keep.recent_close_ready {
                self.leaving_ready = false;
            }
            self.keep.recent_close_ready = false;
        }
        if !self.transport.is_windowed()
            && self.song.record_dir().is_none()
            && self.song.steps() > 0
            && let Some(dir) = self.keep.new_draft_dir(now)
        {
            match self.song.keep_draft_checked(&dir) {
                Ok(()) => {
                    self.save_succeeded();
                    self.keep.remember(&dir, &self.project().name, true, now);
                }
                Err(e) => self.save_failed(&e),
            }
        }
        // An edit goes to the draft, not the song's file: 保存中 flashes only for a save
        // (PRJ-033).
        self.keep.changed(&self.song.project());
    }

    /// What the idle poll does for the record: notices an edit, makes the automatic
    /// save point when it is due, and lets the flash end. True when the mark changed.
    pub fn keep_beat(&mut self, now: u64) -> bool {
        // A host's song is kept there: no draft or autosave of the copy here.
        if self.song.shadow().is_some() {
            return false;
        }
        // Another PC operating this one leaves the song this PC's to keep (ARC-063): its draft
        // and its save points are made here as ever.
        if self.paints_from_caches() {
            // A save or a question asks the plug-ins for itself; an answer to the draft's
            // question collected after it would be older than what it took (PRJ-034).
            self.draft_states_drop();
            return false;
        }
        let before = self.keep.mark(&self.song, now);
        self.keep_edit(now);
        // after_edit can be called several times in one input callback. Only
        // hand off its Session at the next idle boundary, after a drag ended.
        if self.transport.is_windowed()
            && self.song.record_dir().is_none()
            && self.song.steps() > 0
            // Operated from another PC, a window or a menu left open here is nobody's work.
            && (self.remote.operated() || !self.gesture_active() && self.recovery.is_none())
            && let Some(dir) = self.keep.new_draft_dir(now)
        {
            self.start_draft_record(dir);
            return true;
        }
        let busy = self.transport.recording || self.export.running();
        if busy {
            self.draft_states_drop();
        }
        self.late_states_ready();
        // What the plug-ins hold now goes in the draft (PRJ-034): the point waits for their
        // answers, a beat or a few, never the window.
        let states = !busy && self.draft_states_ready(now);
        if states && self.song.record_dir().is_some() {
            match self.song.autosave_checked(now) {
                Ok(true) => {
                    self.keep.autosaves += 1;
                    self.keep.auto_pending = true;
                    self.keep.auto_failed = false;
                }
                Ok(false) => {}
                Err(e) => self.save_failed(&e),
            }
        }
        // A failed step or save point keeps the warning. Handing another point to the writer
        // cannot clear it; that batch must finish without a failed write.
        let errors = self.song.take_write_failures();
        if !errors.is_empty() {
            self.keep.auto_failed = true;
        }
        for error in &errors {
            self.save_failed(error);
        }
        if self.keep.auto_pending && !self.song.writes_pending() {
            self.keep.auto_pending = false;
            if !self.keep.auto_failed {
                self.save_succeeded();
            }
        }
        self.keep.mark(&self.song, now) != before
    }

    /// The song is about to be replaced (another opened, a new one made, the window
    /// closed): the list remembers it, a draft by its folder.
    pub(crate) fn keep_leaving(&mut self) {
        // A note a device's window holds ends while its song is still the one playing
        // (L2-ui-4), not only by the transport's reset after.
        self.window_note_off();
        // What the plugins hold now goes into the song before it is let go of (PLG-057).
        if !self.leaving_ready {
            self.pull_plugins();
        }
        if let Some(dir) = self.song.record_dir() {
            let name = self.project().name.clone();
            self.keep.remember(
                &dir,
                &name,
                self.song.is_draft(),
                xirius_core::store::now_ms(),
            );
        }
        self.keep.abandon = self.empty_draft();
    }

    /// The folder of the song's draft when the song is one nobody has put anything in: a
    /// draft (no place of its own, in the app's drafts), no track but the master, no clip, and
    /// the name it was born with. Anything else is kept, and a saved song never is one.
    pub(crate) fn empty_draft(&self) -> Option<PathBuf> {
        let dir = self.song.record_dir()?;
        if !self.song.is_draft() || !self.keep.is_draft_dir(&dir) {
            return None;
        }
        bare_project(&self.project()).then_some(dir)
    }

    /// The song that was left is gone: its draft, if it was an empty one, goes too. Not
    /// when the song now open is that very folder.
    pub(crate) fn drop_abandoned_draft(&mut self) {
        if let Some(dir) = self.keep.abandon.take()
            && self.song.record_dir().as_deref() != Some(dir.as_path())
        {
            self.delete_old_draft(&dir);
        }
        if let Some(dir) = self.keep.trash.take()
            && self.song.record_dir().as_deref() != Some(dir.as_path())
        {
            self.trash_old_draft(&dir);
        }
    }

    /// Whether leaving the song asks 「変更を保存しますか」 (PRJ-033), and for a song that has
    /// never been saved (`Some(true)`: 「保存しないと、この曲は残りません」). Not for an
    /// untouched new song, nor an empty draft (let go without asking), nor a saved song at its
    /// save.
    pub(crate) fn save_ask(&self) -> Option<bool> {
        // A host's song is not this PC's to save: the host asks about it.
        if self.song.shadow().is_some() {
            return None;
        }
        if self.song.dir().is_none() {
            let kept = self.song.record_dir().is_some() || self.keep.root().is_some();
            (kept && self.song.steps() > 0 && self.empty_draft().is_none()).then_some(true)
        } else {
            self.song.unsaved().then_some(false)
        }
    }

    /// The window closes: the song's folder is let go of, so the next start does not take
    /// this close for a crash.
    pub fn release_song(&mut self) {
        if !self.keep.recent_close_ready {
            self.keep_leaving();
            self.keep.closed_with(&self.open_now());
        }
        self.song.release();
        self.drop_abandoned_draft();
    }
}

/// A new song with nothing worth keeping: its first name, and no track but the master with no
/// clip.
fn bare_project(project: &xirius_core::model::Project) -> bool {
    project.name == crate::song::EMPTY_NAME
        && project
            .tracks
            .values()
            .all(|t| matches!(t.kind, xirius_core::model::TrackKind::Master) && t.clips.is_empty())
}

/// Removes the folder of a draft (the caller has checked it is one). The song that kept it
/// may still be letting go of its files, so a held one is tried again for half a second.
pub(crate) fn remove_draft_folder(path: &Path) -> Result<(), String> {
    #[cfg(any(test, feature = "loading-probe"))]
    xirius_core::io_test::before("draft_remove", path).map_err(|e| e.to_string())?;
    let mut tries = 0;
    loop {
        // design-lint: allow(ui-blocking-io) PRJ-031: worker-only (the draft clean-up and the start list's deletion dispatch it).
        match std::fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            // design-lint: allow(ui-blocking-io) PRJ-031: worker-only (the draft clean-up and the start list's deletion dispatch it).
            Err(_) if !path.exists() => return Ok(()),
            Err(e) if tries >= 10 => return Err(e.to_string()),
            Err(_) => {
                tries += 1;
                // design-lint: allow(ui-blocking-io) PRJ-031: worker-only (the draft clean-up and the start list's deletion dispatch it).
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// Moves a draft's folder to the trash; as [`remove_draft_folder`], a folder the song that
/// kept it still holds is tried again for half a second.
fn trash_draft_folder(path: &Path, bin: &xirius_session::cleanup::Trash) -> Result<(), String> {
    #[cfg(any(test, feature = "loading-probe"))]
    xirius_core::io_test::before("draft_remove", path).map_err(|e| e.to_string())?;
    let mut tries = 0;
    loop {
        match bin(path) {
            Ok(()) => return Ok(()),
            // design-lint: allow(ui-blocking-io) PRJ-031: worker-only (the draft clean-up dispatches it).
            Err(_) if !path.exists() => return Ok(()),
            Err(e) if tries >= 10 => return Err(e),
            Err(_) => {
                tries += 1;
                // design-lint: allow(ui-blocking-io) PRJ-031: worker-only (the draft clean-up dispatches it).
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

impl Studio {
    pub(crate) fn delete_old_draft(&mut self, dir: &Path) {
        if !self.transport.is_windowed() {
            self.keep.delete_draft(dir);
            return;
        }
        if self.keep.is_draft_dir(dir) {
            let path = dir.to_owned();
            if let Err(e) = crate::ancillary_io::dispatch(move || remove_draft_folder(&path)) {
                self.error = Some(e);
            }
            self.keep.forget(dir);
        }
    }

    /// The draft of a new song the person said not to save goes to the system's trash
    /// (PRJ-033), where it can still be taken back, and off the recent list. A failure is
    /// logged: the folder is left where it was.
    pub(crate) fn trash_old_draft(&mut self, dir: &Path) {
        if !self.keep.is_draft_dir(dir) {
            return;
        }
        self.keep.forget(dir);
        let path = dir.to_owned();
        let bin = self.draft_bin();
        if !self.transport.is_windowed() {
            if let Err(e) = trash_draft_folder(&path, &bin) {
                crate::ancillary_io::log!("注意: {e}");
            }
            return;
        }
        if let Err(e) = crate::ancillary_io::dispatch(move || trash_draft_folder(&path, &bin)) {
            self.error = Some(e);
        }
    }

    fn draft_bin(&self) -> xirius_session::cleanup::Trash {
        #[cfg(test)]
        {
            let bin = self.keep.test_bin.clone();
            Arc::new(move |p: &Path| {
                let bin = bin
                    .as_ref()
                    .ok_or_else(|| format!("試験ではごみ箱に移動しません: {}", p.display()))?;
                // design-lint: allow(ui-blocking-io) PRJ-033: test-only bin, called from the worker like the real trash.
                std::fs::create_dir_all(bin).map_err(|e| e.to_string())?;
                // design-lint: allow(ui-blocking-io) PRJ-033: test-only bin, called from the worker like the real trash.
                std::fs::rename(p, bin.join(p.file_name().unwrap_or_default()))
                    .map_err(|e| e.to_string())
            })
        }
        #[cfg(not(test))]
        xirius_session::cleanup::trash_from_env()
            .unwrap_or_else(|| Arc::new(xirius_session::os::trash))
    }

    /// The song is being left: its save or the close's recent-list step is in flight, so a
    /// collect of plugin answers now is the leave's own capture, not an edit (UI-354).
    pub(crate) fn leaving_song(&self) -> bool {
        self.leaving_ready
            || self.keep.recent_close_since().is_some()
            || self.keep.recent_close_ready
            || self
                .saving
                .as_ref()
                .is_some_and(|s| s.leaving.is_some() || s.close_when_done)
    }
}

/// `a` and `b` differ only in the plugins' captured state and parameters: what a save, an
/// open, or a close pulled out of the plugins itself (PLG-057), not an edit the person made
/// in the window. Plugins added or taken away, or any other field moved, still count.
fn only_states_captured(a: &Project, b: &Project) -> bool {
    fn bare(p: &Project) -> Project {
        let mut p = p.clone();
        for t in p.tracks.values_mut() {
            for x in &mut Arc::make_mut(t).inserts {
                x.state = None;
                x.params = Default::default();
            }
        }
        p
    }
    bare(a) == bare(b)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A folder of the test's own, removed when dropped (also when the test fails).
    fn scratch(tag: &str) -> crate::shot::TestFolder {
        crate::shot::TestFolder::new(&format!("xirius-ui-keep-{tag}-"))
    }

    /// A studio that keeps its songs in a folder of the test's own; the folder goes when the
    /// guard is dropped. The guard comes first, so a test's bindings drop it after the studio.
    fn kept(tag: &str) -> (crate::shot::TestFolder, Studio, PathBuf) {
        let root_tmp = scratch(tag);
        let root = root_tmp.path().to_path_buf();
        let mut s = Studio::new(Song::empty());
        s.keep = Keep::at(root.clone());
        s.keep.sync(&s.song.project());
        (root_tmp, s, root)
    }

    fn add(s: &mut Studio, name: &str) {
        assert!(s.run_command("track.add.audio", json!({ "name": name })));
    }

    /// Closes the window until it may go, saying 「保存しない」 if the close asks (PRJ-033).
    fn close_through(s: &mut Studio) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !s.request_close() {
            assert!(std::time::Instant::now() < end, "the close never ended");
            s.discard_if_asked();
            s.wait_for_save();
            s.keep.settle_recent();
            s.poll_recent_close();
        }
    }

    fn add_builtin(
        s: &mut Studio,
        def: &xirius_params::BuiltinDef,
    ) -> (xirius_core::id::TrackId, xirius_core::id::PluginId) {
        let (add_track, kind) = if def.kind == xirius_params::Kind::Instrument {
            ("track.add.instrument", "instrument")
        } else {
            ("track.add.audio", "effect")
        };
        assert!(
            s.run_command(add_track, json!({ "name": def.name })),
            "{}",
            def.name
        );
        let track = s
            .project()
            .tracks
            .values()
            .find(|track| track.name == def.name)
            .unwrap()
            .id;
        assert!(s.run_command(
            "plugin.add",
            json!({"track":track,"name":def.name,"kind":kind,"format":"builtin","uid":def.uid}),
        ));
        let id = s.project().tracks[&track].inserts.last().unwrap().id;
        (track, id)
    }

    #[test]
    fn adding_default_builtins_is_saved_in_history() {
        let (_tmp, mut s, root) = kept("default-builtins");
        let save = root.join("saved");
        s.song.save_as(&save).unwrap();
        let snapshot = std::fs::read(save.join("project.json")).unwrap();
        let mut added = Vec::new();
        for def in xirius_params::BUILTINS {
            added.push(add_builtin(&mut s, def));
            s.song.session().store();
            // Adding is an edit: the history keeps it, the file waits for a save (PRJ-032).
            assert_eq!(
                s.keep.mark(&s.song, u64::MAX),
                SaveMark::Unsaved,
                "{}",
                def.name
            );
        }
        assert_eq!(std::fs::read(save.join("project.json")).unwrap(), snapshot);
        drop(s);
        let mut reopened = Song::empty();
        reopened.open(&save).unwrap();
        let project = reopened.project();
        for (track, id) in added {
            assert!(project.tracks[&track].inserts.iter().any(|p| p.id == id));
        }
    }

    #[test]
    fn each_factory_preset_change_stays_unsaved_after_the_recovery_write() {
        let (_tmp, mut s, root) = kept("factory-preset");
        let save = root.join("saved");
        for def in xirius_params::BUILTINS {
            let names = xirius_params::factory_names(def);
            let Some(preset) = names.first() else {
                continue;
            };
            let (_, id) = add_builtin(&mut s, def);
            if s.song.dir().as_deref() == Some(save.as_path()) {
                s.song.save().unwrap();
            } else {
                s.song.save_as(&save).unwrap();
            }
            assert_eq!(
                s.keep.mark(&s.song, u64::MAX),
                SaveMark::Saved,
                "{}",
                def.name
            );
            assert!(s.load_preset(id, preset), "{}", def.name);
            s.song.session().store();
            assert_eq!(
                s.keep.mark(&s.song, u64::MAX),
                SaveMark::Unsaved,
                "{}",
                def.name
            );
            assert!(s.song.undo());
            s.song.session().store();
            assert_eq!(
                s.keep.mark(&s.song, u64::MAX),
                SaveMark::Saved,
                "{}",
                def.name
            );
            assert!(s.song.redo());
            s.song.session().store();
            assert_eq!(
                s.keep.mark(&s.song, u64::MAX),
                SaveMark::Unsaved,
                "{}",
                def.name
            );
        }
    }

    struct Gate(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
    impl Gate {
        fn new() -> Self {
            Self(Arc::new((
                std::sync::Mutex::new(false),
                std::sync::Condvar::new(),
            )))
        }
        fn release(&self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }
    }
    impl Drop for Gate {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[test]
    fn draft_save_as_and_close_callbacks_return_while_recent_write_is_stopped() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant};
        let (_tmp, mut s, root) = kept("callbacks");
        s.keep.settle_recent();
        let gate = Gate::new();
        let held = gate.0.clone();
        let watch = root.join("recent.json");
        let ui = std::thread::current().id();
        let once = AtomicBool::new(false);
        let (tx, entered) = mpsc::channel();
        let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "write" && path == watch {
                assert_ne!(std::thread::current().id(), ui);
                if !once.swap(true, Ordering::SeqCst) {
                    tx.send(()).unwrap();
                    let lock = held.0.lock().unwrap();
                    drop(held.1.wait_while(lock, |released| !*released).unwrap());
                }
            }
            Ok(())
        }));
        add(&mut s, "draft");
        entered.recv_timeout(Duration::from_secs(15)).unwrap();
        let draft = s.song.record_dir().unwrap();
        let destination = root.join("saved");
        s.start_file_request(crate::studio::FileRequest::SaveAs, &destination);
        s.wait_for_save();
        assert_eq!(s.song.dir(), Some(destination.clone()));
        assert!(!s.request_close());
        assert!(!s.poll_recent_close());
        add(&mut s, "edit while closing");
        assert!(!s.leaving_ready, "new edits need their own writer barrier");
        // Advance the decision's clock, without making test success depend on speed.
        s.keep.closing_recent = Some(Instant::now() - Duration::from_secs(3));
        s.window_ask = None;
        assert!(s.poll_recent_close());
        assert!(s.error.is_none());
        assert_eq!(
            s.window_ask,
            Some(crate::context::key_more::WindowAsk::Quit)
        );
        gate.release();
        s.keep.settle_recent();
        s.song.flush_writes();
        assert!(!s.request_close());
        // The edit made while closing is not saved: the close asks first (PRJ-033).
        assert!(s.save_question().is_some_and(|ask| !ask.new_song));
        close_through(&mut s);
        s.release_song();
        let list = RecentList::in_dir(&root);
        assert_eq!(list.last_open(), LastOpen::Song(destination.clone()));
        assert_eq!(list.songs().len(), 1);
        assert_eq!(list.songs()[0].dir, destination);
        assert!(!list.songs()[0].draft);
        assert!(!draft.exists());
        drop(observation);
    }

    #[test]
    fn recent_failure_never_vetoes_the_first_close() {
        for kind in [
            std::io::ErrorKind::ReadOnlyFilesystem,
            std::io::ErrorKind::StorageFull,
            std::io::ErrorKind::Other,
        ] {
            let (_tmp, mut s, root) = kept("close-error");
            add(&mut s, "draft");
            s.keep.settle_recent();
            s.keep.poll_recent();
            let watch = root.join("recent.json");
            let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
                if op == "write" && path == watch {
                    return Err(std::io::Error::from(kind));
                }
                Ok(())
            }));
            assert!(!s.request_close());
            // The draft's track is not saved: 「保存しない」 comes first (PRJ-033).
            assert!(s.discard_if_asked());
            assert!(!s.request_close());
            s.keep.settle_recent();
            assert!(s.poll_recent_close());
            s.poll_recent_keep();
            assert!(s.error.is_none());
            assert!(s.toast.is_none());
            assert_eq!(
                s.window_ask.take(),
                Some(crate::context::key_more::WindowAsk::Quit)
            );
            assert!(
                s.request_close(),
                "the single close request finishes without lifting the failure"
            );
            s.release_song();
            drop(observation);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_readonly_recent_file_does_not_prevent_the_first_close() {
        let (_tmp, mut s, root) = kept("readonly-close");
        add(&mut s, "saved");
        s.keep.settle_recent();
        s.keep.poll_recent();
        let path = root.join("recent.json");
        struct Restore(PathBuf, std::fs::Permissions);
        impl Drop for Restore {
            fn drop(&mut self) {
                std::fs::set_permissions(&self.0, self.1.clone()).unwrap();
            }
        }
        let restore = Restore(
            path.clone(),
            std::fs::metadata(&path).unwrap().permissions(),
        );
        let mut readonly = restore.1.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&path, readonly).unwrap();
        assert!(!s.request_close());
        assert!(s.discard_if_asked());
        assert!(!s.request_close());
        s.keep.settle_recent();
        assert!(s.keep.owner.as_ref().unwrap().status().unwrap().is_err());
        assert!(s.poll_recent_close());
        s.poll_recent_keep();
        assert!(s.error.is_none() && s.toast.is_none());
        assert_eq!(
            s.window_ask.take(),
            Some(crate::context::key_more::WindowAsk::Quit)
        );
        assert!(s.request_close());
        s.release_song();
        drop(restore);
    }

    #[test]
    fn recent_lock_child() {
        use std::io::{BufRead, Write};
        let Some(root) = std::env::var_os("XIRIUS_RECENT_CLOSE_LOCK_TEST") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(PathBuf::from(root).join("recent.lock"))
            .unwrap();
        file.lock().unwrap();
        println!("RECENT_LOCK_HELD");
        std::io::stdout().flush().unwrap();
        let mut release = String::new();
        std::io::stdin().lock().read_line(&mut release).unwrap();
        assert_eq!(release.trim(), "release");
    }

    #[test]
    fn a_lock_held_by_another_process_cannot_veto_close_or_restart_the_deadline() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Child, Command, Stdio};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let (_tmp, mut s, root) = kept("process-lock-close");
        s.keep.settle_recent();
        s.keep.poll_recent();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "keep::tests::recent_lock_child", "--nocapture"])
            .env("XIRIUS_RECENT_CLOSE_LOCK_TEST", &root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        struct Locker(Child);
        impl Drop for Locker {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        let mut locker = Locker(command.spawn().unwrap());
        let output = locker.0.stdout.take().unwrap();
        let (held_tx, held) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if line.unwrap().contains("RECENT_LOCK_HELD") {
                    let _ = held_tx.send(());
                }
            }
        });
        held.recv_timeout(Duration::from_secs(15)).unwrap();
        let watch = root.join("recent.lock");
        let (tx, entered) = mpsc::channel();
        let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "recent_lock_wait" && path == watch {
                let _ = tx.send(());
            }
            Ok(())
        }));
        add(&mut s, "draft");
        entered.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(!s.request_close());
        assert!(s.discard_if_asked());
        assert!(!s.request_close());
        assert!(!s.poll_recent_close());
        let since = Instant::now() - crate::recent_worker::CLOSE_WAIT;
        s.keep.closing_recent = Some(since);
        assert!(s.poll_recent_close());
        assert!(s.error.is_none() && s.toast.is_none());
        assert_eq!(
            s.window_ask.take(),
            Some(crate::context::key_more::WindowAsk::Quit)
        );
        assert!(s.request_close());
        assert_eq!(s.keep.recent_close_since(), Some(since));
        assert!(
            crate::recent_worker::finish(since).is_some(),
            "last-window fallback shares the expired deadline"
        );
        assert!(
            locker.0.try_wait().unwrap().is_none(),
            "the other process still holds the lock"
        );
        s.release_song();
        writeln!(locker.0.stdin.as_mut().unwrap(), "release").unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = locker.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        s.keep.settle_recent();
        drop(observation);
    }

    #[test]
    fn os_lock_wait_and_multiple_handles_share_one_fifo_without_blocking_the_ui() {
        use std::sync::mpsc;
        use std::time::Duration;
        let (_tmp, mut s, root) = kept("os-lock");
        s.keep.settle_recent();
        s.keep.poll_recent();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("recent.lock"))
            .unwrap();
        lock.lock().unwrap();
        let watch = root.join("recent.lock");
        let ui = std::thread::current().id();
        let (tx, entered) = mpsc::channel();
        let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "recent_lock_wait" && path == watch {
                assert_ne!(std::thread::current().id(), ui);
                tx.send(()).unwrap();
            }
            Ok(())
        }));
        add(&mut s, "old");
        entered.recv_timeout(Duration::from_secs(15)).unwrap();
        let dir = s.song.record_dir().unwrap();
        let second = Keep::at(root.clone());
        assert!(Arc::ptr_eq(
            s.keep.owner.as_ref().unwrap(),
            second.owner.as_ref().unwrap()
        ));
        second.forget(&dir);
        s.keep.closed_with(&LastOpen::Sample);
        assert!(!s.poll_recent_keep());
        drop(lock);
        s.keep.settle_recent();
        assert!(RecentList::in_dir(&root).songs().is_empty());
        assert_eq!(RecentList::in_dir(&root).last_open(), LastOpen::Sample);
        drop(observation);
    }

    #[test]
    fn save_as_during_recent_close_waits_for_the_actual_save_job() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::Duration;
        for fail in [false, true] {
            let (_tmp, mut s, root) = kept("close-save-as");
            add(&mut s, "saved");
            let original = root.join("original");
            s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &original);
            s.keep.settle_recent();
            s.keep.poll_recent();
            let project = s.project();
            let recent_gate = Gate::new();
            let save_gate = Gate::new();
            let recent_held = recent_gate.0.clone();
            let save_held = save_gate.0.clone();
            let watch_recent = root.join("recent.json");
            let destination = root.join("copy");
            let watch_save = destination.clone();
            let once_recent = AtomicBool::new(false);
            let once_save = AtomicBool::new(false);
            let (recent_tx, recent_entered) = mpsc::channel();
            let (save_tx, save_entered) = mpsc::channel();
            let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
                if op == "write"
                    && path == watch_recent
                    && !once_recent.swap(true, Ordering::SeqCst)
                {
                    recent_tx.send(()).unwrap();
                    let lock = recent_held.0.lock().unwrap();
                    drop(
                        recent_held
                            .1
                            .wait_while(lock, |released| !*released)
                            .unwrap(),
                    );
                }
                if op == "write"
                    && path.starts_with(&watch_save)
                    && !once_save.swap(true, Ordering::SeqCst)
                {
                    save_tx.send(()).unwrap();
                    let lock = save_held.0.lock().unwrap();
                    drop(save_held.1.wait_while(lock, |released| !*released).unwrap());
                    if fail {
                        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                    }
                }
                Ok(())
            }));
            assert!(!s.request_close());
            recent_entered
                .recv_timeout(Duration::from_secs(15))
                .unwrap();
            s.start_file_request(crate::studio::FileRequest::SaveAs, &destination);
            save_entered.recv_timeout(Duration::from_secs(15)).unwrap();
            assert!(
                Arc::ptr_eq(&project, &s.project()),
                "the placeholder retains the old Arc"
            );
            assert_eq!(s.song.dir(), Some(original.clone()));
            recent_gate.release();
            s.keep.settle_recent();
            assert!(!s.poll_recent_close());
            assert!(
                !s.request_close(),
                "a completed recent barrier cannot bypass Save As"
            );
            assert!(s.saving.is_some());
            assert!(s.window_ask.is_none());
            save_gate.release();
            s.wait_for_save();
            if fail {
                assert_eq!(s.song.dir(), Some(original));
                assert!(s.toast.as_ref().is_some_and(|t| t.alert));
                assert!(
                    s.window_ask.is_none(),
                    "save failure keeps its existing confirmation flow"
                );
                assert!(!s.keep.recent_close_ready);
            } else {
                assert_eq!(s.song.dir(), Some(destination.clone()));
                assert_eq!(
                    s.window_ask.take(),
                    Some(crate::context::key_more::WindowAsk::Quit)
                );
                assert!(!s.request_close());
                s.keep.settle_recent();
                assert!(s.poll_recent_close());
                assert!(s.request_close());
                s.release_song();
                assert_eq!(
                    RecentList::in_dir(&root).last_open(),
                    LastOpen::Song(destination)
                );
            }
            drop(observation);
        }
    }

    /// UI-282 review: a close called off after the recent list was told of it (the update's
    /// installer could not be checked) tells it again the next time: the window may have been
    /// used in between.
    #[test]
    fn a_close_called_off_tells_the_recent_list_again() {
        use std::time::{Duration, Instant};

        let (_tmp, mut s, root) = kept("calledoff");
        add(&mut s, "first");
        // At its save, so no close asks 「変更を保存しますか」 (PRJ-033).
        s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &root.join("song"));
        let end = Instant::now() + Duration::from_secs(15);
        while !s.request_close() {
            assert!(Instant::now() < end, "the close did not get ready");
            s.wait_for_save();
            s.keep.settle_recent();
            s.poll_recent_close();
        }
        assert!(s.keep.recent_close_ready);
        s.drop_update_install("更新を取りやめました".into());
        assert!(!s.leaving_ready);
        assert!(!s.keep.recent_close_ready);
        assert!(s.keep.closing_recent.is_none());
        assert!(s.keep.recent_close_project.is_none() && s.keep.recent_close_open.is_none());
        assert!(!s.request_close(), "the next close gets ready again");
        assert!(
            s.keep.closing_recent.is_some(),
            "and tells the recent list again"
        );
        // The list is told on its thread; it is done before the test's folder goes.
        s.keep.settle_recent();
    }

    #[test]
    fn a_completion_between_empty_and_the_next_receiver_never_rolls_back_the_cache() {
        use crate::recent_worker::Completion;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        for old_failure in [false, true] {
            let tmp = scratch("completion-order");
            let mut keep = Keep::at(tmp.path().to_path_buf());
            let (a_tx, a_rx) = mpsc::channel();
            let (b_tx, b_rx) = mpsc::channel();
            keep.refresh.get_mut().extend([a_rx, b_rx]);
            let newer = RecentSong {
                dir: tmp.path().join("new"),
                name: "new".into(),
                draft: false,
                at_ms: 2,
            };
            let expected = newer.clone();
            let watch = tmp.path().join("recent.json");
            let once = AtomicBool::new(false);
            let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
                if op == "recent_poll_empty" && path == watch && !once.swap(true, Ordering::SeqCst)
                {
                    a_tx.send(Completion {
                        revision: 1,
                        result: if old_failure {
                            Err("old failure".into())
                        } else {
                            Ok(Vec::new())
                        },
                    })
                    .unwrap();
                    b_tx.send(Completion {
                        revision: 2,
                        result: Ok(vec![newer.clone()]),
                    })
                    .unwrap();
                }
                Ok(())
            }));
            assert!(keep.poll_recent());
            assert_eq!(keep.listed(), std::slice::from_ref(&expected));
            assert!(!keep.poll_recent());
            assert_eq!(keep.listed(), &[expected]);
            assert!(keep.recent_error.take().is_none());
            drop(observation);
        }
    }

    #[test]
    fn worker_panics_retain_the_fifo_and_allow_poll_submit_and_close() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for operation in ["write", "recent_readback"] {
            let (_tmp, mut s, root) = kept("worker-panic");
            s.keep.settle_recent();
            s.keep.poll_recent();
            let watch = root.join("recent.json");
            let once = AtomicBool::new(false);
            let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
                if op == operation && path == watch && !once.swap(true, Ordering::SeqCst) {
                    panic!("injected recent worker panic");
                }
                Ok(())
            }));
            add(&mut s, "recoverable");
            s.keep.settle_recent();
            assert!(s.keep.owner.as_ref().unwrap().pending() > 0);
            assert!(s.poll_recent_keep());
            assert!(s.toast.as_ref().unwrap().text.contains("panicked"));
            let draft = s.song.record_dir().unwrap();
            s.keep.queue_recent(crate::recent_worker::Update::Refresh);
            s.keep.settle_recent();
            assert!(s.keep.recent().iter().any(|r| r.dir == draft && r.draft));
            s.poll_recent_keep();
            assert_eq!(s.keep.owner.as_ref().unwrap().pending(), 0);
            assert!(!s.request_close());
            assert!(s.discard_if_asked());
            assert!(!s.request_close());
            s.keep.settle_recent();
            assert!(s.poll_recent_close());
            assert!(s.request_close());
            s.release_song();
            drop(observation);
        }
    }

    #[test]
    fn a_failed_draft_registration_is_reported_without_losing_the_draft_files() {
        let (_tmp, mut s, root) = kept("recent-failure");
        let recent = root.join("recent.json");
        let watch = recent.clone();
        let observation = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "write" && path == watch {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "test recent failure",
                ));
            }
            Ok(())
        }));
        add(&mut s, "recoverable");
        let draft = s.song.record_dir().unwrap();
        assert!(draft.join("project.json").exists());
        assert!(!recent.exists());
        s.keep.settle_recent();
        assert!(s.poll_recent_keep());
        let toast = s.toast.as_ref().unwrap();
        assert!(toast.alert);
        assert!(toast.text.contains("復旧の一覧を記録できません"));
        assert!(toast.text.contains("test recent failure"));
        assert!(!s.poll_recent_keep());
        drop(observation);
        // A later successful registration remains possible; never delete the
        // recoverable song to compensate for a recent-list failure.
        s.keep.remember(&draft, "recoverable", true, 1);
        assert!(
            s.keep
                .settled_recent()
                .iter()
                .any(|entry| entry.dir == draft && entry.draft)
        );
    }

    #[test]
    fn a_song_with_nothing_done_has_nothing_to_lose() {
        let (_tmp, s, _) = kept("nothing");
        assert_eq!(s.keep.mark(&s.song, 1000), SaveMark::Hidden);
    }

    #[test]
    fn a_new_song_gets_its_first_draft_with_a_channel_window_open() {
        let (_tmp, mut s, _) = kept("draft-window");
        s.song
            .run("track.add.audio", json!({"name":"Draft"}))
            .unwrap();
        let track = *s.project().tracks.keys().next().unwrap();
        s.open_channel(track);
        s.transport.bind_window();
        s.keep_edit(1000);
        s.keep_beat(1000);
        assert!(s.saving.is_some());
        s.wait_for_save();
        assert!(s.song.is_draft() && s.song.record_dir().is_some());
        assert_eq!(s.channel.unwrap().track, track);
    }

    #[test]
    fn draft_success_preserves_plugin_failure_and_clears_an_ordinary_failure() {
        use xirius_core::error::PluginStateFailure;
        for windowed in [false, true] {
            for plugin_failure in [false, true] {
                let (_tmp, mut s, _) = kept("draft-reason");
                if windowed {
                    s.transport.bind_window();
                }
                if plugin_failure {
                    s.plugin_save_failed(PluginStateFailure::Transfer);
                } else {
                    s.save_failed(&xirius_core::CmdError::io("fixture write failure"));
                }
                let reason = s.keep.failed.clone();
                s.song
                    .run("track.add.audio", json!({"name":"Draft"}))
                    .unwrap();
                s.keep_edit(1000);
                if windowed {
                    s.keep_beat(1000);
                    assert!(s.saving.is_some());
                    s.wait_for_save();
                }
                assert!(s.song.is_draft());
                assert!(s.song.record_dir().unwrap().join("project.json").exists());
                if plugin_failure {
                    assert_eq!(s.keep.failed, reason);
                    assert_eq!(
                        s.keep.plugin_state_reason,
                        Some(PluginStateFailure::Transfer)
                    );
                    assert_eq!(s.save_mark(), SaveMark::Failed);
                } else {
                    assert!(s.keep.failed.is_none());
                    assert!(!s.keep.plugin_state_failed);
                }
            }
        }
    }

    #[test]
    fn an_edit_is_kept_in_a_draft_and_shows_unsaved_without_a_flash() {
        let (_tmp, mut s, root) = kept("flash");
        add(&mut s, "a");
        assert!(s.song.is_draft(), "the first edit made a draft folder");
        assert!(!s.song.is_saved() && s.song.dir().is_none());
        assert!(
            s.song
                .record_dir()
                .unwrap()
                .starts_with(root.join("drafts"))
        );
        // Writing the draft is not a save (PRJ-032): no 保存中, and 未保存 until one is made.
        assert_eq!(s.keep.flash_until, 0);
        s.song.flush_writes();
        assert_eq!(s.keep.mark(&s.song, 0), SaveMark::Unsaved);
        assert_eq!(s.keep.mark(&s.song, u64::MAX), SaveMark::Unsaved);
    }

    #[test]
    fn a_song_edited_with_nowhere_to_keep_it_is_unsaved() {
        let mut s = Studio::new(Song::empty());
        add(&mut s, "a");
        assert_eq!(s.keep.mark(&s.song, 1_000_000_000_000), SaveMark::Unsaved);
    }

    #[test]
    fn the_draft_is_listed_and_goes_when_the_song_is_saved_in_a_place_of_its_own() {
        let (_tmp, mut s, root) = kept("draft");
        add(&mut s, "a");
        let draft = s.song.record_dir().unwrap();
        assert_eq!(s.keep.settled_recent().len(), 1);
        assert!(s.keep.settled_recent()[0].draft);
        let place = root.join("my-song");
        s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &place);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(!s.song.is_draft());
        assert_eq!(s.song.dir().as_deref(), Some(place.as_path()));
        assert!(!draft.exists(), "the draft folder is deleted");
        let recent = s.keep.settled_recent();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].dir, place);
        assert!(!recent[0].draft);
    }

    #[test]
    fn delete_draft_refuses_a_folder_that_is_not_a_draft() {
        let (_tmp, s, root) = kept("refuse");
        let other = root.join("someone-elses-song");
        std::fs::create_dir_all(&other).unwrap();
        s.keep.delete_draft(&other);
        assert!(other.exists());
    }

    #[test]
    fn the_recent_list_is_newest_first_and_leaves_out_folders_that_are_gone() {
        let (_tmp, s, root) = kept("recent");
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("project.json"), "{}").unwrap();
            s.keep.remember(&d, name, false, 100 + i as u64);
        }
        let names: Vec<String> = s
            .keep
            .settled_recent()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["c", "b", "a"]);
        // Remembering one again moves it to the front without a second row.
        s.keep.remember(&root.join("a"), "a", false, 200);
        let names: Vec<String> = s
            .keep
            .settled_recent()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["a", "c", "b"]);
        std::fs::remove_dir_all(root.join("c")).unwrap();
        let names: Vec<String> = s
            .keep
            .settled_recent()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["a", "b"]);
    }

    fn autosaves_in(s: &Studio) -> usize {
        s.song
            .versions()
            .iter()
            .filter(|v| v.name == xirius_core::session::DRAFT_NAME)
            .count()
    }

    #[test]
    fn the_beat_makes_an_automatic_save_point_every_thirty_seconds_and_only_for_a_change() {
        let (_tmp, mut s, _) = kept("beat");
        add(&mut s, "a");
        let t0 = xirius_core::store::now_ms();
        assert!(!s.keep_beat(t0 + 1_000) || s.keep.autosaves == 0);
        assert_eq!(s.keep.autosaves, 0, "not yet due");
        // Due: one point. A draft is not a save (PRJ-032): the mark stays 未保存.
        s.keep_beat(t0 + 31_000);
        assert_eq!((s.keep.autosaves, autosaves_in(&s)), (1, 1));
        assert_eq!(s.keep.mark(&s.song, t0 + 31_000), SaveMark::Unsaved);
        s.song.flush_writes();
        s.keep_beat(t0 + 31_100);
        assert_eq!(
            s.keep.mark(&s.song, t0 + 31_000 + FLASH_MS),
            SaveMark::Unsaved
        );
        // Nothing changed since: the next beats make none.
        s.keep_beat(t0 + 62_000);
        s.keep_beat(t0 + 93_000);
        assert_eq!(autosaves_in(&s), 1);
        // A change makes the next one.
        add(&mut s, "b");
        s.keep_beat(t0 + 124_000);
        assert_eq!(autosaves_in(&s), 2);
    }

    #[test]
    fn an_automatic_save_point_waits_while_a_take_is_recorded_and_comes_after() {
        let (_tmp, mut s, _) = kept("recording");
        add(&mut s, "a");
        let t0 = xirius_core::store::now_ms();
        s.transport.recording = true;
        s.keep_beat(t0 + 31_000);
        s.keep_beat(t0 + 62_000);
        assert_eq!(autosaves_in(&s), 0, "none during the take");
        s.transport.recording = false;
        s.keep_beat(t0 + 63_000);
        assert_eq!(autosaves_in(&s), 1, "the first beat after it");
    }

    #[test]
    fn an_automatic_save_point_waits_while_an_export_runs() {
        let (_tmp, mut s, _) = kept("export");
        add(&mut s, "a");
        let t0 = xirius_core::store::now_ms();
        s.export.jobs.push(json!({ "state": "running" }));
        assert!(s.export.running());
        s.keep_beat(t0 + 31_000);
        assert_eq!(autosaves_in(&s), 0);
        s.export.jobs.clear();
        s.keep_beat(t0 + 32_000);
        assert_eq!(autosaves_in(&s), 1);
    }

    #[test]
    fn a_failed_record_keeps_the_failure_mark_until_a_save_point_is_written() {
        let (_tmp, mut s, _) = kept("failed");
        add(&mut s, "a");
        let t0 = xirius_core::store::now_ms();
        s.keep.failed = Some("disk full".into());
        assert_eq!(s.keep.mark(&s.song, t0 + 10_000), SaveMark::Failed);
        s.keep_beat(t0 + 31_000);
        s.song.flush_writes();
        s.keep_beat(t0 + 31_100);
        assert!(s.keep.failed.is_none(), "only a point written clears it");
        // The draft is written; the song is still not saved (PRJ-033).
        assert_eq!(s.keep.mark(&s.song, t0 + 40_000), SaveMark::Unsaved);
    }

    #[test]
    fn edits_on_a_slow_disk_do_not_stop_the_window() {
        let (_tmp, mut s, _) = kept("slow");
        add(&mut s, "a");
        s.song.flush_writes();
        let slow = std::time::Duration::from_millis(300);
        s.song.simulate_slow_disk(slow);
        // The versions' pop-over reads the list after each edit; it does not wait either.
        s.open_popup(
            crate::popup::PopupKind::Versions,
            crate::studio::Rect::new(0.0, 0.0, 0.0, 0.0),
        );
        let started = std::time::Instant::now();
        for i in 0..4 {
            add(&mut s, &format!("t{i}"));
            s.keep_beat(xirius_core::store::now_ms());
        }
        let took = started.elapsed();
        // Written in the window's own thread, the four would take four times `slow`.
        assert!(took < slow, "{took:?}");
        let later = xirius_core::store::now_ms() + FLASH_MS + 1;
        assert!(s.song.writes_pending());
        // The draft's writes are not a save: 未保存 while they go and after (PRJ-033).
        assert_eq!(s.keep.mark(&s.song, later), SaveMark::Unsaved);
        s.song.flush_writes();
        s.keep_beat(later);
        assert_eq!(s.keep.mark(&s.song, later), SaveMark::Unsaved);
        assert!(s.keep.failed.is_none());
    }

    #[test]
    fn a_step_the_thread_could_not_write_shows_the_failure_mark_and_warning() {
        let (_tmp, mut s, _) = kept("thread-failed");
        add(&mut s, "a");
        s.song.flush_writes();
        let history = s.song.record_dir().unwrap().join("history");
        let next = std::fs::read_dir(&history)
            .unwrap()
            .filter_map(|e| {
                e.ok()?
                    .file_name()
                    .to_str()?
                    .strip_suffix(".json")?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap()
            + 1;
        // A folder in the place of the next step's file.
        std::fs::create_dir(history.join(format!("{next}.json"))).unwrap();
        add(&mut s, "b");
        s.song.flush_writes();
        let now = xirius_core::store::now_ms();
        s.keep_beat(now);
        let failed = s.keep.failed.clone().unwrap_or_default();
        assert!(failed.contains("保存できません"), "{failed}");
        assert!(s.toast.as_ref().is_some_and(|t| t.alert));
        assert_eq!(s.keep.mark(&s.song, now + FLASH_MS + 1), SaveMark::Failed);
    }

    #[test]
    fn the_automatic_save_point_costs_little_on_the_sample_song() {
        let root_tmp = scratch("cost");
        let root = root_tmp.path().to_path_buf();
        let mut s = Studio::sample();
        s.keep = Keep::at(root);
        s.keep.sync(&s.song.project());
        s.run_command("track.add.audio", json!({ "name": "edit" }));
        let t0 = xirius_core::store::now_ms();
        let started = std::time::Instant::now();
        s.keep_beat(t0 + 31_000);
        let took = started.elapsed();
        assert_eq!(s.keep.autosaves, 1);
        crate::ancillary_io::log!("autosave of the sample song: {took:?}");
        // The 250 ms beat must not stall the window: a point is far under one frame budget
        // of a second even in a debug build on a slow disk.
        assert!(took.as_millis() < 1000, "{took:?}");
    }

    #[test]
    fn a_new_song_goes_back_to_the_empty_entrance_and_keeps_the_one_it_left() {
        let (_tmp, mut s, _) = kept("new");
        add(&mut s, "a");
        let left = s.song.record_dir().unwrap();
        assert!(!s.start_shown());
        s.new_song_sync();
        assert!(s.start_shown(), "the entrance screen is back");
        assert_eq!(s.project().tracks.len(), 1, "only the master");
        assert!(
            s.song.record_dir().is_none(),
            "nothing is made until the first edit"
        );
        assert_eq!(s.save_mark(), SaveMark::Hidden, "nothing to lose");
        // The song it left is in the list and opens again as it was.
        let listed = s.keep.settled_recent();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].dir, left);
        s.finish_file_request_sync(crate::studio::FileRequest::Open, &left);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(!s.start_shown());
        assert!(s.project().tracks.values().any(|t| t.name == "a"));
    }

    #[test]
    fn the_new_entry_of_the_song_menu_and_ctrl_n_do_the_same() {
        let (_tmp, mut s, _) = kept("new-entry");
        add(&mut s, "a");
        let g = s.geometry(1440.0, 860.0);
        assert!(s.key(&g, "n", true, false));
        assert!(s.opening.is_some());
        assert!(opened_discarding(&mut s), "the track is not saved");
        assert!(s.start_shown());
        add(&mut s, "b");
        s.open_popup(
            crate::popup::PopupKind::Song,
            crate::studio::Rect::new(40.0, -34.0, 160.0, 28.0),
        );
        let l = s.popup.as_ref().unwrap().layout(g.size);
        let new = l.cells.iter().find(|c| c.text == "新規").unwrap();
        assert!(s.popup_action(&g, new.action.clone().unwrap()));
        assert!(opened_discarding(&mut s), "the same question");
        assert!(s.popup.is_none() && s.start_shown());
    }

    /// A launch of the app on `root`: the empty song it is made with, then the keeping.
    fn launch(root: &Path) -> Studio {
        let mut s = Studio::new(Song::empty());
        let keep = Keep::at(root.to_path_buf());
        keep.settle_recent();
        s.start_keeping(keep);
        s.wait_for_open_for_test();
        s
    }

    /// The start screen's list, read.
    fn listed(s: &mut Studio) -> Vec<PathBuf> {
        s.keep.settle_recent();
        s.keep.poll_recent();
        s.home_tick();
        s.keep.listed().iter().map(|r| r.dir.clone()).collect()
    }

    /// The start screen's top row, opened as Enter does.
    fn open_top(s: &mut Studio) {
        let g = s.geometry(1440.0, 860.0);
        assert!(s.home_key(&g, "enter", crate::tools::Mods::NONE));
        s.wait_for_open_for_test();
    }

    #[test]
    fn every_start_shows_the_start_screen_with_the_song_the_last_closed_on_at_the_top() {
        let tmp = scratch("launch");
        let root = tmp.path().to_path_buf();
        // The first start: nothing written yet, the start screen on an empty song.
        let mut s = launch(&root);
        assert_eq!(s.error, None);
        assert!(s.home_shown() && !s.song.is_sample());
        s.request_open(crate::opening::Request::New);
        s.wait_for_open_for_test();
        assert!(!s.home_shown());
        add(&mut s, "mine");
        let place = root.join("mine");
        s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &place);
        assert_eq!(s.error, None);
        s.release_song();
        drop(s);

        // The second (UI-350): the start screen, not the song; the song is the top row.
        let mut s = launch(&root);
        assert_eq!(s.error, None);
        assert!(s.home_shown());
        assert_eq!(s.song.record_dir(), None);
        assert_eq!(listed(&mut s).first(), Some(&place));
        open_top(&mut s);
        assert_eq!(s.song.record_dir(), Some(place.clone()));
        assert!(s.project().tracks.values().any(|t| t.name == "mine"));
        // Closed on the sample: the start screen again.
        s.open_sample_sync();
        assert!(s.song.is_sample());
        s.release_song();
        drop(s);
        let s = launch(&root);
        assert!(s.home_shown() && !s.song.is_sample());
        drop(s);

        // A song whose folder is gone: the start screen, and nothing said.
        let gone = root.join("gone");
        RecentList::in_dir(&root)
            .closed_with(&LastOpen::Song(gone))
            .unwrap();
        let s = launch(&root);
        assert_eq!(s.error, None);
        assert!(s.home_shown());
    }

    #[test]
    fn an_edited_sample_is_listed_as_the_draft_it_was_kept_in() {
        let tmp = scratch("sample-edit");
        let root = tmp.path().to_path_buf();
        let mut s = launch(&root);
        s.open_sample_sync();
        add(&mut s, "added");
        let draft = s.song.record_dir().expect("kept as a draft");
        s.release_song();
        drop(s);
        let mut s = launch(&root);
        assert!(s.home_shown());
        assert_eq!(listed(&mut s).first(), Some(&draft));
        open_top(&mut s);
        assert_eq!(s.song.record_dir(), Some(draft));
        assert!(s.project().tracks.values().any(|t| t.name == "added"));
    }

    #[test]
    fn a_recent_song_in_the_menu_opens_that_song() {
        let (_tmp, mut s, root) = kept("menu-recent");
        // Two songs, each left behind as the other is started.
        add(&mut s, "first");
        let first = s.song.record_dir().unwrap();
        s.new_song_sync();
        add(&mut s, "second");
        s.keep.settle_recent();
        s.keep.poll_recent();
        let g = s.geometry(1440.0, 860.0);
        s.open_popup(
            crate::popup::PopupKind::Song,
            crate::studio::Rect::new(40.0, -34.0, 160.0, 28.0),
        );
        let p = s.popup.as_ref().unwrap();
        assert_eq!(p.recent.len(), 1, "{:?}", p.recent);
        assert_eq!(p.recent[0].dir, first);
        let l = p.layout(g.size);
        let row = l
            .cells
            .iter()
            .find(|c| c.action == Some(crate::popup::Action::OpenRecent(0)))
            .unwrap();
        assert!(
            row.text.ends_with("（保存前）"),
            "a draft says so: {}",
            row.text
        );
        let second = s.song.record_dir().unwrap();
        s.popup_action(&g, row.action.clone().unwrap());
        assert!(s.error.is_none(), "{:?}", s.error);
        // The second song is not saved: the open asks first, and 「保存しない」 lets it go to
        // the trash (PRJ-033).
        assert!(opened_discarding(&mut s));
        assert!(s.project().tracks.values().any(|t| t.name == "first"));
        assert!(!s.project().tracks.values().any(|t| t.name == "second"));
        assert!(root.join("bin").join(second.file_name().unwrap()).exists());
        let left = s.keep.settled_recent();
        assert!(left.iter().all(|r| r.dir != second));
    }

    // ---- a song left with nothing in it keeps no draft

    /// A studio whose song has only a tempo point: that is an edit, so it has a draft.
    fn tempo_only(tag: &str) -> (crate::shot::TestFolder, Studio, PathBuf, PathBuf) {
        let (tmp, mut s, root) = kept(tag);
        assert!(s.run_command("tempo.set", json!({ "at": 0, "bpm": 150 })));
        let draft = s.song.record_dir().expect("the first edit made a draft");
        assert!(s.song.is_draft() && s.keep.is_draft_dir(&draft));
        assert!(s.keep.settled_recent().iter().any(|r| r.dir == draft));
        (tmp, s, root, draft)
    }

    /// A saved song with a track, in the folder `name` under `root`.
    fn saved_song(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        let mut o = Song::empty();
        o.run("track.add.audio", json!({ "name": "t" })).unwrap();
        o.save_as(&dir).unwrap();
        drop(o);
        dir
    }

    /// Waits for the open, saying 「保存しない」 if it asked first (PRJ-033). Whether it did.
    fn opened_discarding(s: &mut Studio) -> bool {
        s.wait_for_open_for_test();
        let asked = s.discard_if_asked();
        if asked {
            s.wait_for_open_for_test();
        }
        asked
    }

    /// Leaves the song by `exit`, saying 「保存しない」 if it asks. Whether it asked.
    fn leave_by(s: &mut Studio, exit: &str, root: &Path) -> bool {
        use crate::saving::Leave;
        let asked = match exit {
            "open" => {
                let other = saved_song(root, "other");
                s.start_leaving(Leave::File(crate::studio::FileRequest::Open, other));
                opened_discarding(s)
            }
            "new" => {
                s.start_leaving(Leave::New);
                opened_discarding(s)
            }
            "sample" => {
                s.start_leaving(Leave::Sample);
                opened_discarding(s)
            }
            "home" => {
                assert!(s.close_to_home());
                opened_discarding(s)
            }
            "close" => {
                let asked = !s.request_close() && s.save_question().is_some();
                close_through(s);
                s.release_song();
                asked
            }
            other => panic!("{other}"),
        };
        assert_eq!(s.error, None);
        s.keep.settle_recent();
        asked
    }

    const EXITS: [&str; 5] = ["open", "new", "sample", "home", "close"];

    #[test]
    fn an_empty_draft_is_not_kept_when_the_song_is_left() {
        for exit in EXITS {
            let (_tmp, mut s, root, draft) = tempo_only(exit);
            assert!(
                !leave_by(&mut s, exit, &root),
                "{exit}: let go without asking"
            );
            assert!(!draft.exists(), "{exit}: the draft folder is gone");
            assert!(
                s.keep.settled_recent().iter().all(|r| r.dir != draft),
                "{exit}: the row is gone"
            );
            if exit == "close" {
                assert_eq!(s.keep.settled_last_open(), Some(LastOpen::Empty));
            }
        }
    }

    /// PRJ-033: a new song with something in it is the person's to keep: leaving asks, and
    /// 「保存しない」 sends its draft to the trash and off the list.
    #[test]
    fn a_draft_with_a_track_a_clip_or_a_name_asks_and_goes_to_the_trash_unsaved() {
        for exit in EXITS {
            for what in ["track", "clip", "name"] {
                let (_tmp, mut s, root, draft) = tempo_only(&format!("{exit}-{what}"));
                match what {
                    "track" => add(&mut s, "a"),
                    "clip" => {
                        assert!(s.run_command("track.add.instrument", json!({ "name": "a" })));
                        let id = s
                            .project()
                            .tracks
                            .values()
                            .find(|t| t.name == "a")
                            .unwrap()
                            .id;
                        assert!(s.run_command(
                            "clip.add.midi",
                            json!({ "track": id.to_string(), "at": 0, "length": 1920 })
                        ));
                    }
                    _ => assert!(s.run_command("project.rename", json!({ "name": "mine" }))),
                }
                assert!(leave_by(&mut s, exit, &root), "{exit} {what}: asked");
                assert!(!draft.exists(), "{exit} {what}: the draft is gone");
                assert!(
                    root.join("bin").join(draft.file_name().unwrap()).exists(),
                    "{exit} {what}: in the trash"
                );
                assert!(
                    s.keep.settled_recent().iter().all(|r| r.dir != draft),
                    "{exit} {what}: the row is gone"
                );
            }
        }
    }

    #[test]
    fn a_saved_song_emptied_is_never_dropped_when_left() {
        for exit in EXITS {
            let (_tmp, mut s, root) = kept(&format!("saved-{exit}"));
            add(&mut s, "a");
            let place = root.join("mine");
            s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &place);
            assert_eq!(s.error, None);
            let id = *s.project().tracks.keys().next_back().unwrap();
            assert!(s.run_command("track.delete", json!({ "ids": [id] })));
            assert_eq!(s.project().tracks.len(), 1, "only the master is left");
            assert!(
                leave_by(&mut s, exit, &root),
                "{exit}: the deletion is unsaved"
            );
            assert!(place.join("project.json").exists(), "{exit}");
            assert!(
                s.keep
                    .settled_recent()
                    .iter()
                    .any(|r| r.dir == place && !r.draft),
                "{exit}"
            );
        }
    }

    #[test]
    fn an_edit_after_a_failed_leave_is_not_taken_for_an_empty_draft() {
        let (_tmp, mut s, _root, draft) = tempo_only("stale");
        s.keep.abandon = s.empty_draft();
        assert_eq!(s.keep.abandon.as_deref(), Some(draft.as_path()));
        add(&mut s, "a");
        s.keep_beat(xirius_core::store::now_ms());
        assert_eq!(s.keep.abandon, None);
    }

    /// Xirius goes down with the song of `s` open: its mark stays, and names a process that is
    /// gone. Returns the song's folder.
    fn go_down(mut s: Studio) -> PathBuf {
        let dir = s.song.record_dir().expect("a song kept");
        s.keep.settle_recent();
        let song = std::mem::replace(&mut s.song, Song::empty());
        song.simulate_crash();
        std::fs::write(dir.join("session.lock"), u32::MAX.to_string()).unwrap();
        dir
    }

    /// Every file below `dir`: what is in it, and when it was written.
    fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let mut all = std::collections::BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.extend(files(&path));
            } else {
                let written = path.metadata().unwrap().modified().unwrap();
                all.insert(path.clone(), (std::fs::read(&path).unwrap(), written));
            }
        }
        all
    }

    #[test]
    fn a_draft_is_there_while_open_and_a_crash_leaves_it_to_be_recovered() {
        let (_tmp, s, root, draft) = tempo_only("crash");
        assert!(draft.join("project.json").exists());
        go_down(s);
        let mut s = launch(&root);
        assert_eq!(s.error, None);
        assert_eq!(s.song.record_dir(), None, "it does not open by itself");
        assert!(draft.exists());
        assert_eq!(listed(&mut s).first(), Some(&draft));
        open_top(&mut s);
        assert_eq!(s.song.record_dir(), Some(draft), "recovered");
        assert!(s.recovery.is_some());
    }

    /// PRJ-012, UI-350 (2026-12-28): the start screen shows after a crash too, however many
    /// starts go by, and the song Xirius went down with is left as it is, its mark with it.
    /// Chosen from the list, it comes back with what was not saved: a draft never saved, a song
    /// saved before, and one with nothing to bring back.
    #[test]
    fn after_a_crash_the_start_screen_shows_and_the_song_chosen_there_comes_back_whole() {
        for (kind, edits) in [("draft", 2), ("saved", 2), ("nothing", 0)] {
            let (_tmp, mut s, root) = kept(&format!("down-{kind}"));
            add(&mut s, "first");
            if kind != "draft" {
                s.finish_file_request_sync(crate::studio::FileRequest::SaveAs, &root.join("mine"));
                assert_eq!(s.error, None);
            }
            for i in 0..edits {
                add(&mut s, &format!("t{i}"));
            }
            let (whole, versions) = (s.project().content_hash(), s.song.versions().len());
            // A draft was never saved: its first edit is one of those to bring back.
            let steps = edits + usize::from(kind == "draft");
            let dir = go_down(s);
            let before = files(&dir);
            for start in 0..2 {
                let mut s = launch(&root);
                assert_eq!(listed(&mut s).first(), Some(&dir), "{kind} {start}");
                assert!(s.home_shown(), "{kind} {start}");
                assert_eq!(s.song.record_dir(), None, "{kind} {start}: nothing opened");
                assert!(s.recovery.is_none() && s.notice_text().is_none(), "{kind}");
                assert!(s.toast.is_none() && s.error.is_none(), "{kind} {start}");
                s.release_song();
                drop(s);
                assert!(files(&dir) == before, "{kind} {start}: left as it was");
            }
            let mut s = launch(&root);
            listed(&mut s);
            open_top(&mut s);
            assert_eq!(s.error, None, "{kind}");
            assert_eq!(s.song.record_dir(), Some(dir), "{kind}");
            assert_eq!(s.project().content_hash(), whole, "{kind}: every edit");
            match &s.recovery {
                Some(card) => {
                    assert_eq!(card.steps, steps, "{kind}");
                    assert_eq!(card.title(), "下書きから復元しました", "{kind}");
                }
                None => {
                    assert_eq!(edits, 0, "{kind}: no card");
                    let said = s.notice_text().expect("a notice");
                    assert!(said.contains("戻す操作はありません"), "{said}");
                }
            }
            // The state it was saved in before the crash is kept as a version.
            if kind == "saved" {
                assert_eq!(s.song.versions().len(), versions + 1, "{kind}");
                assert!(
                    s.song
                        .versions()
                        .iter()
                        .any(|v| v.name.contains("異常終了")),
                    "{kind}"
                );
            }
        }
    }

    #[test]
    fn only_a_folder_below_the_drafts_is_a_draft_folder() {
        let (_tmp, s, root) = kept("guard");
        let drafts = root.join("drafts");
        std::fs::create_dir_all(drafts.join("one")).unwrap();
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "x").unwrap();
        for dir in [
            drafts.clone(),
            drafts.join(".."),
            drafts.join("..").join("outside"),
            drafts.join("one").join("..").join("..").join("outside"),
            outside.clone(),
            root.clone(),
        ] {
            assert!(!s.keep.is_draft_dir(&dir), "{dir:?}");
            s.keep.delete_draft(&dir);
        }
        assert!(outside.join("keep.txt").exists());
        assert!(drafts.join("one").exists());
        assert!(s.keep.is_draft_dir(&drafts.join("one")));
    }
}
