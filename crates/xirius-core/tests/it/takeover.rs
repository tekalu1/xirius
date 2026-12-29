//! A song that goes from one PC to another (PRJ-036), a case each: `B` had it, `A` opens it. Each
//! runs on one folder both see at once (a shared drive) and on two a service keeps the same.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::session::holder::{Mark, Marks, Opened, Pc};
use xirius_core::session::opening::{OpenId, OpenJob, OpenRequest};
use xirius_core::session::{Leaving, RunOptions, Session, Source, TAKE_OVER, keep_received};
use xirius_core::store::{Store, VersionKind};
use xirius_core::{Author, ErrorCode, Project, Registry};

use crate::cloud::{Cloud, files, pc};

pub const A: u32 = 0xa;
pub const B: u32 = 0xb;
pub const C: u32 = 0xc;

struct Case {
    _tmp: tempfile::TempDir,
    cloud: Cloud,
    a: PathBuf,
    b: PathBuf,
}

impl Case {
    fn sync(&mut self) {
        self.cloud.sync();
        assert!(
            self.cloud.conflicts.is_empty(),
            "two PCs wrote one file: {:?}",
            self.cloud.conflicts
        );
    }

    /// A song `B` made and saved with the track "saved", and has open.
    fn opened_by_b(&mut self) -> Session {
        let mut s = Session::new("Night Walk").on_pc(pc(B));
        add(&mut s, "saved");
        s.save_as(&self.b).unwrap();
        self.sync();
        s
    }
}

fn each(f: impl Fn(&mut Case)) {
    for folders in [1, 2] {
        let tmp = tempfile::tempdir().unwrap();
        let b = tmp.path().join("b").join("song");
        let a = if folders == 1 {
            b.clone()
        } else {
            tmp.path().join("a").join("song")
        };
        let mut sides = vec![b.clone(), a.clone()];
        sides.dedup();
        eprintln!("-- {folders} folder(s)");
        f(&mut Case {
            _tmp: tmp,
            cloud: Cloud::new(sides),
            a,
            b,
        });
    }
}

pub fn add(s: &mut Session, name: &str) {
    s.run_value(
        "track.add.audio",
        json!({ "name": name }),
        &RunOptions::human(),
    )
    .unwrap();
}

pub fn open(dir: &Path, who: u32, agreed: Option<&str>) -> xirius_core::CmdResult<Session> {
    Session::open_as(dir, Arc::new(Registry::standard()), pc(who), agreed)
}

/// Lets the song go, which another PC has taken. On a busy PC a look may take longer than it is
/// waited for.
pub fn go(s: &mut Session) {
    let until = Instant::now() + Duration::from_secs(60);
    while !s.has_left() {
        assert!(Instant::now() < until, "it was not let go");
        s.step_aside().unwrap();
    }
}

/// Two PCs look, and one of them finds that the other has the song.
fn one_goes(a: &mut Session, b: &mut Session) {
    let until = Instant::now() + Duration::from_secs(60);
    while !a.has_left() && !b.has_left() {
        assert!(Instant::now() < until, "neither let it go");
        a.step_aside().unwrap();
        b.step_aside().unwrap();
    }
}

/// Waits till the session sees that another PC has taken its song.
fn see(s: &Session) {
    let until = Instant::now() + Duration::from_secs(60);
    while s.taken().is_none() {
        assert!(Instant::now() < until, "the mark was not seen");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn names_of(p: &Project) -> Vec<String> {
    p.tracks
        .values()
        .map(|t| t.name.clone())
        .filter(|n| n != "Master")
        .collect()
}

pub fn names(s: &Session) -> Vec<String> {
    names_of(s.project())
}

pub fn mark(dir: &Path, who: u32) -> Option<Mark> {
    let path = dir.join(pc(who).id.folder()).join("open.json");
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The songs the versions `s` lists as drafts hold.
pub fn drafts(s: &Session) -> Vec<Vec<String>> {
    let store = s.store().unwrap();
    store
        .list_versions()
        .unwrap()
        .iter()
        .filter(|v| v.kind == VersionKind::Auto)
        .map(|v| names_of(&store.read_listed_version(v).unwrap()))
        .collect()
}

fn project_json(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join("project.json")).unwrap()
}

#[test]
fn the_song_the_other_pc_hands_over_goes_on_here_unsaved() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let saved = project_json(&c.b);
        let opening = b.opening().unwrap().to_string();

        let left = b.leave(Leaving::Asked).unwrap();
        assert!(left.draft.is_some());
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Handed);
        // Nothing of it has come yet but the song itself, over the network.
        keep_received(&c.a, pc(A).id, &opening, &left).unwrap();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();

        assert_eq!(names(&a), ["saved", "not saved"]);
        assert!(a.unsaved() && a.is_dirty());
        assert!(a.recovery().is_none());
        assert!(a.notices.is_empty(), "{:?}", a.notices);
        let arrival = a.arrival().unwrap().clone();
        assert_eq!((arrival.source, arrival.whole), (Source::Received, true));
        assert_eq!(arrival.at_ms, left.at_ms);
        assert_eq!(arrival.from.name, "PC-11");
        assert_eq!(a.steps().last().unwrap().command, TAKE_OVER);
        assert_eq!(project_json(&c.a), saved, "only a save writes the song");
        assert!(!c.a.join(pc(A).id.folder()).join("received.json").exists());
        let mine = mark(&c.a, A).unwrap();
        assert_eq!((mine.turn, mine.state), (2, Opened::Open));

        a.undo(1).unwrap();
        assert_eq!(names(&a), ["saved"]);
        assert!(!a.unsaved(), "one undo goes back to what was saved");
        a.redo(1).unwrap();
        c.sync();
        assert_eq!(drafts(&a), [["saved", "not saved"]]);

        // The session that let it go takes no command, and says why.
        let e = b
            .run_value("track.list", json!({}), &RunOptions::human())
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);
    });
}

#[test]
fn a_pc_that_does_not_answer_is_taken_over_from_as_far_as_its_history_came() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        c.sync();
        let opening = b.opening().unwrap().to_string();

        let a = open(&c.a, A, Some(&opening)).unwrap();
        assert_eq!(names(&a), ["saved", "not saved"]);
        let arrival = a.arrival().unwrap();
        assert_eq!((arrival.source, arrival.whole), (Source::History, false));
        assert_eq!(arrival.at_ms, b.steps().last().unwrap().at_ms);

        // B is still at it until the mark comes: what it does goes to its own place.
        add(&mut b, "later");
        c.sync();
        let before = project_json(&c.b);
        go(&mut b);
        c.sync();
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Closed);
        let e = b
            .run_value("track.list", json!({}), &RunOptions::human())
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);
        assert!(e.message.contains("PC-10 で開いたまま"), "{}", e.message);
        assert_eq!(project_json(&c.b), before);
        assert_eq!(drafts(&a), [["saved", "not saved", "later"]]);
        drop(b);
        c.sync();
        assert_eq!(names(&a), ["saved", "not saved"]);
    });
}

#[test]
fn a_song_taken_writes_none_of_the_files_the_pcs_share() {
    each(|c| {
        let mut b = c.opened_by_b();
        let opening = b.opening().unwrap().to_string();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();
        add(&mut a, "by A");
        a.save().unwrap();
        c.sync();
        let shared = ["project.json", "manifest.toml", "view.json"]
            .map(|f| std::fs::read(c.b.join(f)).unwrap());

        add(&mut b, "by B");
        see(&b);
        let e = b.save().unwrap_err();
        assert!(e.message.contains("PC-10"), "{}", e.message);
        assert!(
            b.run_value("project.save", json!({}), &RunOptions::ai("mcp"))
                .is_err()
        );
        b.save_version("mine").unwrap();
        b.auto_interval_ms = 0;
        assert!(b.autosave_if_due(u64::MAX).unwrap().is_some());
        assert_eq!(
            shared,
            ["project.json", "manifest.toml", "view.json"]
                .map(|f| std::fs::read(c.b.join(f)).unwrap())
        );
        c.sync();
        assert_eq!(names(&a), ["saved", "by A"]);
    });
}

