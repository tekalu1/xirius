//! What must not be lost or gone back from when a file cannot be read for a moment, when another
//! process of the PC saved the song meanwhile, and when a third PC takes it (PRJ-036). A service
//! holds a file, or the drive does not answer: the file is there all the same.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use xirius_core::io_test::{Observation, observe};
use xirius_core::session::holder::Opened;
use xirius_core::session::{Leaving, Session, Source, keep_received};
use xirius_core::store::{Store, VersionKind};

use crate::cloud::pc;
use crate::takeover::{A, B, C, add, bring, drafts, go, mark, names, names_of, open, two_folders};

/// Reads (`op`) of the files `which` names fail while this is kept.
fn failing(
    op: &'static str,
    dir: &Path,
    which: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Observation {
    let dir = dir.to_path_buf();
    observe(Arc::new(move |did: &str, path: &Path| {
        let file = path
            .strip_prefix(&dir)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"));
        if did == op && file.is_some_and(|f| which(&f)) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }))
}

fn made(dir: &Path, who: u32) -> Session {
    let mut s = Session::new("Night Walk").on_pc(pc(who));
    add(&mut s, "saved");
    s.save_as(dir).unwrap();
    s
}

fn list(all: &[&str]) -> Vec<String> {
    all.iter().map(ToString::to_string).collect()
}

/// The song's file is written, and the version of the save is not: another PC's save may take the
/// place of the file, and what was saved here is nowhere else.
#[test]
fn a_save_whose_version_cannot_be_written_is_not_done_and_loses_nothing() {
    // The first process of the PC with the song, and another beside it.
    for beside in [false, true] {
        for saves_again in [false, true] {
            let (_tmp, a_dir, b_dir) = two_folders();
            drop(made(&b_dir, B));
            bring(&b_dir, &a_dir, |_| true);
            let first = beside.then(|| open(&b_dir, B, None).unwrap());
            let mut b = open(&b_dir, B, None).unwrap();
            add(&mut b, "X");
            let fails = failing("read", &b_dir, |f| f.ends_with("versions/index.json"));
            assert!(b.save().is_err());
            drop(fails);
            assert!(b.unsaved());
            if saves_again {
                b.save().unwrap();
                assert!(!b.unsaved());
            }

            let mut a = Session::open(&a_dir).unwrap();
            add(&mut a, "Y");
            a.save().unwrap();
            drop(a);
            bring(&a_dir, &b_dir, |f| f == "project.json");
            b.catch_up_with_disk().unwrap();
            add(&mut b, "Z");
            drop(b);
            drop(first);
            // What it left beside the song goes to the list as the song is opened next.
            let b = open(&b_dir, B, None).unwrap();
            let store = b.store().unwrap();
            let all = store.own_versions().unwrap();
            let kept = |v| names_of(&store.read_listed_version(v).unwrap()).contains(&"X".into());
            assert!(
                names(&b).contains(&"X".into()) || all.iter().any(kept),
                "beside {beside}, saved again {saves_again}: {all:?}"
            );
        }
    }
}

/// A process that cannot read its own PC's mark while no other has the song open writes in the
/// PC's own folder: what it left there is there or in the list once the song is opened next,
/// wherever that one goes on from.
#[test]
fn what_a_process_that_could_not_read_its_pc_s_mark_left_is_kept() {
    for marked in [false, true] {
        let (_tmp, a_dir) = known_to_another();
        let own = format!("pc-{}/open.json", pc(A).id);
        let before = std::fs::read(a_dir.join(&own)).unwrap();
        let file = own.clone();
        let fails = failing("read", &a_dir, move |f| f == file);
        let mut a = open(&a_dir, A, None).unwrap();
        add(&mut a, "X");
        a.store().unwrap();
        a.simulate_crash();
        drop(fails);
        if !marked {
            // Its mark did not get to the disk.
            std::fs::write(a_dir.join(&own), before).unwrap();
        }
        for _ in 0..2 {
            let a = open(&a_dir, A, None).unwrap();
            let kept = with(&a, "X");
            assert!(kept <= 1, "marked {marked}: kept {kept} times");
            assert!(
                kept == 1 || names(&a).contains(&"X".into()),
                "marked {marked}"
            );
        }
    }
}

/// Two PCs that opened a song before either saw the other both write at the top. One of them that
/// cannot read its own mark moves out as one that can does: with what it left there.
#[test]
fn what_a_pc_left_at_the_top_is_kept_as_it_moves_out_though_its_mark_cannot_be_read() {
    for reads in [true, false] {
        let (_tmp, a_dir) = known_to_another();
        let mut a = open(&a_dir, A, None).unwrap();
        add(&mut a, "X");
        a.store().unwrap();
        a.simulate_crash();
        let theirs = a_dir.join(format!("pc-{}/open.json", pc(B).id));
        let text = std::fs::read_to_string(&theirs).unwrap();
        assert!(text.contains("\"own\""));
        std::fs::write(&theirs, text.replace("\"own\"", "\"song\"")).unwrap();

        let own = format!("pc-{}/open.json", pc(A).id);
        let fails = (!reads).then(|| failing("read", &a_dir, move |f| f == own));
        drop(open(&a_dir, A, None).unwrap());
        drop(fails);
        let a = open(&a_dir, A, None).unwrap();
        assert_eq!(with(&a, "X"), 1, "reads {reads}");
    }
}

/// Two processes of a PC are in one place, whichever of them cannot read the PC's mark.
#[test]
fn the_processes_of_a_pc_are_in_one_place_though_its_mark_cannot_be_read() {
    for second in [false, true] {
        let (_tmp, a_dir) = known_to_another();
        let own = format!("pc-{}/open.json", pc(A).id);
        let before = std::fs::read(a_dir.join(&own)).unwrap();
        let opened = |fails: bool| {
            let own = own.clone();
            let _fails = fails.then(|| failing("read", &a_dir, move |f| f == own));
            open(&a_dir, A, None).unwrap()
        };
        let mut one = opened(!second);
        if !second {
            std::fs::write(a_dir.join(&own), &before).unwrap();
        }
        let mut two = opened(second);
        assert_eq!(one.store().unwrap().place, two.store().unwrap().place);
        add(&mut one, "X");
        add(&mut two, "Y");
        for s in [one, two] {
            s.store().unwrap();
            s.simulate_crash();
        }
        let a = open(&a_dir, A, None).unwrap();
        for name in ["X", "Y"] {
            assert!(
                with(&a, name) == 1 || names(&a).contains(&name.into()),
                "{name}, second {second}"
            );
        }
    }
}

/// A song of `A`, which another PC has had open.
fn known_to_another() -> (tempfile::TempDir, PathBuf) {
    let (tmp, a_dir, b_dir) = two_folders();
    drop(made(&a_dir, A));
    bring(&a_dir, &b_dir, |_| true);
    drop(open(&b_dir, B, None).unwrap());
    bring(&b_dir, &a_dir, |_| true);
    drop(open(&a_dir, A, None).unwrap());
    (tmp, a_dir)
}

/// How many versions in the list hold `name`.
fn with(s: &Session, name: &str) -> usize {
    let store = s.store().unwrap();
    let all = store.list_versions().unwrap();
    let songs = all.iter().map(|v| store.read_listed_version(v).unwrap());
    songs.filter(|p| names_of(p).contains(&name.into())).count()
}

/// Long enough to be a file of its own.
fn long() -> String {
    "X".repeat(5000)
}

#[test]
fn where_a_history_that_cannot_be_read_ended_is_a_draft_once_it_can() {
    for another in [false, true] {
        // It cannot be read as the song is opened once, and again the next time.
        for times in [1, 2] {
            let (_tmp, a_dir, b_dir) = two_folders();
            let b = made(&b_dir, B);
            bring(&b_dir, &a_dir, |_| true);
            let mut b = b;
            add(&mut b, &long());
            let end = b.cursor();
            let opening = b.opening().unwrap().to_string();
            b.store().unwrap();
            b.simulate_crash();
            if another {
                let mut a = open(&a_dir, A, Some(&opening)).unwrap();
                add(&mut a, "Y");
                a.save().unwrap();
                drop(a);
                bring(&a_dir, &b_dir, |f| {
                    f.starts_with("pc-") || f == "project.json"
                });
            }
            let mut want = list(if another { &["saved", "Y"] } else { &["saved"] });
            for n in 0..times {
                let state = format!("history/{end}.json");
                let fails = failing("read", &b_dir, move |f| f.ends_with(&state));
                let mut b = open(&b_dir, B, None).unwrap();
                drop(fails);
                assert_eq!(names(&b), want);
                add(&mut b, &format!("Z{n}"));
                b.save().unwrap();
                want.push(format!("Z{n}"));
            }
            let b = open(&b_dir, B, None).unwrap();
            assert_eq!(names(&b), want);
            let x = vec!["saved".to_string(), long()];
            assert_eq!(drafts(&b).iter().filter(|d| **d == x).count(), 1);
            let id = &b.store().unwrap().own_versions().unwrap();
            let id = &id.iter().rfind(|v| v.left).unwrap().id;
            assert!(
                b.notices.iter().any(|n| n.contains(id.as_str())),
                "{:?}",
                b.notices
            );
            drop(b);
            // It is kept once, and what the history left goes.
            let mut b = open(&b_dir, B, None).unwrap();
            assert_eq!(drafts(&b).iter().filter(|d| **d == x).count(), 1);
            add(&mut b, "last");
            b.save().unwrap();
            b.store().unwrap();
            let place = b.store().unwrap().history_rel();
            assert_eq!(
                b_dir.join(&place).join(format!("{end}.json")).exists(),
                b.first_step() <= end
            );
        }
    }
}

/// The index of the song's first history, as JSON.
fn index_of(dir: &Path) -> serde_json::Value {
    let bytes = std::fs::read(dir.join("history/index.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// A file that is there and is no state is never read: nothing waits for it, so what the history
/// left goes with the next save.
#[test]
fn where_a_history_ended_that_is_broken_is_not_waited_for() {
    // Broken as the song is opened; broken once a service that held it let it go; with the index
    // gone too.
    for (held, index) in [(false, true), (true, true), (false, false)] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("song");
        let mut b = made(&dir, B);
        add(&mut b, "X");
        let end = b.cursor();
        b.store().unwrap();
        b.simulate_crash();
        let state = format!("history/{end}.json");
        if held {
            let which = state.clone();
            let fails = failing("read", &dir, move |f| f == which);
            let mut b = open(&dir, B, None).unwrap();
            add(&mut b, "between");
            b.undo(1).unwrap();
            drop(b);
            drop(fails);
            assert_eq!(index_of(&dir)["unread"], json!([end]));
        }
        std::fs::write(dir.join(&state), "{}").unwrap();
        if !index {
            std::fs::remove_file(dir.join("history/index.json")).unwrap();
        }
        let mut b = open(&dir, B, None).unwrap();
        assert_eq!(names(&b), ["saved"]);
        b.store().unwrap();
        assert_eq!(index_of(&dir)["unread"], json!(null));
        add(&mut b, "Y");
        b.save().unwrap();
        b.store().unwrap();
        assert!(!dir.join(&state).exists(), "held: {held}, index: {index}");
        assert!(drafts(&b).is_empty());
        drop(b);
        assert_eq!(names(&open(&dir, B, None).unwrap()), ["saved", "Y"]);
    }
}

/// One of the two is broken, and the other is held for a moment: that one is waited for.
#[test]
fn a_broken_end_does_not_keep_one_that_comes_back_from_being_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = made(&dir, B);
    add(&mut b, "X");
    let end = b.cursor();
    b.store().unwrap();
    b.simulate_crash();
    let state = format!("history/{end}.json");
    let which = state.clone();
    let fails = failing("read", &dir, move |f| f == which);
    let mut b = open(&dir, B, None).unwrap();
    add(&mut b, "Y");
    let second = b.cursor();
    b.store().unwrap();
    b.simulate_crash();
    assert_eq!(index_of(&dir)["unread"], json!([end]));
    std::fs::write(dir.join(format!("history/{second}.json")), "{}").unwrap();
    let mut b = open(&dir, B, None).unwrap();
    b.store().unwrap();
    assert_eq!(index_of(&dir)["unread"], json!([end]));
    add(&mut b, "Z");
    b.save().unwrap();
    b.store().unwrap();
    assert!(dir.join(&state).exists());
    drop(b);
    drop(fails);
    let b = open(&dir, B, None).unwrap();
    assert!(drafts(&b).contains(&list(&["saved", "X"])));
}

#[test]
fn a_history_whose_index_is_gone_is_not_written_over() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = made(&dir, B);
    add(&mut b, "X");
    b.store().unwrap();
    b.simulate_crash();
    std::fs::remove_file(dir.join("history/index.json")).unwrap();
    let mut b = open(&dir, B, None).unwrap();
    assert_eq!(names(&b), ["saved"]);
    add(&mut b, "Y");
    b.save().unwrap();
    assert!(drafts(&b).contains(&list(&["saved", "X"])));
}

/// A process that could not read where its lane ended works on beside that, and another process
/// takes the song up again after another PC had it: the lane goes, what it could not read stays.
#[test]
fn what_a_process_left_behind_could_not_read_is_kept_as_its_lane_goes() {
    // It can be read as the process lets the song go, or only later.
    for then in [true, false] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let first = made(&b_dir, B);
        let mut second = open(&b_dir, B, None).unwrap();
        add(&mut second, "X");
        let end = second.cursor();
        second.store().unwrap();
        drop(second);
        let state = format!("history/lanes/1/{end}.json");
        let unread = |dir: &Path| {
            let state = state.clone();
            failing("read", dir, move |f| f.ends_with(&state))
        };
        let fails = unread(&b_dir);
        let mut second = open(&b_dir, B, None).unwrap();
        drop(fails);
        assert_eq!(names(&second), ["saved"]);
        let opening = first.opening().unwrap().to_string();
        bring(&b_dir, &a_dir, |f| !f.starts_with("history/lanes"));
        let mut a = open(&a_dir, A, Some(&opening)).unwrap();
        add(&mut a, "Y");
        a.save().unwrap();
        drop(a);
        bring(&a_dir, &b_dir, |f| {
            f.starts_with("pc-") || f == "project.json"
        });
        drop(first);
        let again = open(&b_dir, B, None).unwrap();
        let fails = (!then).then(|| unread(&b_dir));
        go(&mut second);
        drop(fails);
        drop((second, again));
        for _ in 0..2 {
            let b = open(&b_dir, B, None).unwrap();
            assert_eq!(names(&b), ["saved", "Y"]);
            assert_eq!(with(&b, "X"), 1, "it can be read then: {then}");
            assert!(!b_dir.join("history/lanes/1/index.json").exists());
            assert!(!b_dir.join(&state).exists());
        }
    }
}

