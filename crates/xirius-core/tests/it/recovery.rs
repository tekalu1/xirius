//! A song that was open when the process died (PRJ-001, PRJ-012): the process
//! is really killed, in a temp folder, and the song is opened again.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use xirius_core::recovery;
use xirius_core::session::{AiPermission, RunOptions, Session};

const CHILD: &str = "XIRIUS_RECOVERY_CHILD";

/// A song folder named `tag`, not made yet, in a folder of the test's own that goes when the
/// guard is dropped (also when the test fails).
fn temp_dir(tag: &str) -> (tempfile::TempDir, PathBuf) {
    let base = tempfile::Builder::new()
        .prefix("xirius-recovery-test-")
        .tempdir()
        .unwrap();
    let dir = base.path().join(tag);
    (base, dir)
}

fn run(s: &mut Session, name: &str, args: Value) {
    s.run_value(name, args, &RunOptions::human())
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
}

fn track_names(s: &Session) -> Vec<String> {
    let mut names: Vec<String> = s
        .project()
        .tracks
        .values()
        .map(|t| t.name.clone())
        .collect();
    names.sort();
    names
}

/// Runs only in the child process the tests below start: makes a song, saves
/// it, edits three more times, says so and waits to be killed. Ignored so it is not counted as a
/// test of its own; the parent starts it with `--ignored`.
#[test]
#[ignore = "the child process's body; the tests below start it with --ignored"]
fn child_that_waits_to_be_killed() {
    let Ok(dir) = std::env::var(CHILD) else {
        return;
    };
    let draft = dir.ends_with("-draft");
    let mut s = Session::new("落ちる曲");
    if draft {
        run(&mut s, "track.add.audio", json!({"name": "first"}));
        s.keep_as_draft(&dir).unwrap();
    } else {
        run(&mut s, "track.add.audio", json!({"name": "saved"}));
        s.save_as(&dir).unwrap();
    }
    for name in ["a", "b", "c"] {
        run(&mut s, "track.add.audio", json!({"name": name}));
    }
    println!("READY");
    std::thread::sleep(std::time::Duration::from_secs(120));
}