#[test]
fn a_draft_that_cannot_be_written_keeps_the_song_open() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let index = c.b.join("versions/index.json");
        let list = std::fs::read(&index).unwrap();
        std::fs::remove_file(&index).unwrap();
        std::fs::create_dir(&index).unwrap();

        assert!(b.leave(Leaving::Asked).is_err());
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Open);
        add(&mut b, "still here");

        std::fs::remove_dir(&index).unwrap();
        std::fs::write(&index, list).unwrap();
        assert!(b.leave(Leaving::Asked).unwrap().draft.is_some());
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Handed);
    });
}

#[test]
fn giving_up_after_the_other_pc_closed_leaves_the_song_to_go_on_from_later() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let opening = b.opening().unwrap().to_string();
        let left = b.leave(Leaving::Asked).unwrap();
        c.sync();
        keep_received(&c.a, pc(A).id, &opening, &left).unwrap();
        let before = files(&c.a);

        let id = OpenId {
            job: 1,
            generation: 1,
        };
        let request = OpenRequest::TakeOver {
            path: c.a.clone(),
            opening: opening.clone(),
        };
        let job = OpenJob::start_from_saved(Session::new("here").on_pc(pc(A)), request, id)
            .unwrap_or_else(|e| panic!("{}", e.error));
        let until = Instant::now() + Duration::from_secs(30);
        while job.try_ready().is_err() {
            assert!(Instant::now() < until, "the song was not read");
            std::thread::sleep(Duration::from_millis(5));
        }
        job.decide(id, false);
        let back = loop {
            if let Ok(out) = job.try_finish() {
                break out;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(back.result.is_err());
        assert_eq!(back.session.project().name, "here");
        assert_eq!(
            files(&c.a),
            before,
            "nothing is written for a song given up"
        );

        // No window the next time: B has closed it.
        let a = open(&c.a, A, None).unwrap();
        assert_eq!(names(&a), ["saved", "not saved"]);
        assert!(a.arrival().unwrap().whole);
    });
}

#[test]
fn the_song_a_person_opens_goes_on_from_the_other_pc_and_not_from_what_was_saved() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let left = b.leave(Leaving::Asked).unwrap();
        c.sync();
        let id = OpenId {
            job: 1,
            generation: 1,
        };
        let job = OpenJob::start_from_saved(
            Session::new("here").on_pc(pc(A)),
            OpenRequest::Song(c.a.clone()),
            id,
        )
        .unwrap_or_else(|e| panic!("{}", e.error));
        let out = job.finish_blocking().unwrap();
        out.result.unwrap();
        let a = out.session;
        assert_eq!(names(&a), ["saved", "not saved"]);
        // All of it came through the folder: the hash in the mark tells.
        let arrival = a.arrival().unwrap();
        assert_eq!((arrival.source, arrival.whole), (Source::History, true));
        assert_eq!(arrival.at_ms, left.at_ms);
        assert_eq!(mark(&c.a, A).unwrap().state, Opened::Open);
        drop(a);
        assert_eq!(mark(&c.a, A).unwrap().state, Opened::Closed);
    });
}

#[test]
fn a_song_that_went_down_on_the_other_pc_is_not_recovered_there_once_taken() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let opening = b.opening().unwrap().to_string();
        b.simulate_crash();
        c.sync();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();
        assert!(a.recovery().is_none());
        assert_eq!(names(&a), ["saved", "not saved"]);
        a.undo(1).unwrap();
        add(&mut a, "by A");
        a.save().unwrap();
        drop(a);
        c.sync();

        let b = open(&c.b, B, None).unwrap();
        assert!(b.recovery().is_none(), "{:?}", b.notices);
        assert_eq!(names(&b), ["saved", "by A"]);
        assert!(!b.unsaved());
        assert!(b.arrival().is_none());
        // What went down with it is among the drafts.
        assert_eq!(drafts(&b), [["saved", "not saved"]]);
        assert_eq!(mark(&c.b, B).unwrap().turn, 3);
    });
}

#[test]
fn a_song_still_open_on_the_pc_that_took_it_is_not_opened_and_nothing_is_written() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let opening = b.opening().unwrap().to_string();
        b.simulate_crash();
        c.sync();
        let _a = open(&c.a, A, Some(&opening)).unwrap();
        c.sync();
        let before = files(&c.b);
        let e = open(&c.b, B, None).err().expect("A has it open");
        assert_eq!(e.code, ErrorCode::Conflict);
        assert_eq!(
            e.message,
            "この曲は PC-10 で開いたままです。Xirius の画面で開くと引き継げます"
        );
        assert_eq!(files(&c.b), before);
    });
}

#[test]
fn a_pc_that_goes_down_right_after_it_took_the_song_recovers_it_as_its_own() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        let opening = b.opening().unwrap().to_string();
        c.sync();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();
        add(&mut a, "by A");
        a.simulate_crash();
        let a = open(&c.a, A, None).unwrap();
        assert!(a.recovery().is_some());
        assert_eq!(names(&a), ["saved", "not saved", "by A"]);
        assert_eq!(mark(&c.a, A).unwrap().turn, 3);
    });
}

#[test]
fn the_song_goes_back_and_forth() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "1");
        for n in 2..6 {
            let (from, to, at) = if n % 2 == 0 {
                (B, A, c.a.clone())
            } else {
                (A, B, c.b.clone())
            };
            let opening = b.opening().unwrap().to_string();
            c.sync();
            let mut next = open(&at, to, Some(&opening)).unwrap();
            c.sync();
            go(&mut b);
            assert!(b.taken().is_none() && b.dir().is_none(), "let go");
            c.sync();
            assert_eq!(mark(&at, from).unwrap().state, Opened::Closed);
            assert_eq!(mark(&at, to).unwrap().turn, n);
            add(&mut next, &n.to_string());
            b = next;
        }
        assert_eq!(names(&b), ["saved", "1", "2", "3", "4", "5"]);
        c.sync();
        let places = std::fs::read_dir(&c.a)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("pc-"))
            .count();
        assert_eq!(places, 2);
    });
}

#[test]
fn a_third_pc_that_was_asleep_lets_the_song_go_too() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        c.sync();
        let opening = b.opening().unwrap().to_string();
        let mut third = open(&c.b, C, Some(&opening)).unwrap();
        add(&mut third, "by C");
        c.sync();
        let e = open(&c.a, A, Some(&opening)).err().expect("C has it now");
        assert!(e.message.contains("PC-12"), "{}", e.message);
        let opening = third.opening().unwrap().to_string();
        let a = open(&c.a, A, Some(&opening)).unwrap();
        assert_eq!(names(&a), ["saved", "not saved", "by C"]);
        c.sync();
        for s in [&mut b, &mut third] {
            go(s);
            assert!(s.dir().is_none());
        }
        assert!(a.taken().is_none());
        assert_eq!(mark(&c.a, A).unwrap().turn, 3);
    });
}

