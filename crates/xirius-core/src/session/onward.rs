//! Where a song another PC had goes on from (PRJ-036): what it handed over, or as far as its
//! history came.
//!
//! The other PC's files come late, out of order and in part, and some are only brought when they
//! are read. Each is read on a thread of its own for so long at most, and one that does not come
//! gives way to the next: the song handed over the network, the newest draft when the history does
//! not reach it, the last state of the history, the ones before it, and `project.json` itself. A person who gives up opening
//! the song waits for none of them.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::holder::{Apart, Mark, Opened, PcId, song_hash};
use super::opening::io as fs;
use super::renames::{self, Renames};
use super::saved::{SAVES, bare, saves};
use super::{DRAFT_NAME, Left, SAVE_NAME};
use crate::error::{CmdError, CmdResult};
use crate::model::Project;
use crate::store::{
    FORMAT_VERSION, HistoryIndex, LaneId, Place, Store, VersionInfo, VersionKind, write_inside,
};

/// How long one file is waited for, and all of them together.
const EACH: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 5000 });
const ALL: Duration = Duration::from_secs(30);
/// How many states are compared with `project.json` to tell which came later.
const COMPARED: usize = 64;
/// The song another PC handed over the network, in the folder of the PC that got it.
const RECEIVED: &str = "received.json";

/// What an opened song went on from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// Handed over the network.
    Received,
    /// The other PC's history.
    History,
    /// Its newest draft.
    Draft,
    /// `project.json`: nothing later had come.
    Saved,
}

/// How a song another PC had came to be open here.
#[derive(Clone, PartialEq, Debug)]
pub struct Arrival {
    /// The mark of the PC that had it.
    pub from: Mark,
    /// The version that keeps what was not saved there, when the song does not go on from it.
    pub aside: Option<String>,
    pub source: Source,
    /// When the state the song went on from was made, by that PC's clock.
    pub at_ms: u64,
    /// Nothing that PC did is missing. When it is false, it may have done more than has come.
    pub whole: bool,
}

/// A state to go on from.
pub(super) struct Found {
    pub(super) song: Project,
    pub(super) source: Source,
    pub(super) at_ms: u64,
    pub(super) whole: bool,
    /// [`Left::aside`], of a song handed over.
    pub(super) aside: Option<String>,
}

/// What the other PC's files say.
#[derive(Default)]
pub(super) struct Onward {
    /// Where the song goes on from; none for `project.json`.
    pub(super) next: Option<Found>,
    /// The ends of its histories the song does not go on from (it does not say whether one came
    /// before `project.json` or after it, or another process's is gone on from): kept as drafts.
    pub(super) aside: Vec<Project>,
    /// All of it is in `project.json`.
    pub(super) whole: bool,
}

/// The song without what follows something else than an edit: what the next id is, and the
/// record arm that follows the selection.
fn plain(p: &Project) -> Project {
    let mut p = p.clone();
    p.next_id = 0;
    for t in p.tracks.values_mut() {
        if t.armed || t.monitor {
            let t = std::sync::Arc::make_mut(t);
            t.armed = false;
            t.monitor = false;
        }
    }
    p
}

/// Would a person take the two for the same song?
pub(crate) fn alike(a: &Project, b: &Project) -> bool {
    a == b || plain(a) == plain(b)
}

/// Reads of files that may not come.
struct Reader(Instant);

