//! Taking a song another PC had, and letting it go to one (PRJ-036).
//!
//! What opening the song decides is written only once it is sure to be opened
//! ([`Session::land`]), in an order any of which may be cut off: the drafts and the steps in
//! this PC's own place, then its mark, then what only the holder writes. Cut off before the mark,
//! the song is still the other PC's and can be taken again.

use super::holder::{
    Files, Held, LOOK_LIMIT, Last, Mark, Marks, Opened, Pc, REWRITE_EVERY, open_on, own_mark,
    song_hash, write_mark,
};
use super::lane::{Lane, held_here, marker, others_here, went_down};
use super::onward::{self, Arrival, Received, Source, alike};
use super::renames::{Renames, names_inside, that_moved, undo_in};
use super::*;
use crate::store::{LaneId, Place, split_version_id};

/// What an opened session has still to write once it is sure to be used.
#[derive(Default)]
pub(super) struct Landing {
    /// The marks the opening was decided by.
    pub(super) marks: Marks,
    /// The song was another PC's, or this PC's history moves to a place of its own.
    pub(super) arriving: bool,
    /// Kept as drafts: states that would otherwise be out of sight.
    pub(super) aside: Vec<Arc<Project>>,
    /// Renames of files made after the song was saved, which it does not go on from.
    pub(super) undo: Vec<Renames>,
    /// The states of [`HistoryIndex::unread`] that can be read now; none for one that is broken.
    pub(super) regained: Vec<(u64, Option<Arc<Project>>)>,
    /// A song handed over the network is there and could not be read: it stays.
    pub(super) received_unread: bool,
}

/// How many of a session's last states are looked through for what another process saved.
const HOLDS: usize = 64;
/// The name of the draft that keeps the AI's work copy.
const AI_DRAFT_NAME: &str = "AI の下書き";

/// A song as it was saved, and when.
type SavedAt = (Arc<Project>, u64);

/// Who opens a song, and which opening of another PC's a person agreed to end.
#[derive(Clone)]
pub(super) struct Who {
    pub(super) pc: Arc<Pc>,
    pub(super) agreed: Option<String>,
}

/// How a session lets the song go to another PC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Leaving {
    /// The other PC has taken it: its mark says so.
    Taken,
    /// The other PC asked, and waits for the song.
    Asked,
}

/// What was left of the song in this PC's place.
#[derive(Clone, Debug)]
pub struct Left {
    /// The song as it was.
    pub song: Arc<Project>,
    /// The draft that keeps what was not saved.
    pub draft: Option<VersionInfo>,
    /// When its last edit was made.
    pub at_ms: u64,
    /// The version that keeps what was not saved when `song` does not go on from it, as the other
    /// PCs list it.
    pub aside: Option<String>,
    /// The SHA-256 of the file `project.json` that `song` goes on from.
    pub base: Option<String>,
}

/// Why a session takes no commands.
#[derive(Clone)]
pub(super) struct Unavailable {
    pub(super) error: CmdError,
    /// It let its song go to another PC, and may open another.
    pub(super) left: bool,
}

