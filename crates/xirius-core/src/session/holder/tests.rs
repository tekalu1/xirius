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
    Mark::opened(who, Place::Pc(who.id), turn, None)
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
    // As the screen has it: how busy the disk is does not count.
    s.write_in_background(true);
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
        let took = began.elapsed();
        assert!(
            took < LOOK_LIMIT / 2,
            "an edit waits for nothing, but {op}: {took:?}"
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

/// Fails `op` on the files `which` says while it answers true.
fn failing(
    op: &'static str,
    dir: &Path,
    which: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Observation {
    let dir = dir.to_path_buf();
    observe(Arc::new(move |kind, path| {
        let Ok(rel) = path.strip_prefix(&dir) else {
            return Ok(());
        };
        if kind == op && which(&rel.to_string_lossy().replace('\\', "/")) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }))
}

fn open(dir: &Path, who: u8, agreed: Option<&str>) -> CmdResult<Session> {
    Session::open_as(dir, Arc::new(Registry::standard()), pc(who), agreed)
}

#[test]
fn a_song_is_not_opened_while_the_pcs_that_have_it_cannot_be_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let s = song(&dir);
    let opening = s.opening().unwrap().to_string();
    s.simulate_crash();
    let before = std::fs::read(dir.join("history/index.json")).unwrap();
    // Refused all along: taken for a song nobody has, it would be recovered here.
    let fault = failing("read_dir", &dir, |f| f.is_empty());
    let e = open(&dir, 2, Some(&opening)).err().expect("not opened");
    assert_eq!(e.code, crate::ErrorCode::Io, "{}", e.message);
    assert!(!dir.join(pc(2).id.folder()).exists());
    assert_eq!(
        std::fs::read(dir.join("history/index.json")).unwrap(),
        before
    );
    drop(fault);
    // Refused for a moment.
    let times = std::sync::atomic::AtomicUsize::new(0);
    let _fault = failing("read_dir", &dir, move |f| {
        f.is_empty() && times.fetch_add(1, Ordering::SeqCst) < 3
    });
    let a = open(&dir, 2, Some(&opening)).unwrap();
    assert!(a.arrival().is_some() && a.recovery().is_none());
}

#[test]
fn a_list_of_the_pcs_that_is_slow_to_come_is_waited_for() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let _s = song(&dir);
    let stuck = Stuck::on("read_dir", &dir, |f| f.is_empty());
    std::thread::scope(|scope| {
        let read = scope.spawn(|| Marks::read(&dir).unwrap());
        std::thread::sleep(READ_LIMIT + Duration::from_millis(300));
        assert!(!read.is_finished());
        drop(stuck);
        assert_eq!(read.join().unwrap().holder().unwrap().pc, pc(1).id);
    });
}

#[test]
fn a_song_handed_over_the_network_is_not_asked_about_until_its_mark_comes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = song(&dir);
    let opening = b.opening().unwrap().to_string();
    let mark = dir.join(pc(1).id.folder()).join(MARK);
    let still_open = std::fs::read_to_string(&mark).unwrap();
    let asked = |me: u8| open_elsewhere(&dir, pc(me).id).unwrap().map(|m| m.pc);
    assert_eq!((asked(1), asked(2)), (None, Some(pc(1).id)));
    let left = b.leave(crate::session::Leaving::Asked).unwrap();
    assert_eq!(asked(2), None, "handed over");

    // Its mark as it was before, which is all a service has brought here so far.
    std::fs::write(&mark, &still_open).unwrap();
    assert_eq!(asked(2), Some(pc(1).id));
    crate::session::keep_received(&dir, pc(2).id, &opening, &left).unwrap();
    assert_eq!(asked(2), None, "the song is here");
    assert_eq!(asked(3), Some(pc(1).id), "it was handed to one PC");
    // Opened there again since: that is another opening.
    std::fs::write(&mark, still_open.replace(&opening, "0123456789abcdef")).unwrap();
    assert_eq!(asked(2), Some(pc(1).id));
}