/// A second process of the PC, gone down with an edit in its lane.
fn beside(dir: &Path) -> PathBuf {
    let first = made(dir, B);
    let mut second = open(dir, B, None).unwrap();
    add(&mut second, "X");
    second.store().unwrap();
    second.simulate_crash();
    drop(first);
    let lane = dir.join("history/lanes/1");
    assert!(lane.join("index.json").is_file());
    lane
}

fn of_another_process(dir: &Path) -> Vec<Vec<String>> {
    let store = Store::new(dir);
    let all = store.own_versions().unwrap();
    all.iter()
        .filter(|v| v.kind == VersionKind::OtherProcess)
        .map(|v| names_of(&store.read_listed_version(v).unwrap()))
        .collect()
}

#[test]
fn a_lane_whose_index_cannot_be_asked_for_is_not_taken_for_an_empty_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let lane = beside(&dir);
    let fails = failing("metadata", &dir, |f| f == "history/lanes/1/index.json");
    drop(open(&dir, B, None));
    drop(fails);
    assert!(lane.join("index.json").is_file());
    drop(open(&dir, B, None).unwrap());
    assert_eq!(of_another_process(&dir), [list(&["saved", "X"])]);
    assert!(!lane.exists());
}

#[test]
fn a_lane_with_states_and_no_index_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let lane = beside(&dir);
    std::fs::remove_file(lane.join("index.json")).unwrap();
    let before = std::fs::read_dir(&lane).unwrap().count();
    drop(open(&dir, B, None).unwrap());
    assert_eq!(std::fs::read_dir(&lane).unwrap().count(), before);
}

