//! The near side's song (ARC-064): the song as the host last confirmed it, and the edits not
//! answered yet. The screen draws the confirmed song with those edits made on it, so an edit
//! shows at once however far the host is.
//!
//! An edit runs here with the arguments filled here, and the same filled arguments go to the
//! host, which fills nothing: both make the same change. A command the host alone can run
//! (the history, a save) goes and its answer is waited for; the history moves only once
//! every edit before it is answered. When the host's song changed by itself first, the host
//! does not run the edit and says so; the edits on the way are made again on the host's song
//! and sent again, in their order, and one that no longer makes sense is dropped and counted.
//! When the host's song arrives whole as another song (opened there, or opened again as
//! Xirius started there again), what waits is not sent again, and is counted.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use xirius_core::command::Remote as Mark;
use xirius_core::delta::SongDelta;
use xirius_core::model::Project;
use xirius_core::session::RunOptions;
use xirius_core::{CmdError, Session};
use xirius_remote::proto::{Head, Ran, SaveState, Seq, ToHost, ToNear};

/// A quiet second (nothing waiting, nothing arriving) before the fingerprints are compared.
pub(crate) const QUIET: Duration = Duration::from_secs(1);

struct Pending {
    seq: Seq,
    name: String,
    args: Map<String, Value>,
    /// Made on the copy too (an edit); a command the host alone runs is only waited for.
    here: bool,
    /// Sent with the count of host changes it was made on.
    sent: bool,
    /// What it does to the song's save mark while it waits.
    kind: Kind,
}

/// What a command waiting for the host's answer does to the save mark here.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// Changes nothing in the song (a copy, a version kept): the mark stays the host's.
    Look,
    /// Changes the song: not saved, whatever the host said before.
    Edit,
    /// Saves the song: saving, as this PC's own save is while it writes.
    Save,
}

impl Kind {
    fn of(session: &Session, name: &str) -> Kind {
        use xirius_core::command::Handler;
        match name {
            "project.save" => Kind::Save,
            "version.save" => Kind::Look,
            _ => match session.registry().get(name).map(|d| &d.handler) {
                Some(Handler::Read(_)) => Kind::Look,
                _ => Kind::Edit,
            },
        }
    }
}

/// The near side's song: what [`crate::song::Song`] keeps while it shows a host's song.
pub(crate) struct Shadow {
    /// This copy's mark: the host says by it which of its edits it took, over any link.
    copy: u64,
    /// The host's song this is a copy of, once it arrived whole ([`Bulk::Song`]'s mark).
    ///
    /// [`Bulk::Song`]: xirius_remote::proto::Bulk::Song
    song_mark: Option<u64>,
    /// The host's song as last confirmed.
    base: Arc<Project>,
    /// The host's own changes taken.
    seen: u64,
    pending: VecDeque<Pending>,
    /// Edits sent on a song the host has since changed: their [`ToNear::Retry`] is awaited
    /// before anything is sent again, so the host runs them in their order.
    awaiting: BTreeSet<Seq>,
    /// History moves waiting for every edit to be answered (each changes the song).
    held: VecDeque<(String, Map<String, Value>)>,
    next_seq: Seq,
    head: Head,
    outbox: Vec<ToHost>,
    /// Edits made here and dropped: the host's change came first and they no longer apply.
    dropped: usize,
    /// Edits made here and not sent again: the host's song came whole as another song (opened
    /// there, or opened again as Xirius started again), which may or may not have them.
    reopened: usize,
    /// A save asked from here was done on the host.
    saved: bool,
    /// The link is down: edits are refused and the song stays as it is.
    offline: bool,
    /// The host does not answer for now: new edits are refused, and what waits stays.
    silent: bool,
    /// When something was last sent or taken, and whether the fingerprint was compared since.
    active_at: Instant,
    checked: bool,
    /// The long texts (a plugin's state) had, by hash; the song waits for the others.
    texts: HashMap<String, String>,
    waits: bool,
    /// The copy as this side last left it: one that changed otherwise changed without
    /// [`crate::song::Song::run`], and was never sent.
    shown: Option<Arc<Project>>,
}

impl Shadow {
    pub(crate) fn new(now: Instant) -> Shadow {
        Shadow {
            copy: xirius_remote::proto::new_mark(),
            song_mark: None,
            base: Arc::new(Project::new("")),
            seen: 0,
            pending: VecDeque::new(),
            awaiting: BTreeSet::new(),
            held: VecDeque::new(),
            next_seq: 1,
            head: Head::default(),
            outbox: Vec::new(),
            dropped: 0,
            reopened: 0,
            saved: false,
            offline: true,
            silent: false,
            active_at: now,
            checked: true,
            texts: HashMap::new(),
            waits: false,
            shown: None,
        }
    }