/// Starts the child on `dir`, waits for its edits, and kills it.
fn kill_a_running_session(dir: &PathBuf) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "recovery::child_that_waits_to_be_killed",
            "--nocapture",
        ])
        .env(CHILD, dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ready = false;
    for line in lines.by_ref() {
        if line.unwrap().trim() == "READY" {
            ready = true;
            break;
        }
    }
    assert!(ready, "the child never got as far as editing");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_killed_process_leaves_a_song_that_opens_at_its_last_step_with_a_count() {
    let (_dir_tmp, dir) = temp_dir("killed");
    kill_a_running_session(&dir);
    assert!(dir.join("session.lock").exists());
    assert!(
        recovery::crashed(&dir),
        "the lock names a process that is gone"
    );

    let s = Session::open(&dir).unwrap();
    assert_eq!(track_names(&s), ["Master", "a", "b", "c", "saved"]);
    let r = s.recovery().expect("a crashed song says what came back");
    assert_eq!(r.steps, 3);
    assert_eq!(r.last_command.as_deref(), Some("track.add.audio"));
    assert!(r.last_at_ms > 0);
    let id = r
        .version
        .clone()
        .expect("the saved state is kept as a version");
    assert!(
        s.versions()
            .unwrap()
            .iter()
            .any(|v| v.id == id && format!("{:?}", v.kind).contains("Crash"))
    );
    // An open song holds the lock itself, so it is not a crashed one.
    assert!(!recovery::crashed(&dir));
}

#[test]
fn discarding_goes_back_to_the_save_and_the_steps_stay_as_redo() {
    let (_dir_tmp, dir) = temp_dir("discard");
    kill_a_running_session(&dir);
    let mut s = Session::open(&dir).unwrap();
    s.discard_unsaved().unwrap();
    assert_eq!(track_names(&s), ["Master", "saved"]);
    assert!(s.recovery().is_none());
    s.redo(3).unwrap();
    assert_eq!(track_names(&s), ["Master", "a", "b", "c", "saved"]);
}

#[test]
fn a_draft_comes_back_with_every_step_and_discards_to_where_it_began() {
    let (_dir_tmp, dir) = temp_dir("killed-draft");
    kill_a_running_session(&dir);
    let mut s = Session::open(&dir).unwrap();
    // The first track was added before the song was kept: it is where the
    // history begins, and the three after it are what comes back.
    assert_eq!(s.recovery().unwrap().steps, 4);
    assert_eq!(track_names(&s), ["Master", "a", "b", "c", "first"]);
    assert!(s.is_dirty(), "a draft is never a saved song");
    s.discard_unsaved().unwrap();
    assert_eq!(track_names(&s), ["Master"]);
}

#[test]
fn an_automatic_save_point_does_not_move_where_the_song_was_saved() {
    let (_dir_tmp, dir) = temp_dir("auto");
    let mut s = Session::new("auto");
    run(&mut s, "track.add.audio", json!({"name": "saved"}));
    s.save_as(&dir).unwrap();
    s.auto_interval_ms = 0;
    run(&mut s, "track.add.audio", json!({"name": "later"}));
    let now = xirius_core::store::now_ms() + 1;
    assert!(s.autosave_if_due(now).unwrap().is_some());
    assert_eq!(s.saved_step(), 1);
    s.simulate_crash();
    let s = Session::open(&dir).unwrap();
    assert_eq!(s.recovery().unwrap().steps, 1, "the step since the save");
}

#[test]
fn a_song_left_unsaved_opens_at_its_save_with_a_draft_and_the_rest_as_redo() {
    let (_dir_tmp, dir) = temp_dir("left");
    let mut s = Session::new("left");
    run(&mut s, "track.add.audio", json!({"name": "saved"}));
    s.save_as(&dir).unwrap();
    for name in ["a", "b"] {
        run(&mut s, "track.add.audio", json!({"name": name}));
    }
    assert!(s.unsaved());
    // Undoing back to the save is the save (PRJ-033).
    s.undo(2).unwrap();
    assert!(!s.unsaved());
    s.redo(2).unwrap();
    assert!(s.unsaved());
    s.flush_writes();
    drop(s);
    // Only a save writes the song's file (PRJ-032).
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("project.json")).unwrap()).unwrap();
    assert_eq!(
        file["project"]["tracks"].as_object().map(|t| t.len()),
        Some(2)
    );

    let mut s = Session::open(&dir).unwrap();
    assert!(s.recovery().is_none(), "closed, not crashed");
    s.start_from_saved().unwrap();
    assert_eq!(track_names(&s), ["Master", "saved"]);
    assert!(!s.unsaved());
    let drafts: Vec<_> = s
        .versions()
        .unwrap()
        .into_iter()
        .filter(|v| v.name == xirius_core::session::DRAFT_NAME)
        .collect();
    assert_eq!(drafts.len(), 1, "what was not saved is a draft");
    let kept = s.store().unwrap().read_version(&drafts[0].id).unwrap();
    assert_eq!(kept.tracks.len(), 4);
    s.redo(2).unwrap();
    assert_eq!(track_names(&s), ["Master", "a", "b", "saved"]);
    drop(s);
    // Opened again: the same draft is not added twice.
    let mut s = Session::open(&dir).unwrap();
    s.start_from_saved().unwrap();
    let again = s
        .versions()
        .unwrap()
        .into_iter()
        .filter(|v| v.name == xirius_core::session::DRAFT_NAME)
        .count();
    assert_eq!(again, 1);
}

#[test]
fn after_a_crash_the_song_goes_on_from_its_draft_not_its_save() {
    let (_dir_tmp, dir) = temp_dir("crashed-at-a");
    kill_a_running_session(&dir);
    let mut s = Session::open(&dir).unwrap();
    s.start_from_saved().unwrap();
    assert_eq!(track_names(&s), ["Master", "a", "b", "c", "saved"]);
    assert_eq!(s.recovery().unwrap().steps, 3);
}

#[test]
fn a_song_closed_properly_says_nothing_about_a_crash() {
    let (_dir_tmp, dir) = temp_dir("clean");
    let mut s = Session::new("clean");
    run(&mut s, "track.add.audio", json!({"name": "x"}));
    s.save_as(&dir).unwrap();
    drop(s);
    assert!(!recovery::crashed(&dir));
    let s = Session::open(&dir).unwrap();
    assert!(s.recovery().is_none());
}

/// The names of the tracks but the master.
fn names(s: &Session) -> Vec<String> {
    let mut all = track_names(s);
    all.retain(|n| n != "Master");
    all
}