#[test]
fn a_process_that_cannot_ask_for_its_index_leaves_its_lane() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let first = made(&dir, B);
    let mut second = open(&dir, B, None).unwrap();
    add(&mut second, "X");
    second.store().unwrap();
    let fails = failing("metadata", &dir, |f| f == "history/lanes/1/index.json");
    drop(second);
    drop(fails);
    assert!(dir.join("history/lanes/1/index.json").is_file());
    drop(first);
}

#[test]
fn versions_whose_list_cannot_be_asked_for_stay_in_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = made(&dir, B);
    b.auto_interval_ms = 0;
    for name in ["1", "2", "3"] {
        add(&mut b, name);
        b.save().unwrap();
    }
    let before = Store::new(&dir).own_versions().unwrap().len();
    assert_eq!(before, 4);
    for op in ["metadata", "read"] {
        let fails = failing(op, &dir, |f| f == "versions/index.json");
        add(&mut b, op);
        let _ = b.save();
        let _ = b.autosave_if_due(u64::MAX);
        b.store().unwrap();
        drop(fails);
        assert!(
            Store::new(&dir).own_versions().unwrap().len() >= before,
            "{op}"
        );
    }
}

/// How the song goes from B to A.
#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    /// Over the connection.
    Received,
    /// Closed for A, which finds the mark.
    Marked,
    /// Taken by A, which did not reach B.
    Taken,
}