impl Reader {
    /// What `f` read; none when it failed or did not come in time. An error only when the
    /// opening is cancelled.
    fn get<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> CmdResult<T> + Send + 'static,
    ) -> CmdResult<Option<T>> {
        if Instant::now() >= self.0 {
            return Ok(None);
        }
        let until = self.0.min(Instant::now() + EACH);
        Ok(Apart::start(f).wait(until)?.and_then(Result::ok))
    }

    fn state(&self, store: &Store, n: u64) -> CmdResult<Option<Project>> {
        let store = store.clone();
        self.get(move || store.read_state(n))
    }

    /// State `n` of another PC's history as `index` names it. One of another time counts as not
    /// come: what is in it did not go on to, nor come from, the others `index` names.
    fn state_of(&self, store: &Store, index: &HistoryIndex, n: u64) -> CmdResult<Option<Project>> {
        let (store, index) = (store.clone(), index.clone());
        Ok(self.get(move || store.read_state_of(&index, n))?.flatten())
    }

    fn index(&self, store: &Store) -> CmdResult<Option<HistoryIndex>> {
        let store = store.clone();
        Ok(self.get(move || store.read_index())?.flatten())
    }

    /// The histories at `place` that can be read, each with its index.
    fn histories(&self, dir: &Path, place: Place) -> CmdResult<Vec<(Store, HistoryIndex)>> {
        let first = Store::at(dir, LaneId { place, k: 0 });
        let of = first.clone();
        // The first PC's own is there even when the list of the others does not come.
        let lanes = self.get(move || of.lanes())?.unwrap_or_else(|| vec![0]);
        let mut out = Vec::new();
        for k in lanes {
            let store = Store::at(dir, LaneId { place, k });
            if let Some(index) = self.index(&store)?
                && (index.first..=index.first + index.steps.len() as u64).contains(&index.cursor)
            {
                out.push((store, index));
            }
        }
        Ok(out)
    }

    fn saved_step(&self, store: &Store) -> CmdResult<Option<u64>> {
        let store = store.clone();
        Ok(self.get(move || store.saved_step())?.flatten())
    }

    /// Whether a history ends at what was not saved. The first lane's end is asked about in any
    /// case: its step is in a file every PC writes.
    fn may_be_unsaved(&self, store: &Store, index: &HistoryIndex) -> CmdResult<bool> {
        Ok(store.lane_id().k == 0 || self.saved_step(store)? != Some(index.cursor))
    }

    /// Whether one of the histories holds `p` at any of its states, those undone too. None when
    /// one of the states it does not find it in could not be read: it may be that one.
    fn reach(
        &self,
        histories: &[(Store, HistoryIndex)],
        p: &Project,
        made: u64,
    ) -> CmdResult<Option<bool>> {
        let p = bare(p);
        let mut all = true;
        for (store, index) in histories {
            let last = index.first + index.steps.len() as u64;
            // The state there was at the time is most likely it. The times only say where to look
            // first.
            let likely =
                index.first + index.steps.iter().filter(|s| s.at_ms <= made).count() as u64;
            for n in [likely].into_iter().chain((index.first..=last).rev()) {
                match self.state_of(store, index, n)? {
                    Some(q) if bare(&q) == p => return Ok(Some(true)),
                    Some(_) => {}
                    None => {
                        all = false;
                        break;
                    }
                }
            }
        }
        Ok(all.then_some(false))
    }

    /// The newest draft the timer made after the last save the PC of `from` lists, in the opening
    /// its mark tells of ([`Mark::first_version`]). The drafts of edits left
    /// ([`VersionInfo::left`]) are not where the song went on.
    fn draft(&self, first: &Store, from: &Mark) -> CmdResult<Option<Found>> {
        let Some(begun) = from.first_version else {
            return Ok(None);
        };
        // The versions are in the order they were made, so a save after a draft is the later.
        for v in self.versions(first)?.iter().rev() {
            if v.kind == VersionKind::Named && v.name == SAVE_NAME {
                break;
            }
            let before = v.own_number().is_none_or(|n| n < begun);
            if v.kind != VersionKind::Auto || v.name != DRAFT_NAME || v.left || before {
                continue;
            }
            if let Some(song) = self.version(first, v)? {
                return Ok(Some(Found {
                    song,
                    source: Source::Draft,
                    at_ms: v.created_ms,
                    whole: false,
                    aside: None,
                }));
            }
        }
        Ok(None)
    }

    /// When the PC at `place` saved `p`; none when none of its saves holds it.
    fn save_of(&self, dir: &Path, place: Place, p: &Project) -> CmdResult<Option<u64>> {
        let store = Store::at(dir, LaneId { place, k: 0 });
        for v in saves(&self.versions(&store)?).take(SAVES) {
            if self.version(&store, v)?.is_some_and(|q| alike(&q, p)) {
                return Ok(Some(v.created_ms));
            }
        }
        Ok(None)
    }

    fn versions(&self, store: &Store) -> CmdResult<Vec<VersionInfo>> {
        let store = store.clone();
        Ok(self.get(move || store.own_versions())?.unwrap_or_default())
    }

    fn version(&self, store: &Store, v: &VersionInfo) -> CmdResult<Option<Project>> {
        let (store, v) = (store.clone(), v.clone());
        self.get(move || store.read_listed_version(&v))
    }
}