#[test]
fn the_mark_waits_for_the_song_to_be_in_the_history_here() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = song(&dir);
    b.set_ai_permission(crate::session::AiPermission::Save)
        .unwrap();
    let opening = b.opening().unwrap().to_string();
    let left = b.leave(crate::session::Leaving::Asked).unwrap();
    crate::session::keep_received(&dir, pc(2).id, &opening, &left).unwrap();
    let folder = dir.join(pc(2).id.folder());
    let history = format!("{}/history", pc(2).id.folder());

    // It cannot be written at all: the song is still where the other PC left it.
    let at = history.clone();
    let fault = failing("write", &dir, move |f| f.starts_with(&at));
    let mut a = open(&dir, 2, None).unwrap();
    assert!(named(a.project(), "not saved"));
    assert!(!a.take_write_errors().is_empty(), "it is told");
    a.step_aside().unwrap();
    std::thread::sleep(LOOK_EVERY + Duration::from_millis(300));
    assert!(!folder.join(MARK).exists());
    drop(a);
    assert!(!folder.join(MARK).exists());
    assert!(folder.join("received.json").exists());

    // Then it can: the next save, or the timer, makes the song this PC's.
    let mut a = open(&dir, 2, None).unwrap();
    assert!(named(a.project(), "not saved"));
    let saved = std::fs::read(dir.join("project.json")).unwrap();
    assert!(a.save().is_err());
    let e = a.run_value("project.save", json!({}), &RunOptions::ai("mcp"));
    assert_eq!(e.err().unwrap().code, crate::ErrorCode::Io);
    assert_eq!(std::fs::read(dir.join("project.json")).unwrap(), saved);
    drop(fault);
    a.save().unwrap();
    assert!(folder.join(MARK).exists() && !folder.join("received.json").exists());
    drop(a);
    let a = open(&dir, 2, None).unwrap();
    assert!(named(a.project(), "not saved") && !a.unsaved());
    drop(a);

    // One closed before it is tried again is this PC's as it closes.
    let mut b = open(&dir, 1, None).unwrap();
    add(&mut b, "handed");
    b.leave(crate::session::Leaving::Asked).unwrap();
    let at = history.clone();
    let fault = failing("write", &dir, move |f| f.starts_with(&at));
    let mut a = open(&dir, 2, None).unwrap();
    drop(fault);
    add(&mut a, "after");
    drop(a);
    let a = open(&dir, 2, None).unwrap();
    assert!(named(a.project(), "after") && a.arrival().is_none());
    drop(a);

    // The draft of one that lets the song go needs no history.
    let mut b = open(&dir, 1, None).unwrap();
    add(&mut b, "a draft");
    let fault = failing("write", &dir, |f| f.starts_with("history"));
    add(&mut b, "not in the history");
    assert!(
        b.leave(crate::session::Leaving::Asked)
            .unwrap()
            .draft
            .is_some()
    );
    drop(fault);

    // Refused for a moment only: nobody is told.
    let mut b = open(&dir, 1, None).unwrap();
    add(&mut b, "again");
    let opening = b.opening().unwrap().to_string();
    b.simulate_crash();
    let times = std::sync::atomic::AtomicUsize::new(0);
    let _fault = failing("write", &dir, move |f| {
        f.starts_with(&history) && times.fetch_add(1, Ordering::SeqCst) < 2
    });
    let a = open(&dir, 2, Some(&opening)).unwrap();
    assert!(named(a.project(), "again"));
    assert!(a.take_write_errors().is_empty());
    assert_eq!(
        own_mark(&dir, pc(2).id).unwrap().unwrap().state,
        Opened::Open
    );
}

#[test]
fn the_watch_ends_with_the_session_that_had_it() {
    let tmp = tempfile::tempdir().unwrap();
    let store = song(&tmp.path().join("song")).store().unwrap().clone();
    let held = Held::take(&store, &pc(1), &Marks::default(), true);
    let thread = Arc::downgrade(&held.0);
    assert!(thread.strong_count() > 1);
    drop(held);
    until(|| thread.strong_count() == 0);
}

/// The own mark was not read in time, so the watch is about to write it again as the song is let
/// go of: what is written then says that it was, and stays.
#[test]
fn a_mark_written_again_late_does_not_say_a_song_let_go_of_is_open() {
    for asked in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("song");
        let go = Arc::new(AtomicBool::new(false));
        let late = Arc::new(AtomicBool::new(false));
        let (freed, came, at) = (go.clone(), late.clone(), dir.clone());
        let _hook = observe(Arc::new(move |kind, path| {
            let stuck = match std::thread::current().name() {
                // The look does not get to read the mark.
                Some("xirius-song-read") => kind == "read" && path.ends_with(MARK),
                Some("xirius-holder") => matches!(kind, "write" | "lock"),
                _ => false,
            };
            if stuck && path.starts_with(&at) {
                if kind != "read" {
                    came.store(true, Ordering::SeqCst);
                }
                while !freed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            Ok(())
        }));
        let mut s = song(&dir);
        let thread = Arc::downgrade(&s.store().unwrap().held().unwrap().0);
        until(|| late.load(Ordering::SeqCst));
        if asked {
            s.leave(crate::session::Leaving::Asked).unwrap();
        }
        drop(s);
        let state = || own_mark(&dir, pc(1).id).unwrap().unwrap().state;
        let left = state();
        assert_ne!(left, Opened::Open);
        go.store(true, Ordering::SeqCst);
        until(|| thread.strong_count() == 0);
        assert_eq!(state(), left);
    }
}

