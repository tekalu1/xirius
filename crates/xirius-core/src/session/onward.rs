//! Where a song another PC had goes on from (PRJ-036): what it handed over, or as far as its
//! history came.
//!
//! The other PC's files come late, out of order and in part, and some are only brought when they
//! are read. Each is read on a thread of its own for so long at most, and one that does not come
//! gives way to the next: the song handed over the network, the last state of the history, the
//! ones before it, the newest draft, and `project.json` itself. A person who gives up opening
//! the song waits for none of them.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::holder::{Apart, Mark, Opened, PcId, song_hash};
use super::opening::io as fs;
use super::renames::{self, Renames};
use super::{DRAFT_NAME, SAVE_NAME};
use crate::error::{CmdError, CmdResult};
use crate::model::Project;
use crate::store::{
    FORMAT_VERSION, HistoryIndex, LaneId, Place, Store, VersionInfo, VersionKind, atomic_write,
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

/// [`plain`], without the plugins' own states and values too, which are written into a state of
/// the history after it was made. A built-in device has none of its own: its values are edits.
fn bare(p: &Project) -> Project {
    let mut p = plain(p);
    p.ara = Default::default();
    let own = |x: &crate::model::Plugin| {
        x.format != "builtin" && (x.state.is_some() || !x.params.is_empty())
    };
    for t in p.tracks.values_mut() {
        if t.inserts.iter().any(own) {
            let inserts = &mut std::sync::Arc::make_mut(t).inserts;
            for x in inserts.iter_mut().filter(|x| own(x)) {
                x.state = None;
                x.params.clear();
            }
        }
    }
    p
}

/// Would a person take the two for the same song?
pub(super) fn alike(a: &Project, b: &Project) -> bool {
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

    fn index(&self, store: &Store) -> CmdResult<Option<HistoryIndex>> {
        let store = store.clone();
        Ok(self.get(move || store.read_index())?.flatten())
    }

    /// The histories at `place` that can be read, each with its index.
    fn histories(&self, dir: &Path, place: Place) -> CmdResult<Vec<(Store, HistoryIndex)>> {
        let first = Store::at(dir, LaneId { place, k: 0 });
        let of = first.clone();
        // The first PC's own is there even when the list of the others does not come.
        let lanes = self.get(move || Ok(of.lanes()))?.unwrap_or_else(|| vec![0]);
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
        Ok(self.get(move || Ok(store.saved_step()))?.flatten())
    }

    /// Whether a history ends at what was not saved. The first lane's end is asked about in any
    /// case: its step is in a file every PC writes.
    fn may_be_unsaved(&self, store: &Store, index: &HistoryIndex) -> CmdResult<bool> {
        Ok(store.lane_id().k == 0 || self.saved_step(store)? != Some(index.cursor))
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

/// Where the song goes on from after `from`, whose `project.json` is `saved`.
pub(super) fn find(dir: &Path, from: &Mark, saved: &Project) -> CmdResult<Onward> {
    if from.state == Opened::Closed {
        // It closed the song as a person does: what was saved is the song (PRJ-032).
        return Ok(Onward {
            whole: true,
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
        if let Some((song, source)) = exactly(&read, &first, &last.sha256)? {
            return Ok(Onward {
                next: Some(Found {
                    song,
                    source,
                    at_ms: last.at_ms,
                    whole: true,
                }),
                ..Onward::default()
            });
        }
    }
    // Each process of that PC has a history of its own. The song goes on from the one edited last
    // of those that went on from what is saved: one PC's clock made all their times.
    let mut ahead: Vec<Found> = Vec::new();
    let mut aside = Vec::new();
    let mut told = false;
    for (store, index) in read.histories(dir, from.place())? {
        if !read.may_be_unsaved(&store, &index)? {
            continue;
        }
        for n in (index.first..=index.cursor).rev() {
            let Some(song) = read.state(&store, n)? else {
                continue;
            };
            told = true;
            if alike(&song, saved) {
                // It ends at what was saved.
            } else if passed(&read, &store, &index, n, &song, saved)? {
                ahead.push(Found {
                    song,
                    source: Source::History,
                    at_ms: made_at(&index, n, from.at_ms),
                    whole: false,
                });
            } else {
                aside.push(song);
            }
            break;
        }
    }
    if told {
        // The first of those edited at one time stays: the lanes are in order.
        ahead.sort_by_key(|f| std::cmp::Reverse(f.at_ms));
        let mut ahead = ahead.into_iter();
        let next = ahead.next();
        aside.extend(ahead.map(|f| f.song));
        return Ok(Onward {
            next,
            aside,
            whole: false,
        });
    }
    // The versions are in the order they were made, so a save after a draft is the later.
    for v in read.versions(&first)?.iter().rev() {
        if v.kind == VersionKind::Named && v.name == SAVE_NAME {
            break;
        }
        if v.kind != VersionKind::Auto || v.name != DRAFT_NAME {
            continue;
        }
        if let Some(song) = read.version(&first, v)? {
            return Ok(Onward {
                next: (!alike(&song, saved)).then_some(Found {
                    song,
                    source: Source::Draft,
                    at_ms: v.created_ms,
                    whole: false,
                }),
                ..Onward::default()
            });
        }
    }
    Ok(Onward::default())
}

/// The state whose hash is `sha256`, where the PC that left it may have it: at the end of a
/// history (another of its processes may have had the first lane) or in a draft.
fn exactly(read: &Reader, first: &Store, sha256: &str) -> CmdResult<Option<(Project, Source)>> {
    let is = |p: &Project| song_hash(p) == sha256;
    for (lane, index) in read.histories(&first.dir, first.place)? {
        if let Some(p) = read.state(&lane, index.cursor)?
            && is(&p)
        {
            return Ok(Some((p, Source::History)));
        }
    }
    for v in read.versions(first)?.iter().rev().take(3) {
        if let Some(p) = read.version(first, v)?
            && is(&p)
        {
            return Ok(Some((p, Source::Draft)));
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
    let step = read
        .saved_step(store)?
        .filter(|n| (index.first..=last).contains(n));
    let before = (index.first..at).rev().take(COMPARED);
    for n in step.into_iter().chain(before) {
        if n != at
            && let Some(p) = read.state(store, n)?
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
/// It is not when it was edited after this PC saved that (times of one clock), nor when it began
/// where the first lane's was, which is not older itself. One whose saved step has fallen off it
/// cannot tell.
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
    let Some(step) = read
        .saved_step(store)?
        .filter(|n| (index.first..=last).contains(n))
    else {
        return Ok(false);
    };
    if holds(&read, store, index, step, saved)? {
        return Ok(false);
    }
    let versions = read.versions(store)?;
    let save = versions
        .iter()
        .rfind(|v| v.kind == VersionKind::Named && v.name == SAVE_NAME);
    if let Some(v) = save
        && made_at(index, index.cursor, 0) > v.created_ms
        && read.version(store, v)?.is_some_and(|p| alike(&p, saved))
    {
        return Ok(false);
    }
    if store.lane_id().k != 0 {
        let place = store.lane_id().place;
        let first = Store::at(&store.dir, LaneId { place, k: 0 });
        if let Some(began) = read.state(store, step)?
            && let Some(index) = read.index(&first)?
            && let Some(end) = read.state(&first, index.cursor)?
            && holds(&read, &first, &index, index.cursor, &began)?
        {
            return behind(&first, &index, &end, saved);
        }
    }
    Ok(true)
}

/// Is `p` a state of the history, `likely` or one of the last?
fn holds(
    read: &Reader,
    store: &Store,
    index: &HistoryIndex,
    likely: u64,
    p: &Project,
) -> CmdResult<bool> {
    // What an analysis of the sound adds to a state later is no edit.
    let heard = |p: &Project| {
        let mut p = plain(p);
        p.ara = Default::default();
        p
    };
    let p = heard(p);
    let last = index.first + index.steps.len() as u64;
    let states = (index.first..=last).rev().take(COMPARED);
    for n in std::iter::once(likely).chain(states) {
        if read.state(store, n)?.is_some_and(|q| heard(&q) == p) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where the histories at `place` end, as far as they can be read and were not saved.
pub(super) fn ends_of(dir: &Path, place: Place) -> CmdResult<Vec<Project>> {
    let read = Reader(Instant::now() + ALL);
    let mut out = Vec::new();
    for (store, index) in read.histories(dir, place)? {
        if read.may_be_unsaved(&store, &index)? {
            out.extend(read.state(&store, index.cursor)?);
        }
    }
    Ok(out)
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

/// When the song `from` had was last saved, to be shown.
pub(super) fn saved_at(dir: &Path, from: &Mark, manifest_ms: u64) -> CmdResult<u64> {
    let read = Reader(Instant::now() + EACH);
    let store = Store::at(
        dir,
        LaneId {
            place: from.place(),
            k: 0,
        },
    );
    Ok(read
        .versions(&store)?
        .iter()
        .rev()
        .find(|v| v.kind == VersionKind::Named && v.name == SAVE_NAME)
        .map_or(manifest_ms, |v| v.created_ms))
}

// ---- the song handed over the network --------------------------------------------

fn received_path(dir: &Path, pc: PcId) -> std::path::PathBuf {
    dir.join(pc.folder()).join(RECEIVED)
}

/// Keeps the song the PC of `opening` handed to `pc`, until `pc` has opened it: giving up
/// meanwhile loses nothing. `at_ms` is when its last edit was made.
pub fn keep_received(
    dir: &Path,
    pc: PcId,
    opening: &str,
    at_ms: u64,
    song: &Project,
) -> CmdResult<()> {
    let bytes = serde_json::to_vec(&json!({
        "format_version": FORMAT_VERSION,
        "opening": opening,
        "at_ms": at_ms,
        "project": song,
    }))
    .map_err(|e| CmdError::io(e.to_string()))?;
    atomic_write(&received_path(dir, pc), &bytes)
}

/// The song `pc` was handed for `opening`. One for another opening is not this one's.
pub(super) fn received(dir: &Path, pc: PcId, opening: &str) -> Option<Found> {
    #[derive(Deserialize)]
    struct Head {
        opening: String,
        at_ms: u64,
    }
    let bytes = fs::read(received_path(dir, pc)).ok()?;
    let head: Head = serde_json::from_slice(&bytes).ok()?;
    if head.opening != opening {
        return None;
    }
    let (song, _) = Store::parse_project(RECEIVED, &bytes).ok()?;
    Some(Found {
        song,
        source: Source::Received,
        at_ms: head.at_ms,
        whole: true,
    })
}

/// Every song handed over the network that waits in `dir` to be opened, for each PC.
pub fn received_songs(dir: &Path) -> CmdResult<Vec<Project>> {
    let mut out = Vec::new();
    for pc in super::holder::pcs(dir)? {
        match fs::read(received_path(dir, pc)) {
            Ok(bytes) => out.push(Store::parse_project(RECEIVED, &bytes)?.0),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(out)
}

pub(super) fn drop_received(dir: &Path, pc: PcId) {
    let _ = fs::remove_file(received_path(dir, pc));
}