#[test]
fn a_song_another_process_saved_meanwhile_is_not_gone_back_from() {
    for how in [How::Received, How::Marked, How::Taken] {
        for unsaved in [false, true] {
            eprintln!("-- {how:?}, unsaved {unsaved}");
            let (_tmp, a_dir, b_dir) = two_folders();
            let mut b = made(&b_dir, B);
            let mut run = open(&b_dir, B, None).unwrap();
            add(&mut run, "X");
            run.save().unwrap();
            drop(run);
            // The window has not taken it in.
            if unsaved {
                add(&mut b, "U");
            }
            let opening = b.opening().unwrap().to_string();
            let mut left = None;
            if how != How::Taken {
                left = Some(b.leave(Leaving::Asked).unwrap());
                assert_eq!(names_of(&left.as_ref().unwrap().song), ["saved", "X"]);
                assert_eq!(mark(&b_dir, B).unwrap().state, Opened::Handed);
            }
            b.store();
            bring(&b_dir, &a_dir, |_| true);
            if how == How::Received {
                keep_received(&a_dir, pc(A).id, &opening, left.as_ref().unwrap()).unwrap();
            }
            let mut a = open(&a_dir, A, Some(&opening)).unwrap();
            assert_eq!(names(&a), ["saved", "X"]);
            let arrival = a.arrival().unwrap().clone();
            assert_eq!(
                (arrival.source, arrival.whole),
                (Source::Saved, how != How::Taken)
            );
            if how == How::Taken {
                bring(&a_dir, &b_dir, |f| f.starts_with("pc-"));
                go(&mut b);
            }
            let kept: Vec<_> = Store::new(&b_dir)
                .own_versions()
                .unwrap()
                .into_iter()
                .filter(|v| v.left)
                .collect();
            assert_eq!(kept.len(), usize::from(unsaved));
            if let Some(v) = kept.first() {
                let kept = Store::new(&b_dir).read_listed_version(v).unwrap();
                assert_eq!(names_of(&kept), ["saved", "U"]);
            }
            // The one that goes on is told where they are, as it lists them.
            let told = |s: &Session| {
                let said = s.notices.iter().find(|n| n.contains("ほかで保存された曲"));
                said.cloned()
            };
            if unsaved && how != How::Taken {
                let v = &kept[0];
                let all = a.store().unwrap().list_versions().unwrap();
                let id = all.iter().find(|w| w.left && w.created_ms == v.created_ms);
                let said = told(&a).unwrap();
                assert!(
                    said.contains(&id.unwrap().id) && said.contains("PC-11"),
                    "{said}"
                );
            } else {
                assert_eq!(told(&a), None);
            }
            // What A saves holds what the process saved.
            add(&mut a, "Y");
            a.save().unwrap();
            let saved = Store::new(&a_dir).read_project().unwrap();
            assert_eq!(names_of(&saved), ["saved", "X", "Y"]);
        }
    }
}

#[test]
fn a_song_saved_from_the_window_s_own_state_goes_on_from_the_window() {
    let (_tmp, _, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    add(&mut b, "1");
    b.store().unwrap();
    let mut run = open(&b_dir, B, None).unwrap();
    run.save().unwrap();
    drop(run);
    add(&mut b, "2");
    let left = b.leave(Leaving::Asked).unwrap();
    assert_eq!(names_of(&left.song), ["saved", "1", "2"]);
    assert_eq!(left.aside, None);
}

/// It is beside what another PC saved, whose mark had not come, from the moment it is open.
#[test]
fn a_song_recovered_beside_a_save_hands_over_what_is_saved() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    bring(&b_dir, &a_dir, |f| !f.starts_with("pc-"));
    let mut a = open(&a_dir, A, None).unwrap();
    add(&mut a, "X");
    a.save().unwrap();
    add(&mut b, "U");
    b.simulate_crash();
    bring(&a_dir, &b_dir, |f| f == "project.json");
    let mut b = open(&b_dir, B, None).unwrap();
    assert!(b.recovery().is_some());
    assert_eq!(names(&b), ["saved", "U"]);
    add(&mut b, "V");
    let left = b.leave(Leaving::Asked).unwrap();
    assert_eq!(names_of(&left.song), ["saved", "X"]);
    assert_eq!(names_of(&newest_left(&b_dir)), ["saved", "U", "V"]);
    assert!(left.aside.is_some());
}