#[test]
fn of_two_pcs_that_opened_it_unseen_one_lets_it_go_and_its_edits_stay() {
    // Only with two folders can neither see the other.
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    let mut cloud = Cloud::new(vec![b_dir.clone(), a_dir.clone()]);
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    add(&mut s, "saved");
    s.save_as(&b_dir).unwrap();
    drop(s);
    cloud.sync();
    drop(open(&a_dir, A, None).unwrap());
    cloud.sync();

    let mut a = open(&a_dir, A, None).unwrap();
    let mut b = open(&b_dir, B, None).unwrap();
    assert_eq!(
        mark(&a_dir, A).unwrap().turn,
        mark(&b_dir, B).unwrap().turn,
        "the same turn"
    );
    add(&mut a, "by A");
    add(&mut b, "by B");
    cloud.sync();
    one_goes(&mut a, &mut b);
    cloud.sync();
    assert!(cloud.conflicts.is_empty(), "{:?}", cloud.conflicts);
    let (stays, lost) = match (a.dir().is_some(), b.dir().is_some()) {
        (true, false) => (&a, "by B"),
        (false, true) => (&b, "by A"),
        both => panic!("one of them has it: {both:?}"),
    };
    assert_eq!(drafts(stays), [["saved", lost]]);
}

#[test]
fn two_pcs_that_first_open_a_song_unseen_keep_the_edits_of_the_one_that_lets_it_go() {
    // The one time both write at the top of the folder: a song no PC has marked yet.
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    let mut cloud = Cloud::new(vec![b_dir.clone(), a_dir.clone()]);
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    add(&mut s, "saved");
    s.save_as(&b_dir).unwrap();
    drop(s);
    std::fs::remove_dir_all(b_dir.join(pc(B).id.folder())).unwrap();
    cloud.sync();

    let mut a = open(&a_dir, A, None).unwrap();
    let mut b = open(&b_dir, B, None).unwrap();
    add(&mut a, "by A");
    add(&mut b, "by B");
    cloud.sync();
    one_goes(&mut a, &mut b);
    cloud.sync();
    let (stays, dir, who, lost) = if a.dir().is_some() {
        (&a, &b_dir, B, "by B")
    } else {
        (&b, &a_dir, A, "by A")
    };
    assert!(drafts(stays).contains(&vec!["saved".to_string(), lost.to_string()]));
    let mark = mark(dir, who).unwrap();
    assert_eq!(mark.files, xirius_core::session::holder::Files::Own);
    // From the next time on, no file is written by both.
    drop(a);
    drop(b);
    cloud.sync();
    cloud.conflicts.clear();
    for (dir, who) in [(&a_dir, A), (&b_dir, B)] {
        let mut s = open(dir, who, None).unwrap();
        add(&mut s, "again");
        s.save().unwrap();
        drop(s);
        cloud.sync();
    }
    assert!(cloud.conflicts.is_empty(), "{:?}", cloud.conflicts);
}

#[test]
fn a_folder_no_mark_can_be_written_to_opens_and_saves_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    s.save_as(&dir).unwrap();
    drop(s);
    let folder = dir.join(pc(B).id.folder());
    std::fs::remove_dir_all(&folder).unwrap();
    // Nothing can be made below a file.
    std::fs::write(&folder, b"").unwrap();
    let mut s = open(&dir, B, None).unwrap();
    add(&mut s, "one");
    s.save().unwrap();
    s.step_aside().unwrap();
    assert!(s.dir().is_some());
    drop(s);
    let s = open(&dir, B, None).unwrap();
    assert_eq!(names(&s), ["one"]);
    assert!(s.recovery().is_none());
}

/// Closing says so in the song's folder. One thrown away or moved while the song was open is not
/// made again for that.
#[test]
fn closing_a_song_whose_folder_is_gone_makes_no_folder() {
    for saved in [true, false] {
        for agreed in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("song");
            let mut s = Session::new("Night Walk").on_pc(pc(B));
            s.save_as(&dir).unwrap();
            if agreed {
                // Another PC's, just taken.
                drop(s);
                s = open(&dir, A, None).unwrap();
            }
            if !saved {
                add(&mut s, "one");
                s.flush_writes();
            }
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(!dir.exists());
            drop(s);
            assert!(
                !dir.exists(),
                "saved {saved}, agreed {agreed}: {:?}",
                files(&dir)
            );
        }
    }
}

/// Nor is it made again for the mark, the lock, the history or the list of versions while the song
/// stays open. Saving says that it is not there, and the song can be saved as another.
#[test]
fn a_song_open_whose_folder_is_gone_makes_no_folder_until_it_is_saved_as_another() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    s.save_as(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let gone = |after: &str| assert!(!dir.exists(), "{after}: {:?}", files(&dir));
    let (looks, _) = s.looks().unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while s.looks().unwrap().0 < looks + 3 {
        assert!(Instant::now() < until);
        s.step_aside().unwrap();
    }
    gone("looks");
    add(&mut s, "one");
    s.flush_writes();
    gone("an edit");
    assert!(s.autosave_if_due(u64::MAX / 2).is_err());
    gone("a draft");
    let e = s.save().unwrap_err();
    assert_eq!(e.io_kind, Some(std::io::ErrorKind::NotFound), "{e:?}");
    gone("a save");
    assert!(s.unsaved());
    let other = tmp.path().join("other");
    s.save_as(&other).unwrap();
    gone("saved as another");
    drop(s);
    gone("closed");
    assert_eq!(names(&open(&other, B, None).unwrap()), ["one"]);
}

#[test]
fn a_song_of_one_pc_gains_a_mark_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    s.save_as(&dir).unwrap();
    add(&mut s, "one");
    assert!(dir.join("history/1.json").is_file());
    drop(s);
    let own: Vec<_> = files(&dir)
        .into_keys()
        .filter(|p| p.starts_with(pc(B).id.folder()))
        .collect();
    assert_eq!(own, [Path::new(&pc(B).id.folder()).join("open.json")]);
    let m = mark(&dir, B).unwrap();
    assert_eq!((m.turn, m.state), (1, Opened::Closed));
    let s = open(&dir, B, None).unwrap();
    assert_eq!(names(&s), ["one"], "its history goes on as before");
    assert_eq!(mark(&dir, B).unwrap().turn, 2);
}

#[test]
fn every_process_of_the_pc_lets_the_song_go_and_the_last_to_close_says_so() {
    each(|c| {
        let mut screen = c.opened_by_b();
        let mut mcp = open(&c.b, B, None).unwrap();
        assert_eq!(screen.opening(), mcp.opening(), "one opening for the PC");
        add(&mut screen, "by the screen");
        add(&mut mcp, "by the AI");
        c.sync();
        let opening = screen.opening().unwrap().to_string();
        let a = open(&c.a, A, Some(&opening)).unwrap();
        c.sync();
        for s in [&mut mcp, &mut screen] {
            go(s);
            assert!(
                s.run_value("track.list", json!({}), &RunOptions::ai("mcp"))
                    .is_err()
            );
        }
        c.sync();
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Closed);
        // A keeps the AI's too: it could not know that B would.
        let mut kept = drafts(&a);
        kept.sort();
        kept.dedup();
        assert_eq!(kept, [["saved", "by the AI"], ["saved", "by the screen"]]);
        drop(a);
        c.sync();
        // One that let it go can take the song up again once it is free.
        mcp.run_value(
            "project.open",
            json!({ "path": c.b.display().to_string() }),
            &RunOptions::human(),
        )
        .unwrap();
        assert!(mcp.opening().is_some());
        add(&mut mcp, "again");
    });
}