    /// The copy is as `session` has it now, by this side's own doing.
    pub(crate) fn saw(&mut self, session: &Session) {
        self.shown = Some(session.project_arc());
    }

    /// The copy changed since this side last left it, by something that did not go through
    /// [`crate::song::Song::run`]: the host never heard of it.
    pub(crate) fn strayed(&self, session: &Session) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|s| !Arc::ptr_eq(s, &session.project_arc()))
    }

    pub(crate) fn head(&self) -> &Head {
        &self.head
    }

    pub(crate) fn base(&self) -> &Arc<Project> {
        &self.base
    }

    pub(crate) fn seen(&self) -> u64 {
        self.seen
    }

    /// Edits not answered yet.
    pub(crate) fn waiting(&self) -> usize {
        self.pending.len() + self.held.len()
    }

    /// Takes the count of edits dropped since the last call.
    pub(crate) fn take_dropped(&mut self) -> usize {
        std::mem::take(&mut self.dropped)
    }

    /// Takes the count of edits not sent again since the last call: the host's song came as
    /// another song.
    pub(crate) fn take_reopened(&mut self) -> usize {
        std::mem::take(&mut self.reopened)
    }

    /// Whether a save asked from here was done on the host since the last call.
    pub(crate) fn take_saved(&mut self) -> bool {
        std::mem::take(&mut self.saved)
    }

    pub(crate) fn take_outbox(&mut self) -> Vec<ToHost> {
        std::mem::take(&mut self.outbox)
    }

    /// The song has not come whole over the link there is: nothing of the host's (its song, its
    /// save mark) is fresh.
    pub(crate) fn is_offline(&self) -> bool {
        self.offline
    }

    /// The link was lost: edits are refused until the song arrives whole again. What waits
    /// for an answer is kept, and shown as it is: the whole song says which of it the host
    /// took ([`Shadow::take_song`]), and the rest goes again.
    pub(crate) fn lose_link(&mut self) {
        for p in &mut self.pending {
            p.sent = false;
        }
        self.awaiting.clear();
        self.outbox.clear();
        self.offline = true;
    }

    /// The host does not answer (`true`), or answers again: while it does not, new edits are
    /// refused, saying so, and what was sent waits for its answer as it is.
    pub(crate) fn set_silent(&mut self, silent: bool) {
        self.silent = silent;
    }

    /// The save mark here: the host's, as it last said, unless something waits for its
    /// answer. The newest waiting that changes the song says: an edit is not saved, a save is
    /// saving. While the link is cut or the host does not answer, there is none: the host
    /// may save, or close the song, meanwhile.
    pub(crate) fn save_state(&self) -> SaveState {
        if self.offline || self.silent {
            return SaveState::Hidden;
        }
        let newest = if self.held.is_empty() {
            self.pending
                .iter()
                .rev()
                .map(|p| p.kind)
                .find(|k| *k != Kind::Look)
        } else {
            Some(Kind::Edit)
        };
        match newest {
            Some(Kind::Edit) => SaveState::Unsaved,
            Some(Kind::Save) => SaveState::Saving,
            _ => self.head.mark,
        }
    }

    /// Runs `name` for the person. `None` when it is the near side's own (a look, a setting):
    /// the song runs it as without a host.
    pub(crate) fn run(
        &mut self,
        session: &mut Session,
        name: &str,
        args: &Value,
        now: Instant,
    ) -> Option<Result<Value, String>> {
        let (canonical, mark) = {
            let registry = session.registry();
            let canonical = registry.canonical(name);
            (canonical.to_string(), registry.get(canonical)?.remote())
        };
        if mark == Some(Mark::Near) {
            return None;
        }
        let result = self.run_marked(session, &canonical, mark, args, now);
        self.saw(session);
        Some(result)
    }

    fn run_marked(
        &mut self,
        session: &mut Session,
        name: &str,
        mark: Option<Mark>,
        args: &Value,
        now: Instant,
    ) -> Result<Value, String> {
        if mark.is_none() || mark == Some(Mark::Never) {
            return Err(NOT_THERE.into());
        }
        if self.offline {
            return Err(OFFLINE.into());
        }
        if self.silent {
            return Err(SILENT.into());
        }
        let raw = match args {
            Value::Object(m) => m.clone(),
            Value::Null => Map::new(),
            _ => return Err("引数が正しくありません".into()),
        };
        let kind = Kind::of(session, name);
        if mark == Some(Mark::Far) {
            if name.starts_with("history.") && !self.pending.is_empty() {
                self.held.push_back((name.to_string(), raw));
            } else {
                self.push(name.to_string(), raw, false, kind, now);
            }
            return Ok(Value::Null);
        }
        let filled = session.filled_args(name, &raw).map_err(|e| e.to_string())?;
        let result = session
            // design-lint: allow(ui-blocking-io) ARC-064: an edit (Handler::Edit) of the copy in memory; the host runs it with these arguments.
            .run_value(
                name,
                Value::Object(filled.clone()),
                &RunOptions::human().filled(),
            )
            .map_err(|e| e.to_string())?;
        self.push(name.to_string(), filled, true, kind, now);
        Ok(result.data)
    }

    fn push(
        &mut self,
        name: String,
        args: Map<String, Value>,
        here: bool,
        kind: Kind,
        now: Instant,
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let sent = self.awaiting.is_empty();
        if sent {
            self.outbox.push(ToHost::Run {
                copy: self.copy,
                song_mark: self.song_mark(),
                seq,
                seen: self.seen,
                name: name.clone(),
                args: args.clone(),
            });
        }
        self.pending.push_back(Pending {
            seq,
            name,
            args,
            here,
            sent,
            kind,
        });
        self.touch(now);
    }

    /// The host's song this is a copy of: an edit is made only once it arrived.
    fn song_mark(&self) -> u64 {
        self.song_mark.unwrap_or_default()
    }

    fn touch(&mut self, now: Instant) {
        self.active_at = now;
        self.checked = false;
    }

    /// The whole song arrived (on opening, after a fingerprint differed, after reconnecting):
    /// it replaces the copy. What waited and the host took (`ran`) is in it already; the rest
    /// is made again on it, and what was not sent (the link was lost) goes now. Another song
    /// than the copy's (`song_mark`: the host opened another, or started again and does not
    /// know what it took) gets none of what waited: it is let go, and counted.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn take_song(
        &mut self,
        session: &mut Session,
        song: Project,
        song_mark: u64,
        seen: u64,
        head: Head,
        ran: Option<Ran>,
        now: Instant,
    ) -> Result<(), CmdError> {
        self.base = Arc::new(song);
        self.seen = seen;
        self.head = head;
        self.offline = false;
        if self
            .song_mark
            .replace(song_mark)
            .is_some_and(|m| m != song_mark)
        {
            self.reopened += self.pending.len() + self.held.len();
            self.pending.clear();
            self.held.clear();
            self.awaiting.clear();
            self.outbox.clear();
        }
        if let Some(ran) = ran.filter(|r| r.copy == self.copy) {
            // A save whose answer was cut: done, if the host says the song is saved.
            let took = |p: &Pending| p.kind == Kind::Save && p.seq <= ran.seq;
            self.saved |= self.head.mark == SaveState::Saved && self.pending.iter().any(took);
            self.pending.retain(|p| p.seq > ran.seq);
        }
        let rebased = self.rebase(session);
        self.saw(session);
        rebased?;
        if self.awaiting.is_empty() {
            self.send_unsent();
        }
        if self.pending.is_empty() {
            self.release_held(now);
        }
        self.touch(now);
        Ok(())
    }

    /// Takes a message of the operation stream.
    pub(crate) fn take(
        &mut self,
        session: &mut Session,
        message: ToNear,
        now: Instant,
    ) -> Result<(), CmdError> {
        let taken = self.take_message(session, message, now);
        self.saw(session);
        taken
    }

    fn take_message(
        &mut self,
        session: &mut Session,
        message: ToNear,
        now: Instant,
    ) -> Result<(), CmdError> {
        self.touch(now);
        match message {
            ToNear::Done {
                seq,
                result,
                delta,
                head,
            } => {
                if self.pending.front().map(|p| p.seq) != Some(seq) {
                    // Not one of ours on the way (dropped when the host changed first).
                    return Ok(());
                }
                let done = self.pending.pop_front();
                self.saved |= result.is_ok() && done.is_some_and(|p| p.kind == Kind::Save);
                self.base = Arc::new(self.apply(&delta)?);
                self.head = head;
                if self.pending.is_empty() {
                    follow_to(session, &self.base)?;
                    self.release_held(now);
                }
            }
            ToNear::Retry { seq } => {
                if self.awaiting.remove(&seq) && self.awaiting.is_empty() {
                    self.send_unsent();
                }
            }
            ToNear::Changed { seen, delta, head } => {
                self.base = Arc::new(self.apply(&delta)?);
                self.seen = seen;
                self.head = head;
                if self.pending.is_empty() {
                    follow_to(session, &self.base)?;
                } else {
                    // Everything on the way was sent on the song before this change: the host
                    // answers each with Retry, and they go again once the last has.
                    for p in self.pending.iter_mut().filter(|p| p.sent) {
                        p.sent = false;
                        self.awaiting.insert(p.seq);
                    }
                    self.rebase(session)?;
                    if self.awaiting.is_empty() {
                        self.send_unsent();
                    }
                }
            }
            ToNear::Head(head) => self.head = head,
            _ => {}
        }
        Ok(())
    }

    /// The copy becomes the confirmed song with the edits on the way made again on it; an
    /// edit that fails there is dropped.
    fn rebase(&mut self, session: &mut Session) -> Result<(), CmdError> {
        follow_to(session, &self.base)?;
        let mut kept = VecDeque::with_capacity(self.pending.len());
        for p in self.pending.drain(..) {
            if !p.here {
                kept.push_back(p);
                continue;
            }
            // design-lint: allow(ui-blocking-io) ARC-064: an edit of the copy in memory, made again on the host's newer song.
            let again = session.run_value(
                &p.name,
                Value::Object(p.args.clone()),
                &RunOptions::human().filled(),
            );
            // One dropped while its Retry is awaited is still awaited: the host answers it.
            match again {
                Ok(_) => kept.push_back(p),
                Err(_) => self.dropped += 1,
            }
        }
        self.pending = kept;
        Ok(())
    }

    fn send_unsent(&mut self) {
        let song_mark = self.song_mark();
        for p in self.pending.iter_mut().filter(|p| !p.sent) {
            p.sent = true;
            self.outbox.push(ToHost::Run {
                copy: self.copy,
                song_mark,
                seq: p.seq,
                seen: self.seen,
                name: p.name.clone(),
                args: p.args.clone(),
            });
        }
    }

    fn release_held(&mut self, now: Instant) {
        if let Some((name, args)) = self.held.pop_front() {
            self.push(name, args, false, Kind::Edit, now);
        }
    }

    /// The confirmed song with `delta` made, its long texts from the delta or had, or waiting.
    fn apply(&mut self, delta: &SongDelta) -> Result<Project, CmdError> {
        self.texts
            .extend(delta.blobs.iter().map(|(h, t)| (h.clone(), t.clone())));
        let texts = &self.texts;
        let missed = std::cell::Cell::new(false);
        let song = delta.apply_waiting(&self.base, |h| {
            let text = texts.get(h).cloned();
            missed.set(missed.get() || text.is_none());
            text
        })?;
        // A long text the host sends after the change: the song waits for it.
        self.waits |= missed.get();
        Ok(song)
    }

    /// The long texts the host sent after the song: they go into it, and into the copy.
    pub(crate) fn add_texts(
        &mut self,
        session: &mut Session,
        texts: Vec<(String, String)>,
    ) -> Result<(), CmdError> {
        self.texts.extend(texts);
        let known = |h: &str| self.texts.get(h).cloned();
        self.base = Arc::new(xirius_core::delta::fill_waiting(&self.base, known)?);
        let shown = xirius_core::delta::fill_waiting(&session.project_arc(), known)?;
        let followed = follow_to(session, &shown);
        self.saw(session);
        followed?;
        self.waits = !xirius_core::delta::waiting_in(&self.base)?.is_empty();
        Ok(())
    }

    /// The whole song as the host sent it, its long texts had or waiting.
    pub(crate) fn whole(&mut self, song: &SongDelta) -> Result<Project, CmdError> {
        self.texts
            .extend(song.blobs.iter().map(|(h, t)| (h.clone(), t.clone())));
        let texts = &self.texts;
        let p = song.apply_waiting(&Project::new(""), |h| texts.get(h).cloned())?;
        self.waits = !xirius_core::delta::waiting_in(&p)?.is_empty();
        Ok(p)
    }

    /// Whether the song waits for long texts.
    pub(crate) fn waits(&self) -> bool {
        self.waits
    }

    /// After a quiet second, the fingerprint of the confirmed song for the host to compare.
    pub(crate) fn check_due(&mut self, now: Instant) -> Option<(u64, Arc<Project>)> {
        if self.checked
            || self.waits
            || self.offline
            || self.waiting() > 0
            || now.saturating_duration_since(self.active_at) < QUIET
        {
            return None;
        }
        self.checked = true;
        Some((self.seen, self.base.clone()))
    }
}

/// What the screen says while the link to the host is down.
pub(crate) const OFFLINE: &str = "ホストとのつながりが切れています。つながると編集できます";

/// What the screen says of a command that is not for another PC's song.
pub(crate) const NOT_THERE: &str = "この操作はほかの PC の曲には使えません";

/// What the screen says while the host does not answer.
pub(crate) const SILENT: &str = "ホストから応答がありません。応答があると編集できます";

/// Makes the copy `to` without a step of its history.
fn follow_to(session: &mut Session, to: &Project) -> Result<(), CmdError> {
    let delta = SongDelta::between(&session.project_arc(), to)?;
    if !delta.is_empty() {
        session.follow(&delta)?;
    }
    Ok(())
}