fn newest_left(dir: &Path) -> xirius_core::Project {
    let store = Store::new(dir);
    let all = store.own_versions().unwrap();
    let v = all.iter().rfind(|v| v.left).unwrap();
    store.read_listed_version(v).unwrap()
}

#[test]
fn a_song_whose_file_cannot_be_read_is_not_handed_over() {
    let (_tmp, _, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    let mut run = open(&b_dir, B, None).unwrap();
    add(&mut run, "X");
    run.save().unwrap();
    drop(run);
    let fails = failing("read", &b_dir, |f| f == "project.json");
    assert!(b.leave(Leaving::Asked).is_err());
    drop(fails);
    assert!(!b.has_left());
    let left = b.leave(Leaving::Asked).unwrap();
    assert_eq!(names_of(&left.song), ["saved", "X"]);
}

#[test]
fn a_draft_one_pc_put_aside_is_not_gone_on_from_by_the_next() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = |n: &str| tmp.path().join(n);
    let mut a = made(&dir("a"), A);
    add(&mut a, "X");
    a.store().unwrap();
    bring(&dir("a"), &dir("b"), |_| true);
    add(&mut a, "Y");
    a.save().unwrap();
    bring(&dir("a"), &dir("b"), |f| {
        f == "project.json" || f.starts_with("versions/")
    });

    let mut b = open(&dir("b"), B, a.opening()).unwrap();
    assert_eq!(names(&b), ["saved", "X", "Y"]);
    assert!(drafts(&b).contains(&list(&["saved", "X"])));
    b.store().unwrap();
    bring(&dir("b"), &dir("c"), |_| true);

    let c = open(&dir("c"), C, b.opening()).unwrap();
    assert_eq!(names(&c), ["saved", "X", "Y"]);
    let arrival = c.arrival().unwrap();
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));

    // What B drafts while it has the song is gone on from, once its history says that it goes on
    // from what is saved, which A saved.
    add(&mut b, "W");
    b.store().unwrap();
    for to in ["d", "e"] {
        bring(&dir("b"), &dir(to), |_| true);
    }
    b.auto_interval_ms = 0;
    add(&mut b, "Z");
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    b.store().unwrap();
    bring(&dir("b"), &dir("d"), |f| !f.contains("history/"));
    bring(&dir("b"), &dir("f"), |f| !f.contains("history/"));
    let d = open(&dir("d"), 0xd, b.opening()).unwrap();
    assert_eq!(names(&d), ["saved", "X", "Y", "W", "Z"]);
    assert_eq!(d.arrival().unwrap().source, Source::Draft);
    let f = open(&dir("f"), 0xf, b.opening()).unwrap();
    assert_eq!(names(&f), ["saved", "X", "Y"]);
    // A mark that does not say which are of this opening: none is gone on from.
    bring(&dir("b"), &dir("e"), |f| !f.contains("history/"));
    let path = dir("e").join(pc(B).id.folder()).join("open.json");
    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    old.as_object_mut()
        .unwrap()
        .remove("first_version")
        .unwrap();
    std::fs::write(&path, json!(old).to_string()).unwrap();
    let e = open(&dir("e"), 0xe, b.opening()).unwrap();
    assert_eq!(names(&e), ["saved", "X", "Y", "W"]);
    assert_eq!(e.arrival().unwrap().source, Source::History);
}

/// A number of the history is used again once its step is undone, and what is at the step saved is
/// written over by a song another PC saved: a state may come without the list that names it.
#[test]
fn states_of_two_times_are_not_taken_for_one_history() {
    // Another edit takes the number of one undone.
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    add(&mut b, "X");
    let n = b.cursor();
    add(&mut b, "Y");
    b.store().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    b.undo(2).unwrap();
    add(&mut b, "Z");
    assert_eq!(b.cursor(), n);
    b.save().unwrap();
    let state = format!("history/{n}.json");
    bring(&b_dir, &a_dir, |f| f == "project.json" || f == state);
    let mut a = open(&a_dir, A, b.opening()).unwrap();
    assert_eq!(names(&a), ["saved", "Z"]);
    assert!(!a.arrival().unwrap().whole);
    assert!(drafts(&a).contains(&list(&["saved", "X", "Y"])));
    // Once the list is there too, it is one history again.
    add(&mut b, "W");
    b.store().unwrap();
    let c_dir = b_dir.with_file_name("c");
    bring(&b_dir, &c_dir, |_| true);
    let c = open(&c_dir, C, b.opening()).unwrap();
    assert_eq!(names(&c), ["saved", "Z", "W"]);
    add(&mut a, "ends");

    // The song another PC saved takes the place of the state at the step saved.
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    let saved = b.cursor();
    add(&mut b, "X");
    b.store().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    let mut a = open(&a_dir, A, b.opening()).unwrap();
    b.simulate_crash();
    a.discard_unsaved().unwrap();
    add(&mut a, "Y");
    a.save().unwrap();
    std::fs::remove_file(b_dir.join("history/lock")).ok();
    bring(&a_dir, &b_dir, |f| f == "project.json");
    let c_dir = b_dir.with_file_name("c");
    bring(&b_dir, &c_dir, |_| true);
    let mut b = open(&b_dir, B, None).unwrap();
    b.clear_recovery();
    b.start_from_saved().unwrap();
    assert_eq!(names(&b), ["saved", "Y"]);
    b.store().unwrap();
    let state = format!("history/{saved}.json");
    bring(&b_dir, &c_dir, |f| f == state || f.ends_with("open.json"));
    let c = open(&c_dir, C, b.opening()).unwrap();
    assert_eq!(names(&c), ["saved", "Y"]);
    assert!(!c.arrival().unwrap().whole);
}