#[test]
fn the_mark_is_not_closed_while_another_process_has_the_song() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut screen = Session::new("Night Walk").on_pc(pc(B));
    screen.save_as(&dir).unwrap();
    let mcp = open(&dir, B, None).unwrap();
    drop(screen);
    assert_eq!(mark(&dir, B).unwrap().state, Opened::Open);
    drop(mcp);
    assert_eq!(mark(&dir, B).unwrap().state, Opened::Closed);
}

#[test]
fn a_session_hands_over_for_the_others_of_its_pc() {
    each(|c| {
        let mut screen = c.opened_by_b();
        let mut mcp = open(&c.b, B, None).unwrap();
        add(&mut mcp, "by the AI");
        screen.leave(Leaving::Asked).unwrap();
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Handed);
        go(&mut mcp);
        assert!(
            mcp.run_value("track.list", json!({}), &RunOptions::ai("mcp"))
                .is_err()
        );
        let m = mark(&c.b, B).unwrap();
        assert_eq!(m.state, Opened::Handed, "what the screen handed stands");
        c.sync();
        let a = open(&c.a, A, None).unwrap();
        assert_eq!(names(&a), ["saved"]);
        assert!(drafts(&a).contains(&vec!["saved".to_string(), "by the AI".to_string()]));
    });
}

/// What the next PC saved may come before its mark does: the process that is still there has nothing
/// to write of it.
#[test]
fn a_process_left_behind_lets_the_song_go_though_another_pc_saved_it_since() {
    each(|c| {
        let mut screen = c.opened_by_b();
        let mut mcp = open(&c.b, B, None).unwrap();
        screen.leave(Leaving::Asked).unwrap();
        c.sync();
        let mut a = open(&c.a, A, None).unwrap();
        add(&mut a, "by A");
        a.save().unwrap();
        let saved = std::fs::read(c.a.join("project.json")).unwrap();
        std::fs::write(c.b.join("project.json"), &saved).unwrap();
        go(&mut mcp);
        assert_eq!(std::fs::read(c.b.join("project.json")).unwrap(), saved);
    });
}

#[test]
fn a_song_closed_as_usual_starts_from_what_was_saved_on_the_next_pc() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        drop(b);
        c.sync();
        let mut a = open(&c.a, A, None).unwrap();
        assert_eq!(names(&a), ["saved"]);
        assert!(!a.unsaved() && a.arrival().is_none());
        assert!(a.notices.is_empty(), "{:?}", a.notices);
        add(&mut a, "by A");
        a.save().unwrap();
        drop(a);
        c.sync();
        let b = open(&c.b, B, None).unwrap();
        assert_eq!(names(&b), ["saved", "by A"]);
        assert!(!b.unsaved());
        assert_eq!(drafts(&b), [["saved", "not saved"]]);
    });
}

#[test]
fn a_save_that_came_before_the_history_is_not_gone_back_from() {
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    let mut cloud = Cloud::new(vec![b_dir.clone(), a_dir.clone()]);
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&b_dir).unwrap();
    add(&mut b, "older");
    cloud.sync();
    add(&mut b, "newer");
    b.save().unwrap();
    // Only the song itself has come of the save.
    let newest = std::fs::read(b_dir.join("project.json")).unwrap();
    cloud.bring(1, Path::new("project.json"), Some(&newest));

    let a = open(&a_dir, A, b.opening()).unwrap();
    assert_eq!(names(&a), ["saved", "older", "newer"]);
    assert!(!a.unsaved());
    let arrival = a.arrival().unwrap();
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
    // Which of the two came first cannot be told from what is here: the history is kept.
    assert!(drafts(&a).contains(&vec!["saved".to_string(), "older".to_string()]));
}

#[test]
fn a_state_that_has_not_come_gives_way_to_the_one_before_it_and_then_to_the_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&dir).unwrap();
    add(&mut b, "1");
    b.auto_interval_ms = 0;
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    add(&mut b, "2");
    let opening = b.opening().unwrap().to_string();
    b.simulate_crash();
    let copy = |to: &str, gone: &[&str]| {
        let to = tmp.path().join(to);
        for (file, bytes) in files(&dir) {
            if gone.iter().any(|g| file == Path::new(g)) {
                continue;
            }
            let path = to.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        to
    };
    let last = Store::new(&dir).read_index().unwrap().unwrap().cursor;
    let state = |n: u64| format!("history/{n}.json");

    let a = open(&copy("no-last", &[&state(last)]), A, Some(&opening)).unwrap();
    assert_eq!(names(&a), ["saved", "1"]);
    assert_eq!(a.arrival().unwrap().source, Source::History);

    let a = open(
        &copy("no-index", &["history/index.json"]),
        A,
        Some(&opening),
    )
    .unwrap();
    assert_eq!(names(&a), ["saved", "1"]);
    assert_eq!(a.arrival().unwrap().source, Source::Draft);

    let gone = ["history/index.json", "versions/index.json"];
    let a = open(&copy("nothing", &gone), A, Some(&opening)).unwrap();
    assert_eq!(names(&a), ["saved"]);
    let arrival = a.arrival().unwrap();
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
}

#[test]
fn a_mark_half_brought_counts_as_not_there_and_is_read_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    b.save_as(&dir).unwrap();
    let other = dir.join(pc(A).id.folder()).join("open.json");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    let text = json!({
        "format": 1, "pc": pc(A).id, "name": "PC-10", "files": "own", "turn": 9,
        "opening": "ff", "state": "open", "later": {"a": 1},
    })
    .to_string();
    std::fs::write(&other, &text[..text.len() / 2]).unwrap();
    b.step_aside().unwrap();
    assert!(b.dir().is_some());
    std::fs::write(other.with_file_name("open (1).json"), &text).unwrap();
    b.step_aside().unwrap();
    assert!(b.dir().is_some(), "a copy the service made is not a mark");
    std::fs::write(&other, &text).unwrap();
    // Seen by the watch alone, which a window goes by.
    let until = Instant::now() + Duration::from_secs(20);
    while b.taken().is_none() {
        assert!(Instant::now() < until, "the mark was not seen");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(b.taken().unwrap().name, "PC-10");
}

#[test]
fn a_mark_that_comes_whole_as_the_song_is_opened_is_seen() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    b.save_as(&dir).unwrap();
    let path = dir.join(pc(B).id.folder()).join("open.json");
    let text = std::fs::read(&path).unwrap();
    std::fs::write(&path, &text[..text.len() / 2]).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            std::fs::write(&path, &text).unwrap();
        });
        assert!(open(&dir, A, None).is_err());
    });
}

#[test]
fn a_copy_of_the_song_has_every_version_and_no_mark_of_the_others() {
    each(|c| {
        let mut b = c.opened_by_b();
        b.save_version("by B").unwrap();
        drop(b);
        c.sync();
        let mut a = open(&c.a, A, None).unwrap();
        a.save_version("by A").unwrap();
        let ids: Vec<String> = a.versions().unwrap().into_iter().map(|v| v.id).collect();
        assert!(ids.iter().any(|id| id.ends_with("-song")), "{ids:?}");
        for id in &ids {
            a.store().unwrap().read_version(id).unwrap();
        }
        let copy = c.a.with_file_name("copy");
        a.save_as(&copy).unwrap();
        let list = Store::new(&copy).list_versions().unwrap();
        for name in ["by A", "by B"] {
            let v = list.iter().find(|v| v.name == name).unwrap();
            assert!(v.own_number().is_some());
            Store::new(&copy).read_version(&v.id).unwrap();
        }
        let mut numbers: Vec<_> = list.iter().map(|v| v.id.clone()).collect();
        numbers.sort();
        numbers.dedup();
        assert_eq!(numbers.len(), list.len(), "each its own number");
        assert!(mark(&copy, B).is_none());
        assert_eq!(mark(&copy, A).unwrap().turn, 1);
        assert_eq!(mark(&c.a, A).unwrap().state, Opened::Closed);
    });
}