/// Where `pc` keeps its history and versions of the song in `dir`, and the place it moves from.
///
/// The first PC has them at the top of the folder, any other in a folder of its own. Two PCs
/// that opened the song before either saw the other are both at the top: the next to open it
/// moves out, unless another of its processes is still there.
///
/// A PC whose own mark is not there while others' are goes to its own folder. The history at the
/// top may be the one it wrote before there were marks, unless another PC says it writes there.
/// When it has a folder, its mark cannot be read, and it may have written at the top as well.
///
/// The processes of a PC that have the song open at once are in one place, also while its mark
/// cannot be read. A lane held at the top may be another PC's, in a folder on a server: it is
/// this PC's when no other says it writes there.
fn place_for(dir: &Path, pc: &Pc, marks: &Marks) -> (Place, Option<Place>) {
    let own = Place::Pc(pc.id);
    let shared = marks
        .read
        .iter()
        .any(|m| m.pc != pc.id && m.place() == Place::Song);
    // One that cannot be told may be there.
    let has_history = |place| {
        let at = |k| Store::at(dir, LaneId { place, k });
        let has = |k| !matches!(at(k).has_history(), Ok(false));
        at(0).lanes().map_or(true, |all| all.into_iter().any(has))
    };
    match marks.of(pc.id) {
        _ if held_here(dir, own) => (own, None),
        Some(m) if m.place() == own => (own, None),
        Some(_) if shared && !others_here(dir, Place::Song, None) => (own, Some(Place::Song)),
        Some(_) => (Place::Song, None),
        None if !shared && marks.pcs.contains(&pc.id) && held_here(dir, Place::Song) => {
            (Place::Song, None)
        }
        None if has_history(own) || marks.pcs.iter().any(|&id| id != pc.id) => {
            let unread = marks.pcs.contains(&pc.id);
            let left = (unread || !shared) && has_history(Place::Song);
            (own, left.then_some(Place::Song))
        }
        None => (Place::Song, None),
    }
}

/// What the marks in a song's folder say to `who` before anything is read or written.
pub(super) struct Decided {
    pub(super) marks: Marks,
    /// The PC the song is taken from.
    pub(super) from: Option<Mark>,
    pub(super) received: Option<Received>,
    pub(super) received_unread: bool,
    pub(super) place: Place,
    pub(super) moved_from: Option<Place>,
}

/// An error when another PC has the song open and nobody agreed to end that.
pub(super) fn decide(dir: &Path, who: &Who) -> CmdResult<Decided> {
    let marks = Marks::read(dir)?;
    let from = marks.elsewhere(who.pc.id).cloned();
    let received = from
        .as_ref()
        .map(|m| onward::received(dir, who.pc.id, &m.opening));
    let received_unread = matches!(received, Some(Err(_)));
    let received = received.and_then(Result::ok).flatten();
    if let Some(m) = &from
        && m.state == Opened::Open
        && received.is_none()
        && who.agreed.as_deref() != Some(&m.opening)
    {
        return Err(open_on(&m.name));
    }
    let (place, moved_from) = place_for(dir, &who.pc, &marks);
    Ok(Decided {
        marks,
        from,
        received,
        received_unread,
        place,
        moved_from,
    })
}

/// The song as it is saved, whichever process saved it.
fn saved(store: &Store) -> Option<Last> {
    Some(Last {
        sha256: store.project_hash().ok()??,
        at_ms: store.read_manifest().ok()?.saved_at_ms,
        aside: None,
        base: None,
    })
}

/// Lets `lane` of the song in `store` go. The mark says the song is closed once no other process
/// of this PC has it open, whichever of them wrote the mark. After one that went down it stays
/// open: what that one had not saved is to be gone on from. A PC that hands the song over
/// (`handed`) says so at once, which the others see. With `moves`, the last to go also says that
/// this PC writes in its own place from now on.
pub(super) fn let_go(store: &Store, lane: Lane, handed: Option<Last>, moves: bool) {
    if let Some(held) = store.held() {
        held.stop();
    }
    let _ = fs::remove_file(marker(&store.dir, lane.id));
    let Some(held) = store.held() else { return };
    // Opening takes its lane before it reads the mark under this lock ([`Held::take`]), so one
    // of the two sees the other.
    let Ok(_locked) = store.lock_versions() else {
        return;
    };
    drop(lane);
    let mine = held.mine();
    let on_disk = match own_mark(&store.dir, mine.pc) {
        Ok(Some(m)) => m,
        Ok(None) if held.claimed() => mine.clone(),
        // One that cannot be read may say what another process handed over: it stays.
        _ => return,
    };
    let last = !others_here(&store.dir, store.place, None);
    let mut mark = on_disk.clone();
    if on_disk.state == Opened::Open {
        if handed.is_some() && on_disk.opening == mine.opening {
            mark.state = Opened::Handed;
            mark.left = handed;
        } else if last && !went_down(&store.dir, store.place) {
            mark.state = Opened::Closed;
            mark.left = held.taken().is_none().then(|| saved(store)).flatten();
        }
    }
    if moves && last {
        mark.files = Files::Own;
    }
    if mark != on_disk {
        // Of a song handed over it stays the time it was, which its saves are held against.
        if mark.state != on_disk.state {
            mark.at_ms = now_ms();
        }
        let _ = write_mark(&store.dir, &mark);
    }
}

