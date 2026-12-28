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
