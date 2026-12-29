//! A song open on two PCs (PRJ-036), as their windows show it: two of them on this machine, with
//! one folder that both see at once.

use std::path::PathBuf;

use serde_json::json;
use xirius_core::Session;
use xirius_core::session::holder::{Opened, Pc, PcId, set_device};
use xirius_core::store::{Store, VersionKind};

use super::*;
use crate::keep::Keep;
use crate::opening::Request;
use crate::remote::Opening as FarOpening;
use crate::remote::net::Ended;
use crate::remote::tests::{loopback_with, net_at, register, until_net};
use crate::song::Song;
use crate::studio::FileRequest;
use crate::unsaved::{After, CANCEL, said};

const STUDIO: &str = "スタジオの PC";
const LAPTOP: &str = "ノート PC";

fn on(mut s: Studio, n: u32, name: &str, root: &Path) -> Studio {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).unwrap();
    let pc = Arc::new(Pc::new(id, name));
    let session = s.song.session_mut();
    *session = std::mem::replace(session, Session::new("")).on_pc(pc);
    s.keep = Keep::at(root.join(format!("keep-{n}")));
    s.keep.sync(&s.song.project());
    s
}

fn add(s: &mut Studio, name: &str) {
    assert!(s.run_command("track.add.audio", json!({ "name": name })));
}

fn tracks_of(p: &xirius_core::Project) -> Vec<String> {
    let names = p.tracks.values().map(|t| t.name.clone());
    names.filter(|n| n != "Master").collect()
}

fn tracks(s: &Studio) -> Vec<String> {
    tracks_of(&s.project())
}

/// The studio's PC has the song open, saved with one track and with another one since; the
/// laptop's window is on the start screen.
fn two(tag: &str) -> (crate::shot::TestFolder, Studio, Studio, PathBuf) {
    let tmp = crate::shot::TestFolder::new(&format!("xirius-ui-elsewhere-{tag}-"));
    let dir = tmp.path().join("夜の散歩");
    let mut studio = on(Studio::new(Song::empty()), 1, STUDIO, tmp.path());
    let laptop = on(Studio::new(Song::empty()), 2, LAPTOP, tmp.path());
    has(&mut studio, &dir);
    (tmp, studio, laptop, dir)
}

fn has(s: &mut Studio, dir: &Path) {
    let session = s.song.session_mut();
    session.amend(|p| p.name = "夜の散歩".into()).unwrap();
    add(s, "保存した");
    s.finish_file_request_sync(FileRequest::SaveAs, dir);
    assert_eq!(s.song.dir().as_deref(), Some(dir));
    add(s, "まだの");
    s.song.flush_writes();
}