impl Session {
    /// [`Session::open_with`] as `pc`, ending the opening `agreed` of another PC when there is
    /// one: a person agreed to it, or that PC was asked and closed the song.
    pub fn open_as(
        dir: impl AsRef<Path>,
        registry: Arc<Registry>,
        pc: Arc<Pc>,
        agreed: Option<&str>,
    ) -> CmdResult<Session> {
        let who = Who {
            pc,
            agreed: agreed.map(str::to_string),
        };
        let mut s = Session::open_inner(dir.as_ref(), registry, &who, &mut None)?;
        s.land();
        Ok(s)
    }

    /// This session as `pc`'s, for the songs it makes from now on.
    pub fn on_pc(mut self, pc: Arc<Pc>) -> Session {
        self.pc = Some(pc);
        self
    }

    /// The PC this session is on.
    pub fn pc(&self) -> Arc<Pc> {
        self.pc.clone().unwrap_or_else(Pc::this)
    }

    pub(super) fn who(&self) -> Who {
        Who {
            pc: self.pc(),
            agreed: None,
        }
    }

    /// How the song came here from another PC, when it did as it was opened.
    pub fn arrival(&self) -> Option<&Arrival> {
        self.arrival.as_ref()
    }

    pub(super) fn arriving(&self) -> bool {
        self.landing.as_ref().is_some_and(|l| l.arriving)
    }