/// A drive that takes most of the time a save waits to bring a mark: the save has it.
#[test]
fn a_mark_that_comes_slowly_is_waited_for_before_a_write() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let s = song(&dir);
    let store = s.store().unwrap().clone();
    let folder = pc(2).id.folder();
    let stuck = Stuck::on("read", &dir, move |f| f.starts_with(&folder));
    std::fs::create_dir_all(dir.join(pc(2).id.folder())).unwrap();
    std::fs::write(
        mark_path(&dir, pc(2).id),
        serde_json::to_vec(&mark_of(&pc(2), 9)).unwrap(),
    )
    .unwrap();
    stuck.wait();
    let go = stuck.go.clone();
    std::thread::spawn(move || {
        std::thread::sleep(LOOK_LIMIT * 7 / 10);
        go.store(true, Ordering::SeqCst);
    });
    assert!(store.write_project(&Project::new("written over")).is_err());
}

const STOPPED: &str = "XIRIUS_TEST_STOPPED";

/// Runs only in the process the test below stops: a look at the marks hangs from before the stop
/// till a while after it, and a save asks for the marks before the stop or after it. Ignored so it
/// is not counted as a test of its own.
#[test]
#[ignore = "the child process's body; the test below starts it with --ignored"]
fn child_that_is_stopped_with_a_look_under_way() {
    let Ok(at) = std::env::var(STOPPED) else {
        return;
    };
    let (dir, asked) = (Path::new(&at).join("song"), at.ends_with("-asked"));
    let s = song(&dir);
    let folder = pc(2).id.folder();
    std::fs::create_dir_all(dir.join(&folder)).unwrap();
    let stuck = Stuck::on("metadata", &dir, move |f| f.starts_with(&folder));
    stuck.wait();
    let store = s.store().unwrap().clone();
    let go = stuck.go.clone();
    let resumed = Path::new(&at).join("resumed");
    let after = resumed.clone();
    std::thread::spawn(move || {
        until(|| after.exists());
        std::thread::sleep(Duration::from_millis(300));
        go.store(true, Ordering::SeqCst);
    });
    println!("READY");
    if !asked {
        until(|| resumed.exists());
    }
    let saved = store.write_project(&Project::new("written over"));
    println!("{}", if saved.is_err() { "REFUSED" } else { "WRITTEN" });
    until(|| s.taken().is_some());
    s.simulate_crash();
}

/// Stops the process, or lets it go on: what sleep does to it.
#[cfg(windows)]
fn stop(child: &std::process::Child, stop: bool) {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: *mut std::ffi::c_void) -> i32;
        fn NtResumeProcess(process: *mut std::ffi::c_void) -> i32;
    }
    let h = child.as_raw_handle();
    // SAFETY: the handle is the child's own, open with every right for as long as `child`.
    let status = unsafe {
        if stop {
            NtSuspendProcess(h)
        } else {
            NtResumeProcess(h)
        }
    };
    assert_eq!(status, 0);
}

#[cfg(unix)]
fn stop(child: &std::process::Child, stop: bool) {
    let signal = if stop { libc::SIGSTOP } else { libc::SIGCONT };
    // SAFETY: a signal to this process's own child, which has not been waited for.
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
}

#[test]
fn a_pc_that_slept_looks_at_the_marks_before_it_writes() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    // The save waits for the look as the PC goes to sleep, or begins after it woke up.
    for name in ["sleeps-asked", "sleeps"] {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().join(name);
        let dir = at.join("song");
        std::fs::create_dir_all(&at).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("session::holder::tests::child_that_is_stopped_with_a_look_under_way")
            .env(STOPPED, &at)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut said = |what: &[&str]| {
            let line = lines
                .by_ref()
                .map(Result::unwrap)
                .find(|l| what.iter().any(|w| l.ends_with(w)));
            line.unwrap_or_else(|| panic!("{name}: the child ended before {what:?}"))
        };
        said(&["READY"]);
        // Long enough for the save to wait, and far from what a save waits for.
        std::thread::sleep(Duration::from_millis(200));
        stop(&child, true);
        let before = std::fs::read(dir.join("project.json")).unwrap();
        std::fs::write(
            mark_path(&dir, pc(2).id),
            serde_json::to_vec(&mark_of(&pc(2), 9)).unwrap(),
        )
        .unwrap();
        std::thread::sleep(LOOK_LIMIT * 2);
        std::fs::write(at.join("resumed"), "").unwrap();
        stop(&child, false);
        let end = said(&["REFUSED", "WRITTEN"]);
        assert!(child.wait().unwrap().success());
        assert!(end.ends_with("REFUSED"), "{name}: {end}");
        assert_eq!(std::fs::read(dir.join("project.json")).unwrap(), before);
    }
}