fn until(s: &mut Studio, what: &str, mut done: impl FnMut(&mut Studio) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(s) {
        assert!(Instant::now() < end, "{what}: not in a minute");
        s.idle();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ask(s: &mut Studio, dir: &Path) {
    assert!(s.request_open(Request::File(FileRequest::Open, dir.to_path_buf())));
    assert!(
        s.opening.is_some(),
        "the folder is not read on the window's thread"
    );
    until(s, "the question", |s| s.unsaved.is_some());
    assert!(s.elsewhere_question().is_some());
}

fn opened(s: &mut Studio) {
    until(s, "opened", |s| s.opening.is_none());
}

fn words(s: &Studio) -> (String, Vec<&'static str>) {
    let said = said(s, &s.geometry(1600.0, 1000.0)).unwrap();
    (said.title, said.buttons.iter().map(|b| b.0).collect())
}

fn warned(s: &Studio) -> &str {
    let toast = s.toast.as_ref().expect("something is said");
    assert!(toast.alert && toast.stays());
    &toast.text
}

fn mark_of(s: &Studio, dir: &Path) -> Mark {
    let marks = xirius_core::session::holder::Marks::read(dir).unwrap();
    marks.of(s.song.session().pc().id).unwrap().clone()
}

/// The drafts in the song's list of versions.
fn drafts(dir: &Path) -> Vec<Vec<String>> {
    let store = Store::new(dir);
    let all = store.list_versions().unwrap();
    all.iter()
        .filter(|v| v.kind == VersionKind::Auto)
        .map(|v| tracks_of(&store.read_listed_version(v).unwrap()))
        .collect()
}

fn let_go(s: &mut Studio) {
    until(s, "let go", |s| s.home.is_some() && s.opening.is_none());
}

#[test]
fn a_song_open_elsewhere_is_asked_about_before_the_one_open_here_is_touched() {
    let (tmp, studio, mut laptop, dir) = two("asked");
    let own = tmp.path().join("own");
    add(&mut laptop, "a");
    laptop.finish_file_request_sync(FileRequest::SaveAs, &own);
    add(&mut laptop, "b");
    let before = laptop.project();

    ask(&mut laptop, &dir);
    let (title, buttons) = words(&laptop);
    assert_eq!(
        title,
        format!(
            "「夜の散歩」は{STUDIO} で開いたままです。{STUDIO} で曲を閉じ、編集の続きから開きます"
        )
    );
    assert_eq!(buttons, [CANCEL, CLOSE_AND_OPEN]);
    assert_eq!(laptop.unsaved.as_ref().unwrap().focus, 1);
    // The keys go round the two, and Esc is 「やめる」.
    assert!(laptop.unsaved_key("tab"));
    assert_eq!(laptop.unsaved.as_ref().unwrap().focus, 0);
    assert!(laptop.unsaved_key("tab"));
    assert!(laptop.unsaved_key("escape"));
    assert!(laptop.unsaved.is_none() && laptop.opening.is_none());
    assert_eq!(laptop.project(), before);
    assert_eq!(laptop.song.dir(), Some(own.clone()));
    assert!(laptop.song.session().unsaved(), "nothing was saved");
    assert_eq!(mark_of(&studio, &dir).state, Opened::Open);
    assert!(studio.song.session().taken().is_none());

    // 「閉じてから開く」: the song open here is asked about next, and nothing is taken till then.
    ask(&mut laptop, &dir);
    assert!(laptop.unsaved_key("enter"));
    until(&mut laptop, "the song here", |s| {
        s.save_question().is_some()
    });
    assert!(matches!(
        laptop.save_question().unwrap().after,
        After::Open(_)
    ));
    assert!(laptop.unsaved_key("escape"));
    assert!(laptop.opening.is_none());
    assert_eq!(laptop.project(), before);
    let marks = xirius_core::session::holder::Marks::read(&dir).unwrap();
    assert_eq!(marks.read.len(), 1, "the laptop has not taken it");
}

#[test]
fn a_pc_that_is_not_reached_is_taken_over_from_and_closes_the_song_when_it_sees_it() {
    let (_tmp, mut studio, mut laptop, dir) = two("taken");
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    opened(&mut laptop);
    assert_eq!(laptop.song.dir(), Some(dir.clone()));
    assert_eq!(tracks(&laptop), ["保存した", "まだの"]);
    assert!(laptop.song.session().unsaved());
    assert!(laptop.song.recovery().is_none(), "no card of a crash");
    let said = warned(&laptop);
    assert!(
        said.ends_with(" の下書きから開きました。最新とは限りません"),
        "{said}"
    );

    // Meanwhile it was edited there.
    add(&mut studio, "知らないうち");
    let_go(&mut studio);
    assert!(studio.song.dir().is_none());
    assert!(tracks(&studio).is_empty());
    assert_eq!(
        warned(&studio),
        format!("「夜の散歩」は{LAPTOP} で開いたため、閉じました")
    );
    assert!(drafts(&dir).contains(&vec![
        "保存した".into(),
        "まだの".into(),
        "知らないうち".into()
    ]));
    // It can take it back.
    add(&mut laptop, "ノートで");
    laptop.song.flush_writes();
    ask(&mut studio, &dir);
    assert!(words(&studio).0.contains(LAPTOP));
    studio.answer_unsaved(true);
    opened(&mut studio);
    assert_eq!(tracks(&studio), ["保存した", "まだの", "ノートで"]);
    let_go(&mut laptop);
}

#[test]
fn the_notice_of_a_song_that_was_closed_goes_once_that_song_is_open_again() {
    let (tmp, mut studio, mut laptop, dir) = two("notice");
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    opened(&mut laptop);
    let_go(&mut studio);
    let closed = format!("「夜の散歩」は{LAPTOP} で開いたため、閉じました");
    assert_eq!(warned(&studio), closed);

    let other = tmp.path().join("朝の散歩");
    Session::new("朝の散歩").save_as(&other).unwrap();
    assert!(studio.request_open(Request::File(FileRequest::Open, other.clone())));
    opened(&mut studio);
    assert_eq!(studio.song.dir(), Some(other));
    assert_eq!(warned(&studio), closed, "it is not about the other song");

    laptop.song.session_mut().save().unwrap();
    drop(laptop);
    assert!(studio.request_open(Request::File(FileRequest::Open, dir.clone())));
    opened(&mut studio);
    assert_eq!(studio.song.dir(), Some(dir));
    assert!(studio.toast.is_none(), "{:?}", studio.toast);
}

/// An AI that asks meanwhile is told what the screen asks, and why the PC does not close it.
#[test]
fn an_ai_is_told_that_the_song_is_open_on_another_pc_while_that_is_asked() {
    let (_tmp, _studio, mut laptop, dir) = two("ai");
    ask(&mut laptop, &dir);
    let told = |s: &mut Studio| {
        ["track.list", "track.add.audio"].map(|name| {
            let (job, answer) = xirius_mcp::Job::new(
                name,
                serde_json::Map::new(),
                xirius_core::session::RunOptions::human(),
            );
            s.ai_job(job);
            answer.try_recv().unwrap().expect_err(name).message
        })
    };
    let open = format!("「夜の散歩」は{STUDIO} で開いたままです。");
    let asked = format!("{open}閉じてから開くかを聞いています");
    assert_eq!(told(&mut laptop), [asked.clone(), asked]);
    let Some(Pending::Elsewhere(question)) = laptop.unsaved.as_mut().map(|q| &mut q.pending) else {
        unreachable!("asked above");
    };
    question.refused = Some(RECORDING.into());
    let refused = format!("{open}{RECORDING}");
    assert_eq!(told(&mut laptop), [refused.clone(), refused]);
}

#[test]
fn a_song_taken_while_it_records_or_is_exported_is_closed_once_that_ends() {
    let (_tmp, mut studio, mut laptop, dir) = two("busy");
    studio.transport.recording = true;
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    opened(&mut laptop);
    until(&mut studio, "seen", |s| s.song.session().taken().is_some());
    let wait = |s: &mut Studio| {
        for _ in 0..20 {
            s.idle();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.saving.is_none() && s.opening.is_none() && s.song.dir().is_some());
    };
    wait(&mut studio);
    studio.transport.recording = false;
    studio.export.jobs.push(json!({ "state": "running" }));
    wait(&mut studio);
    studio.export.jobs.clear();
    let_go(&mut studio);
}

#[test]
fn a_song_whose_draft_cannot_be_written_stays_open_and_the_window_does_not_drop_it() {
    let (_tmp, mut studio, mut laptop, dir) = two("unwritten");
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    opened(&mut laptop);
    add(&mut studio, "知らないうち");
    let versions = dir.clone();
    let fails = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "write" && path.starts_with(&versions) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }));
    until(&mut studio, "tried", |s| s.handing.failed.is_some());
    assert_eq!(studio.song.dir(), Some(dir.clone()));
    assert_eq!(tracks(&studio), ["保存した", "まだの", "知らないうち"]);
    assert!(studio.home.is_none());
    // Closing the window asks rather than lose it.
    assert!(!studio.request_close());
    until(&mut studio, "asked", |s| {
        s.request_close();
        s.unsaved.is_some()
    });
    studio.answer_unsaved(false);
    drop(fails);
    studio.handing.failed = None;
    let_go(&mut studio);
    assert!(drafts(&dir).iter().any(|d| d.len() == 3));
}