    /// Puts the song together from what another PC left: `project.json` as it is saved, and
    /// where that PC went on from there as one step on top (the song is then unsaved, and one
    /// undo goes back to what was saved). Where this PC's own history was is under them, and
    /// kept as a draft when no version holds it. Nothing is written yet.
    pub(super) fn arrive(
        &mut self,
        decided: Decided,
        own_history: bool,
        manifest: &Manifest,
        saved_hash: &str,
    ) -> CmdResult<()> {
        let store = self.store.clone().ok_or_else(no_store)?;
        let saved = self.saved.clone().ok_or_else(no_store)?;
        self.writer.hold();
        let handed = decided.from.as_ref().filter(|m| m.state == Opened::Handed);
        let put_aside = match &decided.received {
            Some(got) => got.aside().cloned(),
            None => handed.and_then(|m| m.left.as_ref()?.aside.clone()),
        };
        let put_aside = put_aside.filter(|id| split_version_id(id).is_some());
        let onward = match (&decided.from, decided.received) {
            (Some(_), Some(got)) => got.onward(&saved, saved_hash),
            (Some(m), None) => onward::find(&store.dir, m, &saved, saved_hash)?,
            (None, _) => onward::Onward::default(),
        };
        let from = decided.from.as_ref().map(Mark::place);
        let own = own_history.then_some(store.place);
        let mut undo = Vec::new();
        let mut disk = Renames::new();
        if onward.next.is_some() {
            let names = names_inside(&saved);
            if let Some(place) = from {
                for made in onward::renamed(&store.dir, place)? {
                    if disk.is_empty() {
                        disk = that_moved(names.clone(), made);
                    }
                }
            }
        } else {
            let mut gone = names_inside(&saved);
            gone.retain(|f| fs::symlink_metadata(store.dir.join(f)).is_err());
            // Only a song that names a file not there under that name has a rename to undo.
            let places = from.into_iter().chain(own).chain(decided.moved_from);
            for place in places.filter(|_| !gone.is_empty()) {
                for made in onward::renamed(&store.dir, place)? {
                    undo.push(that_moved(gone.clone(), made));
                }
            }
        }
        let mut ends: Vec<Arc<Project>> = own.map(|_| self.current.clone()).into_iter().collect();
        if let Some(place) = decided.moved_from {
            ends.extend(
                onward::ends_of(&store.dir, place)?
                    .into_iter()
                    .map(Arc::new),
            );
        }
        let mut aside = Vec::new();
        for p in ends {
            let known = alike(&p, &saved)
                || onward.next.as_ref().is_some_and(|n| alike(&p, &n.song))
                || Session::saved_here(&store, &p);
            if !known {
                aside.push(p);
            }
        }
        aside.extend(onward.aside.into_iter().map(Arc::new));

        if *self.current != *saved {
            self.push_state((*saved).clone(), super::RELOAD, json!({}));
        }
        self.saved_step = self.hist.cursor;
        self.saved = Some(self.current.clone());
        let all = |m: &Mark| m.state == Opened::Closed && onward.whole;
        if let Some(m) = decided.from.filter(|m| !all(m)) {
            let (source, at_ms, whole) = match &onward.next {
                Some(n) => (n.source, n.at_ms, n.whole),
                None => (
                    Source::Saved,
                    onward::saved_at(&store.dir, &m, &saved, manifest.saved_at_ms)?,
                    onward.whole,
                ),
            };
            if let Some(n) = onward.next {
                let mut args = json!({ "from": m.name, "at_ms": at_ms });
                if !disk.is_empty() {
                    args["disk"] = disk
                        .iter()
                        .map(|(from, to)| json!({ "from": from, "to": to }))
                        .collect();
                }
                self.push_state(n.song, TAKE_OVER, args);
            }
            if let Some(id) = &put_aside {
                self.notices.push(format!(
                    "ほかで保存された曲から始めました。{} に残っていた未保存の編集は、バージョン {id} に残しました",
                    m.name
                ));
            }
            self.arrival = Some(Arrival {
                from: m,
                aside: put_aside,
                source,
                at_ms,
                whole,
            });
        }
        self.landing = Some(Landing {
            marks: decided.marks,
            arriving: true,
            aside,
            undo,
            received_unread: decided.received_unread,
            ..Landing::default()
        });
        Ok(())
    }

    /// `p` as the next step, by a person.
    fn push_state(&mut self, mut p: Project, command: &str, args: Value) {
        p.next_id = p.next_id.max(self.hist.id_floor);
        let changes = diff(&self.current, &p);
        self.push_step(p, command, args, &Author::Human, changes.summary());
    }

    /// Does the newest save of this PC hold `p`?
    fn saved_here(store: &Store, p: &Project) -> bool {
        saved::saves(&store.own_versions().unwrap_or_default())
            .next()
            .is_some_and(|v| store.read_listed_version(v).is_ok_and(|q| alike(&q, p)))
    }

    /// The opened session is the one that is used: writes what opening it decided, and its PC's
    /// mark. One dropped before this leaves the song as the other PC left it.
    pub(super) fn land(&mut self) {
        let Some(landing) = self.landing.take() else {
            return;
        };
        let Some(mut store) = self.store.clone() else {
            return;
        };
        for p in &landing.aside {
            if let Err(e) = self.keep_left_in(&store, DRAFT_NAME, p) {
                self.notices
                    .push(format!("下書きを残せませんでした: {}", e.message));
            }
        }
        let regained = self.keep_regained(&store, landing.regained);
        // The mark tells the PC that has the song to let it go, so it waits for the song to be
        // in the history here: a service may hold a file for a moment.
        let mut kept = self.writer.release();
        for wait in [50, 200, 800] {
            if kept {
                break;
            }
            std::thread::sleep(Duration::from_millis(wait));
            kept = self.write_history(&store).is_ok();
            if kept {
                self.writer.take_errors();
            }
        }
        let held = Held::take(&store, &self.pc(), &landing.marks, kept);
        store.set_held(Some(held));
        self.store = Some(store);
        if regained && kept {
            self.persist_cursor();
        }
        if !landing.arriving {
            return;
        }
        self.received_unread = landing.received_unread;
        if kept {
            self.landed(&landing.undo);
        } else {
            self.undo_renames = landing.undo;
        }
    }

