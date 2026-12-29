//! Two and three PCs at one song through a service that brings each file when it likes
//! (PRJ-036): late, in any order, in part, and not at all while a PC sleeps. People edit, save,
//! close, take the song over with and without a connection, and go down, as a seed has it.
//!
//! `XIRIUS_SYNC_SEEDS=0..5000` runs those seeds, with a second process (an AI's) on each PC when
//! `XIRIUS_SYNC_TWO` is set, on three PCs with `XIRIUS_SYNC_THREE`, and with files that cannot be
//! read or asked for now and then with `XIRIUS_SYNC_HARD`; the failing ones are told by number.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::session::holder::{Mark, Marks, Opened};
use xirius_core::session::{Leaving, RunOptions, Session, Source, keep_received};
use xirius_core::store::{Place, Store};
use xirius_core::{ErrorCode, Project, Registry};

use crate::cloud::{files, pc};

/// Seeds that found something once: these, that on a busy PC the end came before the marks were
/// read (a look gives up after a second), when two PCs may both still have the song.
const FOUND: [u64; 6] = [1758, 1769, 2411, 2412, 2418, 2433];
/// The same with two processes on a PC: the one left behind took in what another PC saved, which was
/// no longer its to write, and never let the song go.
const FOUND_TWO: [u64; 1] = [3084];
/// The same of three PCs whose reads fail at times: a song recovered beside a save was handed over
/// without what was saved, and a draft was gone on from that did not hold what this PC saved. From
/// 3348 on: a state of the history that is of another time than its list, one the song went back
/// from, and an edit that took the number of the step saved. In 3719 a PC that could not read its
/// own mark moved out of the top of the folder without what it had left there.
const FOUND_HARD: [u64; 10] = [3036, 3070, 3348, 3428, 3486, 3487, 3569, 3593, 3695, 3719];
/// The same with two processes on a PC: a save whose version was not written was counted as done,
/// and a process that could not read its PC's mark once wrote where the other one does not. In 3314
/// the second process opens a song handed over that does not hold what is saved ([`World::over`]). In
/// 3969 one that could not read where its lane ended left without it, in no version.
const FOUND_HARD_TWO: [u64; 6] = [3024, 3027, 3029, 3042, 3314, 3969];
/// The seeds of an ordinary run.
const SEEDS: u64 = 8;
const STEPS: usize = 90;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// What a world has besides its seed.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Kind {
    /// A second process on each PC.
    two: bool,
    /// Three PCs whatever the seed says.
    three: bool,
    /// Files that are there cannot be read or asked for now and then.
    hard: bool,
}

/// Files a service or a drive holds back for a moment: one in some, another at each step.
struct Faults {
    #[cfg(feature = "test-io")]
    seed: u64,
    #[cfg(feature = "test-io")]
    root: PathBuf,
    step: AtomicU64,
    on: AtomicBool,
    met: AtomicU64,
}

/// While this is kept the files are held back.
struct Held<'a>(Option<&'a Faults>);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Some(f) = self.0 {
            f.on.store(false, Ordering::SeqCst);
        }
    }
}

