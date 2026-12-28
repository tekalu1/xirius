//! Taking a song another PC had, and letting it go to one (PRJ-036).
//!
//! What opening the song decides is written only once it is sure to be opened
//! ([`Session::land`]), in an order any of which may be cut off: the drafts and the steps in
//! this PC's own place, then its mark, then what only the holder writes. Cut off before the mark,
//! the song is still the other PC's and can be taken again.

use super::holder::{
    Held, LOOK_LIMIT, Last, Mark, Marks, Opened, Pc, open_on, own_mark, song_hash, write_mark,
};
use super::lane::{Lane, marker, others_here};
use super::onward::{self, Arrival, Found, Source, alike};
use super::*;
use crate::store::{LaneId, Place};

/// What an opened session has still to write once it is sure to be used.
#[derive(Default)]
pub(super) struct Landing {
    /// The marks the opening was decided by.
    pub(super) marks: Marks,
    /// The song was another PC's, or this PC's history moves to a place of its own.
    pub(super) arriving: bool,
    /// Kept as drafts: states that would otherwise be out of sight.
    pub(super) aside: Vec<Arc<Project>>,
}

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
fn place_for(dir: &Path, pc: &Pc, marks: &Marks) -> (Place, Option<Place>) {
    let own = Place::Pc(pc.id);
    match marks.of(pc.id) {
        Some(m) if m.place() == own => (own, None),
        Some(_) => {
            let shared = marks
                .read
                .iter()
                .any(|m| m.pc != pc.id && m.place() == Place::Song);
            if shared && !others_here(dir, Place::Song, None) {
                (own, Some(Place::Song))
            } else {
                (Place::Song, None)
            }
        }
        None if marks.pcs.iter().any(|&id| id != pc.id)
            || Store::at(dir, LaneId { place: own, k: 0 }).has_index() =>
        {
            (own, None)
        }
        None => (Place::Song, None),
    }
}

/// What the marks in a song's folder say to `who` before anything is read or written.
pub(super) struct Decided {
    pub(super) marks: Marks,
    /// The PC the song is taken from.
    pub(super) from: Option<Mark>,
    pub(super) received: Option<Found>,
    pub(super) place: Place,
    pub(super) moved_from: Option<Place>,
}

/// An error when another PC has the song open and nobody agreed to end that.
pub(super) fn decide(dir: &Path, who: &Who) -> CmdResult<Decided> {
    let marks = Marks::read(dir)?;
    let from = marks.elsewhere(who.pc.id).cloned();
    let received = from
        .as_ref()
        .and_then(|m| onward::received(dir, who.pc.id, &m.opening));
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
        place,
        moved_from,
    })
}