    /// Where the histories ended that could not be read before (`unread`), as far as they can be
    /// now. One that is broken is never read: it is not waited for.
    pub(super) fn readable(store: &Store, unread: &[u64]) -> Vec<(u64, Option<Arc<Project>>)> {
        unread
            .iter()
            .filter_map(|&n| Some((n, onward::unless_broken(store.read_state(n)).ok()?)))
            .map(|(n, end)| (n, end.map(Arc::new)))
            .collect()
    }

    /// Keeps the ends of this PC's histories that could not be read before as drafts, but for the
    /// broken ones. The states of those histories may go once none is left; true when one less is.
    fn keep_regained(&mut self, store: &Store, regained: Vec<(u64, Option<Arc<Project>>)>) -> bool {
        let mut any = false;
        for (n, p) in regained {
            let new = p.filter(|p| {
                !alike(p, &self.current)
                    && !self.saved.as_ref().is_some_and(|s| alike(p, s))
                    && !Session::saved_here(store, p)
            });
            if let Some(p) = new {
                match self.keep_left_in(store, DRAFT_NAME, &p) {
                    Ok(info) => self.notices.push(format!(
                        "前に読み込めなかった履歴の最後の状態を、バージョン {} に残しました",
                        info.id
                    )),
                    Err(e) => {
                        self.notices
                            .push(format!("下書きを残せませんでした: {}", e.message));
                        continue;
                    }
                }
            }
            self.hist.unread.retain(|&m| m != n);
            any = true;
        }
        self.prune_due |= any;
        any
    }

    /// The song that came from another PC is in this PC's history, and its mark may go in: writes
    /// what only the holder does.
    fn landed(&mut self, undo: &[Renames]) {
        let Some(store) = self.store.clone() else {
            return;
        };
        if let Err(e) = self.write_manifest() {
            self.writer.keep_error(e);
        }
        if self.lane.as_ref().is_some_and(|l| l.id.k == 0)
            && let Err(e) = self.close_free_lanes()
        {
            self.writer.keep_error(e);
        }
        for renames in undo {
            undo_in(&store.dir, renames);
        }
        // The song handed over is in this PC's history now, and the next opening finds it there:
        // it goes by the mark.
        if !self.received_unread && store.held().is_some_and(|h| h.written()) {
            onward::drop_received(&store.dir, self.pc().id);
        }
    }

    /// Writes the history again after a write of it failed, or when the song that came from
    /// another PC is not in it yet; that song is then this PC's.
    pub(super) fn settle_history(&mut self, store: &Store) -> CmdResult<()> {
        let unclaimed = store.held().is_some_and(|h| !h.claimed());
        if !self.writer.take_behind() && !unclaimed {
            return Ok(());
        }
        self.write_history(store)?;
        if store.held().is_some_and(|h| h.claim()) {
            let undo = std::mem::take(&mut self.undo_renames);
            self.landed(&undo);
        }
        Ok(())
    }

    /// [`Session::settle_history`] now and then for a song that is not this PC's yet.
    fn claim_again(&mut self) {
        let due = self
            .claim_tried
            .is_none_or(|t| t.elapsed() >= REWRITE_EVERY);
        if due
            && let Some(store) = self.store.clone()
            && store.held().is_some_and(|h| !h.claimed())
        {
            self.claim_tried = Some(Instant::now());
            self.writer.flush();
            let _ = self.settle_history(&store);
        }
    }