/// An older Xirius writes the list, or a state, without the ids it does not know.
#[test]
fn a_history_an_older_xirius_wrote_over_is_still_one() {
    for of_the_list in [true, false] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let mut b = made(&b_dir, B);
        add(&mut b, "X");
        add(&mut b, "Y");
        let n = b.cursor();
        b.store().unwrap();
        bring(&b_dir, &a_dir, |_| true);
        let file = if of_the_list {
            a_dir.join("history/index.json")
        } else {
            a_dir.join(format!("history/{n}.json"))
        };
        let bytes = std::fs::read(&file).unwrap();
        let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if of_the_list {
            v.as_object_mut().unwrap().remove("first_id").unwrap();
            for step in v["steps"].as_array_mut().unwrap() {
                step.as_object_mut().unwrap().remove("id").unwrap();
            }
        } else {
            v.as_object_mut().unwrap().remove("id").unwrap();
        }
        std::fs::write(&file, v.to_string()).unwrap();
        let a = open(&a_dir, A, b.opening()).unwrap();
        assert_eq!(names(&a), ["saved", "X", "Y"], "list: {of_the_list}");
    }
}

/// B took in another file over X, which A had taken and saved meanwhile: X is in B's history, but
/// not in what B went on to.
#[test]
fn a_state_a_reload_went_back_from_is_not_what_the_song_went_on_from() {
    for reopened in [false, true] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let mut b = made(&b_dir, B);
        let before = b.project().clone();
        add(&mut b, "X");
        b.store().unwrap();
        bring(&b_dir, &a_dir, |_| true);
        let mut a = open(&a_dir, A, b.opening()).unwrap();
        a.save().unwrap();

        let mut other = Session::new("Night Walk");
        other.amend(|p| *p = before).unwrap();
        add(&mut other, "other");
        Store::new(&b_dir).write_project(other.project()).unwrap();
        if reopened {
            // Its unsaved X is kept as a draft, and the file takes the place of the state saved.
            drop(b);
            b = open(&b_dir, B, None).unwrap();
            b.start_from_saved().unwrap();
        } else {
            let who = xirius_core::command::Author::Human;
            b.reload_from_disk(&who).unwrap().unwrap();
        }
        add(&mut b, "W");
        assert_eq!(names(&b), ["saved", "other", "W"]);
        b.store().unwrap();

        let c_dir = b_dir.with_file_name("c");
        bring(&b_dir, &c_dir, |_| true);
        bring(&a_dir, &c_dir, |f| f == "project.json");
        let c = open(&c_dir, C, b.opening()).unwrap();
        assert_eq!(names(&c), ["saved", "X"]);
        assert!(drafts(&c).contains(&list(&["saved", "other", "W"])));

        // B itself, whose own history it is, once it has gone down. A's mark has not come.
        b.simulate_crash();
        bring(&a_dir, &b_dir, |f| {
            f == "project.json" || f.starts_with("pc-") && !f.ends_with("open.json")
        });
        let b = open(&b_dir, B, None).unwrap();
        assert_eq!(names(&b), ["saved", "X"]);
        assert!(drafts(&b).contains(&list(&["saved", "other", "W"])));
    }
}

/// The PC went down between the number of the step saved and that step.
#[test]
fn a_step_that_takes_the_number_of_one_that_was_not_written_is_not_saved() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let a = made(&a_dir, A);
    bring(&a_dir, &b_dir, |_| true);
    let mut b = open(&b_dir, B, a.opening()).unwrap();
    add(&mut b, "X");
    let n = b.cursor();
    let rel = b.store().unwrap().history_rel();
    b.simulate_crash();
    let lane = b_dir.join(rel).join("lane.json");
    std::fs::write(lane, json!({ "saved_step": n + 1 }).to_string()).unwrap();

    let mut b = open(&b_dir, B, None).unwrap();
    assert_eq!(names(&b), ["saved", "X"]);
    add(&mut b, "Y");
    assert_eq!(b.cursor(), n + 1);
    assert!(b.unsaved());
    drop(b);
    let mut b = open(&b_dir, B, None).unwrap();
    b.start_from_saved().unwrap();
    assert_eq!(names(&b), ["saved"]);
    assert!(drafts(&b).contains(&list(&["saved", "X", "Y"])));
}

/// The same, when the song is asked for while it is open: what A saved is handed over.
#[test]
fn a_state_a_reload_went_back_from_is_not_what_a_song_handed_over_holds() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    let before = b.project().clone();
    add(&mut b, "X");
    b.store().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    let mut a = open(&a_dir, A, b.opening()).unwrap();
    a.save().unwrap();
    let mut other = Session::new("Night Walk");
    other.amend(|p| *p = before).unwrap();
    add(&mut other, "other");
    Store::new(&b_dir).write_project(other.project()).unwrap();
    let who = xirius_core::command::Author::Human;
    b.reload_from_disk(&who).unwrap().unwrap();
    add(&mut b, "W");
    bring(&a_dir, &b_dir, |f| f == "project.json");
    let left = b.leave(Leaving::Asked).unwrap();
    assert_eq!(names_of(&left.song), ["saved", "X"]);
    assert_eq!(names_of(&newest_left(&b_dir)), ["saved", "other", "W"]);
    assert!(left.aside.is_some());
}