#[test]
fn a_look_reads_the_marks_only_when_they_change() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    b.save_as(&dir).unwrap();
    let held = |s: &Session| s.looks().unwrap();
    // The mark is read once, and once more when a coarse clock would tell a write after it.
    let until = Instant::now() + Duration::from_secs(20);
    while held(&b).1 < 2 {
        assert!(Instant::now() < until, "{:?}", held(&b));
        std::thread::sleep(Duration::from_millis(50));
    }
    let (looks, reads) = held(&b);
    for _ in 0..50 {
        b.step_aside().unwrap();
    }
    let after = held(&b);
    // One that comes while another looks has what that one saw.
    assert!(after.0 > looks + 20, "{looks} to {}", after.0);
    assert_eq!(after.1, reads, "nothing changed");
}

#[test]
fn pc_ids_are_checked() {
    let ok = |s: &str| xirius_core::session::holder::PcId::parse(s).is_some();
    assert!(ok("4f1c09b27ae3"));
    for bad in [
        "",
        "4f1c09b27ae",
        "4F1C09B27AE3",
        "../09b27ae3x",
        "4f1c09b27ae3 (1)",
    ] {
        assert!(!ok(bad), "{bad}");
    }
    assert_eq!(Pc::new(pc(A).id, "x").id.folder(), "pc-00000a00000a");
}

#[test]
fn a_process_left_behind_brings_no_old_state_back() {
    for told in [true, false] {
        each(|c| {
            let mut mcp = c.opened_by_b();
            add(&mut mcp, "by the AI");
            c.sync();
            let opening = mcp.opening().unwrap().to_string();
            let mut a = open(&c.a, A, Some(&opening)).unwrap();
            add(&mut a, "by A");
            a.save().unwrap();
            drop(a);
            c.sync();
            // Another process of B takes the song up again while the first still sits on it.
            add(&mut mcp, "late");
            let mut cli = open(&c.b, B, None).unwrap();
            assert_ne!(cli.opening(), mcp.opening());
            add(&mut cli, "newest");
            cli.save().unwrap();
            drop(cli);
            assert_eq!(mark(&c.b, B).unwrap().state, Opened::Open, "one is left");
            if told {
                go(&mut mcp);
                assert!(mcp.has_left());
            }
            drop(mcp);
            assert_eq!(mark(&c.b, B).unwrap().state, Opened::Closed);
            c.sync();
            for (dir, who) in [(c.b.clone(), B), (c.a.clone(), A)] {
                let s = open(&dir, who, None).unwrap();
                assert_eq!(names(&s), ["saved", "by the AI", "by A", "newest"]);
                assert!(!s.unsaved() && !s.is_dirty());
                let late = ["saved", "by the AI", "late"].map(String::from).to_vec();
                assert!(drafts(&s).contains(&late), "{:?}", drafts(&s));
                drop(s);
                c.sync();
            }
        });
    }
}

#[test]
fn the_song_goes_on_from_any_process_of_the_other_pc_and_the_rest_are_drafts() {
    for screen_too in [false, true] {
        each(|c| {
            // Whichever opened it first, the one edited last goes on.
            let mut mcp = c.opened_by_b();
            let mut screen = open(&c.b, B, None).unwrap();
            add(&mut mcp, "by the AI");
            if screen_too {
                add(&mut screen, "by the screen");
            }
            let opening = screen.opening().unwrap().to_string();
            screen.simulate_crash();
            mcp.simulate_crash();
            c.sync();
            let a = open(&c.a, A, Some(&opening)).unwrap();
            assert_eq!(a.arrival().unwrap().source, Source::History);
            if screen_too {
                assert_eq!(names(&a), ["saved", "by the screen"]);
                assert_eq!(drafts(&a), [["saved", "by the AI"]]);
            } else {
                assert_eq!(names(&a), ["saved", "by the AI"]);
            }
        });
    }
}

#[test]
fn edits_from_before_there_were_marks_are_kept_when_another_pc_marked_the_song_first() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&dir).unwrap();
    add(&mut b, "not saved");
    drop(b);
    std::fs::remove_dir_all(dir.join(pc(B).id.folder())).unwrap();
    let theirs = dir.join(pc(A).id.folder());
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(
        theirs.join("open.json"),
        json!({
            "format": 1, "pc": pc(A).id, "name": "PC-10", "files": "own", "turn": 1,
            "opening": "ff", "state": "closed",
        })
        .to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let b = open(&dir, B, None).unwrap();
        assert_eq!(names(&b), ["saved"]);
        assert_eq!(drafts(&b), [["saved", "not saved"]], "once");
    }
}