/// When state `n` was made; `other` for one that no step made.
fn made_at(index: &HistoryIndex, n: u64, other: u64) -> u64 {
    n.checked_sub(index.first + 1)
        .and_then(|i| index.steps.get(i as usize))
        .map_or(other, |s| s.at_ms)
}

/// Where the song goes on from after `from`. `project.json` holds `saved`, and is the file of
/// `saved_hash`.
pub(super) fn find(
    dir: &Path,
    from: &Mark,
    saved: &Project,
    saved_hash: &str,
) -> CmdResult<Onward> {
    if from.state == Opened::Closed {
        // It closed the song as a person does: what was saved is the song (PRJ-032). Its mark is
        // small and may come before the save does. Another program may have written the file too,
        // so nothing else is gone on from: it is only told.
        return Ok(Onward {
            // One that does not say what was saved could not read it as it closed.
            whole: from.left.as_ref().is_some_and(|l| l.sha256 == saved_hash),
            ..Onward::default()
        });
    }
    let read = Reader(Instant::now() + ALL);
    let first = Store::at(
        dir,
        LaneId {
            place: from.place(),
            k: 0,
        },
    );
    if let Some(last) = &from.left {
        if song_hash(saved) == last.sha256 {
            return Ok(Onward {
                whole: true,
                ..Onward::default()
            });
        }
        if let Some((song, source, history)) = exactly(&read, &first, &last.sha256)? {
            // As with one received ([`Received::onward`]), but here what was saved before it was
            // handed over can be told from what was saved since.
            if last.base.as_deref() != Some(saved_hash)
                && !saved_before(&read, &first, from, history.as_ref(), saved)?
            {
                return Ok(Onward {
                    aside: vec![song],
                    ..Onward::default()
                });
            }
            return Ok(Onward {
                next: Some(Found {
                    song,
                    source,
                    at_ms: last.at_ms,
                    whole: true,
                    aside: None,
                }),
                ..Onward::default()
            });
        }
    }
    // Each process of that PC has a history of its own. The song goes on from the one edited last
    // of those that went on from what is saved: one PC's clock made all their times.
    let mut ahead: Vec<Found> = Vec::new();
    let mut aside = Vec::new();
    let mut known = false;
    let histories = read.histories(dir, from.place())?;
    for (store, index) in &histories {
        if !read.may_be_unsaved(store, index)? {
            continue;
        }
        for n in (index.first..=index.cursor).rev() {
            let Some(song) = read.state_of(store, index, n)? else {
                continue;
            };
            if alike(&song, saved) {
                // It ends at what was saved.
                known = true;
            } else if passed(&read, store, index, n, &song, saved)? {
                known = true;
                ahead.push(Found {
                    song,
                    source: Source::History,
                    at_ms: made_at(index, n, from.at_ms),
                    whole: false,
                    aside: None,
                });
            } else {
                aside.push(song);
            }
            break;
        }
    }
    // The index of a history is written again at every step and may come later than a draft. The
    // draft is then in no state of it. What is saved must be known to come before the draft: a
    // save may have come without the list that names it, or be another PC's that had the song too.
    let draft = read.draft(&first, from)?.filter(|d| !alike(&d.song, saved));
    if let Some(d) = draft
        && read.reach(&histories, &d.song, d.at_ms)? == Some(false)
        && (known || read.save_of(dir, from.place(), saved)?.is_some())
    {
        aside.extend(ahead.into_iter().map(|f| f.song));
        return Ok(Onward {
            next: Some(d),
            aside,
            whole: false,
        });
    }
    // The first of those edited at one time stays: the lanes are in order.
    ahead.sort_by_key(|f| std::cmp::Reverse(f.at_ms));
    let mut ahead = ahead.into_iter();
    let next = ahead.next();
    aside.extend(ahead.map(|f| f.song));
    Ok(Onward {
        next,
        aside,
        whole: false,
    })
}