/// `A` was handed the song and gave up opening it; `B` went on, and what it saved then has come
/// without its new mark. The song handed over does not hold that save.
#[test]
fn a_song_handed_over_does_not_go_over_a_save_made_since() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    b.store().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    add(&mut b, "X");
    let opening = b.opening().unwrap().to_string();
    let left = b.leave(Leaving::Asked).unwrap();
    keep_received(&a_dir, pc(A).id, &opening, &left).unwrap();
    drop(b);

    let mut b = open(&b_dir, B, None).unwrap();
    b.start_from_saved().unwrap();
    add(&mut b, "Y");
    b.save().unwrap();
    drop(b);
    bring(&b_dir, &a_dir, |f| f == "project.json");

    let mut a = open(&a_dir, A, None).unwrap();
    assert_eq!(names(&a), ["saved", "Y"]);
    let arrival = a.arrival().unwrap();
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
    assert!(drafts(&a).contains(&list(&["saved", "X"])));
    a.save().unwrap();
    let saved = Store::new(&a_dir).read_project().unwrap();
    assert_eq!(names_of(&saved), ["saved", "Y"]);
}

/// The same with nothing received over the network: the song handed over is found in the folder,
/// in the history or only in a draft. What `B` did since comes as its save alone, or as all but its
/// new mark: its list of versions then names the new save too.
#[test]
fn a_song_found_in_the_folder_does_not_go_over_a_save_made_since() {
    for (history, all) in [(true, false), (false, false), (true, true)] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let mut b = made(&b_dir, B);
        bring(&b_dir, &a_dir, |_| true);
        add(&mut b, "X");
        b.leave(Leaving::Asked).unwrap();
        drop(b);
        bring(&b_dir, &a_dir, |f| history || !f.starts_with("history/"));

        let mut b = open(&b_dir, B, None).unwrap();
        b.start_from_saved().unwrap();
        add(&mut b, "Y");
        b.save().unwrap();
        drop(b);
        bring(&b_dir, &a_dir, |f| {
            f == "project.json" || all && !f.starts_with("pc-")
        });

        let mut a = open(&a_dir, A, None).unwrap();
        let case = format!("history {history}, all {all}");
        assert_eq!(names(&a), ["saved", "Y"], "{case}");
        let arrival = a.arrival().unwrap();
        assert_eq!(arrival.from.state, Opened::Handed, "{case}");
        assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
        assert!(drafts(&a).contains(&list(&["saved", "X"])), "{case}");
        a.save().unwrap();
        let saved = Store::new(&a_dir).read_project().unwrap();
        assert_eq!(names_of(&saved), ["saved", "Y"], "{case}");
    }
}

/// The files of a song handed over come in any order, and `project.json` as a rule last: the song
/// goes on from what was handed over, and nothing says that it may not be the newest.
#[test]
fn a_song_found_in_the_folder_goes_on_from_a_save_that_comes_late_or_not_yet() {
    let (tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    add(&mut b, "0");
    b.save().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    add(&mut b, "1");
    b.save().unwrap();
    add(&mut b, "2");
    b.leave(Leaving::Asked).unwrap();
    drop(b);
    let kind = |f: &str| match f {
        f if f.starts_with("pc-") => 0,
        f if f.starts_with("history/") => 1,
        f if f.starts_with("versions/") => 2,
        _ => 3,
    };
    let mut opened = 0;
    // Which of the four have come: every order goes through some of these.
    for come in 0..16_u32 {
        let has = |k: u32| come & (1 << k) != 0;
        // Without the mark `B` still has the song.
        if !has(0) {
            continue;
        }
        let dir = tmp.path().join(format!("a{come}"));
        bring(&a_dir, &dir, |_| true);
        bring(&b_dir, &dir, |f| has(kind(f)));
        let a = open(&dir, A, None).unwrap();
        let arrival = a.arrival().unwrap();
        if has(1) || has(2) {
            assert_eq!(names(&a), ["saved", "0", "1", "2"], "{come:04b}");
            assert!(arrival.whole, "{come:04b}");
            opened += 1;
        } else {
            assert!(!arrival.whole, "{come:04b}: the song has not come");
        }
    }
    assert_eq!(opened, 6);
}

/// The save here is this PC's own, and `B` went on from it and saved. Its history says so; with
/// its versions alone nothing does, and what is saved here is gone on from.
#[test]
fn a_song_found_in_the_folder_goes_on_from_a_save_of_the_pc_that_opens_it() {
    for history in [true, false] {
        let (_tmp, a_dir, b_dir) = two_folders();
        drop(made(&a_dir, A));
        bring(&a_dir, &b_dir, |_| true);
        let mut b = open(&b_dir, B, None).unwrap();
        add(&mut b, "1");
        b.save().unwrap();
        add(&mut b, "2");
        b.leave(Leaving::Asked).unwrap();
        drop(b);
        let own = pc(B).id.folder();
        bring(&b_dir, &a_dir, |f| {
            f.starts_with(&own) && (history || !f.starts_with(&format!("{own}/history/")))
        });
        let a = open(&a_dir, A, None).unwrap();
        let whole = a.arrival().unwrap().whole;
        if history {
            assert_eq!((names(&a), whole), (list(&["saved", "1", "2"]), true));
        } else {
            assert_eq!((names(&a), whole), (list(&["saved"]), false));
            assert!(drafts(&a).contains(&list(&["saved", "1", "2"])));
        }
    }
}

/// The network is faster than the service: the song handed over goes on from a save that has
/// come only after it, or has not come yet, and is all there is.
#[test]
fn a_song_handed_over_goes_on_from_a_save_that_comes_late_or_not_yet() {
    for comes in [false, true] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let mut b = made(&b_dir, B);
        b.store().unwrap();
        bring(&b_dir, &a_dir, |_| true);
        add(&mut b, "1");
        b.save().unwrap();
        add(&mut b, "2");
        let opening = b.opening().unwrap().to_string();
        let left = b.leave(Leaving::Asked).unwrap();
        keep_received(&a_dir, pc(A).id, &opening, &left).unwrap();
        if comes {
            bring(&b_dir, &a_dir, |f| f == "project.json");
        }
        let a = open(&a_dir, A, None).unwrap();
        assert_eq!(names(&a), ["saved", "1", "2"]);
        let arrival = a.arrival().unwrap();
        assert_eq!((arrival.source, arrival.whole), (Source::Received, true));
    }
}