#[test]
fn a_pc_moves_to_its_own_place_with_the_last_of_its_processes() {
    let tmp = tempfile::tempdir().unwrap();
    let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
    let mut cloud = Cloud::new(vec![b_dir.clone(), a_dir.clone()]);
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    add(&mut s, "saved");
    s.save_as(&b_dir).unwrap();
    drop(s);
    std::fs::remove_dir_all(b_dir.join(pc(B).id.folder())).unwrap();
    cloud.sync();
    let mut a = [(); 2].map(|_| open(&a_dir, A, None).unwrap());
    let mut b = [(); 2].map(|_| open(&b_dir, B, None).unwrap());
    cloud.sync();
    for (a, b) in a.iter_mut().zip(&mut b) {
        one_goes(a, b);
    }
    let (dir, who) = if a[0].has_left() {
        (&a_dir, A)
    } else {
        (&b_dir, B)
    };
    assert_eq!(a[0].has_left(), a[1].has_left());
    assert_ne!(a[0].has_left(), b[0].has_left());
    use xirius_core::session::holder::Files;
    let m = mark(dir, who).unwrap();
    assert_eq!((m.files, m.state), (Files::Own, Opened::Closed));

    // While one is still at the top, the mark says so.
    let (stays, dir, who) = if a[0].has_left() {
        (&mut b, &b_dir, B)
    } else {
        (&mut a, &a_dir, A)
    };
    let mut theirs = mark(dir, who).unwrap();
    theirs.pc = pc(C).id;
    theirs.turn += 1;
    let path = dir.join(pc(C).id.folder()).join("open.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(&theirs).unwrap()).unwrap();
    for files in [Files::Song, Files::Own] {
        let s = stays.iter_mut().find(|s| !s.has_left()).unwrap();
        go(s);
        assert!(s.has_left());
        assert_eq!(mark(dir, who).unwrap().files, files);
    }
}

/// Gives a file of the song in `dir` another name, as `file.rename` does.
fn rename(s: &mut Session, dir: &Path, disk: (&str, &str), file: (&str, &str)) {
    std::fs::rename(dir.join(disk.0), dir.join(disk.1)).unwrap();
    s.run_value(
        "clip.relink",
        json!({
            "files": [{ "from": file.0, "to": file.1 }],
            "disk": [{ "from": disk.0, "to": disk.1 }],
        }),
        &RunOptions::human(),
    )
    .unwrap();
}

/// A song whose saved file names `Loops/1.wav`, renamed since to `Beats/2.wav`.
fn renamed(c: &mut Case) -> Session {
    let mut b = c.opened_by_b();
    std::fs::create_dir(c.b.join("Loops")).unwrap();
    std::fs::write(c.b.join("Loops/1.wav"), b"sound").unwrap();
    b.run_value(
        "clip.import.place",
        json!({ "file": "Loops/1.wav", "length": 480 }),
        &RunOptions::human(),
    )
    .unwrap();
    b.save().unwrap();
    rename(
        &mut b,
        &c.b,
        ("Loops", "Beats"),
        ("Loops/1.wav", "Beats/1.wav"),
    );
    rename(
        &mut b,
        &c.b,
        ("Beats/1.wav", "Beats/2.wav"),
        ("Beats/1.wav", "Beats/2.wav"),
    );
    c.sync();
    // The service leaves the folder it emptied.
    let _ = std::fs::remove_dir(c.a.join("Loops"));
    b
}

fn sound(dir: &Path) -> Vec<String> {
    files(dir)
        .into_keys()
        .filter(|f| f.extension().is_some_and(|e| e == "wav"))
        .map(|f| f.to_string_lossy().replace('\\', "/"))
        .collect()
}

#[test]
fn a_file_renamed_on_the_other_pc_goes_back_with_the_undo_to_what_was_saved() {
    each(|c| {
        let b = renamed(c);
        let opening = b.opening().unwrap().to_string();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();
        assert_eq!(sound(&c.a), ["Beats/2.wav"]);
        a.undo(1).unwrap();
        assert_eq!(sound(&c.a), ["Loops/1.wav"]);
        a.redo(1).unwrap();
        assert_eq!(sound(&c.a), ["Beats/2.wav"]);
        // A disk that cannot follow does not keep the history from moving.
        std::fs::remove_file(c.a.join("Beats/2.wav")).unwrap();
        a.undo(1).unwrap();
    });
}

#[test]
fn a_file_renamed_and_not_saved_has_its_name_back_when_the_song_starts_from_what_was_saved() {
    each(|c| {
        drop(renamed(c));
        c.sync();
        let a = open(&c.a, A, None).unwrap();
        assert!(!a.unsaved());
        assert_eq!(sound(&c.a), ["Loops/1.wav"]);
        drop(a);
        c.sync();
        // B's own history still ends at the other name.
        let b = open(&c.b, B, None).unwrap();
        assert!(!b.unsaved());
        assert_eq!(sound(&c.b), ["Loops/1.wav"]);
    });
    each(|c| {
        let mut b = renamed(c);
        b.save().unwrap();
        drop(b);
        c.sync();
        let a = open(&c.a, A, None).unwrap();
        assert!(!a.unsaved());
        assert_eq!(sound(&c.a), ["Beats/2.wav"], "it was saved so");
    });
}

#[test]
fn the_work_copy_of_an_ai_is_kept_as_a_draft_too() {
    each(|c| {
        let mut b = c.opened_by_b();
        add(&mut b, "not saved");
        b.run_value(
            "ai.request.begin",
            json!({ "title": "drums", "draft": true }),
            &RunOptions::ai("mcp"),
        )
        .unwrap();
        b.run_value(
            "track.add.audio",
            json!({ "name": "on the work copy" }),
            &RunOptions::ai("mcp"),
        )
        .unwrap();
        assert_eq!(names(&b), ["saved", "not saved"]);
        b.leave(Leaving::Asked).unwrap();
        c.sync();
        let a = open(&c.a, A, None).unwrap();
        assert_eq!(names(&a), ["saved", "not saved"]);
        assert_eq!(
            drafts(&a),
            [
                vec!["saved", "not saved", "on the work copy"],
                vec!["saved", "not saved"]
            ]
        );
    });
}

#[test]
fn a_song_saved_on_another_pc_is_not_gone_back_from_to_what_a_process_here_had() {
    each(|c| {
        let mut left = c.opened_by_b();
        add(&mut left, "1");
        c.sync();
        let opening = left.opening().unwrap().to_string();
        let mut a = open(&c.a, A, Some(&opening)).unwrap();
        add(&mut a, "by A");
        a.save().unwrap();
        drop(a);
        c.sync();
        add(&mut left, "late");
        let newest = ["saved", "1", "by A"];
        // One that only looked leaves no history of its own; the next is not to start from the
        // process that was left with the song.
        for _ in 0..2 {
            let s = open(&c.b, B, None).unwrap();
            assert_eq!(names(&s), newest);
            assert!(!s.unsaved() && !s.is_dirty());
        }
        // Nor is the one after that process went down, or could not say how it left.
        left.simulate_crash();
        let s = open(&c.b, B, None).unwrap();
        assert_eq!(names(&s), newest);
        assert!(s.recovery().is_none() && !s.unsaved());
        assert!(drafts(&s).contains(&["saved", "1", "late"].map(String::from).to_vec()));
        drop(s);
        let n = open(&c.b, B, None).map(|s| drafts(&s).len()).unwrap();
        assert_eq!(open(&c.b, B, None).map(|s| drafts(&s).len()).unwrap(), n);
    });
}

#[test]
fn edits_go_on_from_run_to_run_in_a_song_two_pcs_have() {
    each(|c| {
        drop(c.opened_by_b());
        c.sync();
        drop(open(&c.a, A, None).unwrap());
        c.sync();
        let mut want = vec!["saved".to_string()];
        for n in 0..3 {
            let mut b = open(&c.b, B, None).unwrap();
            assert_eq!(names(&b), want);
            add(&mut b, &n.to_string());
            want.push(n.to_string());
            if n == 1 {
                b.save().unwrap();
            }
        }
        let b = open(&c.b, B, None).unwrap();
        assert!(names(&b) == want && b.unsaved());
        b.simulate_crash();
        assert!(open(&c.b, B, None).unwrap().recovery().is_some());
    });
}

#[test]
fn a_song_whose_window_went_down_stays_open_when_the_ai_s_server_closes_it() {
    each(|c| {
        let mut screen = c.opened_by_b();
        let mcp = open(&c.b, B, None).unwrap();
        add(&mut screen, "not saved");
        let opening = screen.opening().unwrap().to_string();
        screen.simulate_crash();
        drop(mcp);
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Open);
        c.sync();
        let a = open(&c.a, A, Some(&opening)).unwrap();
        assert_eq!(names(&a), ["saved", "not saved"]);
        drop(a);
        c.sync();
        drop(open(&c.b, B, None).unwrap());
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Closed);
    });
}

/// A song both PCs have opened, which `B` has open again with nothing done.
fn known_to_both(c: &mut Case) -> Session {
    drop(c.opened_by_b());
    c.sync();
    drop(open(&c.a, A, None).unwrap());
    c.sync();
    open(&c.b, B, None).unwrap()
}

#[test]
fn a_value_saved_on_another_pc_is_not_gone_back_from() {
    each(|c| {
        let run = |s: &mut Session, name: &str, args| {
            s.run_value(name, args, &RunOptions::human()).unwrap()
        };
        let gain = |s: &Session| {
            let x = s.project().tracks.values().find_map(|t| t.inserts.first());
            x.unwrap().params.values().copied().collect::<Vec<_>>()
        };
        let mut left = c.opened_by_b();
        let track = left
            .project()
            .tracks
            .values()
            .find(|t| t.name == "saved")
            .unwrap()
            .id
            .to_string();
        run(
            &mut left,
            "plugin.add",
            json!({ "track": track, "name": "EQ" }),
        );
        left.save().unwrap();
        let x = left
            .project()
            .tracks
            .values()
            .find_map(|t| t.inserts.first());
        let x = x.unwrap();
        assert_eq!(x.format, "builtin");
        let set = |v: f64| json!({ "id": x.id.to_string(), "param": "gain", "value": v });
        let (theirs, late) = (set(3.0), set(1.0));
        c.sync();
        let mut a = open(&c.a, A, left.opening()).unwrap();
        run(&mut a, "plugin.param.set", theirs);
        a.save().unwrap();
        let want = gain(&a);
        drop(a);
        c.sync();
        run(&mut left, "plugin.param.set", late);
        assert_ne!(gain(&left), want);
        for _ in 0..2 {
            assert_eq!(gain(&open(&c.b, B, None).unwrap()), want);
        }
        left.simulate_crash();
        assert_eq!(gain(&open(&c.b, B, None).unwrap()), want);
    });
}