/// A song handed over, where it was found, and the history that ends at it.
type Handed = (Project, Source, Option<(Store, HistoryIndex)>);

/// Was `saved` saved before the PC of `from` handed the song over? It was when the history that
/// ends at that song (`history`) holds it before, or when that PC saved it before it wrote the
/// mark (times of one clock): a save it made since is in the same list. Not told is no.
fn saved_before(
    read: &Reader,
    first: &Store,
    from: &Mark,
    history: Option<&(Store, HistoryIndex)>,
    saved: &Project,
) -> CmdResult<bool> {
    if let Some((store, index)) = history {
        let before = (index.first..index.cursor).rev().take(COMPARED);
        for n in before.chain((index.first < index.cursor).then_some(index.first)) {
            if read
                .state_of(store, index, n)?
                .is_some_and(|p| alike(&p, saved))
            {
                return Ok(true);
            }
        }
    }
    let versions = read.versions(first)?;
    let before = saves(&versions).filter(|v| v.created_ms <= from.at_ms);
    for v in before.take(SAVES) {
        if read.version(first, v)?.is_some_and(|p| alike(&p, saved)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The state whose hash is `sha256`, where the PC that left it may have it: at the end of a
/// history (another of its processes may have had the first lane), which is given too, or in a
/// draft.
fn exactly(read: &Reader, first: &Store, sha256: &str) -> CmdResult<Option<Handed>> {
    let is = |p: &Project| song_hash(p) == sha256;
    for (lane, index) in read.histories(&first.dir, first.place)? {
        if let Some(p) = read.state(&lane, index.cursor)?
            && is(&p)
        {
            return Ok(Some((p, Source::History, Some((lane, index)))));
        }
    }
    for v in read.versions(first)?.iter().rev().take(3) {
        if let Some(p) = read.version(first, v)?
            && is(&p)
        {
            return Ok(Some((p, Source::Draft, None)));
        }
    }
    Ok(None)
}

/// Has the history gone on from `saved` at state `at`, which holds `end`? It has when it holds
/// `saved` at another state: only the PC that had the song could save it, and it went on.
fn passed(
    read: &Reader,
    store: &Store,
    index: &HistoryIndex,
    at: u64,
    end: &Project,
    saved: &Project,
) -> CmdResult<bool> {
    let saved = bare(saved);
    if bare(end) == saved {
        // Only a plugin's state differs, and nothing says which is the later.
        return Ok(false);
    }
    let last = index.first + index.steps.len() as u64;
    // Another PC may have saved a state this one went back from.
    let root = index.root(at);
    let step = read
        .saved_step(store)?
        .filter(|n| (root..=last).contains(n));
    let before = (root..at).rev().take(COMPARED);
    for n in step.into_iter().chain(before) {
        if n != at
            && let Some(p) = read.state_of(store, index, n)?
            && bare(&p) == saved
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Is this PC's history, which ends at `end`, older than `saved`? It is when another PC, or
/// another process of this one, saved the song since: it does not hold what is saved.
///
/// The first lane's is not when it was edited after this PC saved that (times of one clock).
/// Another lane's is edited beside the first, which may save meanwhile, so the time tells nothing
/// there: it is not older when it began at a state of the first lane's that came after what is
/// saved. One whose saved step has fallen off it cannot tell. One whose saved step cannot be read
/// counts as older: what it holds is then kept as a draft.
pub(super) fn behind(
    store: &Store,
    index: &HistoryIndex,
    end: &Project,
    saved: &Project,
) -> CmdResult<bool> {
    if alike(end, saved) {
        return Ok(false);
    }
    let read = Reader(Instant::now() + ALL);
    let last = index.first + index.steps.len() as u64;
    let of = store.clone();
    let Some(step) = read.get(move || of.saved_step())? else {
        return Ok(true);
    };
    let Some(step) = step.filter(|n| (index.first..=last).contains(n)) else {
        return Ok(false);
    };
    if position(&read, store, index, step, saved)?.is_some() {
        return Ok(false);
    }
    if store.lane_id().k == 0 {
        let versions = read.versions(store)?;
        if let Some(v) = saves(&versions).next()
            && made_at(index, index.cursor, 0) > v.created_ms
            && read.version(store, v)?.is_some_and(|p| alike(&p, saved))
        {
            return Ok(false);
        }
    } else {
        let place = store.lane_id().place;
        let first = Store::at(&store.dir, LaneId { place, k: 0 });
        if let Some(began) = read.state(store, step)?
            && let Some(index) = read.index(&first)?
            && let Some(began) = position(&read, &first, &index, index.cursor, &began)?
            && let Some(saved) = position(&read, &first, &index, index.cursor, saved)?
        {
            return Ok(began < saved);
        }
    }
    Ok(true)
}

/// Which state of the history `p` is: one of the last, or `likely`.
fn position(
    read: &Reader,
    store: &Store,
    index: &HistoryIndex,
    likely: u64,
    p: &Project,
) -> CmdResult<Option<u64>> {
    let p = plain(p);
    let states = (index.root(index.cursor)..=index.last())
        .rev()
        .take(COMPARED);
    for n in states.chain([likely]) {
        if read.state(store, n)?.is_some_and(|q| plain(&q) == p) {
            return Ok(Some(n));
        }
    }
    Ok(None)
}

/// Where the histories at `place` end, which this PC leaves for good, as far as they were not
/// saved. One that is broken is left out; an error when one cannot be read now, as nobody looks
/// there again.
pub(super) fn ends_of(dir: &Path, place: Place) -> CmdResult<Vec<Project>> {
    let mut out = Vec::new();
    for k in Store::at(dir, LaneId { place, k: 0 }).lanes()? {
        super::opening::check()?;
        let store = Store::at(dir, LaneId { place, k });
        let Some(index) = unless_broken(store.read_index())?.flatten() else {
            continue;
        };
        let mut ends = index.unread.clone();
        if k == 0 || unless_broken(store.saved_step())?.flatten() != Some(index.cursor) {
            ends.push(index.cursor);
        }
        for n in ends {
            out.extend(unless_broken(store.read_state(n))?);
        }
    }
    Ok(out)
}

/// What was read; none for a file that is broken or gone, an error for one there that cannot be
/// read now.
pub(super) fn unless_broken<T>(read: CmdResult<T>) -> CmdResult<Option<T>> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.io_kind.is_some_and(|k| !fs::none_there(k)) => Err(e),
        Err(_) => Ok(None),
    }
}

/// The files the PC at `place` renamed since it saved the song, for each of its histories.
pub(super) fn renamed(dir: &Path, place: Place) -> CmdResult<Vec<Renames>> {
    let read = Reader(Instant::now() + ALL);
    let mut out = Vec::new();
    for (store, index) in read.histories(dir, place)? {
        if let Some(saved) = read.saved_step(&store)? {
            out.push(renames::since_saved(&index, saved));
        }
    }
    Ok(out)
}

/// When `saved`, which `project.json` holds, was saved, to be shown. The newest save in the list
/// may be one that has not come: it is the one that holds `saved`. Without it the file's own time
/// says it, or the manifest's.
pub(super) fn saved_at(
    dir: &Path,
    from: &Mark,
    saved: &Project,
    manifest_ms: u64,
) -> CmdResult<u64> {
    let read = Reader(Instant::now() + EACH);
    let at = dir.to_path_buf();
    let others = read.get(move || Store::places(&at))?;
    let others = others.into_iter().flatten().filter(|&x| x != from.place());
    for place in [from.place()].into_iter().chain(others) {
        if let Some(at) = read.save_of(dir, place, saved)? {
            return Ok(at);
        }
    }
    let store = Store::new(dir);
    let file = || {
        let made = store.project_stamp().ok()??.modified?;
        let since = made.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    };
    Ok(file().unwrap_or(manifest_ms))
}

// ---- the song handed over the network --------------------------------------------

fn received_path(dir: &Path, pc: PcId) -> std::path::PathBuf {
    dir.join(pc.folder()).join(RECEIVED)
}

/// Keeps the song the PC of `opening` handed to `pc`, until `pc` has opened it: giving up
/// meanwhile loses nothing. What is saved now, here and where it comes from, is kept with it: a
/// save made since is of neither ([`Received::onward`]).
pub fn keep_received(dir: &Path, pc: PcId, opening: &str, left: &Left) -> CmdResult<()> {
    let bytes = serde_json::to_vec(&json!({
        "format_version": FORMAT_VERSION,
        "opening": opening,
        "at_ms": left.at_ms,
        "aside": left.aside,
        "saved_here": Store::new(dir).project_hash().ok().flatten(),
        "saved_there": left.base,
        "project": left.song,
    }))
    .map_err(|e| CmdError::io(e.to_string()))?;
    write_inside(dir, &received_path(dir, pc), &bytes)
}

/// A song handed over that waits to be opened.
pub(super) struct Received {
    found: Found,
    /// The files `project.json` was as the song came: the one here, and the one the song goes on
    /// from.
    saves: [Option<String>; 2],
}

impl Received {
    pub(super) fn aside(&self) -> Option<&String> {
        self.found.aside.as_ref()
    }

    /// Where the song goes on from when `project.json` holds `saved`, and is the file of
    /// `saved_hash`.
    ///
    /// The network is faster than the service, so `project.json` is as a rule still the one that
    /// was here, and the one the song goes on from comes later: the song handed over is ahead of
    /// both. Any other was saved by somebody who may have opened the song since. As with a history
    /// that does not hold what is saved, nothing says which is the later: what was saved is gone
    /// on from, and the song handed over is a draft.
    pub(super) fn onward(self, saved: &Project, saved_hash: &str) -> Onward {
        let same = alike(&self.found.song, saved);
        if same || self.saves.iter().flatten().any(|h| h == saved_hash) {
            return Onward {
                next: (!same).then_some(self.found),
                whole: true,
                ..Onward::default()
            };
        }
        Onward {
            aside: vec![self.found.song],
            ..Onward::default()
        }
    }
}

/// The song `pc` was handed for `opening`. One for another opening is not this one's, and one
/// that is broken is none. An error when it cannot be read now.
pub(super) fn received(dir: &Path, pc: PcId, opening: &str) -> CmdResult<Option<Received>> {
    #[derive(Deserialize)]
    struct Head {
        opening: String,
        at_ms: u64,
        #[serde(default)]
        aside: Option<String>,
        #[serde(default)]
        saved_here: Option<String>,
        #[serde(default)]
        saved_there: Option<String>,
    }
    let read = fs::read(received_path(dir, pc)).map_err(CmdError::from);
    let Some(bytes) = unless_broken(read)? else {
        return Ok(None);
    };
    let head = serde_json::from_slice::<Head>(&bytes).ok();
    let Some(head) = head.filter(|h| h.opening == opening) else {
        return Ok(None);
    };
    let song = Store::parse_project(RECEIVED, &bytes).ok();
    Ok(song.map(|(song, _)| Received {
        found: Found {
            song,
            source: Source::Received,
            at_ms: head.at_ms,
            whole: true,
            aside: head.aside,
        },
        saves: [head.saved_here, head.saved_there],
    }))
}

/// Every song handed over the network that waits in `dir` to be opened, for each PC.
pub fn received_songs(dir: &Path) -> CmdResult<Vec<Project>> {
    let mut out = Vec::new();
    for pc in super::holder::pcs(dir)? {
        match fs::read(received_path(dir, pc)) {
            Ok(bytes) => out.push(Store::parse_project(RECEIVED, &bytes)?.0),
            Err(e) if fs::none_there(e.kind()) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(out)
}

pub(super) fn drop_received(dir: &Path, pc: PcId) {
    let _ = fs::remove_file(received_path(dir, pc));
}