    /// The mark of the PC that took this song, as last seen. Reads nothing: the marks are looked
    /// at every [`holder::LOOK_EVERY`] on a thread of their own.
    pub fn taken(&self) -> Option<Mark> {
        self.store.as_ref()?.held()?.taken()
    }

    /// This opening of the song, which another PC names when it asks for it.
    pub fn opening(&self) -> Option<&str> {
        Some(&self.store.as_ref()?.held()?.mine().opening)
    }

    /// How many times the marks were looked at, and how many times one was read.
    pub fn looks(&self) -> Option<(u64, u64)> {
        Some(self.store.as_ref()?.held()?.looked())
    }

    /// Looks whether another PC took the song, and lets it go if so ([`Session::leave`]): what a
    /// session held open across commands does on its timer. Commands are then refused with the
    /// PC's name; opening a song is not. While it records or exports, the song stays till that
    /// ends.
    ///
    /// An error when the draft could not be written: the song stays, and it is tried again.
    pub fn step_aside(&mut self) -> CmdResult<()> {
        self.step_aside_for(None, false)
    }

    /// [`Session::step_aside`] before `command` runs, with whether the caller itself is at work
    /// the song must stay for. While it is, only an edit is refused: what stops a recording and
    /// tells how far an export is goes on. An error once the song is let go: the command may be
    /// one that does not come to the session (the transport, a recording).
    pub fn step_aside_for(&mut self, command: Option<&str>, at_work: bool) -> CmdResult<()> {
        self.claim_again();
        self.let_taken_go(command, at_work)?;
        command.map_or(Ok(()), |name| self.check_command(name))
    }

    fn let_taken_go(&mut self, command: Option<&str>, at_work: bool) -> CmdResult<()> {
        let Some(by) = self
            .store
            .as_ref()
            .and_then(Store::held)
            .and_then(|h| h.look(LOOK_LIMIT))
        else {
            return Ok(());
        };
        if at_work || self.extensions.iter().any(|e| e.at_work()) {
            let edit = command
                .and_then(|name| self.registry.get(name))
                .is_some_and(|def| def.history);
            return if edit { Err(open_on(&by.name)) } else { Ok(()) };
        }
        self.leave(Leaving::Taken).map(|_| ())
    }

    /// Whether this session let its song go to another PC, and has opened none since.
    pub fn has_left(&self) -> bool {
        self.unavailable.as_ref().is_some_and(|u| u.left)
    }