impl Faults {
    fn while_on(faults: &Option<Arc<Faults>>) -> Held<'_> {
        if let Some(f) = faults {
            f.on.store(true, Ordering::SeqCst);
        }
        Held(faults.as_deref())
    }

    #[cfg(feature = "test-io")]
    fn meet(&self, op: &str, path: &Path) -> std::io::Result<()> {
        use std::hash::{Hash, Hasher};
        if !self.on.load(Ordering::SeqCst) || !matches!(op, "read" | "metadata" | "read_dir") {
            return Ok(());
        }
        let Ok(file) = path.strip_prefix(&self.root) else {
            return Ok(());
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.seed, self.step.load(Ordering::SeqCst), file).hash(&mut h);
        if h.finish().is_multiple_of(20) {
            self.met.fetch_add(1, Ordering::Relaxed);
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

type Bytes = Option<Arc<Vec<u8>>>;

/// The service: a revision of each file, and the one each PC has.
#[derive(Default)]
struct Service {
    files: BTreeMap<PathBuf, (u64, Bytes)>,
    known: Vec<BTreeMap<PathBuf, (u64, Bytes)>>,
    conflicts: Vec<PathBuf>,
}

/// One the service may bring in part first. A half `project.json` cannot be opened by any
/// Xirius, and the services put a file in its place whole.
fn may_be_cut(file: &Path) -> bool {
    file.components().count() > 1
}

impl Service {
    /// The files that differ between `side` and the service, one way or the other.
    fn waiting(&self, side: usize, dir: &Path) -> Vec<PathBuf> {
        let here = files(dir);
        let known = &self.known[side];
        let changed = here
            .iter()
            .filter(|(p, b)| known.get(*p).and_then(|k| k.1.as_deref()) != Some(*b))
            .map(|(p, _)| p.clone());
        let gone = known
            .iter()
            .filter(|(p, k)| k.1.is_some() && !here.contains_key(*p))
            .map(|(p, _)| p.clone());
        let behind = self
            .files
            .iter()
            .filter(|(p, f)| known.get(*p).is_none_or(|k| k.0 < f.0))
            .map(|(p, _)| p.clone());
        changed
            .chain(gone)
            .chain(behind)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Takes one file up from `side`, or brings it down there; with `cut`, half of it first.
    fn carry(&mut self, side: usize, dir: &Path, file: &Path, cut: bool) {
        let path = dir.join(file);
        let here: Bytes = std::fs::read(&path).ok().map(Arc::new);
        let (known_rev, known) = self.known[side].get(file).cloned().unwrap_or_default();
        let (rev, there) = self.files.get(file).cloned().unwrap_or_default();
        let changed = here != known;
        if changed && known_rev == rev {
            self.files
                .insert(file.to_path_buf(), (rev + 1, here.clone()));
            self.known[side].insert(file.to_path_buf(), (rev + 1, here));
            return;
        }
        if changed && here.is_some() && here != there {
            self.conflicts.push(file.to_path_buf());
            let copy = format!(
                "{} (1).{}",
                file.file_stem().unwrap().to_string_lossy(),
                file.extension().unwrap_or_default().to_string_lossy()
            );
            if std::fs::rename(&path, path.with_file_name(copy)).is_err() {
                return;
            }
        }
        match &there {
            Some(bytes) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let half = cut && may_be_cut(file) && bytes.len() > 1;
                let bytes = if half {
                    &bytes[..bytes.len() / 2]
                } else {
                    &bytes[..]
                };
                let tmp = path.with_extension("tmpservice");
                std::fs::write(&tmp, bytes).unwrap();
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return;
                }
                if half {
                    // Its revision is still to come; what is there is the service's own.
                    self.known[side].insert(
                        file.to_path_buf(),
                        (known_rev, Some(Arc::new(bytes.to_vec()))),
                    );
                    return;
                }
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        self.known[side].insert(file.to_path_buf(), (rev, there));
    }
}

struct Desk {
    dir: PathBuf,
    song: Option<Session>,
    /// Another process of the PC with the song open, as the AI's server.
    second: Option<Session>,
    asleep: bool,
}

struct World {
    seed: u64,
    random: Random,
    /// What the second processes do, when there are any.
    seconds: Option<Random>,
    desks: Vec<Desk>,
    service: Service,
    /// Every edit made, by its track's name.
    edits: Vec<String>,
    /// Every `project.json` a save wrote.
    saved: BTreeSet<Vec<u8>>,
    /// `project.json` as it was when each opening of the song was closed.
    closed: BTreeMap<String, Vec<u8>>,
    /// What was saved where a song handed over was opened that does not hold it: a PC saved the
    /// song before it saw that another had taken it. It stays a step, and a version of the PC that
    /// saved it. It is one of two:
    ///
    /// - Of a song that came over the network, what was saved here already when it came
    ///   ([`World::here`]). The one that got it cannot tell that from a save that is only older.
    /// - Of one found in the folder, what the PC that handed it over had as `project.json` before
    ///   it did ([`World::knew`]), and left for the save of another that does not hold it.
    ///
    /// A save made since, or one that PC never had, is under neither.
    over: BTreeSet<BTreeSet<String>>,
    /// What each PC had as `project.json` at any time.
    had: Vec<BTreeSet<BTreeSet<String>>>,
    /// [`World::had`] of the PC that handed the song over, as it did, by the opening it is of.
    knew: BTreeMap<String, BTreeSet<BTreeSet<String>>>,
    /// `project.json` where a song came over the network, by the opening it is of.
    here: BTreeMap<(usize, String), Vec<u8>>,
    log: Vec<String>,
    faults: Option<Arc<Faults>>,
    #[cfg(feature = "test-io")]
    _observed: Option<xirius_core::io_test::Observation>,
}

fn names(p: &Project) -> BTreeSet<String> {
    p.tracks.values().map(|t| t.name.clone()).collect()
}

/// The tracks of every state and version in the song's folder that can be read.
fn kept(dir: &Path) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for history in Store::histories(dir).unwrap() {
        let Ok(index) = history.read_index() else {
            continue;
        };
        for n in history.kept_states(index.as_ref()).unwrap() {
            if let Ok(p) = history.read_state(n) {
                all.extend(names(&p));
            }
        }
    }
    for place in Store::places(dir).unwrap() {
        // Each place's own list: what one PC sees of another's is a copy of it.
        let store = Store::at(dir, xirius_core::store::LaneId { place, k: 0 });
        for v in store.list_versions().unwrap_or_default() {
            if v.own_number().is_some()
                && let Ok(p) = store.read_listed_version(&v)
            {
                all.extend(names(&p));
            }
        }
    }
    all
}

impl World {
    /// Nobody undoes here: a song that does not hold what is saved in `dir` has gone back from it,
    /// unless a song handed over was opened over that ([`World::over`]).
    fn goes_on_from_saved(&self, dir: &Path, song: &Project) {
        let saved = names(&Store::new(dir).read_project().unwrap());
        let now = names(song);
        assert!(
            saved.is_subset(&now) || self.over.contains(&saved),
            "gone back from {saved:?} to {now:?}"
        );
    }

    /// Notes what is saved in `dir` when a song handed over was opened there that does not hold it.
    fn note_over(&mut self, i: usize, dir: &Path, song: &Session) {
        let Some(a) = song.arrival().filter(|a| a.whole) else {
            return;
        };
        let saved = names(&Store::new(dir).read_project().unwrap());
        if saved.is_subset(&names(song.project())) {
            return;
        }
        if a.source == Source::Received {
            let here = &self.here[&(i, a.from.opening.clone())];
            let now = std::fs::read(dir.join("project.json")).unwrap();
            assert!(now == *here, "a song handed over is over a save made since");
        } else {
            assert!(
                self.knew[&a.from.opening].contains(&saved),
                "a song found in the folder is over a save its PC did not have: {saved:?}"
            );
        }
        self.over.insert(saved);
    }

    fn new(root: &Path, seed: u64, kind: Kind) -> World {
        let mut random = Random(seed);
        let n = 2 + random.below(2);
        let n = if kind.three { 3 } else { n };
        let desks: Vec<Desk> = (0..n)
            .map(|i| Desk {
                dir: root.join(format!("{i}")).join("song"),
                song: None,
                second: None,
                asleep: false,
            })
            .collect();
        let mut first = Session::new("Night Walk").on_pc(pc(0));
        first.save_as(&desks[0].dir).unwrap();
        let faults = kind.hard.then(|| {
            Arc::new(Faults {
                #[cfg(feature = "test-io")]
                seed,
                #[cfg(feature = "test-io")]
                root: root.to_path_buf(),
                step: AtomicU64::new(0),
                on: AtomicBool::new(false),
                met: AtomicU64::new(0),
            })
        });
        let mut w = World {
            #[cfg(feature = "test-io")]
            _observed: faults.clone().map(|f| {
                xirius_core::io_test::observe(Arc::new(move |op: &str, path: &Path| {
                    f.meet(op, path)
                }))
            }),
            faults,
            seed,
            random,
            seconds: kind.two.then_some(Random(!seed)),
            service: Service {
                known: vec![BTreeMap::new(); n],
                ..Service::default()
            },
            desks,
            edits: Vec::new(),
            saved: BTreeSet::new(),
            closed: BTreeMap::new(),
            over: BTreeSet::new(),
            had: vec![BTreeSet::new(); n],
            knew: BTreeMap::new(),
            here: BTreeMap::new(),
            log: Vec::new(),
        };
        w.desks[0].song = Some(first);
        w.note_save(0);
        w.settle();
        for i in 0..n {
            w.note_had(i);
        }
        w
    }

    fn note(&mut self, text: String) {
        self.log.push(text);
    }

    fn note_save(&mut self, i: usize) {
        self.saved
            .insert(std::fs::read(self.desks[i].dir.join("project.json")).unwrap());
    }

    /// Notes what `i` has as `project.json` now ([`World::had`]).
    fn note_had(&mut self, i: usize) {
        if let Ok(p) = Store::new(&self.desks[i].dir).read_project() {
            self.had[i].insert(names(&p));
        }
    }

    /// [`World::note_save`] when a save wrote the song: one refused may have, when the mark of
    /// the PC that took it was seen only after.
    fn note_written(&mut self, i: usize, before: &[u8]) {
        if std::fs::read(self.desks[i].dir.join("project.json")).unwrap() != before {
            self.note_save(i);
        }
        self.note_had(i);
    }

    /// Brings everything everywhere.
    fn settle(&mut self) {
        for _ in 0..20 {
            let mut moved = false;
            for i in 0..self.desks.len() {
                for file in self.service.waiting(i, &self.desks[i].dir) {
                    moved = true;
                    self.service.carry(i, &self.desks[i].dir, &file, false);
                }
            }
            if !moved {
                return;
            }
        }
        panic!("the service does not come to rest");
    }

    fn edit(&mut self, i: usize, second: bool) {
        let name = format!("{i}-{}", self.edits.len());
        let d = &mut self.desks[i];
        let song = if second { &mut d.second } else { &mut d.song };
        let Some(s) = song else {
            return;
        };
        let held = Faults::while_on(&self.faults);
        s.run_value(
            "track.add.audio",
            json!({ "name": name }),
            &RunOptions::human(),
        )
        .unwrap();
        drop(held);
        self.edits.push(name.clone());
        let who = if second { "'s second" } else { "" };
        self.note(format!("{i}{who} edits {name}"));
    }

    /// `e` is one of those a person is told and tries again after.
    #[track_caller]
    fn told(&mut self, i: usize, e: &xirius_core::CmdError) {
        assert!(self.faults.is_some(), "{i} is refused: {}", e.message);
        self.note(format!("{i} is refused: {}", e.message));
    }

    /// `i` looks at the marks, as a window does every two seconds and the MCP server before a
    /// command.
    fn look(&mut self, i: usize) {
        let Some(s) = &mut self.desks[i].song else {
            return;
        };
        let held = Faults::while_on(&self.faults);
        let done = s.step_aside();
        drop(held);
        if let Err(e) = done {
            self.told(i, &e);
        } else if s.dir().is_none() {
            self.desks[i].song = None;
            self.note(format!("{i} lets the song go"));
        }
    }

    /// Before each command of the second process, as the MCP server does.
    fn look_second(&mut self, i: usize) {
        let Some(s) = &mut self.desks[i].second else {
            return;
        };
        let held = Faults::while_on(&self.faults);
        if let Err(e) = s.step_aside() {
            drop(held);
            self.told(i, &e);
        } else if s.dir().is_none() {
            drop(held);
            self.desks[i].second = None;
            self.note(format!("{i}'s second lets the song go"));
        } else if s.taken().is_none()
            && let Err(e) = s.catch_up_with_disk()
        {
            drop(held);
            if e.code != ErrorCode::Conflict {
                self.told(i, &e);
            }
        }
    }

    fn step_second(&mut self, i: usize, what: usize) {
        if self.desks[i].asleep {
            return;
        }
        let before = std::fs::read(self.desks[i].dir.join("project.json")).unwrap();
        if self.desks[i].second.is_none() {
            if what < 4 {
                let dir = self.desks[i].dir.clone();
                let held = Faults::while_on(&self.faults);
                let opened =
                    Session::open_as(&dir, Arc::new(Registry::standard()), pc(i as u32), None);
                drop(held);
                match opened {
                    Ok(s) => {
                        self.note_over(i, &dir, &s);
                        self.desks[i].second = Some(s);
                        self.note(format!("{i}'s second opens"));
                    }
                    Err(e) if e.code == ErrorCode::Conflict => {}
                    Err(e) => self.told(i, &e),
                }
            }
            return;
        }
        match what {
            0..=6 => {
                self.look_second(i);
                self.edit(i, true);
            }
            7 | 8 => {
                self.look_second(i);
                let hard = self.faults.is_some();
                let held = Faults::while_on(&self.faults);
                let second = self.desks[i].second.as_mut();
                let saved = second.is_some_and(|s| save_over_none(s, hard));
                drop(held);
                if saved {
                    self.note(format!("{i}'s second saves"));
                }
                self.note_written(i, &before);
            }
            9 => self.look_second(i),
            10 => {
                let held = Faults::while_on(&self.faults);
                self.desks[i].second = None;
                drop(held);
                self.note_closed(i);
                self.note(format!("{i}'s second closes"));
            }
            _ => {
                self.desks[i].second.take().unwrap().simulate_crash();
                self.note(format!("{i}'s second goes down"));
            }
        }
    }

    /// The song goes on from what was said of it: one that was closed says when what it saved
    /// last is not there, and one gone on from its history had no draft further on.
    fn check_arrival(&self, dir: &Path, before: &Marks, me: usize, song: &Session) {
        // What the other PC did not say is all of it goes on from what is saved here.
        if song.arrival().is_some_and(|a| !a.whole) {
            self.goes_on_from_saved(dir, song.project());
        }
        if self.faults.is_some() {
            return;
        }
        let Some(from) = before.elsewhere(pc(me as u32).id) else {
            assert!(song.arrival().is_none());
            return;
        };
        let here = std::fs::read(dir.join("project.json")).unwrap();
        if from.state == Opened::Closed {
            if let Some(at_close) = self.closed.get(&from.opening) {
                let missing = from.left.is_none() || *at_close != here;
                assert_eq!(song.arrival().is_some_and(|a| !a.whole), missing);
            }
            return;
        }
        let source = song.arrival().unwrap().source;
        let first = Store::at(
            dir,
            xirius_core::store::LaneId {
                place: from.place(),
                k: 0,
            },
        );
        let whole = |h: &Store| {
            h.read_index().is_ok_and(|x| {
                x.is_none_or(|x| {
                    (x.first..=x.first + x.steps.len() as u64).all(|n| h.read_state(n).is_ok())
                })
            })
        };
        if source != Source::History || !Store::histories(dir).unwrap().iter().all(whole) {
            return;
        }
        let all = first.own_versions().unwrap_or_default();
        let after = all.iter().rev().take_while(|v| v.name != "保存");
        let draft = after
            .filter(|v| v.name == "下書き" && !v.left && v.own_number() >= from.first_version)
            .find_map(|v| first.read_listed_version(v).ok());
        // Nobody undoes here: a song holds all it held before.
        if let Some(d) = draft
            && self.seconds.is_none()
        {
            assert!(names(&d).is_subset(&names(song.project())));
        }
    }

    fn note_closed(&mut self, i: usize) {
        let marks = Marks::read(&self.desks[i].dir).unwrap();
        if let Some(m) = marks.of(pc(i as u32).id)
            && m.state == Opened::Closed
        {
            let now = std::fs::read(self.desks[i].dir.join("project.json")).unwrap();
            self.closed.entry(m.opening.clone()).or_insert(now);
        }
    }

    fn open(&mut self, i: usize) {
        let dir = self.desks[i].dir.clone();
        let before = marks(&dir);
        let faults = self.faults.clone();
        let open = |agreed: Option<&str>| {
            let _held = Faults::while_on(&faults);
            Session::open_as(&dir, Arc::new(Registry::standard()), pc(i as u32), agreed)
        };
        let mut song = match open(None) {
            Ok(s) => s,
            Err(e) if e.code != ErrorCode::Conflict => return self.told(i, &e),
            Err(e) => {
                if self.random.one_in(3) {
                    self.note(format!("{i} is told: {}", e.message));
                    return;
                }
                let marks = marks(&dir);
                let Some(from) = marks.elsewhere(pc(i as u32).id).cloned() else {
                    // This PC's own mark could not be read when it was refused.
                    return self.told(i, &e);
                };
                if from.state != Opened::Open {
                    // The last mark could not be read when it was refused for an older one.
                    return self.told(i, &e);
                }
                let other = (0..self.desks.len())
                    .find(|&j| pc(j as u32).id == from.pc)
                    .unwrap();
                // Reached only when both are awake and it still has that opening.
                let reached = !self.desks[other].asleep && self.random.one_in(2);
                let mut handed = None;
                if reached
                    && let Some(s) = &mut self.desks[other].song
                    && s.opening() == Some(&from.opening)
                {
                    let held = Faults::while_on(&faults);
                    let left = match s.leave(Leaving::Asked) {
                        Ok(left) => left,
                        Err(e) => return self.told(other, &e),
                    };
                    drop(held);
                    self.note_had(other);
                    self.knew
                        .insert(from.opening.clone(), self.had[other].clone());
                    // As its own process may have saved it since.
                    self.goes_on_from_saved(&self.desks[other].dir, &left.song);
                    keep_received(&dir, pc(i as u32).id, &from.opening, &left).unwrap();
                    let here = std::fs::read(dir.join("project.json")).unwrap();
                    self.here.insert((i, from.opening.clone()), here);
                    handed = Some(names(&left.song));
                    self.desks[other].song = None;
                    self.note(format!("{other} hands the song to {i}"));
                    if self.random.one_in(4) {
                        self.note(format!("{i} gives up"));
                        return;
                    }
                }
                let s = match open(Some(&from.opening)) {
                    Ok(s) => s,
                    Err(e) => return self.told(i, &e),
                };
                if let Some(handed) = handed
                    && (faults.is_none() || s.arrival().is_some_and(|a| a.whole))
                {
                    assert_eq!(names(s.project()), handed);
                    assert!(s.arrival().unwrap().whole);
                }
                s
            }
        };
        self.note_over(i, &dir, &song);
        // One that goes on from this PC's own history may be ahead of what is saved or, once
        // recovered, beside it.
        if song.recovery().is_none() {
            self.check_arrival(&dir, &before, i, &song);
        }
        // As a person opens it.
        if song.arrival().is_none()
            && let Err(e) = song.start_from_saved()
        {
            // The mark of a PC that has it could not be read as it was opened, and can be now.
            let held = Faults::while_on(&self.faults);
            drop(song);
            drop(held);
            return self.told(i, &e);
        }
        let from = song.arrival().map(|a| (a.from.name.clone(), a.source));
        if let Some(a) = song.arrival().filter(|a| a.from.state == Opened::Handed) {
            let how = if a.whole { "whole" } else { "told" };
            self.note(format!("handed-over {:?} {how}", a.source));
        }
        self.note(format!(
            "{i} opens, turn {:?}, from {from:?}, recovery {}",
            song.opening().and_then(|o| Marks::read(&dir)
                .unwrap()
                .read
                .iter()
                .find(|m| m.opening == o)
                .map(|m| m.turn)),
            song.recovery().is_some()
        ));
        song.auto_interval_ms = 0;
        self.desks[i].song = Some(song);
    }

    fn step(&mut self) {
        if let Some(f) = &self.faults {
            f.step.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(r) = &mut self.seconds {
            let (i, what) = (r.below(self.desks.len()), r.below(12));
            self.step_second(i, what);
        }
        let i = self.random.below(self.desks.len());
        // The service, a few files at a time.
        if self.random.one_in(2) {
            for _ in 0..1 + self.random.below(12) {
                let i = self.random.below(self.desks.len());
                if self.desks[i].asleep {
                    continue;
                }
                let waiting = self.service.waiting(i, &self.desks[i].dir);
                if waiting.is_empty() {
                    continue;
                }
                let file = &waiting[self.random.below(waiting.len())];
                let cut = self.random.one_in(6);
                self.service.carry(i, &self.desks[i].dir, file, cut);
                self.note_had(i);
                let line = format!(
                    "service {i} {}{}",
                    file.display(),
                    if cut { " cut" } else { "" }
                );
                self.note(line);
            }
        }
        if self.desks[i].asleep {
            if self.random.one_in(4) {
                self.desks[i].asleep = false;
                self.note(format!("{i} wakes"));
            }
            return;
        }
        if self.desks[i].song.is_none() {
            if self.random.one_in(2) {
                self.open(i);
            }
            return;
        }
        let before = std::fs::read(self.desks[i].dir.join("project.json")).unwrap();
        match self.random.below(14) {
            0..=5 => self.edit(i, false),
            6 | 7 => {
                let hard = self.faults.is_some();
                let held = Faults::while_on(&self.faults);
                let s = self.desks[i].song.as_mut().unwrap();
                let done = if self.seconds.is_some() {
                    save_over_none(s, hard)
                } else {
                    save(s, hard)
                };
                drop(held);
                let how = if done { "saves" } else { "may not save" };
                self.note(format!("{i} {how}"));
                self.note_written(i, &before);
            }
            8 => {
                let held = Faults::while_on(&self.faults);
                let s = self.desks[i].song.as_mut().unwrap();
                let done = s.autosave_if_due(u64::MAX / 2);
                drop(held);
                match done {
                    Ok(_) => self.note(format!("{i} drafts")),
                    Err(e) => self.told(i, &e),
                }
            }
            9 | 10 => self.look(i),
            11 => {
                let held = Faults::while_on(&self.faults);
                self.desks[i].song = None;
                drop(held);
                self.note_closed(i);
                self.note(format!("{i} closes"));
            }
            12 => {
                self.desks[i].song.take().unwrap().simulate_crash();
                self.note(format!("{i} goes down"));
            }
            _ => {
                self.desks[i].asleep = true;
                self.note(format!("{i} sleeps"));
            }
        }
    }

    /// What holds at every moment, however little has come.
    fn check(&self) {
        let own: Vec<_> = self
            .service
            .conflicts
            .iter()
            .filter(|p| p.components().count() > 1)
            .collect();
        assert!(own.is_empty(), "two PCs wrote one file: {own:?}");
        let mut all = BTreeSet::new();
        for d in &self.desks {
            all.extend(kept(&d.dir));
            let project = std::fs::read(d.dir.join("project.json")).unwrap();
            assert!(
                self.saved.contains(&project),
                "project.json is not one that was saved"
            );
        }
        let lost: Vec<_> = self.edits.iter().filter(|e| !all.contains(*e)).collect();
        assert!(lost.is_empty(), "lost: {lost:?}");
    }

    /// The service catches up and everybody looks: one PC at most has the song.
    fn finish(&mut self) {
        if let Some(f) = &self.faults {
            assert!(f.met.load(Ordering::Relaxed) > 0, "no file was held back");
        }
        for d in &mut self.desks {
            d.asleep = false;
        }
        // A look that takes too long goes by what was read before, and one may meet a file that
        // cannot be read, so it may take a few. The time alone does not end it: on a busy PC a
        // single look can take many seconds.
        let until = Instant::now() + Duration::from_secs(60);
        let mut looks = 0;
        let open = loop {
            self.settle();
            if let Some(f) = &self.faults {
                f.step.fetch_add(1, Ordering::SeqCst);
            }
            for i in 0..self.desks.len() {
                self.look(i);
                self.look_second(i);
            }
            self.settle();
            looks += 1;
            let open: Vec<_> = (0..self.desks.len())
                .filter(|&i| self.desks[i].song.is_some() || self.desks[i].second.is_some())
                .collect();
            let marks = Marks::read(&self.desks[0].dir).unwrap();
            let one = open.iter().all(|&i| {
                let m = marks.holder();
                m.is_some_and(|m| m.pc == pc(i as u32).id && m.state == Opened::Open)
            });
            if looks >= 3 && one || looks >= 30 && Instant::now() > until {
                break open;
            }
        };
        self.check();
        assert!(open.len() <= 1, "open on {open:?}");
        let holder = holder(&self.desks[0].dir);
        for i in open {
            assert_eq!(holder.pc, pc(i as u32).id);
            assert_eq!(holder.state, Opened::Open);
        }
        // Everything has come to every PC, in the places it was written to.
        for d in &self.desks {
            let all = kept(&d.dir);
            let lost: Vec<_> = self.edits.iter().filter(|e| !all.contains(*e)).collect();
            assert!(lost.is_empty(), "not come to {}: {lost:?}", d.dir.display());
            assert!(Store::places(&d.dir).unwrap().contains(&Place::Song));
        }
        self.seen_by_a_person();
    }

    /// Everybody opens the song once more and closes it, twice (what a crash left is a draft
    /// only once the song that came back is closed): every edit is then in the song that was
    /// saved or in the list of versions, where a person finds it.
    fn seen_by_a_person(&mut self) {
        for _ in 0..2 {
            for i in 0..self.desks.len() {
                for d in &mut self.desks {
                    d.song = None;
                    d.second = None;
                }
                self.settle();
                let dir = self.desks[i].dir.clone();
                let holder = holder(&dir);
                let agreed = (holder.state == Opened::Open).then_some(holder.opening);
                let mut s = Session::open_as(
                    &dir,
                    Arc::new(Registry::standard()),
                    pc(i as u32),
                    agreed.as_deref(),
                )
                .unwrap();
                if s.arrival().is_none() {
                    s.start_from_saved().unwrap();
                }
            }
        }
        self.settle();
        let store = Store::new(&self.desks[0].dir);
        let mut all = names(&store.read_project().unwrap());
        for v in store.list_versions().unwrap() {
            all.extend(names(&store.read_listed_version(&v).unwrap()));
        }
        let lost: Vec<_> = self.edits.iter().filter(|e| !all.contains(*e)).collect();
        assert!(lost.is_empty(), "in no version: {lost:?}");
    }
}

/// The marks in `dir`, each read here and now and not by [`Marks::read`]: on a busy PC that may give
/// up on one that is whole. Half of one is none, as there.
fn marks(dir: &Path) -> Marks {
    let until = Instant::now() + Duration::from_secs(60);
    let mut marks = Marks::default();
    for id in (0..3).map(|i| pc(i).id) {
        let path = dir.join(id.folder()).join("open.json");
        let bytes = loop {
            match std::fs::read(&path) {
                Ok(bytes) => break Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break None,
                Err(e) => assert!(Instant::now() < until, "{}: {e}", path.display()),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if let Some(bytes) = bytes {
            marks.pcs.push(id);
            marks.read.extend(serde_json::from_slice::<Mark>(&bytes));
        }
    }
    marks
}

/// The mark that holds the song in `dir`, where all of every mark has come.
fn holder(dir: &Path) -> Mark {
    let marks = marks(dir);
    assert_eq!(marks.read.len(), marks.pcs.len(), "a mark is broken");
    marks.holder().expect("a PC that opened the song").clone()
}

/// Saves the song unless another process has since: a person is asked then, and an AI refused.
fn save_over_none(s: &mut Session, hard: bool) -> bool {
    match s.disk_changed() {
        Ok(changed) => changed.is_none() && save(s, hard),
        Err(e) => {
            assert!(hard, "{}", e.message);
            false
        }
    }
}

fn save(s: &mut Session, hard: bool) -> bool {
    match s.save() {
        Ok(()) => true,
        Err(e) => {
            assert!(hard || e.code == ErrorCode::Conflict, "{}", e.message);
            false
        }
    }
}

/// How often each kind of thing happened, over all the seeds: a run in which nobody took the
/// song over would say nothing.
static HAPPENED: std::sync::Mutex<BTreeMap<String, usize>> = std::sync::Mutex::new(BTreeMap::new());

fn count(log: &[String]) {
    let mut all = HAPPENED.lock().unwrap();
    for line in log {
        let what: Vec<&str> = line
            .split([' ', ','])
            .filter(|w| !w.is_empty() && !w.contains(|c: char| c.is_ascii_digit()))
            .take(if line.contains(" opens") { 9 } else { 3 })
            .collect();
        let what = if line.starts_with("service") {
            line.rsplit(' ')
                .next()
                .filter(|w| *w == "cut")
                .map_or("service", |_| "service cut")
                .to_string()
        } else {
            what.join(" ")
        };
        *all.entry(what).or_default() += 1;
    }
}

fn run(seed: u64, kind: Kind) -> Result<(), String> {
    let tmp = tempfile::tempdir().unwrap();
    let world = std::sync::Mutex::new(World::new(tmp.path(), seed, kind));
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut w = world.lock().unwrap();
        for n in 0..STEPS {
            w.step();
            if n % 10 == 9 {
                w.check();
            }
        }
        w.finish();
    }));
    count(&world.lock().unwrap_or_else(|e| e.into_inner()).log);
    done.map_err(|e| {
        let w = world.lock().unwrap_or_else(|e| e.into_inner());
        let why = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(ToString::to_string))
            .unwrap_or_default();
        format!("seed {} {kind:?}: {why}\n  {}", w.seed, w.log.join("\n  "))
    })
}

#[test]
fn no_edit_is_lost_whatever_order_the_files_come_in() {
    let given = std::env::var("XIRIUS_SYNC_SEEDS").ok().map(|s| {
        let (a, b) = s.split_once("..").expect("a..b");
        a.parse::<u64>().unwrap()..b.parse::<u64>().unwrap()
    });
    let set = |name: &str| std::env::var_os(name).is_some();
    let seeds: Vec<(u64, Kind)> = match given {
        Some(range) => {
            let kind = Kind {
                two: set("XIRIUS_SYNC_TWO"),
                three: set("XIRIUS_SYNC_THREE"),
                hard: set("XIRIUS_SYNC_HARD"),
            };
            range.map(|seed| (seed, kind)).collect()
        }
        None => {
            let hard = |two| Kind {
                two,
                three: true,
                hard: cfg!(feature = "test-io"),
            };
            let found = FOUND.into_iter().map(|seed| (seed, Kind::default()));
            let two = Kind {
                two: true,
                ..Kind::default()
            };
            let found = found.chain(FOUND_TWO.into_iter().map(|seed| (seed, two)));
            let found = found.chain(FOUND_HARD.into_iter().map(|seed| (seed, hard(false))));
            let found = found.chain(FOUND_HARD_TWO.into_iter().map(|seed| (seed, hard(true))));
            let kinds = [(false, false), (true, false), (false, true), (true, true)];
            let kinds = kinds.into_iter().map(|(two, hard)| Kind {
                two,
                three: hard,
                hard: hard && cfg!(feature = "test-io"),
            });
            let ordinary = kinds.flat_map(|kind| (0..SEEDS).map(move |seed| (seed, kind)));
            found.chain(ordinary).collect()
        }
    };
    let next = AtomicU64::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(16));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(&(seed, kind)) =
                    seeds.get(next.fetch_add(1, Ordering::Relaxed) as usize)
                {
                    if let Err(e) = run(seed, kind) {
                        failed.lock().unwrap().push((seed, e));
                    }
                }
            });
        }
    });
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    eprintln!("{} seeds, {} failed", seeds.len(), failed.len());
    for (what, n) in HAPPENED.lock().unwrap().iter() {
        eprintln!("{n:6} {what}");
    }
    for (_, e) in &failed {
        eprintln!("{e}\n");
    }
    let numbers: Vec<_> = failed.iter().map(|f| f.0).collect();
    assert!(numbers.is_empty(), "failed seeds {numbers:?}");
}