#[test]
fn runs_beside_a_window_go_on_from_each_other_in_a_song_two_pcs_have() {
    each(|c| {
        let mut window = known_to_both(c);
        add(&mut window, "in the window");
        let mut want = vec!["saved".to_string(), "in the window".to_string()];
        for n in 0..3 {
            let mut cli = open(&c.b, B, None).unwrap();
            assert_eq!(names(&cli), want);
            assert!(cli.notices.is_empty(), "{:?}", cli.notices);
            add(&mut cli, &n.to_string());
            want.push(n.to_string());
        }
    });
}

#[test]
fn a_window_that_went_down_after_another_process_saved_is_recovered_as_before() {
    each(|c| {
        let mut window = known_to_both(c);
        add(&mut window, "1");
        let mut mcp = open(&c.b, B, None).unwrap();
        add(&mut mcp, "by the AI");
        mcp.save().unwrap();
        drop(mcp);
        std::thread::sleep(Duration::from_millis(5));
        add(&mut window, "2");
        window.simulate_crash();
        let s = open(&c.b, B, None).unwrap();
        assert!(s.recovery().is_some());
        assert_eq!(names(&s), ["saved", "1", "2"]);
    });
}

#[test]
fn a_process_that_went_down_with_nothing_unsaved_does_not_keep_the_song_open() {
    each(|c| {
        let mut screen = c.opened_by_b();
        let mcp = open(&c.b, B, None).unwrap();
        mcp.simulate_crash();
        add(&mut screen, "1");
        screen.save().unwrap();
        drop(screen);
        assert_eq!(mark(&c.b, B).unwrap().state, Opened::Closed);
        c.sync();
        assert_eq!(names(&open(&c.a, A, None).unwrap()), ["saved", "1"]);
    });
}

#[test]
fn a_lane_that_began_before_the_song_was_saved_is_older_than_it() {
    each(|c| {
        let mut window = known_to_both(c);
        add(&mut window, "1");
        let mut cli = open(&c.b, B, None).unwrap();
        add(&mut cli, "by the CLI");
        drop(cli);
        add(&mut window, "2");
        window.save().unwrap();
        for told in [true, false] {
            let cli = open(&c.b, B, None).unwrap();
            assert_eq!(names(&cli), ["saved", "1", "2"]);
            assert_eq!(!cli.notices.is_empty(), told, "{:?}", cli.notices);
            let want = ["saved", "1", "by the CLI"].map(String::from).to_vec();
            assert!(drafts(&cli).contains(&want));
        }
    });
}

#[test]
fn a_person_is_told_of_edits_that_were_a_draft_already() {
    each(|c| {
        let mut window = known_to_both(c);
        window.auto_interval_ms = 0;
        add(&mut window, "1");
        window.autosave_if_due(u64::MAX).unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let mut mcp = open(&c.b, B, None).unwrap();
        add(&mut mcp, "by the AI");
        mcp.save().unwrap();
        drop(mcp);
        window.simulate_crash();
        let s = open(&c.b, B, None).unwrap();
        assert_eq!(names(&s), ["saved", "1", "by the AI"]);
        let draft = s.store().unwrap().own_versions().unwrap();
        let draft = draft.iter().find(|v| v.kind == VersionKind::Auto).unwrap();
        let told = format!("未保存の編集は、バージョン {} に", draft.id);
        assert!(
            s.notices.iter().any(|n| n.contains(&told)),
            "{:?}",
            s.notices
        );
        assert_eq!(drafts(&s), [["saved", "1"]]);
    });
}

fn autosaves(s: &mut Session, n: usize) {
    s.auto_interval_ms = 0;
    for i in 0..n {
        add(s, &format!("t{i}"));
        s.autosave_if_due(u64::MAX).unwrap().unwrap();
    }
}

#[test]
fn edits_left_are_not_pushed_out_by_the_drafts_of_the_timer() {
    each(|c| {
        // The same whether the edits left were the timer's draft already.
        for timed in [false, true] {
            let mut b = match Marks::read(&c.b) {
                Ok(m) if !m.pcs.is_empty() => {
                    let taken = m.elsewhere(pc(B).id).map(|m| m.opening.clone());
                    open(&c.b, B, taken.as_deref()).unwrap()
                }
                _ => c.opened_by_b(),
            };
            let late = format!("late {timed}");
            add(&mut b, &late);
            if timed {
                b.auto_interval_ms = 0;
                b.autosave_if_due(u64::MAX).unwrap().unwrap();
            }
            c.sync();
            let a = open(&c.a, A, b.opening()).unwrap();
            c.sync();
            go(&mut b);
            c.sync();
            drop(a);
            c.sync();
            let mut b = open(&c.b, B, None).unwrap();
            autosaves(&mut b, 25);
            let all = b.store().unwrap().own_versions().unwrap();
            let count = |left| {
                let of = all.iter().filter(|v| v.kind == VersionKind::Auto);
                of.filter(|v| v.left == left).count()
            };
            assert_eq!(count(false), xirius_core::session::AUTO_KEEP);
            let kept = drafts(&b);
            assert!(
                kept.iter().any(|d| d.last() == Some(&late)),
                "{late}: {kept:?}"
            );
            // The list while the drafts are still being written says the same.
            assert_eq!(b.versions().unwrap().len(), kept_versions(&b));
            b.save().unwrap();
            drop(b);
            c.sync();
        }
    });
}

fn kept_versions(s: &Session) -> usize {
    s.store().unwrap().list_versions().unwrap().len()
}

#[test]
fn no_more_edits_left_are_kept_than_drafts_of_the_timer() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Session::new("Night Walk").on_pc(pc(B));
    s.save_as(tmp.path().join("song")).unwrap();
    autosaves(&mut s, 3);
    let store = s.store().unwrap().clone();
    let mut p = Project::new("Night Walk");
    for n in 0..30 {
        p.name = format!("{n}");
        let v = store.keep_left(1, "下書き", &p).unwrap();
        assert!(v.left);
        assert_eq!(store.keep_left(1, "下書き", &p).unwrap().id, v.id);
    }
    store.prune_auto(20).unwrap();
    let all = store.own_versions().unwrap();
    assert_eq!(all.iter().filter(|v| v.left).count(), 20);
    let timed = all
        .iter()
        .filter(|v| v.kind == VersionKind::Auto && !v.left);
    assert_eq!(timed.count(), 3);
    // An older Xirius does not know the field, and reads the list without it.
    let text = std::fs::read_to_string(store.dir.join("versions/index.json")).unwrap();
    assert_eq!(text.matches("\"left\"").count(), 20);
}