/// The names of the tracks in each draft of the song, oldest first.
fn drafts(s: &Session) -> Vec<Vec<String>> {
    let versions = s.versions().unwrap();
    versions
        .iter()
        .filter(|v| v.name == xirius_core::session::DRAFT_NAME)
        .map(|v| {
            let p = s.store().unwrap().read_version(&v.id).unwrap();
            let names = p.tracks.values().map(|t| t.name.clone());
            let mut names: Vec<String> = names.filter(|n| n != "Master").collect();
            names.sort();
            names
        })
        .collect()
}

/// "A" saved, then undone, and "B" added in its place: the new step has the number of the one
/// saved.
fn edited_under_the_saved_number(dir: &PathBuf) -> Session {
    let mut s = Session::new("Night Walk");
    s.save_as(dir).unwrap();
    run(&mut s, "track.add.audio", json!({"name": "A"}));
    s.save().unwrap();
    let saved = s.cursor();
    s.undo(1).unwrap();
    run(&mut s, "track.add.audio", json!({"name": "B"}));
    assert_eq!(s.cursor(), saved);
    s
}

/// Leaves the song as an Xirius before 1.1.0-beta.61 did, which went by the number alone.
fn call_the_last_step_saved(dir: &std::path::Path, step: u64) {
    let path = dir.join("manifest.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    let lines = text.lines().map(|l| {
        if l.starts_with("saved_step = ") {
            format!("saved_step = {step}")
        } else {
            l.to_string()
        }
    });
    let lines: Vec<String> = lines.collect();
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

fn close(s: Session, crash: bool) {
    if crash {
        s.simulate_crash();
    } else {
        drop(s);
    }
}

#[test]
fn an_edit_with_the_number_of_the_saved_step_is_not_saved() {
    let (_dir_tmp, dir) = temp_dir("same-number");
    let mut s = edited_under_the_saved_number(&dir);
    assert!(s.unsaved());
    // Undo and redo do not make it the saved one.
    s.undo(1).unwrap();
    assert!(s.unsaved());
    s.redo(1).unwrap();
    assert!(s.unsaved());
    // A save does.
    s.save().unwrap();
    assert!(!s.unsaved());
    drop(s);
    let mut s = Session::open(&dir).unwrap();
    s.start_from_saved().unwrap();
    assert_eq!(names(&s), ["B"]);
    assert!(!s.unsaved());
    assert!(drafts(&s).is_empty());
}

#[test]
fn an_edit_with_the_number_of_the_saved_step_is_kept_when_the_song_is_opened_again() {
    // As this Xirius leaves it, and as an older one did.
    for older in [false, true] {
        let (_dir_tmp, dir) = temp_dir("same-number-closed");
        let s = edited_under_the_saved_number(&dir);
        let step = s.cursor();
        close(s, false);
        if older {
            call_the_last_step_saved(&dir, step);
        }

        let mut s = Session::open(&dir).unwrap();
        assert!(s.recovery().is_none(), "older: {older}");
        assert!(s.unsaved(), "older: {older}");
        s.start_from_saved().unwrap();
        assert_eq!(names(&s), ["A"], "older: {older}");
        assert!(!s.unsaved());
        assert_eq!(drafts(&s), [["B"]], "older: {older}");
        // It is a step back too.
        s.undo(1).unwrap();
        assert_eq!(names(&s), ["B"]);
        s.redo(1).unwrap();
        assert!(!s.unsaved());
        drop(s);
        // And again: nothing is added.
        let mut s = Session::open(&dir).unwrap();
        s.start_from_saved().unwrap();
        assert_eq!(names(&s), ["A"]);
        assert_eq!(drafts(&s).len(), 1);
    }
}

#[test]
fn an_edit_with_the_number_of_the_saved_step_comes_back_after_a_crash() {
    for older in [false, true] {
        let (_dir_tmp, dir) = temp_dir("same-number-crash");
        let s = edited_under_the_saved_number(&dir);
        let step = s.cursor();
        close(s, true);
        if older {
            call_the_last_step_saved(&dir, step);
        }

        let mut s = Session::open(&dir).unwrap();
        s.start_from_saved().unwrap();
        assert_eq!(names(&s), ["B"], "older: {older}");
        assert!(s.unsaved(), "older: {older}");
        assert_eq!(s.recovery().unwrap().steps, 1, "the one since the save");
        s.discard_unsaved().unwrap();
        assert_eq!(names(&s), ["A"]);
        assert!(!s.unsaved() && !s.is_dirty());
        s.undo(1).unwrap();
        assert_eq!(names(&s), ["B"]);
    }
}