/// Lets `lane` of the song in `store` go. The mark says `state`, once no other process of this
/// PC has the song open; a PC that hands the song over says so at once, which the others see.
pub(super) fn let_go(store: &Store, lane: Lane, state: Opened, left: Option<Last>) {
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
    let on_disk = own_mark(&store.dir, mine.pc).unwrap_or_else(|| mine.clone());
    if on_disk.opening == mine.opening
        && on_disk.state == Opened::Open
        && (state == Opened::Handed || !others_here(&store.dir, store.place, None))
    {
        let _ = write_mark(
            &store.dir,
            &Mark {
                state,
                left,
                at_ms: now_ms(),
                ..on_disk
            },
        );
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
    ) -> CmdResult<()> {
        let store = self.store.clone().ok_or_else(no_store)?;
        let saved = self.saved.clone().ok_or_else(no_store)?;
        self.writer.hold();
        let onward = match (&decided.from, decided.received) {
            (Some(_), Some(got)) => onward::Onward {
                next: (!alike(&got.song, &saved)).then_some(got),
                whole: true,
                ..onward::Onward::default()
            },
            (Some(m), None) => onward::find(&store.dir, m, &saved)?,
            (None, _) => onward::Onward::default(),
        };
        let ends = own_history.then(|| self.current.clone()).into_iter().chain(
            decided
                .moved_from
                .and_then(|place| onward::end_of(&store.dir, place))
                .map(Arc::new),
        );
        let mut aside = Vec::new();
        for p in ends {
            let known = alike(&p, &saved)
                || onward.next.as_ref().is_some_and(|n| alike(&p, &n.song))
                || self.has_version_of(&store, &p);
            if !known {
                aside.push(p);
            }
        }
        aside.extend(onward.aside.map(Arc::new));

        if *self.current != *saved {
            self.push_state((*saved).clone(), "project.reload", json!({}));
        }
        self.saved_step = self.hist.cursor;
        self.saved = Some(self.current.clone());
        if let Some(m) = decided.from.filter(|m| m.state != Opened::Closed) {
            let (source, at_ms, whole) = match &onward.next {
                Some(n) => (n.source, n.at_ms, n.whole),
                None => (
                    Source::Saved,
                    onward::saved_at(&store.dir, &m, manifest.saved_at_ms)?,
                    onward.whole,
                ),
            };
            if let Some(n) = onward.next {
                self.push_state(n.song, TAKE_OVER, json!({ "from": m.name, "at_ms": at_ms }));
            }
            self.arrival = Some(Arrival {
                from: m,
                source,
                at_ms,
                whole,
            });
        }
        self.landing = Some(Landing {
            marks: decided.marks,
            arriving: true,
            aside,
        });
        Ok(())
    }

    /// `p` as the next step, by a person.
    fn push_state(&mut self, mut p: Project, command: &str, args: Value) {
        p.next_id = p.next_id.max(self.hist.id_floor);
        let changes = diff(&self.current, &p);
        self.push_step(p, command, args, &Author::Human, changes.summary());
    }

    /// Does the newest draft or save of this PC hold `p`?
    fn has_version_of(&self, store: &Store, p: &Project) -> bool {
        let all = store.own_versions().unwrap_or_default();
        [
            all.iter().rfind(|v| v.kind == VersionKind::Auto),
            all.iter()
                .rfind(|v| v.kind == VersionKind::Named && v.name == SAVE_NAME),
        ]
        .into_iter()
        .flatten()
        .any(|v| store.read_listed_version(v).is_ok_and(|q| alike(&q, p)))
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
        let mut kept = true;
        for p in &landing.aside {
            match store.add_version(self.next_version, DRAFT_NAME, VersionKind::Auto, p) {
                Ok(v) => self.next_version = v.own_number().unwrap_or(0) + 1,
                Err(e) => {
                    kept = false;
                    self.notices
                        .push(format!("下書きを残せませんでした: {}", e.message));
                }
            }
        }
        kept &= self.writer.release();
        let held = Held::take(&store, &self.pc(), &landing.marks);
        store.set_held(Some(held));
        let dir = store.dir.clone();
        self.store = Some(store);
        if !landing.arriving {
            return;
        }
        if let Err(e) = self.write_manifest() {
            self.writer.keep_error(e);
        }
        if self.lane.as_ref().is_some_and(|l| l.id.k == 0)
            && let Err(e) = self.close_free_lanes()
        {
            self.writer.keep_error(e);
        }
        // The song handed over is in this PC's history now.
        if kept {
            onward::drop_received(&dir, self.pc().id);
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
    /// tells how far an export is goes on.
    pub fn step_aside_for(&mut self, command: Option<&str>, at_work: bool) -> CmdResult<()> {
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
    /// When the draft cannot be written, nothing changes.
    pub fn leave(&mut self, how: Leaving) -> CmdResult<Left> {
        self.check_available()?;
        let mut store = self.store.clone().ok_or_else(no_store)?;
        let taker = store.held().and_then(|h| h.taken());
        self.writer.flush();
        self.rewrite_history(&store)?;
        // Two PCs that opened the song before either saw the other both write at the top of the
        // folder. The one that goes writes its draft where the other does not.
        let pc = self.pc();
        let shared = store.place == Place::Song
            && taker
                .as_ref()
                .is_some_and(|m| m.pc != pc.id && m.place() == Place::Song);
        if shared {
            store.place = Place::Pc(pc.id);
        }
        let song = self.current.clone();
        let draft = if (self.unsaved() || self.is_dirty())
            && (shared || !self.same_as_newest_draft(&song))
        {
            Some(store.add_version(self.next_version, DRAFT_NAME, VersionKind::Auto, &song)?)
        } else {
            None
        };
        let _ = store.prune_auto(AUTO_KEEP);
        let at_ms = self
            .hist
            .rel(self.hist.cursor)
            .checked_sub(1)
            .and_then(|i| self.hist.steps.get(i))
            .map_or_else(now_ms, |s| s.at_ms);
        let (state, left, error) = match (how, &taker) {
            (Leaving::Taken, Some(m)) if m.pc != pc.id => (
                Opened::Closed,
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
                Opened::Handed,
                Some(Last {
                    sha256: song_hash(&song),
                    at_ms,
                }),
                CmdError::conflict("この曲はほかの PC に引き継ぐため、閉じました"),
            ),
        };
        self.writer.flush();
        if let (Some(old), Some(lane)) = (self.store.take(), self.lane.take()) {
            let_go(&old, lane, state, left);
            if shared && let Some(m) = own_mark(&old.dir, pc.id) {
                let _ = write_mark(
                    &old.dir,
                    &Mark {
                        files: super::holder::Files::Own,
                        ..m
                    },
                );
            }
        }
        self.unavailable = Some(Unavailable { error, left: true });
        Ok(Left { song, draft, at_ms })
    }
}
