//! The update asked from another device, on both sides (ARC-066): the host's steps with the
//! update's own test feed and key (nothing reaches the network, nothing is installed), the
//! device's card and question, and both over the loopback.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::json;
use xirius_remote::proto::Answer;
use xirius_remote::update::{Ask, Step, UpdateState};
use xirius_session::update;

use super::host::{self as serve, ANSWER_WAIT};
use super::near::{self, BACK_WAIT, Following};
use super::{Asked, Asking, FarUpdate};
use crate::about::tests::{Started, download_of, newer_version, scratch, signed_release};
use crate::remote::view::home::{Chosen, Part, Shown};
use crate::remote::view::{Phase, stage};
use crate::remote::{LinkState, LinkView, Question};
use crate::studio::Studio;
use crate::unsaved::{After, Choice};

/// One update's stream, in memory: what the host tells, what the device answers.
#[derive(Default)]
struct Line {
    steps: Vec<Step>,
    answers: VecDeque<Answer>,
    closed: bool,
}

struct HostEnd(Ask, Rc<RefCell<Line>>);
struct NearEnd(Rc<RefCell<Line>>);

fn pipe(ask: Ask) -> (HostEnd, NearEnd) {
    let line = Rc::new(RefCell::new(Line::default()));
    (HostEnd(ask, line.clone()), NearEnd(line))
}

impl Asked for HostEnd {
    fn ask(&self) -> Ask {
        self.0
    }
    fn tell(&self, step: Step) {
        let mut line = self.1.borrow_mut();
        if !line.closed {
            line.steps.push(step);
        }
    }
    fn answer(&mut self) -> Option<Answer> {
        self.1.borrow_mut().answers.pop_front()
    }
    fn is_closed(&self) -> bool {
        self.1.borrow().closed
    }
}

impl Asking for NearEnd {
    fn state(&self) -> UpdateState {
        let line = self.0.borrow();
        let last = line.steps.last().cloned();
        match last {
            _ if line.closed => UpdateState::Ended { last },
            Some(step) => UpdateState::Step(step),
            None => UpdateState::Taken(Default::default()),
        }
    }
    fn answer(&self, choice: Answer) -> bool {
        self.0.borrow_mut().answers.push_back(choice);
        true
    }
}

impl NearEnd {
    fn steps(&self) -> Vec<Step> {
        self.0.borrow().steps.clone()
    }
    fn close(&self) {
        self.0.borrow_mut().closed = true;
    }
    fn tell(&self, step: Step) {
        self.0.borrow_mut().steps.push(step);
    }
}

/// The installer's bytes in the test feed.
const BODY: &[u8] = b"the installer";
/// The song open on the host.
const SONG: &str = "夜の散歩";