/// Brings the files of `from` that `which` names to `to`, and no others.
pub fn bring(from: &Path, to: &Path, which: impl Fn(&str) -> bool) {
    for (file, bytes) in files(from) {
        if which(&file.to_string_lossy().replace('\\', "/")) {
            let path = to.join(&file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
    }
}

pub fn two_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    (tmp, a, b)
}

fn save_times(dir: &Path) -> Vec<u64> {
    let all = Store::new(dir).own_versions().unwrap();
    all.iter()
        .filter(|v| v.kind == VersionKind::Named)
        .map(|v| v.created_ms)
        .collect()
}

#[test]
fn a_song_whose_last_save_has_not_come_says_it_may_not_be_the_newest() {
    // The mark alone has come of the save, and then the list of versions too.
    for listed in [false, true] {
        let (_tmp, a_dir, b_dir) = two_folders();
        let mut b = Session::new("Night Walk").on_pc(pc(B));
        add(&mut b, "saved");
        b.save_as(&b_dir).unwrap();
        bring(&b_dir, &a_dir, |_| true);
        std::thread::sleep(Duration::from_millis(5));
        add(&mut b, "newer");
        b.save().unwrap();
        drop(b);
        let left = mark(&b_dir, B).unwrap().left.unwrap();
        let hash = Store::new(&b_dir).project_hash().unwrap().unwrap();
        assert_eq!(left.sha256, hash);
        bring(&b_dir, &a_dir, |f| {
            f.starts_with("pc-") || listed && f.starts_with("versions/")
        });

        let mut a = open(&a_dir, A, None).unwrap();
        assert_eq!(names(&a), ["saved"]);
        assert!(!a.unsaved() && a.steps().iter().all(|s| s.command != TAKE_OVER));
        let arrival = a.arrival().unwrap().clone();
        assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
        let times = save_times(&b_dir);
        assert_eq!(times.len(), 2);
        assert_eq!(arrival.at_ms, times[0], "when what is open was saved");
        assert_eq!(a.disk_changed().unwrap(), None);
        // The save comes after all: it is a change by another program, as ever.
        bring(&b_dir, &a_dir, |f| f == "project.json");
        assert_eq!(a.disk_changed().unwrap(), Some(hash));
        assert!(a.reload_from_disk(&Author::Human).unwrap().is_some());
        assert_eq!(names(&a), ["saved", "newer"]);
    }
}

#[test]
fn a_mark_closed_after_another_pc_took_the_song_says_nothing_of_what_is_saved() {
    each(|c| {
        let mut b = c.opened_by_b();
        let mut a = open(&c.a, A, b.opening()).unwrap();
        c.sync();
        go(&mut b);
        let mine = mark(&c.b, B).unwrap();
        assert_eq!((mine.state, mine.left), (Opened::Closed, None));
        add(&mut a, "by A");
        a.save().unwrap();
        drop(a);
        c.sync();
        // The one that saved it says so, and the next to open it is told nothing.
        assert!(mark(&c.a, A).unwrap().left.is_some());
        let b = open(&c.b, B, None).unwrap();
        assert_eq!(names(&b), ["saved", "by A"]);
        assert!(b.arrival().is_none());
    });
}

#[test]
fn a_draft_that_came_before_the_history_it_is_ahead_of_is_gone_on_from() {
    let drafts_only = |f: &str| f.starts_with("versions/");
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&b_dir).unwrap();
    b.auto_interval_ms = 0;
    add(&mut b, "1");
    bring(&b_dir, &a_dir, |_| true);
    std::thread::sleep(Duration::from_millis(5));
    add(&mut b, "2");
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    add(&mut b, "3");
    b.store().unwrap();
    bring(&b_dir, &a_dir, drafts_only);
    let a = open(&a_dir, A, b.opening()).unwrap();
    assert_eq!(names(&a), ["saved", "1", "2"]);
    assert!(a.unsaved());
    let arrival = a.arrival().unwrap().clone();
    assert_eq!((arrival.source, arrival.whole), (Source::Draft, false));
    let listed = Store::new(&b_dir).own_versions().unwrap();
    let draft = listed
        .iter()
        .rfind(|v| v.kind == VersionKind::Auto)
        .unwrap();
    assert_eq!(arrival.at_ms, draft.created_ms, "as the list has it");
    // Where the history ended is kept.
    assert!(drafts(&a).contains(&["saved", "1"].map(String::from).to_vec()));
}

#[test]
fn a_draft_the_history_has_been_at_is_not_gone_back_to() {
    // The history went on after it, or an undo went back from it.
    for undo in [false, true] {
        each(|c| {
            let mut b = c.opened_by_b();
            b.auto_interval_ms = 0;
            add(&mut b, "1");
            add(&mut b, "2");
            b.autosave_if_due(u64::MAX).unwrap().unwrap();
            let want: &[&str] = if undo {
                b.undo(1).unwrap();
                &["saved", "1"]
            } else {
                add(&mut b, "3");
                &["saved", "1", "2", "3"]
            };
            c.sync();
            let a = open(&c.a, A, b.opening()).unwrap();
            assert_eq!(names(&a), want);
            assert_eq!(a.arrival().unwrap().source, Source::History);
        });
    }
}

#[test]
fn a_draft_from_before_a_save_that_came_alone_is_not_gone_back_to() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&b_dir).unwrap();
    b.auto_interval_ms = 0;
    add(&mut b, "1");
    bring(&b_dir, &a_dir, |_| true);
    add(&mut b, "2");
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    b.store().unwrap();
    bring(&b_dir, &a_dir, |f| f.starts_with("versions/"));
    add(&mut b, "3");
    b.save().unwrap();
    bring(&b_dir, &a_dir, |f| f == "project.json");
    // With the history as it was then, and with none.
    for history in [true, false] {
        if !history {
            std::fs::remove_file(a_dir.join("history/index.json")).unwrap();
        }
        let a = open(&a_dir, A, b.opening()).unwrap();
        assert_eq!(names(&a), ["saved", "1", "2", "3"]);
        assert_eq!(a.arrival().unwrap().source, Source::Saved);
        drop(a);
        std::fs::remove_dir_all(a_dir.join(pc(A).id.folder())).unwrap();
    }
}

/// Two PCs had the song before either saw the other. Nothing says the draft of one goes on from
/// what the other saved.
#[test]
fn a_draft_beside_what_this_pc_saved_is_not_gone_on_from() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut a = Session::new("Night Walk").on_pc(pc(A));
    add(&mut a, "saved");
    a.save_as(&a_dir).unwrap();
    bring(&a_dir, &b_dir, |_| true);
    let mut b = open(&b_dir, B, a.opening()).unwrap();
    b.auto_interval_ms = 0;
    add(&mut b, "by B");
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    add(&mut a, "by A");
    a.save().unwrap();
    drop(a);
    bring(&b_dir, &a_dir, |f| {
        f.starts_with("pc-") && !f.contains("/history/")
    });
    let a = open(&a_dir, A, b.opening()).unwrap();
    assert_eq!(names(&a), ["saved", "by A"]);
    let arrival = a.arrival().unwrap();
    assert_eq!((arrival.source, arrival.whole), (Source::Saved, false));
}

#[test]
fn a_draft_of_an_opening_before_this_one_is_not_gone_on_from() {
    let (_tmp, a_dir, b_dir) = two_folders();
    let mut b = Session::new("Night Walk").on_pc(pc(B));
    add(&mut b, "saved");
    b.save_as(&b_dir).unwrap();
    b.auto_interval_ms = 0;
    add(&mut b, "given up");
    b.autosave_if_due(u64::MAX).unwrap().unwrap();
    drop(b);
    std::thread::sleep(Duration::from_millis(5));
    // A person opens it again: from what was saved.
    let mut b = open(&b_dir, B, None).unwrap();
    b.start_from_saved().unwrap();
    assert_eq!(names(&b), ["saved"]);
    b.store().unwrap();
    bring(&b_dir, &a_dir, |f| !f.starts_with("history/"));
    let a = open(&a_dir, A, b.opening()).unwrap();
    assert_eq!(names(&a), ["saved"]);
    assert_eq!(a.arrival().unwrap().source, Source::Saved);
}