#[test]
fn a_command_opens_no_question() {
    let (_tmp, studio, mut laptop, dir) = two("command");
    assert!(laptop.request_open(Request::Core(OpenRequest::Song(dir.clone()))));
    opened(&mut laptop);
    assert!(laptop.unsaved.is_none());
    assert!(laptop.song.dir().is_none());
    assert_eq!(mark_of(&studio, &dir).state, Opened::Open);
}

// ---- the PCs linked -----------------------------------------------------------

/// [`two`], where the laptop may operate the studio's PC and reaches it.
fn linked(tag: &str) -> (crate::shot::TestFolder, Studio, Studio, PathBuf) {
    let tmp = crate::shot::TestFolder::new(&format!("xirius-ui-elsewhere-{tag}-"));
    let dir = tmp.path().join("夜の散歩");
    let (host, near, _) = loopback_with(tmp.path(), Studio::new(Song::empty()));
    let mut studio = on(host, 1, STUDIO, tmp.path());
    let near = on(near, 2, LAPTOP, tmp.path());
    let mut laptop = near;
    laptop.remote_choose(None);
    until_net(&mut studio, &mut laptop, |h, n| {
        h.remote.host.is_none() && n.remote.near.is_none()
    });
    // Both are this process: the mark is the studio's.
    let id = studio.remote.device().unwrap().id();
    set_device(Some(device_mark(&id)));
    has(&mut studio, &dir);
    assert_eq!(mark_of(&studio, &dir).device, Some(device_mark(&id)));
    (tmp, studio, laptop, dir)
}