/// Its mark says that it closed the song, and not what it had saved: the save may come later.
#[test]
fn a_song_closed_without_saying_what_was_saved_may_not_be_the_newest() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = made(&b_dir, B);
    b.store().unwrap();
    bring(&b_dir, &a_dir, |_| true);
    add(&mut b, "X");
    b.save().unwrap();
    let fails = failing("read", &b_dir, |f| f == "manifest.toml");
    drop(b);
    drop(fails);
    let closed = mark(&b_dir, B).unwrap();
    assert_eq!((closed.state, closed.left), (Opened::Closed, None));
    bring(&b_dir, &a_dir, |f| f.starts_with("pc-"));

    let a = open(&a_dir, A, None).unwrap();
    assert_eq!(names(&a), ["saved"]);
    let arrival = a.arrival().expect("it may not be the newest");
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
}

/// What was not saved is in the list already: that it cannot be written now loses nothing.
#[test]
fn a_song_whose_draft_is_there_opens_though_the_list_cannot_be_written() {
    for (op, file) in [
        ("write", "versions/index.json"),
        ("lock_open", "versions/index.lock"),
    ] {
        let (_tmp, dir, _) = two_folders();
        let mut s = made(&dir, A);
        s.auto_interval_ms = 0;
        add(&mut s, "X");
        s.autosave_if_due(u64::MAX).unwrap().unwrap();
        drop(s);
        let mut s = open(&dir, A, None).unwrap();
        let fails = failing(op, &dir, move |f| f == file);
        s.start_from_saved().unwrap();
        assert_eq!(names(&s), ["saved"]);
        // Edits in no version are not let go of so.
        add(&mut s, "Y");
        assert!(s.leave(Leaving::Asked).is_err(), "{file}");
        s.flush_writes();
        drop(s);
        let mut s = open(&dir, A, None).unwrap();
        assert!(s.start_from_saved().is_err(), "{file}");
        drop(fails);
        s.start_from_saved().unwrap();
        let all = drafts(&s);
        assert!(all.contains(&list(&["saved", "X"])) && all.contains(&list(&["saved", "Y"])));
    }
}

/// A service holds the lock of the first lane, which another process of this PC has: what that
/// one writes is its own, and it keeps the song.
#[test]
fn a_process_that_cannot_ask_for_the_first_lane_leaves_it_to_who_has_it() {
    for (op, which) in [
        ("lock_open", "history/lanes/0.lock"),
        ("try_lock", "history/lanes/0.lock"),
        ("lock_open", "history/lanes/"),
        ("try_lock", "history/lanes/"),
    ] {
        let (_tmp, dir, _) = two_folders();
        let mut first = made(&dir, A);
        add(&mut first, "1");
        first.store().unwrap();
        let fails = failing(op, &dir, move |f| f.starts_with(which));
        let mut second = open(&dir, A, None).unwrap();
        drop(fails);
        add(&mut second, "2");
        let at = |s: &Session| s.store().unwrap().lane_id();
        assert_ne!(at(&first), at(&second), "{op} {which}");
        for _ in 0..3 {
            first.step_aside().unwrap();
            second.step_aside().unwrap();
        }
        assert!(!first.has_left() && !second.has_left(), "{op} {which}");
        add(&mut first, "3");
        first.store().unwrap();
        first.simulate_crash();
        drop(second);
        let again = open(&dir, A, None).unwrap();
        assert_eq!(names(&again), ["saved", "1", "3"], "{op} {which}");
    }
}

/// A file where this PC's folder would be. Windows says that nothing is below it, and the others
/// that it is not a folder: neither keeps the song from opening.
#[test]
fn a_file_in_the_place_of_the_folder_of_this_pc_keeps_no_song_from_opening() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    drop(made(&dir, B));
    let folder = dir.join(pc(B).id.folder());
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::write(&folder, b"").unwrap();
    let _not_a_folder = observe(Arc::new(move |_: &str, path: &Path| {
        if path != folder && path.starts_with(&folder) {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        Ok(())
    }));
    let mut s = open(&dir, B, None).unwrap();
    add(&mut s, "one");
    s.save().unwrap();
    s.step_aside().unwrap();
    assert!(s.dir().is_some());
    drop(s);
    let s = open(&dir, B, None).unwrap();
    assert_eq!(names(&s), ["saved", "one"]);
    assert!(s.recovery().is_none());
}