/// More edits after it: the step of the saved number is not what was saved either.
#[test]
fn what_an_older_xirius_called_saved_is_not_gone_back_to_after_a_crash() {
    let (_dir_tmp, dir) = temp_dir("same-number-more");
    let mut s = edited_under_the_saved_number(&dir);
    let step = s.cursor();
    run(&mut s, "track.add.audio", json!({"name": "C"}));
    close(s, true);
    call_the_last_step_saved(&dir, step);

    let mut s = Session::open(&dir).unwrap();
    assert_eq!(names(&s), ["B", "C"]);
    assert!(s.unsaved());
    s.discard_unsaved().unwrap();
    assert_eq!(names(&s), ["A"]);
    assert!(!s.unsaved());
    s.redo(1).unwrap();
    assert_eq!(names(&s), ["B", "C"]);
}

/// The AI's request thrown away takes its steps out of the history, a save among them.
#[test]
fn an_edit_after_a_request_thrown_away_is_not_the_save_made_in_it() {
    let (_dir_tmp, dir) = temp_dir("request");
    let mut s = Session::new("Night Walk");
    s.save_as(&dir).unwrap();
    s.set_ai_permission(AiPermission::Edit).unwrap();
    let ai = RunOptions::ai("claude");
    s.run_value("ai.request.begin", json!({"title": "drums"}), &ai)
        .unwrap();
    s.run_value("track.add.audio", json!({"name": "A"}), &ai)
        .unwrap();
    s.save().unwrap();
    let saved = s.cursor();
    s.revert_request().unwrap();
    assert!(s.unsaved());
    run(&mut s, "track.add.audio", json!({"name": "B"}));
    assert_eq!(s.cursor(), saved);
    assert!(s.unsaved());
    drop(s);

    let mut s = Session::open(&dir).unwrap();
    s.start_from_saved().unwrap();
    assert_eq!(names(&s), ["A"]);
    assert_eq!(drafts(&s), [["B"]]);
}

/// A history that cannot be read starts again from the file, with numbers after those of the
/// states there.
#[test]
fn an_edit_of_a_history_started_again_is_not_the_one_saved_before() {
    let (_dir_tmp, dir) = temp_dir("again");
    let mut s = Session::new("Night Walk");
    s.save_as(&dir).unwrap();
    run(&mut s, "track.add.audio", json!({"name": "A"}));
    s.save().unwrap();
    let saved = s.cursor();
    drop(s);
    let state = dir.join(format!("history/{saved}.json"));
    std::fs::write(state, "not a state").unwrap();

    let mut s = Session::open(&dir).unwrap();
    s.start_from_saved().unwrap();
    assert!(!s.unsaved());
    run(&mut s, "track.add.audio", json!({"name": "B"}));
    assert!(s.cursor() > saved);
    assert!(s.unsaved());
    drop(s);
    let mut s = Session::open(&dir).unwrap();
    assert!(s.unsaved());
    s.start_from_saved().unwrap();
    assert_eq!(names(&s), ["A"]);
    assert_eq!(drafts(&s), [["A", "B"]]);
}

/// The file written since by another program: where the history ends is a save, no edit.
#[test]
fn a_song_at_an_earlier_save_leaves_no_draft() {
    let (_dir_tmp, dir) = temp_dir("earlier-save");
    let mut s = Session::new("Night Walk");
    s.save_as(&dir).unwrap();
    run(&mut s, "track.add.audio", json!({"name": "A"}));
    s.save().unwrap();
    let mut other = Session::new("Night Walk");
    other.amend(|p| *p = s.project().clone()).unwrap();
    run(&mut other, "track.add.audio", json!({"name": "B"}));
    drop(s);
    let store = xirius_core::store::Store::new(&dir);
    store.write_project(other.project()).unwrap();

    let mut s = Session::open(&dir).unwrap();
    assert!(!s.unsaved());
    s.start_from_saved().unwrap();
    assert_eq!(names(&s), ["A", "B"]);
    assert!(drafts(&s).is_empty());
}