fn both(
    studio: &mut Studio,
    laptop: &mut Studio,
    what: &str,
    mut done: impl FnMut(&mut Studio, &mut Studio) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(studio, laptop) {
        assert!(Instant::now() < end, "{what}: not in a minute");
        for s in [&mut *studio, &mut *laptop] {
            s.remote_step(Instant::now(), false);
            s.idle();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_pc_that_is_reached_hands_the_song_over_and_closes_it() {
    let (_tmp, mut studio, mut laptop, dir) = linked("handed");
    ask(&mut laptop, &dir);
    assert_eq!(laptop.unsaved.as_ref().unwrap().focus, 1);
    laptop.answer_unsaved(true);
    let mut waited = false;
    both(&mut studio, &mut laptop, "opened", |_, l| {
        let line = l.opening.as_ref().map(crate::opening::Opening::detail);
        waited |= line.is_some_and(|t| t.starts_with(STUDIO));
        l.opening.is_none()
    });
    assert!(waited, "the card says which PC is waited for");
    assert_eq!(tracks(&laptop), ["保存した", "まだの"]);
    assert!(laptop.song.session().unsaved());
    assert!(laptop.song.session().arrival().unwrap().whole);
    assert!(laptop.toast.is_none(), "all of it came: nothing to tell");
    let received = dir.join("pc-000002000002/received.json");
    assert!(!received.exists());
    let_go(&mut studio);
    // As the PC it is registered as.
    assert_eq!(
        warned(&studio),
        "「夜の散歩」はnear で開いたため、閉じました"
    );
    assert_eq!(mark_of(&studio, &dir).state, Opened::Handed);
}

#[test]
fn a_pc_that_records_says_so_and_only_the_way_back_is_offered() {
    let (_tmp, mut studio, mut laptop, dir) = linked("refused");
    studio.transport.recording = true;
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    both(&mut studio, &mut laptop, "refused", |_, l| {
        l.elsewhere_question().is_some()
    });
    let (title, buttons) = words(&laptop);
    assert_eq!(
        title,
        format!("「夜の散歩」は{STUDIO} で開いたままです。{RECORDING}")
    );
    assert_eq!(buttons, [CANCEL]);
    assert_eq!(laptop.unsaved.as_ref().unwrap().focus, 0);
    assert!(laptop.unsaved_key("tab"));
    assert_eq!(laptop.unsaved.as_ref().unwrap().focus, 0);
    assert!(laptop.unsaved_key("enter"));
    assert!(laptop.unsaved.is_none() && laptop.opening.is_none());
    assert_eq!(tracks(&studio), ["保存した", "まだの"]);
    assert_eq!(mark_of(&studio, &dir).state, Opened::Open);
}

/// Two asks at once: the song let go of is the one the first asks for, and the second names
/// another opening.
#[test]
fn an_ask_for_another_song_that_comes_as_one_is_let_go_of_does_not_get_that_one() {
    let (tmp, mut studio, mut laptop, dir) = linked("other");
    let pc = laptop.song.session().pc().id;
    let mark = mark_of(&studio, &dir);
    let first = laptop.remote.ask_to_close(&dir, &mark, pc).unwrap();
    both(&mut studio, &mut laptop, "let go of", |s, _| {
        s.saving.is_some()
    });
    let old = Mark {
        opening: "0123456789abcdef0123456789abcdef".into(),
        ..mark
    };
    let other = tmp.path().join("other");
    let second = laptop.remote.ask_to_close(&other, &old, pc).unwrap();
    // The window's thread does not go on with the first till the second has come.
    until_net(&mut studio, &mut laptop, |s, _| s.handing.asked.len() == 2);
    let mut ended = Vec::new();
    both(&mut studio, &mut laptop, "both ended", |_, _| {
        ended.extend(
            first
                .end
                .try_recv()
                .into_iter()
                .chain(second.end.try_recv()),
        );
        ended.len() == 2
    });
    assert_eq!(ended, [Ended::Done, Ended::Done]);
    assert!(dir.join("pc-000002000002/received.json").exists());
    assert!(!other.join("pc-000002000002/received.json").exists());
}

/// Each PC asks the other for the song it has: one of them says no, and nobody waits for ever.
#[test]
fn two_pcs_that_ask_each_other_do_not_wait_for_each_other() {
    let (tmp, mut studio, mut laptop, dir) = linked("each");
    register(&mut laptop, &mut studio);
    laptop.home = None;
    set_device(Some(device_mark(&laptop.remote.device().unwrap().id())));
    let own = tmp.path().join("own");
    has(&mut laptop, &own);
    laptop.song.session_mut().save().unwrap();
    studio.song.session_mut().save().unwrap();
    for (s, dir) in [(&mut studio, &own), (&mut laptop, &dir)] {
        ask(s, dir);
        s.answer_unsaved(true);
    }
    let waits = |s: &Studio| s.opening.is_some() || s.saving.is_some();
    both(&mut studio, &mut laptop, "ended", |s, l| {
        !waits(s) && !waits(l) && s.handing.asked.is_empty() && l.handing.asked.is_empty()
    });
    // The one that was told so first gives its song up all the same when it is still asked for.
    let told = |s: &Studio| {
        s.elsewhere_question()
            .and_then(|q| q.refused.as_deref())
            .is_some_and(|why| why == OPENING)
    };
    let home = |s: &Studio| s.home_shown() && s.song.dir().is_none();
    assert!(told(&studio) || told(&laptop) || home(&studio) || home(&laptop));
    assert!(studio.song.dir() != laptop.song.dir());
}

#[test]
fn an_open_called_off_after_the_song_was_handed_over_goes_on_from_it_the_next_time() {
    let (_tmp, mut studio, mut laptop, dir) = linked("called-off");
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    both(&mut studio, &mut laptop, "taken up", |_, l| {
        let waits = l.opening.as_ref().and_then(|o| o.ahead.waits());
        waits.is_some_and(|(_, closing)| closing)
    });
    laptop.cancel_opening();
    let received = dir.join("pc-000002000002/received.json");
    both(&mut studio, &mut laptop, "closed there", |s, l| {
        l.opening.is_none() && s.home.is_some() && s.opening.is_none() && received.exists()
    });
    assert!(laptop.song.dir().is_none());

    assert!(laptop.request_open(Request::File(FileRequest::Open, dir.clone())));
    opened(&mut laptop);
    assert!(laptop.unsaved.is_none(), "it is not asked again");
    assert_eq!(tracks(&laptop), ["保存した", "まだの"]);
    assert!(laptop.song.session().unsaved());
    assert!(!received.exists());
}

/// The system's window for a file is open as the song goes: the answer is about a song that is
/// here no more, whenever it comes.
#[test]
fn a_file_chosen_for_a_song_that_was_let_go_of_is_not_written() {
    for request in [FileRequest::SaveAs, FileRequest::ExportDawproject] {
        for when in ["going", "gone", "another"] {
            let what = format!("{request:?} {when}");
            let (tmp, mut studio, mut laptop, dir) = two("chosen");
            let to = tmp.path().join("chosen.dawproject");
            let intent = studio.begin_picker();
            ask(&mut laptop, &dir);
            laptop.answer_unsaved(true);
            opened(&mut laptop);
            match when {
                "going" => until(&mut studio, "going", |s| s.opening.is_some()),
                _ => let_go(&mut studio),
            }
            if when == "another" {
                add(&mut studio, "別の曲");
            }
            // As the window's answer comes (`Screen::files`).
            if studio.accept_picker(intent) {
                studio.start_file_request(request.clone(), &to);
            }
            if when == "going" {
                let_go(&mut studio);
            }
            for _ in 0..20 {
                studio.idle();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!to.exists(), "{what}");
            assert!(studio.song.dir().is_none(), "{what}");
            assert!(studio.save_as_after.is_none(), "{what}");
            assert_eq!(
                warned(&studio),
                format!("「夜の散歩」は{LAPTOP} で開いたため、閉じました"),
                "{what}"
            );
        }
    }
}

/// The song goes between the button and the system's window: none opens for the empty one.
#[test]
fn a_place_asked_for_as_the_song_goes_is_not_asked_for_the_next() {
    let (_tmp, mut studio, mut laptop, dir) = two("asks");
    ask(&mut laptop, &dir);
    laptop.answer_unsaved(true);
    opened(&mut laptop);
    studio.file_request = Some(FileRequest::SaveAs);
    let_go(&mut studio);
    assert_eq!(studio.file_request, None);
}

// ---- a song of the PC operated from here ----------------------------------------

/// The laptop operates the PC in the living room (`host`), which has the song among its recent
/// ones, closed. The studio's PC has it open, with a track since the save.
struct Far {
    _tmp: crate::shot::TestFolder,
    studio: Studio,
    host: Studio,
    laptop: Studio,
    dir: PathBuf,
}

const LIVING: &str = "居間の PC";

impl Far {
    /// `device` is what the studio's PC says of itself in its mark, given the laptop and it.
    /// `reached`: the PC in the living room may operate the studio's.
    fn new(tag: &str, reached: bool, device: fn(&Studio, &Studio) -> Option<String>) -> Far {
        let tmp = crate::shot::TestFolder::new(&format!("xirius-ui-elsewhere-{tag}-"));
        let dir = tmp.path().join("夜の散歩");
        let (host, laptop, _) = loopback_with(tmp.path(), Studio::new(Song::empty()));
        let mut host = on(host, 3, LIVING, tmp.path());
        let laptop = on(laptop, 2, LAPTOP, tmp.path());
        let mut studio = on(Studio::new(Song::empty()), 1, STUDIO, tmp.path());

        let session = host.song.session_mut();
        session.amend(|p| p.name = "夜の散歩".into()).unwrap();
        add(&mut host, "保存した");
        host.finish_file_request_sync(FileRequest::SaveAs, &dir);
        assert!(host.close_to_home());
        until(&mut host, "closed", |s| s.home_shown());

        if reached {
            net_at(&mut studio, tmp.path(), "studio");
            register(&mut studio, &mut host);
        }
        set_device(device(&laptop, &studio));
        assert!(studio.request_open(Request::File(FileRequest::Open, dir.clone())));
        opened(&mut studio);
        assert!(studio.unsaved.is_none(), "it was closed there");
        add(&mut studio, "まだの");
        studio.song.flush_writes();
        Far {
            _tmp: tmp,
            studio,
            host,
            laptop,
            dir,
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Far) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            assert!(Instant::now() < end, "{what}: not in a minute");
            for s in [&mut self.studio, &mut self.host, &mut self.laptop] {
                s.remote_step(Instant::now(), false);
                s.idle();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The laptop opens the song in the list of the PC in the living room, and is asked.
    fn ask(&mut self) {
        self.until("the list", |f| !f.laptop.remote.songs().is_empty());
        let number = self.laptop.remote.songs()[0].number;
        self.laptop.remote.open_song(number).unwrap();
        self.asked();
        assert!(self.host.elsewhere_question().is_some(), "it waits there");
        assert!(self.host.song.dir().is_none());
    }

    fn asked(&mut self) {
        self.until("the question", |f| f.laptop.elsewhere_question().is_some());
    }

    /// 「やめる」 leaves everything as it was.
    fn stays(&mut self) {
        assert!(self.laptop.unsaved_key("escape"));
        self.until("given up", |f| {
            f.laptop.remote.opening() == Some(FarOpening::Failed) && f.host.unsaved.is_none()
        });
        assert!(self.laptop.unsaved.is_none());
        assert!(self.laptop.song.shadow().is_none());
        assert!(self.host.opening.is_none() && self.host.home_shown());
        assert_eq!(tracks(&self.studio), ["保存した", "まだの"]);
        assert_eq!(mark_of(&self.studio, &self.dir).state, Opened::Open);
        assert_eq!(mark_of(&self.host, &self.dir).state, Opened::Closed);
    }

    /// The song shows on the laptop, open in the living room.
    fn shown(&mut self) {
        self.until("shown", |f| f.laptop.song.shadow().is_some());
        assert_eq!(self.host.song.dir(), Some(self.dir.clone()));
        assert!(self.host.song.session().unsaved());
        for s in [&self.host, &self.laptop] {
            assert_eq!(tracks(s), ["保存した", "まだの"]);
        }
        assert!(self.laptop.unsaved.is_none() && self.host.unsaved.is_none());
    }
}

#[test]
fn a_song_opened_on_a_pc_operated_from_here_is_asked_about_here() {
    let mut f = Far::new("far", false, |_, _| None);
    f.ask();
    let (title, buttons) = words(&f.laptop);
    assert_eq!(
        title,
        format!(
            "「夜の散歩」は{STUDIO} で開いたままです。{STUDIO} で曲を閉じ、編集の続きから開きます"
        )
    );
    assert_eq!(buttons, [CANCEL, CLOSE_AND_OPEN]);
    assert_eq!(f.laptop.unsaved.as_ref().unwrap().focus, 1);
    f.stays();

    // It can be asked for again. That PC is not reached: what is in the folder is what opens.
    f.ask();
    assert!(f.laptop.unsaved_key("enter"));
    f.until("shown", |f| f.laptop.song.shadow().is_some());
    f.until("told", |f| f.laptop.toast.is_some());
    let said = warned(&f.laptop);
    assert!(
        said.ends_with(" の下書きから開きました。最新とは限りません"),
        "{said}"
    );
    f.until("let go", |f| f.studio.home_shown());
    assert_eq!(
        warned(&f.studio),
        format!("「夜の散歩」は{LIVING} で開いたため、閉じました")
    );
}

#[test]
fn a_song_open_on_the_pc_that_operates_another_is_said_to_be_open_on_this_pc() {
    let mut f = Far::new("this", false, |laptop, _| {
        Some(device_mark(&laptop.remote.device().unwrap().id()))
    });
    f.ask();
    let (title, _) = words(&f.laptop);
    assert_eq!(
        title,
        "「夜の散歩」はこの PC で開いたままです。この PC で曲を閉じ、編集の続きから開きます"
    );
    // The PC in the living room says its name to whoever is there.
    assert!(words(&f.host).0.contains(STUDIO));
    f.stays();
}

fn of_the_studio(_: &Studio, studio: &Studio) -> Option<String> {
    Some(device_mark(&studio.remote.device().unwrap().id()))
}

#[test]
fn the_card_here_says_which_pc_the_one_operated_waits_for() {
    let mut f = Far::new("far-waits", true, of_the_studio);
    f.ask();
    assert!(f.laptop.unsaved_key("enter"));
    let mut waited = None;
    f.until("shown", |f| {
        waited = waited.take().or_else(|| f.laptop.remote_src().waits());
        f.laptop.song.shadow().is_some()
    });
    assert_eq!(waited.map(|(pc, _)| pc), Some(STUDIO.to_string()));
    f.shown();
    assert!(f.host.song.session().arrival().unwrap().whole);
    assert!(f.laptop.toast.is_none(), "all of it came: nothing to tell");
    f.until("closed there", |f| f.studio.home_shown());
    assert_eq!(mark_of(&f.studio, &f.dir).state, Opened::Handed);
}

/// Another process of the studio's PC saved the song beside its window: the song goes on from
/// that, and the laptop says where the window's edits are.
#[test]
fn what_is_kept_beside_the_song_is_told_on_the_pc_that_operates() {
    let mut f = Far::new("far-aside", true, of_the_studio);
    let pc = f.studio.song.session().pc();
    let registry = Arc::new(xirius_core::Registry::standard());
    let mut other = Session::open_as(&f.dir, registry, pc, None).unwrap();
    other.discard_unsaved().unwrap();
    let args = json!({ "name": "ほかで" });
    let human = xirius_core::session::RunOptions::human();
    other.run_value("track.add.audio", args, &human).unwrap();
    other.save().unwrap();
    drop(other);
    f.ask();
    assert!(f.laptop.unsaved_key("enter"));
    f.until("shown", |f| f.laptop.song.shadow().is_some());
    f.until("told", |f| f.laptop.toast.is_some());
    let id = f.host.song.session().arrival().unwrap().aside.clone();
    assert_eq!(
        warned(&f.laptop),
        format!(
            "未保存だった編集は、バージョン {} に残っています",
            id.unwrap()
        )
    );
}

#[test]
fn a_pc_that_records_refuses_the_one_operated_from_here_too() {
    let mut f = Far::new("far-refused", true, of_the_studio);
    f.studio.transport.recording = true;
    f.ask();
    assert!(f.laptop.unsaved_key("enter"));
    assert!(f.laptop.unsaved.is_none());
    f.asked();
    let (title, buttons) = words(&f.laptop);
    assert_eq!(
        title,
        format!("「夜の散歩」は{STUDIO} で開いたままです。{RECORDING}")
    );
    assert_eq!(buttons, [CANCEL]);
    f.stays();
}