    /// Lets the song go to another PC: what is not saved is kept as a draft in this PC's own
    /// place, the mark says how it went, and the session takes no more commands. Nothing the
    /// PCs share is written. The plugins' states are the caller's to collect first.
    ///
    /// What is handed over holds what is saved, as what is opened does: when another process of
    /// this PC saved the song and this session has not taken that in, that is the song, and what
    /// is not saved here is only kept as a draft.
    ///
    /// When the draft cannot be written, or the song that is saved cannot be read, nothing
    /// changes.
    pub fn leave(&mut self, how: Leaving) -> CmdResult<Left> {
        self.check_available()?;
        let mut store = self.store.clone().ok_or_else(no_store)?;
        let taker = store.held().and_then(|h| h.taken());
        self.writer.flush();
        let pc = self.pc();
        // A PC that has taken the song has started from what is there, and may have saved it.
        let gone = how == Leaving::Taken && taker.as_ref().is_some_and(|m| m.pc != pc.id);
        // Taken by either, how it is handed over is said already: what is saved is not taken in,
        // which would write what is no longer this session's.
        let (saved, base) = match &taker {
            Some(_) if how == Leaving::Taken => (None, None),
            _ => self.saved_since()?,
        };
        // The draft holds the song without the history too.
        let _ = self.settle_history(&store);
        // Two PCs that opened the song before either saw the other both write at the top of the
        // folder. The one that goes writes its draft where the other does not.
        let shared = store.place == Place::Song
            && taker
                .as_ref()
                .is_some_and(|m| m.pc != pc.id && m.place() == Place::Song);
        if shared {
            store.place = Place::Pc(pc.id);
        }
        // Another process of this PC took the song up again after another PC had it: what is in
        // this lane is older than the song, and the next to open it is not to go on from there.
        let mine = store.held().map(|h| h.mine().opening.clone());
        let replaced = taker
            .as_ref()
            .is_some_and(|m| m.pc == pc.id && Some(&m.opening) != mine.as_ref());
        if replaced {
            let regained = Session::readable(&store, &self.hist.unread);
            self.keep_regained(&store, regained);
        }
        let mut song = self.current.clone();
        // The AI's work copy lives only here. Its draft goes in first, so that the song's is the
        // newest.
        if let Some(work) = self.draft_project().filter(|p| !alike(p, &song)) {
            self.keep_left_in(&store, AI_DRAFT_NAME, &work)?;
        }
        let draft = if self.unsaved() || self.is_dirty() {
            Some(self.keep_left_in(&store, DRAFT_NAME, &song)?)
        } else {
            None
        };
        let mut at_ms = self
            .hist
            .rel(self.hist.cursor)
            .checked_sub(1)
            .and_then(|i| self.hist.steps.get(i))
            .map_or_else(now_ms, |s| s.at_ms);
        let mut aside = None;
        if let Some(last) = saved {
            aside = draft.as_ref().map(|v| store.place.version_id(&v.id));
            (song, at_ms) = last;
        }
        let (handed, error) = match &taker {
            Some(m) if gone => (
                None,
                if m.state == Opened::Open {
                    open_on(&m.name)
                } else {
                    CmdError::conflict(format!(
                        "この曲は {} で開かれたため、閉じました。開き直すと続けられます",
                        m.name
                    ))
                },
            ),
            _ => (
                Some(Last {
                    sha256: song_hash(&song),
                    at_ms,
                    aside: aside.clone(),
                    base: base.clone(),
                }),
                CmdError::conflict("この曲はほかの PC に引き継ぐため、閉じました"),
            ),
        };
        self.writer.flush();
        if let (Some(old), Some(lane)) = (self.store.take(), self.lane.take()) {
            // One with an end still not read stays, for the next to open the song to keep.
            // Nor does one that another process may be writing in.
            if replaced && self.hist.unread.is_empty() && lane.is_locked() {
                old.remove_history();
            }
            let_go(&old, lane, handed, shared);
        }
        self.unavailable = Some(Unavailable { error, left: true });
        Ok(Left {
            song,
            draft,
            at_ms,
            aside,
            base,
        })
    }

    /// The song as another process saved it since, when this session's does not go on from that,
    /// and when it was saved; with the hash of the file that is saved. With nothing unsaved here
    /// it is taken in instead. One recovered after a crash may have been beside what is saved from
    /// the start.
    fn saved_since(&mut self) -> CmdResult<(Option<SavedAt>, Option<String>)> {
        if self.disk_changed()?.is_none() && self.recovery.is_none() {
            return Ok((None, self.disk_hash.clone()));
        }
        if !self.unsaved() && !self.is_dirty() {
            self.catch_up_with_disk()?;
            return Ok((None, self.disk_hash.clone()));
        }
        let store = self.store.clone().ok_or_else(no_store)?;
        let (saved, hash) = store.read_project_hashed()?;
        let root = self.hist.index().root(self.hist.cursor);
        for n in (root..=self.hist.cursor).rev().take(HOLDS) {
            if alike(&*self.state_at(n)?, &saved) {
                return Ok((None, Some(hash)));
            }
        }
        let at_ms = store.read_manifest()?.saved_at_ms;
        Ok((Some((Arc::new(saved), at_ms)), Some(hash)))
    }
}
