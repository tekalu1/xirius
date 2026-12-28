//! Files that do not come: read while a service has only listed them, with no network.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::*;
use crate::io_test::{Observation, observe};
use crate::session::opening::{OpenId, OpenJob, OpenRequest};
use crate::session::{RunOptions, Session, Source};
use crate::{Project, Registry};

fn pc(n: u8) -> Arc<Pc> {
    let id = PcId::parse(&format!("{n:012x}")).unwrap();
    Arc::new(Pc::new(id, format!("PC-{n}")))
}

fn add(s: &mut Session, name: &str) {
    s.run_value(
        "track.add.audio",
        json!({ "name": name }),
        &RunOptions::human(),
    )
    .unwrap();
}

/// Holds `op` on the files `which` says until dropped or let go, and counts those held.
struct Stuck {
    go: Arc<AtomicBool>,
    held: Arc<std::sync::atomic::AtomicUsize>,
    _hook: Observation,
}

impl Stuck {
    fn on(
        op: &'static str,
        dir: &Path,
        which: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Stuck {
        let go = Arc::new(AtomicBool::new(false));
        let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (freed, count, dir) = (go.clone(), held.clone(), dir.to_path_buf());
        let hook = observe(Arc::new(move |kind, path| {
            let Ok(rel) = path.strip_prefix(&dir) else {
                return Ok(());
            };
            if kind == op && which(&rel.to_string_lossy().replace('\\', "/")) {
                count.fetch_add(1, Ordering::SeqCst);
                while !freed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Ok(())
        }));
        Stuck {
            go,
            held,
            _hook: hook,
        }
    }

    fn wait(&self) {
        until(|| self.held.load(Ordering::SeqCst) > 0);
    }
}

impl Drop for Stuck {
    fn drop(&mut self) {
        self.go.store(true, Ordering::SeqCst);
    }
}

fn until(done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < end, "it did not come to it");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn mark_of(who: &Pc, turn: u64) -> Mark {
    Mark::opened(who, Place::Pc(who.id), turn)
}

/// A song PC 1 saved with the track "saved", with "not saved" added since.
fn song(dir: &Path) -> Session {
    let mut s = Session::new("Night Walk").on_pc(pc(1));
    add(&mut s, "saved");
    s.save_as(dir).unwrap();
    add(&mut s, "not saved");
    s
}

fn named(p: &Project, name: &str) -> bool {
    p.tracks.values().any(|t| t.name == name)
}

#[test]
fn a_mark_that_does_not_come_keeps_no_edit_and_no_save_waiting() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut s = song(&dir);
    for op in ["read", "metadata"] {
        let folder = pc(2).id.folder();
        let stuck = Stuck::on(op, &dir, move |f| f.starts_with(&folder));
        let mark = mark_of(&pc(2), 0);
        std::fs::create_dir_all(dir.join(pc(2).id.folder())).unwrap();
        std::fs::write(
            mark_path(&dir, pc(2).id),
            serde_json::to_vec(&mark).unwrap(),
        )
        .unwrap();
        stuck.wait();
        let began = Instant::now();
        add(&mut s, op);
        assert!(
            began.elapsed() < LOOK_LIMIT / 2,
            "an edit waits for nothing"
        );
        // The manifest, the song, the view and the versions each ask: together they wait for
        // the look that hangs no longer than one would.
        s.save().unwrap();
        s.step_aside().unwrap();
        assert!(
            began.elapsed() < LOOK_LIMIT * 4,
            "{op}: {:?}",
            began.elapsed()
        );
        drop(stuck);
        std::fs::remove_file(mark_path(&dir, pc(2).id)).unwrap();
        until(|| s.taken().is_none());
    }
    // It comes at last, with a turn that takes the song.
    let mark = mark_of(&pc(2), 9);
    std::fs::write(
        mark_path(&dir, pc(2).id),
        serde_json::to_vec(&mark).unwrap(),
    )
    .unwrap();
    until(|| s.taken().is_some());
    assert!(s.save().is_err());
}

#[test]
fn a_mark_that_does_not_come_hides_no_other() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let s = song(&dir);
    let folder = pc(2).id.folder();
    let stuck = Stuck::on("read", &dir, move |f| f.starts_with(&folder));
    for (n, turn) in [(2, 1), (3, 9)] {
        std::fs::create_dir_all(dir.join(pc(n).id.folder())).unwrap();
        let mark = mark_of(&pc(n), turn);
        std::fs::write(
            mark_path(&dir, pc(n).id),
            serde_json::to_vec(&mark).unwrap(),
        )
        .unwrap();
    }
    stuck.wait();
    until(|| s.taken().is_some());
    assert_eq!(s.taken().unwrap().pc, pc(3).id);
}

#[test]
fn a_state_that_does_not_come_gives_way_to_the_one_before() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut s = song(&dir);
    add(&mut s, "last");
    let opening = s.opening().unwrap().to_string();
    let last = format!("history/{}.json", s.cursor());
    s.simulate_crash();
    let _stuck = Stuck::on("read", &dir, move |f| f == last);
    let a = Session::open_as(&dir, Arc::new(Registry::standard()), pc(2), Some(&opening)).unwrap();
    assert!(named(a.project(), "not saved") && !named(a.project(), "last"));
    assert_eq!(a.arrival().unwrap().source, Source::History);
}

#[test]
fn giving_up_is_answered_while_what_it_reads_does_not_come() {
    let id = OpenId {
        job: 1,
        generation: 1,
    };
    // The marks, and the state the song goes on from.
    for which in ["pc-000000000001/", "history/"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("song");
        let s = song(&dir);
        let opening = s.opening().unwrap().to_string();
        s.simulate_crash();
        let stuck = Stuck::on("read", &dir, move |f| f.starts_with(which));
        let request = OpenRequest::TakeOver {
            path: dir.clone(),
            opening,
        };
        let job = OpenJob::start(Session::new("here").on_pc(pc(2)), request, id)
            .unwrap_or_else(|e| panic!("{}", e.error));
        stuck.wait();
        let began = Instant::now();
        assert!(job.cancel());
        until(|| job.try_finish().is_ok());
        assert!(began.elapsed() < Duration::from_secs(3), "{which}");
        assert!(!dir.join(pc(2).id.folder()).join(MARK).exists());
    }
}

#[test]
fn an_id_is_made_once_and_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("made");
    let ids: Vec<_> = std::thread::scope(|s| {
        let runs: Vec<_> = (0..8).map(|_| s.spawn(|| kept_id(&dir).unwrap())).collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    assert_eq!(kept_id(&dir), Some(ids[0]));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    // One cut short is made anew.
    std::fs::write(dir.join("pc-id"), "4f1c").unwrap();
    let new = kept_id(&dir).unwrap();
    assert_eq!(kept_id(&dir), Some(new));
}