/// A host that may be updated from afar: its song saved in the test's folder with a change not
/// saved since, the update's own test feed and key, an install folder of its own, and the
/// installer recorded in place of being started.
fn updatable(tag: &str) -> (crate::shot::TestFolder, Studio, Started, Feed) {
    let tmp = scratch(tag);
    let mut s = Studio::new(crate::song::Song::empty());
    s.song.load_settings(tmp.path());
    s.run_command("project.rename", json!({ "name": SONG }));
    s.song.save_as(&tmp.path().join(SONG)).unwrap();
    s.run_command("track.add.audio", json!({"name": "まだ保存していない"}));
    let (release, files, public) = signed_release(newer_version(), BODY);
    let feed = json!({
        "tag_name": format!("v{}", release.version),
        "html_url": release.url,
        "body": "- 変わったこと",
        "assets": release
            .assets
            .iter()
            .map(|a| json!({"name": a.name, "size": a.size}))
            .collect::<Vec<_>>(),
    })
    .to_string();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = count.clone();
    s.update.fetch = std::sync::Arc::new(move |url: &str| {
        if url == update::LATEST || url == update::RELEASES {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(if url == update::LATEST {
                feed.clone()
            } else {
                format!("[{feed}]")
            });
        }
        files(url)
    });
    s.update.download = download_of(BODY);
    s.update.key = public;
    s.update.root = Some(tmp.path().to_path_buf());
    let app = tmp.path().join("local").join("Programs").join("Xirius");
    s.update.location = Some(update::Location {
        exe_dir: app.clone(),
        install_dir: app,
    });
    let started = Started::default();
    let programs = started.programs.clone();
    s.update.spawn = std::sync::Arc::new(move |install| {
        programs.lock().unwrap().push(install.clone());
        Ok(())
    });
    let leaves = started.leaves.clone();
    s.update.leave = std::sync::Arc::new(move || {
        leaves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    (tmp, s, started, count)
}

/// How often the feed was asked.
type Feed = std::sync::Arc<std::sync::atomic::AtomicUsize>;

/// Steps the host as the window does, on a clock `ahead` of the real one, until `done` (given
/// whether the window has closed for the update), for at most 30 seconds. Says whether it closed.
fn serve_until(
    s: &mut Studio,
    ahead: Duration,
    mut done: impl FnMut(&mut Studio, bool) -> bool,
) -> bool {
    let end = Instant::now() + Duration::from_secs(30);
    let mut gone = false;
    while Instant::now() < end {
        s.idle();
        s.remote_step(Instant::now() + ahead, false);
        gone |= s.remote_update_quit();
        if done(s, gone) {
            return gone;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("not done in 30 seconds");
}

#[test]
fn an_update_asked_from_afar_goes_as_the_panel_s_and_the_device_answers_the_song_s_question() {
    let (_tmp, mut s, started, _) = updatable("afar");
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    let mut answered = false;
    serve_until(&mut s, Duration::ZERO, |s, gone| {
        if !answered && let Some(Step::Unsaved { name, new_song }) = near_end.steps().last() {
            assert_eq!((name.as_str(), *new_song), (SONG, false));
            // The question is the device's: nothing waits on this PC's screen for it.
            assert!(s.remote.serving.running());
            near_end.answer(Answer::Save);
            answered = true;
        }
        gone
    });
    assert!(answered, "the song's question went to the device");
    assert_eq!(started.count(), 1, "the checked installer was started");
    assert!(s.update.launched());
    assert!(s.song.is_saved(), "saved as the device answered");
    let steps = near_end.steps();
    assert_eq!(steps.first(), Some(&Step::Checking));
    let at = |want: fn(&Step) -> bool| steps.iter().position(want).unwrap();
    let unsaved = at(|s| matches!(s, Step::Unsaved { .. }));
    let closing = steps
        .iter()
        .rposition(|s| matches!(s, Step::Closing { .. }))
        .unwrap();
    assert!(unsaved < closing);
    assert_eq!(
        steps.last(),
        Some(&Step::Restarting {
            song: Some(SONG.into())
        }),
        "the device is told the song to open again"
    );
    // The latest of the feed this PC is set to: what the panel's own check asks.
    assert_eq!(
        started.programs.lock().unwrap()[0].program,
        s.update
            .root
            .clone()
            .unwrap()
            .join(update::DOWNLOAD_DIR)
            .join(newer_version())
            .join(update::setup_name(newer_version()))
    );
}

#[test]
fn unanswered_a_saved_song_s_changes_stay_in_its_draft_and_a_new_song_stops_the_update() {
    for new_song in [false, true] {
        let (tmp, mut s, started, _) = updatable(if new_song { "new" } else { "kept" });
        if new_song {
            // A song never saved: nothing of it would be kept.
            s.song = crate::song::Song::empty();
            s.song.load_settings(tmp.path());
            s.keep = crate::keep::Keep::at(tmp.path().join("keep"));
            s.run_command("track.add.audio", json!({"name": "新しい曲の変更"}));
        }
        let (host_end, near_end) = pipe(Ask::Start);
        s.remote.serving.incoming.push(Box::new(host_end));
        serve_until(&mut s, Duration::ZERO, |_, _| {
            matches!(near_end.steps().last(), Some(Step::Unsaved { .. }))
        });
        assert_eq!(
            near_end.steps().last(),
            Some(&Step::Unsaved {
                name: s.project().name.clone(),
                new_song
            })
        );
        // Nobody answers: past the wait, on the test's clock.
        let gone = serve_until(&mut s, ANSWER_WAIT + Duration::from_secs(1), |s, gone| {
            gone || !s.remote.serving.running()
        });
        if new_song {
            assert!(!gone, "the window stays");
            assert_eq!(started.count(), 0, "nothing is installed");
            assert!(matches!(near_end.steps().last(), Some(Step::Failed { .. })));
            assert!(
                s.project()
                    .tracks
                    .values()
                    .any(|t| t.name == "新しい曲の変更"),
                "the song stays as it was"
            );
        } else {
            assert!(gone, "the update went on");
            assert_eq!(started.count(), 1);
            assert!(
                s.song.record_dir().is_some(),
                "the changes stay in the song's draft"
            );
        }
    }
}

#[test]
fn a_device_s_cancel_or_the_plug_ins_question_keeps_the_window_and_says_why() {
    // 「やめる」 on the device: the update is called off, the window stays with the change.
    let (_tmp, mut s, started, _) = updatable("cancel");
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    serve_until(&mut s, Duration::ZERO, |_, _| {
        matches!(near_end.steps().last(), Some(Step::Unsaved { .. }))
    });
    near_end.answer(Answer::Cancel);
    let gone = serve_until(&mut s, Duration::ZERO, |s, gone| {
        gone || !s.remote.serving.running()
    });
    assert!(!gone, "the window stays");
    assert_eq!(started.count(), 0);
    assert!(matches!(near_end.steps().last(), Some(Step::Failed { .. })));
    assert!(s.update.pending.is_none());
    assert!(
        s.unsaved.is_none(),
        "no question is left on this PC's screen"
    );

    // The song's record could not be written: only the person at the host could let the edits
    // go, so the update stops at once rather than wait on a question nobody there may see.
    let (_tmp, mut s, started, _) = updatable("unwritten");
    s.keep.failed = Some("保存できません".into());
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    let gone = serve_until(&mut s, Duration::ZERO, |s, gone| {
        if let Some(Step::Unsaved { .. }) = near_end.steps().last()
            && near_end.0.borrow().answers.is_empty()
        {
            near_end.answer(Answer::Discard);
        }
        gone || !s.remote.serving.running()
    });
    assert!(!gone, "the window stays");
    assert_eq!(started.count(), 0);
    assert_eq!(
        near_end.steps().last(),
        Some(&Step::Failed {
            why: serve::UNWRITTEN.into()
        })
    );
    assert!(s.unsaved.is_none());
}

/// A question asked of the person at the host (here 「変更を保存しますか」 before another song)
/// is theirs: an update asked meanwhile is refused with why, and one that comes to its close
/// while it shows stops there. The question stays, and nothing is put in.
#[test]
fn a_question_on_the_host_s_screen_stays_its_person_s_and_stops_the_update() {
    let open_another = |s: &mut Studio| {
        assert!(s.request_open(crate::opening::Request::New));
        // The question comes once the open has taken what it needs.
        let end = Instant::now() + Duration::from_secs(30);
        while s.opening.is_some() && s.unsaved.is_none() {
            assert!(Instant::now() < end, "the open came to its question");
            s.poll_opening();
            std::thread::yield_now();
        }
        assert!(
            matches!(s.save_question().map(|a| &a.after), Some(After::Open(_))),
            "the person at the host is asked"
        );
    };
    let asking = || Step::Failed {
        why: serve::CANNOT_ASKING.into(),
    };

    // Asked while the question shows: refused at once, and the feed is not asked.
    let (_tmp, mut s, started, feed) = updatable("asking");
    open_another(&mut s);
    assert_eq!(s.update_cannot(), Some(serve::CANNOT_ASKING));
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    s.remote_step(Instant::now(), false);
    assert_eq!(near_end.steps(), [asking()]);
    assert!(!s.remote.serving.running());
    assert_eq!(feed.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(matches!(
        s.save_question().map(|a| &a.after),
        Some(After::Open(_))
    ));
    assert_eq!(started.count(), 0);

    // Asked at the update's close: the update stops with that word, not the plug-ins'.
    let (_tmp, mut s, started, _) = updatable("asked-at-close");
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    let end = Instant::now() + Duration::from_secs(30);
    // The window is not closed yet: the question comes before it.
    while !matches!(near_end.steps().last(), Some(Step::Closing { .. })) {
        assert!(Instant::now() < end, "the update came to its close");
        s.idle();
        s.remote_step(Instant::now(), false);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(s.update.pending.is_some());
    open_another(&mut s);
    let gone = serve_until(&mut s, Duration::ZERO, |s, gone| {
        gone || !s.remote.serving.running()
    });
    assert!(!gone, "the window stays");
    assert_eq!(near_end.steps().last(), Some(&asking()));
    assert!(s.update.pending.is_none(), "nothing is put in later");
    assert!(
        matches!(s.save_question().map(|a| &a.after), Some(After::Open(_))),
        "the question stays the person's"
    );
    assert_eq!(started.count(), 0);
}

#[test]
fn what_keeps_the_host_from_updating_is_said_and_nothing_is_asked_of_its_feed() {
    let (_tmp, mut s, started, feed) = updatable("cannot");
    assert_eq!(s.update_cannot(), None);
    s.remote.in_use = true;
    assert_eq!(s.update_cannot(), Some(serve::CANNOT_OPERATED));
    s.remote.in_use = false;
    s.update.location = None;
    assert_eq!(s.update_cannot(), Some(serve::CANNOT_INSTALL));
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    s.remote_step(Instant::now(), false);
    assert_eq!(
        near_end.steps(),
        [Step::Failed {
            why: serve::CANNOT_INSTALL.into()
        }]
    );
    assert!(!s.remote.serving.running());
    assert_eq!(
        feed.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the feed was not asked"
    );
    assert_eq!(s.update.check, crate::about::CheckState::Idle);
    assert_eq!(started.count(), 0);
}

/// An AI only looking at the song borrows it as a save does, and nothing is saved (MCP-009):
/// the update is not held up for it, whether the person works meanwhile or not.
#[test]
fn an_ai_looking_at_the_song_does_not_keep_the_host_from_updating() {
    let (_tmp, mut s, started, _) = updatable("looks");
    s.save_test_delay = Duration::from_millis(200);
    // On the song's worker, as in a window ([`Studio::ai_job`]).
    let ask = |s: &mut Studio, name: &str, on_worker: fn(&mut Studio, xirius_mcp::Job)| {
        let (job, answer) = xirius_mcp::Job::new(
            name,
            serde_json::Map::new(),
            xirius_core::session::RunOptions::human(),
        );
        on_worker(s, job);
        assert!(s.saving.is_some(), "{name} is on the song's worker");
        answer
    };
    for on_worker in [Studio::io_command_for_mcp, Studio::read_on_worker] {
        let answer = ask(&mut s, "track.list", on_worker);
        assert_eq!(s.update_cannot(), None, "nothing is saved");
        s.wait_for_save();
        answer.recv().unwrap().expect("the look is answered");
    }
    // What writes the song still keeps the update waiting, and so does an edit.
    let answer = ask(&mut s, "track.add.audio", Studio::io_command_for_mcp);
    assert_eq!(s.update_cannot(), Some(serve::CANNOT_SAVING));
    s.wait_for_save();
    answer.recv().unwrap().expect("edited");
    let answer = ask(&mut s, "project.save", |s, job| s.save_for_mcp(job, None));
    assert_eq!(s.update_cannot(), Some(serve::CANNOT_SAVING));
    s.wait_for_save();
    answer.recv().unwrap().expect("saved");
    // Looks that go on all the while do not stop an update on its way: the close waits for
    // the one it meets.
    let (host_end, near_end) = pipe(Ask::Start);
    let mut looks = vec![ask(&mut s, "track.list", Studio::io_command_for_mcp)];
    s.remote.serving.incoming.push(Box::new(host_end));
    serve_until(&mut s, Duration::ZERO, |s, gone| {
        if !gone && s.saving.is_none() && looks.len() < 5 {
            looks.push(ask(s, "track.list", Studio::io_command_for_mcp));
        }
        gone
    });
    assert_eq!(started.count(), 1, "{:?}", near_end.steps());
}

#[test]
fn a_second_press_follows_the_update_going_on_and_a_watch_says_what_is_left() {
    let (_tmp, mut s, started, _) = updatable("twice");
    // Nothing going on: a watch is told so, and so is one after a failure.
    let (host_end, near_end) = pipe(Ask::Watch);
    s.remote.serving.incoming.push(Box::new(host_end));
    s.remote_step(Instant::now(), false);
    assert_eq!(near_end.steps(), [Step::Idle]);
    let (first, one) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(first));
    s.remote_step(Instant::now(), false);
    assert!(s.remote.serving.running());
    // Pressed again (and from a cut link that follows again): the same update, told where it
    // is, never a second one.
    let (second, two) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(second));
    let (third, three) = pipe(Ask::Watch);
    s.remote.serving.incoming.push(Box::new(third));
    s.remote_step(Instant::now(), false);
    assert_eq!(two.steps().first(), one.steps().last());
    assert_eq!(three.steps().first(), one.steps().last());
    // The first device leaves: the update goes on for the others.
    one.close();
    serve_until(&mut s, Duration::ZERO, |_, _| {
        matches!(two.steps().last(), Some(Step::Unsaved { .. }))
    });
    three.answer(Answer::Discard);
    assert!(serve_until(&mut s, Duration::ZERO, |_, gone| gone));
    assert_eq!(started.count(), 1, "one install");
    for end in [&two, &three] {
        assert!(matches!(end.steps().last(), Some(Step::Restarting { .. })));
    }
}

#[test]
fn a_feed_with_nothing_newer_or_that_cannot_be_read_ends_the_update_with_a_word() {
    let (_tmp, mut s, started, _) = updatable("latest");
    let current = json!({"tag_name": format!("v{}", update::CURRENT), "html_url": "https://example.invalid/", "assets": []}).to_string();
    s.update.fetch = std::sync::Arc::new(move |_: &str| Ok(current.clone()));
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    serve_until(&mut s, Duration::ZERO, |s, _| !s.remote.serving.running());
    assert_eq!(near_end.steps().last(), Some(&Step::Latest));

    s.update.fetch = std::sync::Arc::new(|_: &str| Err("つながりません".into()));
    let (host_end, near_end) = pipe(Ask::Start);
    s.remote.serving.incoming.push(Box::new(host_end));
    serve_until(&mut s, Duration::ZERO, |s, _| !s.remote.serving.running());
    let Some(Step::Failed { why }) = near_end.steps().last().cloned() else {
        panic!("{:?}", near_end.steps());
    };
    assert!(why.contains("つながりません"), "{why}");
    // A device that comes to look afterwards is told why.
    let (host_end, near_end) = pipe(Ask::Watch);
    s.remote.serving.incoming.push(Box::new(host_end));
    s.remote_step(Instant::now(), false);
    assert_eq!(near_end.steps(), [Step::Failed { why }]);
    assert_eq!(started.count(), 0);
}

// ---- This PC's side ----

const HOST: usize = 0;

/// This PC, with the studio PC chosen on the start screen and its Xirius the older.
fn near() -> Studio {
    let mut s = Studio::sample();
    let st = stage::Stage {
        hosts: vec![stage::sample_peer(HOST, stage::STUDIO, Some(0))],
        ..stage::Stage::default()
    };
    s.remote_view.stage = Some(st);
    s.home = Some(crate::home::Home::default());
    s.home
        .as_mut()
        .unwrap()
        .choose(Some(stage::sample_id(HOST)));
    s.remote.view = Some(link(version_state()));
    s
}

fn version_state() -> LinkState {
    let local = xirius_remote::Hello {
        app: "1.2.0".into(),
        ..xirius_remote::Hello::current()
    };
    let host = xirius_remote::Hello {
        app: "1.1.0".into(),
        ..xirius_remote::Hello::current()
    };
    LinkState::Version { host, local }
}

fn link(state: LinkState) -> LinkView {
    LinkView {
        host: stage::sample_id(HOST),
        state,
        retry_at: None,
        route: None,
        dropped: 0,
        rtt: None,
        silent_since: None,
    }
}

/// Follows the host's update through `end`, as 「相手の PC を更新」 starts it.
fn follow(s: &mut Studio) -> NearEnd {
    let (_host, near_end) = pipe(Ask::Start);
    let line = near_end.0.clone();
    s.remote.following = Some(Following::new(
        stage::sample_id(HOST),
        ("1.2.0".into(), "1.1.0".into()),
        Box::new(NearEnd(line)),
    ));
    near_end
}

/// The card's update, as the start screen reads it from the real side.
fn card(s: &Studio) -> crate::remote::view::home::UpdateCard {
    let mut shown_from = stage::Stage {
        hosts: vec![stage::sample_peer(HOST, stage::STUDIO, Some(0))],
        ..stage::Stage::default()
    };
    shown_from.link = s.remote.view.clone();
    shown_from.far_update = s
        .remote
        .far_update()
        .map(|(_, versions, state)| (versions, state));
    let mut v = Studio::sample();
    v.remote_view.stage = Some(shown_from);
    v.home = s.home.clone();
    match Shown::of(&v).chosen {
        Chosen::Host { update, phase, .. } => {
            assert_eq!(phase, Phase::OlderThere);
            update
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_card_follows_the_host_s_steps_and_its_question_is_asked_here() {
    let mut s = near();
    let end = follow(&mut s);
    let now = Instant::now();
    s.update_follow(now);
    assert_eq!(card(&s).button, Some((super::CHECKING.into(), true)));
    end.tell(Step::Downloading {
        got: 42,
        total: Some(100),
    });
    s.update_follow(now);
    assert_eq!(s.remote.far_update().unwrap().2, FarUpdate::Downloading(42));
    assert_eq!(card(&s).button, Some(("ダウンロード 42%".into(), true)));
    // The host's song has changes: asked here, as its card asks before a song is replaced.
    end.tell(Step::Unsaved {
        name: SONG.into(),
        new_song: false,
    });
    s.update_follow(now);
    assert_eq!(
        s.remote.question(),
        Some(&Question::Unsaved {
            name: SONG.into(),
            new_song: false
        })
    );
    // The real side answers through the screen's source: the stand-in is out of the way.
    s.remote_view.stage = None;
    s.remote.net = None;
    assert!(s.remote_question_tick() || s.save_question().is_some());
    assert!(matches!(
        s.save_question().map(|a| &a.after),
        Some(After::Remote { .. })
    ));
    s.answer_save(Choice::Discard);
    assert_eq!(end.0.borrow().answers.front(), Some(&Answer::Discard));
    assert!(s.remote.question().is_none());
    // It closes and starts again: 「再起動しています」 while this PC waits for it.
    end.tell(Step::Closing {
        song: Some(SONG.into()),
    });
    s.update_follow(now);
    assert_eq!(s.remote.far_update().unwrap().2, FarUpdate::Restarting);
    s.remote.view = Some(link(LinkState::Reconnecting { attempt: 1 }));
    end.close();
    s.update_follow(now);
    assert_eq!(s.remote.far_update().unwrap().2, FarUpdate::Restarting);
    assert_eq!(card(&s).button, Some((super::RESTARTING.into(), true)));
    // Back, in the new version: the song it had open opens again.
    s.remote.view = Some(link(LinkState::Ready));
    s.update_follow(now + Duration::from_secs(20));
    assert!(s.remote.following.is_none());
    assert_eq!(
        s.remote.reopen.as_ref().map(|(w, _)| w.clone()),
        Some(near::Wanted::Named(SONG.into()))
    );
}

#[test]
fn a_host_that_does_not_come_back_or_comes_back_as_it_was_is_said_with_what_to_do() {
    // Not back in time: said, with 「もう一度」.
    let mut s = near();
    let end = follow(&mut s);
    let now = Instant::now();
    end.tell(Step::Restarting { song: None });
    s.remote.view = Some(link(LinkState::Connecting));
    end.close();
    s.update_follow(now);
    s.update_follow(now + BACK_WAIT);
    assert_eq!(s.remote.far_update().unwrap().2, FarUpdate::Gone);
    let gone = card(&s);
    assert_eq!(gone.button, None, "「もう一度」 in its place");
    assert!(gone.note.unwrap().contains(near::GONE.trim()));
    // 「もう一度」 links as before.
    s.remote.forget_update();
    assert!(s.remote.following.is_none());

    // Back in the version it had: the update did not take.
    let mut s = near();
    let end = follow(&mut s);
    end.tell(Step::Closing { song: None });
    s.remote.view = Some(link(LinkState::Connecting));
    end.close();
    s.update_follow(now);
    s.remote.view = Some(link(version_state()));
    s.update_follow(now + Duration::from_secs(5));
    assert_eq!(
        s.remote.far_update().unwrap().2,
        FarUpdate::Failed(near::NOT_TAKEN.into())
    );
    let failed = card(&s);
    assert_eq!(failed.note.as_deref(), Some(near::NOT_TAKEN));
    assert_eq!(
        failed.button,
        Some((super::UPDATE_THERE.into(), false)),
        "it can be asked again"
    );

    // Cut while it downloads: followed again; cut each time, the card says so.
    let mut s = near();
    let end = follow(&mut s);
    end.tell(Step::Downloading {
        got: 1,
        total: Some(2),
    });
    s.update_follow(now);
    end.close();
    s.update_follow(now);
    assert_eq!(
        s.remote.far_update().unwrap().2,
        FarUpdate::Failed(near::CUT.into()),
        "no device here to follow it again with"
    );
}

/// The host tells `step` and closes the stream at once, before this PC, which looks once a
/// frame, has read anything: the card says `said`, and goes on saying it.
fn told_and_closed(step: Step, said: &str) {
    let now = Instant::now();
    let mut s = near();
    let end = follow(&mut s);
    end.tell(step);
    end.close();
    s.update_follow(now);
    let shown = card(&s);
    assert_eq!(shown.note.as_deref(), Some(said));
    assert_eq!(
        shown.button,
        Some((super::UPDATE_THERE.into(), false)),
        "it can be asked again"
    );
    s.update_follow(now + Duration::from_secs(5));
    assert_eq!(card(&s).note.as_deref(), Some(said));
}

#[test]
fn nothing_newer_told_just_before_the_stream_closes_is_still_said() {
    told_and_closed(Step::Latest, near::LATEST);
}

#[test]
fn a_failure_told_just_before_the_stream_closes_is_still_said() {
    let why = "更新を確かめられませんでした";
    told_and_closed(Step::Failed { why: why.into() }, why);
}

#[test]
fn an_update_no_longer_going_on_told_just_before_the_stream_closes_is_still_said() {
    told_and_closed(Step::Idle, near::STOPPED);
}

/// With the device there to ask again: an update that ended is not followed again, one cut on
/// the way is.
#[test]
fn only_an_update_cut_on_the_way_is_followed_again() {
    let folder = tempfile::tempdir().unwrap();
    let (_host, mut s, id) = crate::remote::tests::loopback_with(folder.path(), Studio::sample());
    let mut after = |step: Step| {
        let (_, end) = pipe(Ask::Start);
        s.remote.following = Some(Following::new(
            id,
            ("1.2.0".into(), "1.1.0".into()),
            Box::new(NearEnd(end.0.clone())),
        ));
        end.tell(step);
        end.close();
        s.update_follow(Instant::now());
        s.remote.far_update().unwrap().2
    };
    assert_eq!(after(Step::Latest), FarUpdate::Failed(near::LATEST.into()));
    let failed = Step::Failed { why: "断".into() };
    assert_eq!(after(failed), FarUpdate::Failed("断".into()));
    let cut = Step::Downloading {
        got: 1,
        total: None,
    };
    assert!(after(cut).busy(), "followed again");
}

#[test]
fn the_song_told_just_before_the_stream_closes_opens_again() {
    let now = Instant::now();
    let song = || Some(SONG.to_string());
    for step in [
        Step::Closing { song: song() },
        Step::Restarting { song: song() },
    ] {
        let mut s = near();
        let end = follow(&mut s);
        end.tell(step.clone());
        s.remote.view = Some(link(LinkState::Connecting));
        end.close();
        s.update_follow(now);
        assert_eq!(s.remote.far_update().unwrap().2, FarUpdate::Restarting);
        s.remote.view = Some(link(LinkState::Ready));
        s.update_follow(now + Duration::from_secs(20));
        let opened = s.remote.reopen.as_ref().map(|(w, _)| w.clone());
        assert_eq!(opened, song().map(near::Wanted::Named), "{step:?}");
    }
}

#[test]
fn the_card_offers_the_update_only_as_the_host_says_and_this_pc_s_own_when_it_is_older() {
    use xirius_remote::update::Offer;
    let shown = |offer: Option<Offer>, state: LinkState| {
        let mut s = near();
        let st = s.remote_view.stage.as_mut().unwrap();
        st.offer = offer;
        st.linked(stage::sample_id(HOST), state);
        let shown = Shown::of(&s);
        match shown.chosen {
            Chosen::Host { update, .. } => update,
            other => panic!("{other:?}"),
        }
    };
    // A host without this work: 「もう一度」, as before.
    assert_eq!(shown(None, version_state()).button, None);
    assert_eq!(
        shown(Some(Offer::default()), version_state()).button,
        Some((super::UPDATE_THERE.into(), false))
    );
    let busy = shown(
        Some(Offer {
            cannot: Some(serve::CANNOT_RECORDING.into()),
            ..Offer::default()
        }),
        version_state(),
    );
    assert_eq!(busy.button, None);
    assert_eq!(busy.note.as_deref(), Some(serve::CANNOT_RECORDING));
    // This PC is the older: its own update, nothing asked of the host.
    let LinkState::Version { host, local } = version_state() else {
        unreachable!()
    };
    let older_here = LinkState::Version {
        host: local,
        local: host,
    };
    assert_eq!(
        shown(Some(Offer::default()), older_here).button,
        Some((super::UPDATE_HERE.into(), false))
    );
}

#[test]
fn the_buttons_ask_the_host_once_and_open_this_pc_s_update() {
    let mut s = near();
    s.remote.view = None;
    let st = s.remote_view.stage.as_mut().unwrap();
    st.offer = Some(Default::default());
    st.linked(stage::sample_id(HOST), version_state());
    let g = s.geometry(1600.0, 900.0);
    s.remote_home_press(Part::Update);
    s.remote_home_press(Part::Update);
    let st = s.remote_view.stage.as_ref().unwrap();
    assert_eq!(
        st.asked.iter().filter(|a| *a == "update host").count(),
        2,
        "pressed twice"
    );
    assert_eq!(st.far_update.as_ref().unwrap().1, FarUpdate::Checking);
    // This PC the older: 「Xirius について」 opens, asking for this PC's update.
    let LinkState::Version { host, local } = version_state() else {
        unreachable!()
    };
    let st = s.remote_view.stage.as_mut().unwrap();
    st.far_update = None;
    st.linked(
        stage::sample_id(HOST),
        LinkState::Version {
            host: local,
            local: host,
        },
    );
    s.update.fetch = std::sync::Arc::new(|_: &str| Err("テストでは尋ねません".into()));
    assert!(s.home_press(&g, crate::home::Spot::Remote(Part::UpdateHere)));
    assert!(s.popup.as_ref().is_some_and(|p| p.about.is_some()));
    assert_eq!(s.update.check, crate::about::CheckState::Checking);
}

/// This PC the older, the other PC a beta, and the betas not taken here: the panel says what
/// keeps this PC back in place of 「最新のバージョンです」 and leads to the switch, which only
/// the person turns on; then the update is asked for again at once.
#[test]
fn an_older_pc_that_does_not_take_the_betas_is_led_to_the_switch() {
    use crate::about::{Act, BETA_THERE, CheckState};
    use crate::popup::Action;
    use crate::settings::Do;
    let tmp = scratch("beta-there");
    let current = update::CURRENT;
    let mut s = near();
    s.song.load_settings(tmp.path());
    s.remote.view = None;
    s.update.root = Some(tmp.path().into());
    let g = s.geometry(960.0, 640.0);
    let host = |s: &mut Studio, app: &str| {
        let hello = |app: &str| xirius_remote::Hello {
            app: app.into(),
            ..xirius_remote::Hello::current()
        };
        s.remote_view.stage.as_mut().unwrap().linked(
            stage::sample_id(HOST),
            LinkState::Version {
                host: hello(app),
                local: hello(current),
            },
        );
    };
    let row = |v: &str, beta: bool| {
        json!({"tag_name": format!("v{v}"), "html_url": "https://example.invalid/", "body": "",
            "prerelease": beta, "assets": []})
    };
    s.update.fetch = std::sync::Arc::new(move |url: &str| {
        Ok(if url == update::RELEASES {
            json!([row("99.0.0-beta.2", true), row(current, false)]).to_string()
        } else {
            row(current, false).to_string()
        })
    });
    let settled = |s: &mut Studio| {
        let end = Instant::now() + Duration::from_secs(10);
        s.poll_update();
        while s.update.asking() || s.update.check == CheckState::Checking {
            assert!(Instant::now() < end, "asked for too long");
            s.poll_update();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let panel = |s: &Studio| -> Vec<(String, Option<Action>)> {
        let p = s.popup.as_ref().expect("「Xirius について」");
        let cells = p.layout(g.size).cells;
        cells.into_iter().map(|c| (c.text, c.action)).collect()
    };
    let says = |cells: &[(String, Option<Action>)], text: &str| cells.iter().any(|c| c.0 == text);
    let latest = "最新のバージョンです";
    let to_switch = Some(Action::About(Act::BetaSwitch));

    // A release there, not a beta: nothing about the betas.
    host(&mut s, "99.0.0");
    assert!(s.home_press(&g, crate::home::Spot::Remote(Part::UpdateHere)));
    settled(&mut s);
    assert!(says(&panel(&s), latest));
    s.popup = None;

    host(&mut s, "99.0.0-beta.2");
    assert!(s.home_press(&g, crate::home::Spot::Remote(Part::UpdateHere)));
    settled(&mut s);
    let cells = panel(&s);
    assert!(!says(&cells, latest), "a dead end: {cells:?}");
    assert!(says(&cells, BETA_THERE), "said on one line: {cells:?}");
    assert!(cells.iter().any(|c| c.1 == to_switch));
    let beta = |s: &Studio| {
        let shared = s.song.settings().clone();
        let s = shared.lock().unwrap();
        s.prefs.bool(update::BETA_PREF)
    };
    // The settings open with the switch in view, still off.
    assert!(s.about_action(Act::BetaSwitch));
    assert!(s.popup.is_none());
    s.resized(&g);
    let on = Do::Pref(update::BETA_PREF.into(), "true".into());
    let scene = s.settings_scene(&g);
    let r = scene.find(&on).expect("the switch, off").r;
    assert_eq!(
        scene.item_at(r.x + r.w / 2.0, r.y + r.h / 2.0).unwrap().act,
        on
    );
    assert!(!beta(&s), "only the person turns it on");
    assert!(!scene.has_text(latest));
    assert!(scene.has_text("「ベータ版も受け取る」"), "said there too");
    assert!(scene.find(&Do::Update(Act::BetaSwitch)).is_none());
    // Turned on: asked again at once, and the beta is offered.
    s.settings_do(&g, on, r);
    assert!(beta(&s));
    s.poll_update();
    assert_eq!(s.update.check, CheckState::Checking);
    settled(&mut s);
    let newer = s.newer_release().expect("the beta is offered");
    assert_eq!(newer.version, "99.0.0-beta.2");
    assert!(s.settings_scene(&g).has_text("新しいバージョンがあります"));
}

#[test]
fn where_the_device_is_not_open_the_update_adds_nothing() {
    let mut s = Studio::sample();
    assert!(s.remote.net.is_none());
    assert!(!s.remote_step(Instant::now(), false));
    assert!(!s.update_follow(Instant::now()));
    assert!(!s.remote.serving.running());
    assert!(s.remote.far_update().is_none());
    assert!(!s.remote_update_quit());
    let shown = Shown::of(&s);
    assert!(shown.hosts.is_empty() && shown.chosen == Chosen::Here);
}

// ---- Both sides, over the loopback ----

/// This PC is told where `host` listens, as on the same machine.
fn told_where(host: &Studio, near: &Studio) {
    let h = host.remote.device().unwrap();
    let n = near.remote.device().unwrap();
    for addr in h.local_addrs() {
        n.guest().add_direct_address(h.id(), addr);
    }
}

#[test]
fn over_the_loopback_the_host_updates_comes_back_taking_devices_and_this_pc_links_again() {
    use crate::remote::net::Net;
    use crate::remote::tests::{loopback_with, until_closed, until_net};
    use xirius_remote::{Hello, Options, Settings, Store};
    let folder = tempfile::tempdir().unwrap();
    let start = |app: Option<&str>| {
        let hello = Hello {
            app: app.map_or_else(|| Hello::current().app, str::to_string),
            ..Hello::current()
        };
        let options = Options {
            hello,
            ..Options::default()
        };
        let store = Store::new(folder.path().join("host"));
        Box::new(Net::start_with(Settings::loopback(), store, "host".into(), options).unwrap())
    };
    // Paired while both were the same version.
    let (paired, mut near, id) = loopback_with(folder.path(), Studio::sample());
    drop(paired);
    // Its device closes on the application FIFO, as when a window closes.
    until_closed();
    // The host, in an older version, with a song whose change is not saved.
    let (_tmp, mut host, started, _) = updatable("loopback");
    host.remote.net = Some(start(Some("0.0.1")));
    until_net(&mut host, &mut near, |h, _| h.remote.available());
    host.remote.set_accepting(true).unwrap();
    told_where(&host, &near);
    until_net(&mut host, &mut near, |_, n| {
        n.remote
            .view
            .as_ref()
            .is_some_and(|v| matches!(v.state, LinkState::Version { .. }))
            && n.remote.update_offer(id).is_some()
    });
    assert_eq!(
        near.remote.update_offer(id).unwrap().cannot,
        None,
        "nothing keeps it from updating"
    );
    assert!(near.remote.near.is_none(), "not linked: no song list");
    // 「相手の PC を更新」: its question is asked here, and the host closes for the installer.
    near.remote.update_host(id).unwrap();
    let mut asked = false;
    let mut gone = false;
    until_net(&mut host, &mut near, |h, n| {
        h.idle();
        if n.remote_question_tick() || n.save_question().is_some() {
            asked = true;
            n.answer_save(Choice::Discard);
        }
        gone |= h.remote_update_quit();
        gone
    });
    assert!(asked, "the host's question was asked on this PC");
    assert_eq!(started.count(), 1);
    let note = folder.path().join("host").join("resume.json");
    until_net(&mut host, &mut near, |_, _| note.exists());
    drop(host);
    until_closed();
    // Started again in this PC's version: it takes devices again by itself.
    let mut host = Studio::sample();
    host.remote.net = Some(start(None));
    until_net(&mut host, &mut near, |h, _| {
        h.remote.available() && h.remote.accepting()
    });
    assert!(!note.exists(), "the note is read once");
    told_where(&host, &near);
    until_net(&mut host, &mut near, |_, n| {
        n.remote.following.is_none()
            && n.remote
                .view
                .as_ref()
                .is_some_and(|v| v.state == LinkState::Ready)
    });
    assert_eq!(
        near.remote.reopen.as_ref().map(|(w, _)| w.clone()),
        Some(super::near::Wanted::Named(SONG.into())),
        "the same song is asked for once the host's list comes"
    );
}

/// 「もう一度」 to a host of another version: its answer comes in a moment, and is drawn then.
/// The window draws only when something asks for it: here as its two timers do, with no pointer
/// moved and nothing else changing on the screen.
#[test]
fn over_the_loopback_a_second_answer_of_another_version_is_drawn_when_it_comes() {
    use crate::remote::net::Net;
    use crate::remote::tests::{loopback_with, until_closed, until_net};
    use xirius_remote::{Hello, Options, Settings, Store};
    let folder = tempfile::tempdir().unwrap();
    let (paired, mut near, id) = loopback_with(folder.path(), Studio::sample());
    drop(paired);
    until_closed();
    let options = Options {
        hello: Hello {
            app: "0.0.1".into(),
            ..Hello::current()
        },
        ..Options::default()
    };
    let mut host = Studio::sample();
    let store = Store::new(folder.path().join("host"));
    host.remote.net = Some(Box::new(
        Net::start_with(Settings::loopback(), store, "host".into(), options).unwrap(),
    ));
    until_net(&mut host, &mut near, |h, _| h.remote.available());
    host.remote.set_accepting(true).unwrap();
    told_where(&host, &near);
    let phase = |s: &Studio| s.remote.link().map(|l| Phase::of(&l.state));
    // Runs the window's timers until the versions are drawn, for at most `limit`: when the
    // answer came, and when it was drawn.
    let drawn = |host: &mut Studio, near: &mut Studio, limit: Duration| {
        let start = Instant::now();
        let mut polled = start;
        let mut came = None;
        while start.elapsed() < limit {
            host.remote_step(Instant::now(), false);
            let mut draw = near.remote_step(Instant::now(), false);
            if polled.elapsed() >= crate::health::POLL {
                polled = Instant::now();
                draw |= near.idle().changed;
            }
            if phase(near) == Some(Phase::OlderThere) {
                came.get_or_insert(start.elapsed());
                if draw {
                    return (came, Some(start.elapsed()));
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        (came, None)
    };
    near.remote_choose(None);
    let _ = near.idle();
    near.remote_choose(Some(id));
    let limit = Duration::from_secs(10);
    let (_, first) = drawn(&mut host, &mut near, limit);
    assert!(first.is_some(), "chosen: the versions are drawn");
    for _ in 0..2 {
        near.remote_home_press(Part::Retry);
        assert_eq!(phase(&near), Some(Phase::Connecting));
        let (came, again) = drawn(&mut host, &mut near, limit);
        assert!(
            again.is_some(),
            "the answer came after {came:?} and was not drawn in {limit:?}"
        );
    }
}
