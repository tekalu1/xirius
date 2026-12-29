//! A song is saved whatever its plug-ins answer (PRJ-035, PRJ-033), and a plug-in whose saved
//! bytes change by themselves is not the person's edit (PRJ-035). Two plug-ins, each in a host
//! process of its own: the test VST3, whose getState behaves as a file says, and the test CLAP,
//! which always answers. No window on the screen and no sound device.

use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::id::PluginId;
use xirius_core::model::Project;
use xirius_session::host::SAVE_WAIT;

use crate::context::key_more::WindowAsk;
use crate::studio::{FileRequest, Studio};
use crate::unsaved::Choice;
use crate::wait::TestClock;

/// How far the waits' clock goes in a frame that waits for the spoiled plug-in alone.
const STEP: Duration = Duration::from_millis(100);
/// When a slow plug-in answers, by that clock: later than a draft waits, sooner than a save does.
const SLOW: Duration = Duration::from_millis(2500);

/// The song of these tests, saved in its folder and playing silently. The waits' clock is the
/// test's: it stands while a host that is only behind has not answered, and runs ahead while
/// the plug-in held back is waited for, so neither a slow runner nor a long wait counts.
pub(crate) struct Desk {
    pub s: Studio,
    /// The plug-in whose answers the test spoils, and the one that always answers.
    spoiled: PluginId,
    sound: PluginId,
    clock: TestClock,
    /// When the clock was last moved.
    seen: Instant,
    /// The spoiled plug-in's answer is held back ([`Slow`], [`Late`]).
    held: Option<Trouble>,
    /// How long the plug-in held back was waited for, by the clock.
    waited: Duration,
    _records: crate::shot::CrashRecords,
    root: crate::shot::TestFolder,
}

impl Desk {
    pub fn new(name: &str) -> Self {
        let root = crate::shot::TestFolder::new(name);
        // nextest runs each test in a process of its own; the hosts inherit this.
        unsafe {
            std::env::set_var("XIRIUS_TEST_VST3_STATE_FILE", root.path().join("answers"));
        }
        let records = crate::shot::CrashRecords::new();
        let mut s = crate::user_flow_tests::studio(root.path());
        let track = crate::user_flow_tests::add_audio(&mut s, "Vocal");
        crate::user_flow_tests::import_level(&mut s, root.path(), &track);
        crate::plugin_reload_shots::prepare(&mut s, 0);
        let spoiled = crate::plugin_reload_shots::id(&s);
        let clap = crate::user_flow_tests::clap_fixture();
        let clap = xirius_plugins::probe(&clap).unwrap().remove(0);
        let vst3 = xirius_plugins::probe(&crate::plugin_fixture_shots::fixture_path()).unwrap();
        let track = s
            .project()
            .tracks
            .values()
            .find(|t| t.name == "Vocal")
            .unwrap()
            .id;
        assert!(s.run_command(
            "plugin.add",
            json!({ "track": track.to_string(), "name": clap.name, "kind": "effect",
                "format": "clap", "uid": clap.uid })
        ));
        let sound = s.project().tracks[&track].inserts[1].id;
        assert!(s.run_command(
            "plugin.isolation.set",
            json!({ "ids": [sound.to_string()], "mode": "dedicated" })
        ));
        s.use_plugins(xirius_plugins::Catalog {
            entries: vec![vst3[0].clone(), clap],
            failures: Vec::new(),
        });
        s.keep = crate::keep::Keep::at(root.path().join("keep"));
        s.keep.sync(&s.song.project());
        let g = s.geometry(1600.0, 1000.0);
        s.resized(&g);
        // As in the window: files and commands go to the workers.
        s.transport.bind_window();
        s.prepare_song();
        let mut desk = Desk {
            s,
            spoiled,
            sound,
            clock: TestClock::stopped(),
            seen: Instant::now(),
            held: None,
            waited: Duration::ZERO,
            _records: records,
            root,
        };
        desk.frames("the sound", |s| {
            s.preparing.is_none() && s.transport.has_player()
        });
        assert!(desk.s.toggle_play());
        let both = [spoiled, sound];
        desk.frames("the plug-ins", |s| {
            s.transport.host().is_some_and(|host| {
                !host.swap_pending()
                    && host
                        .plugins()
                        .reports()
                        .iter()
                        .filter(|r| {
                            both.contains(&r.id) && !r.status.crashed && r.status.wet_blocks > 0
                        })
                        .count()
                        == 2
            })
        });
        desk.frames("the window", |s| !s.input_blocked());
        // The states of a song saved once with its plug-ins open.
        desk.save();
        assert!(!desk.s.song.unsaved(), "{:?}", desk.s.error);
        desk
    }

    fn frames(&mut self, what: &str, done: impl Fn(&Studio) -> bool) {
        let end = Instant::now() + Duration::from_secs(40);
        while !done(&self.s) {
            assert!(
                Instant::now() < end,
                "timed out: {what}: {:?}",
                self.s.error
            );
            self.step();
        }
    }

    /// A frame.
    fn step(&mut self) {
        self.run_clock();
        self.s.idle();
        self.s.tick();
        std::thread::sleep(Duration::from_millis(5));
    }

    fn run_clock(&mut self) {
        let passed = std::mem::replace(&mut self.seen, Instant::now()).elapsed();
        let saving = self
            .s
            .saving
            .as_ref()
            .and_then(|x| x.awaited().zip(Some(x.since)));
        let opening = self
            .s
            .opening
            .as_ref()
            .and_then(|x| x.awaited().zip(Some(x.since)));
        let Some((awaited, since)) = saving.or(opening) else {
            if self.held == Some(Slow) {
                self.answers("held");
            }
            self.clock.advance(passed);
            return;
        };
        if self.held.is_none() || awaited != [self.spoiled] {
            return;
        }
        if self.held == Some(Slow) && crate::wait::now().duration_since(since) >= SLOW {
            self.answers("");
            return;
        }
        self.clock.advance(STEP);
        self.waited += STEP;
    }

    /// Lets go of what is held back, and of the sound.
    fn end(mut self) {
        self.held = None;
        self.answers("");
        self.s.transport.reset();
    }

    /// How the spoiled plug-in answers from now on: `volatile`, `held`, `fail`.
    fn answers(&self, how: &str) {
        std::fs::write(self.root.path().join("answers"), how).unwrap();
    }

    fn save(&mut self) {
        assert!(self.s.start_save(), "{:?}", self.s.error);
        self.frames("the save", |s| s.saving.is_none());
    }

    /// What the song's file holds: what was saved, not the draft beside it.
    pub fn file(&self) -> Project {
        self.file_at(&self.root.path().join("song"))
    }

    fn file_at(&self, dir: &std::path::Path) -> Project {
        // A copy: the folder is the window's while its song is open.
        let copy = tempfile::tempdir().unwrap();
        copy_dir(dir, copy.path());
        let mut song = xirius_core::session::Session::open_with(
            copy.path(),
            xirius_session::commands::shared_registry(),
        )
        .unwrap();
        song.start_from_saved().unwrap();
        song.project().clone()
    }

    /// Asks the window to close and goes on until it closes (true) or asks something.
    fn close(&mut self) -> bool {
        let end = Instant::now() + Duration::from_secs(40);
        self.s.window_ask = Some(WindowAsk::Quit);
        loop {
            self.step();
            if self.s.take_window_ask() == Some(WindowAsk::Quit) && self.s.close_now() {
                return true;
            }
            if self.s.unsaved.is_some() {
                return false;
            }
            assert!(Instant::now() < end, "the close neither ended nor asked");
        }
    }

    /// Goes on until the window may go (true) or asks something.
    fn closes(&mut self) -> bool {
        let end = Instant::now() + Duration::from_secs(40);
        while self.s.unsaved.is_none() && Instant::now() < end {
            self.step();
            if self.s.take_window_ask() == Some(WindowAsk::Quit) && self.s.close_now() {
                return true;
            }
        }
        false
    }

    /// `n` automatic drafts' worth of beats, 31 s apart by the song's clock.
    fn beats(&mut self, mut now: u64, n: u32) -> u64 {
        for _ in 0..n {
            now += 31_000;
            for _ in 0..40 {
                self.s.keep_beat(now);
                self.s.poll_saving();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        now
    }

    fn question(&self) -> String {
        let g = self.s.geometry(1600.0, 1000.0);
        crate::unsaved::said(&self.s, &g).map_or_else(String::new, |q| {
            format!(
                "{} {:?}",
                q.title,
                q.buttons.iter().map(|b| b.0).collect::<Vec<_>>()
            )
        })
    }
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to);
        } else if entry.file_name() != "lock" {
            match std::fs::copy(entry.path(), to) {
                // The window's own temporary file, put in its place meanwhile.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                copied => drop(copied.unwrap()),
            }
        }
    }
}

fn state(p: &Project, id: PluginId) -> Option<String> {
    p.tracks
        .values()
        .flat_map(|t| &t.inserts)
        .find(|x| x.id == id)
        .unwrap()
        .state
        .clone()
}

/// How the spoiled plug-in fails to say its state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Trouble {
    /// Longer than a draft waits, shorter than a save does.
    Slow,
    /// Longer than a save waits. The test's clock runs the wait out.
    Late,
    Fails,
    /// Down for good: a host that comes back by itself would answer or not as the runner's
    /// speed has it.
    HostGone,
}
use Trouble::*;

impl Desk {
    /// An edit of each kind that a save must keep: a track, and the other plug-in's patch,
    /// changed with no step of the song's. The spoiled one's is changed too, then it is spoiled.
    pub fn edited(&mut self, trouble: Trouble) {
        assert!(
            self.s
                .run_command("track.add.audio", json!({ "name": "Kept" }))
        );
        self.turned(trouble);
    }

    /// The part of [`Desk::edited`] done in the plug-ins.
    pub fn turned(&mut self, trouble: Trouble) {
        self.turn_both();
        self.spoil(trouble);
    }

    fn turn_both(&mut self) {
        self.turn(self.sound, "1", 0.25);
        self.turn(self.spoiled, "Gain", 0.5);
        // The parameters are with the plug-ins once some blocks have played.
        let end = Instant::now() + Duration::from_millis(300);
        self.frames("the blocks", |_| Instant::now() >= end);
    }

    /// A parameter turned past the song, as in the plug-in's own window.
    fn turn(&mut self, id: PluginId, key: &str, value: f64) {
        let host = self.s.transport.host().unwrap();
        let link = host.plugins().link(id).unwrap();
        let server = host.plugins().server_of(id).unwrap();
        server.set_param(&link, key, value);
    }

    fn spoil(&mut self, trouble: Trouble) {
        match trouble {
            Slow | Late => {
                self.held = Some(trouble);
                self.answers("held");
            }
            Fails => self.answers("fail"),
            HostGone => {
                let host = self.s.transport.host().unwrap();
                let server = host.plugins().server_of(self.spoiled).unwrap();
                server.kill_for_good();
                assert!(server.wait_down(Duration::from_secs(5)));
            }
        }
    }

    /// The song in `file` has every edit, and of the spoiled plug-in the state it had before
    /// unless it answered: what a save says ([`Desk::says`]) and what it wrote go together.
    pub fn kept(&self, file: &Project, before: &Project, trouble: Trouble) {
        assert!(
            file.tracks.values().any(|t| t.name == "Kept"),
            "{trouble:?}: the track"
        );
        assert_ne!(
            state(file, self.sound),
            state(before, self.sound),
            "{trouble:?}: the other plug-in's patch"
        );
        let same = state(file, self.spoiled) == state(before, self.spoiled);
        assert_eq!(same, trouble != Slow, "{trouble:?}: the spoiled plug-in");
        assert!(state(file, self.spoiled).is_some());
    }

    /// The AI's or the CLI's `project.save`, through the window.
    fn ai_save(&mut self) -> xirius_core::session::RunResult {
        use xirius_mcp::Host;
        let (bridge, mut jobs) = xirius_mcp::bridge(xirius_session::commands::shared_registry());
        let call = std::thread::spawn(move || {
            let human = xirius_core::session::RunOptions::human();
            bridge.run("project.save", &serde_json::Map::new(), &human, false)
        });
        let end = Instant::now() + Duration::from_secs(10);
        let job = loop {
            if let Ok(job) = jobs.try_recv() {
                break job;
            }
            assert!(Instant::now() < end, "the command did not come");
            std::thread::yield_now();
        };
        self.s.ai_job(job);
        self.frames("the AI's save", |s| s.saving.is_none());
        call.join().unwrap().unwrap()
    }

    fn told(&self) -> Option<String> {
        self.s.toast.as_ref().map(|t| t.text.clone())
    }

    /// What a save says once it is done, `None` for a plug-in that answered.
    pub fn says(&self, trouble: Trouble) -> Option<String> {
        let name = "Xirius Test Latency";
        match trouble {
            Slow => None,
            Late => Some(format!(
                "「{name}」の最新の設定がまだ届いていないため、前の設定で保存しました。届くと未保存に戻ります"
            )),
            Fails | HostGone => Some(format!(
                "「{name}」の最新の設定を取れないため、前の設定で保存しました"
            )),
        }
    }
}

/// Ctrl+S: everything else is saved, the notice names the plug-in, and no mark is left.
fn plain_save(trouble: Trouble) {
    let mut d = Desk::new("xirius-ui-save-plain-");
    let before = d.file();
    d.edited(trouble);
    d.save();
    match trouble {
        Slow => assert_eq!(d.waited, SLOW),
        Late => assert_eq!(d.waited, SAVE_WAIT, "the whole wait and no longer"),
        Fails | HostGone => assert_eq!(d.waited, Duration::ZERO),
    }
    assert_eq!(d.told(), d.says(trouble), "{trouble:?}");
    assert_eq!(d.s.error, None, "{trouble:?}");
    assert!(d.s.keep.failed.is_none(), "{trouble:?}");
    assert!(!d.s.song.unsaved(), "{trouble:?}");
    d.kept(&d.file(), &before, trouble);
    let noted = xirius_engine::crash::noted().join("\n");
    assert_eq!(noted.contains("plugin state left out"), trouble != Slow);
    // Nothing of the song's name or folder is in the log.
    assert!(!noted.contains(&d.s.project().name) && !noted.contains("xirius-ui-save-plain-"));
    match trouble {
        // It comes after the save, and only that makes the song unsaved again.
        Late => {
            d.held = None;
            d.answers("");
            d.frames("the late state", |s| s.song.unsaved());
            d.save();
            assert_ne!(state(&d.file(), d.spoiled), state(&before, d.spoiled));
        }
        // The next save asks again.
        Fails => {
            d.answers("");
            d.save();
            assert_ne!(state(&d.file(), d.spoiled), state(&before, d.spoiled));
        }
        // As the person starts it again.
        HostGone => {
            let host = d.s.transport.host().unwrap();
            let server = host.plugins().server_of(d.spoiled).unwrap();
            server.restart().unwrap();
            d.save();
            assert_ne!(state(&d.file(), d.spoiled), state(&before, d.spoiled));
        }
        Slow => {}
    }
    d.end();
}

#[test]
fn a_save_waits_for_a_plugin_slower_than_a_draft_does() {
    plain_save(Slow);
}
#[test]
fn a_save_keeps_everything_else_when_a_plugin_is_later_than_the_wait() {
    plain_save(Late);
}
#[test]
fn a_save_keeps_everything_else_when_a_plugin_cannot_say_its_state() {
    plain_save(Fails);
}
#[test]
fn a_save_keeps_everything_else_when_a_plugin_s_host_is_gone() {
    plain_save(HostGone);
}

/// A knob turned while the save waits puts the answer on its way out of date: it is asked for
/// again, and the file has the plug-in as it is after the turn.
#[test]
fn a_plugin_turned_while_a_save_waits_is_asked_again() {
    for slow in [false, true] {
        let mut d = Desk::new("xirius-ui-save-stale-");
        if slow {
            d.spoil(Slow);
        }
        d.turn(d.spoiled, "Gain", 0.5);
        assert!(d.s.start_save());
        d.turn(d.spoiled, "Gain", 0.25);
        d.frames("the save", |s| s.saving.is_none());
        assert_eq!(d.told(), None, "slow: {slow}");
        let file = state(&d.file(), d.spoiled).unwrap();
        let state = xirius_plugins::decode_state(&file).unwrap();
        assert_eq!(state.component[4..], 0.25f32.to_le_bytes(), "slow: {slow}");
        d.end();
    }
}

/// 閉じる: the usual question, saying which plug-in is saved as it was. 「保存」 saves and closes,
/// at once: the wait is not run out twice.
fn close_and_save(trouble: Trouble) {
    let mut d = Desk::new("xirius-ui-save-close-");
    let before = d.file();
    d.edited(trouble);
    assert!(!d.close(), "{trouble:?}: the close asks");
    let ask = d.s.save_question().expect("the usual question");
    let lines = crate::unsaved::save_lines(ask, |name, _| name.into());
    let mut said = vec![crate::unsaved::SAVE_BODY.to_string()];
    if trouble != Slow {
        said.push("「Xirius Test Latency」の最新の設定を取れません。".into());
        said.push("前の設定で保存します".into());
    }
    assert_eq!(lines, said, "{trouble:?}");
    // 「やめる」 leaves nothing behind that holds the next close back.
    d.s.answer_save(Choice::Cancel);
    assert!(d.s.keep.failed.is_none());
    assert!(!d.close());
    assert!(
        d.s.save_question().is_some(),
        "{trouble:?}: {}",
        d.question()
    );
    d.waited = Duration::ZERO;
    d.s.answer_save(Choice::Save);
    assert!(d.closes(), "{trouble:?}: {}", d.question());
    assert!(d.waited <= SLOW, "{trouble:?}: {:?}", d.waited);
    d.kept(&d.file(), &before, trouble);
    d.end();
}

#[test]
fn a_close_with_a_slow_plugin_asks_the_usual_question_and_saves() {
    close_and_save(Slow);
}
#[test]
fn a_close_with_a_plugin_later_than_the_wait_asks_the_usual_question_and_saves() {
    close_and_save(Late);
}
#[test]
fn a_close_with_a_plugin_that_fails_asks_the_usual_question_and_saves() {
    close_and_save(Fails);
}
#[test]
fn a_close_with_a_plugin_s_host_gone_asks_the_usual_question_and_saves() {
    close_and_save(HostGone);
}

/// Another song opened, a new one, and an update's restart ask the same question, and
/// 「保存」 goes on with each. 名前を付けて保存 and the AI's save are saves as Ctrl+S.
fn every_other_way(trouble: Trouble) {
    for way in ["open", "new", "update", "save-as", "ai"] {
        let mut d = Desk::new("xirius-ui-save-ways-");
        let before = d.file();
        let other = d.root.path().join("other");
        if way == "open" {
            let mut o = crate::song::Song::empty();
            o.save_as(&other).unwrap();
        }
        d.edited(trouble);
        let mut saved = d.root.path().join("song");
        match way {
            "open" | "new" => {
                if way == "open" {
                    assert!(d.s.request_open_file(FileRequest::Open, &other));
                } else {
                    d.s.new_song();
                }
                d.frames("the question", |s| s.unsaved.is_some());
                let ask = d.s.save_question().expect("the usual question");
                assert_eq!(ask.left.is_empty(), trouble == Slow, "{way} {trouble:?}");
                d.s.answer_save(Choice::Save);
                d.frames("the other song", |s| {
                    s.saving.is_none() && s.opening.is_none() && s.unsaved.is_none()
                });
                assert!(
                    !d.s.project().tracks.values().any(|t| t.name == "Kept"),
                    "{way} {trouble:?}: the other song is open"
                );
            }
            "update" => {
                let started = crate::about::tests::Started::default();
                started.arm(&mut d.s, d.root.path());
                assert!(!d.close());
                assert!(d.s.update.pending.is_some(), "it waits for the answer");
                d.s.answer_save(Choice::Save);
                assert!(d.closes(), "{way} {trouble:?}");
                assert_eq!(started.count(), 1, "the installer runs");
            }
            "save-as" => {
                saved = d.root.path().join("another");
                d.s.start_file_request(FileRequest::SaveAs, &saved);
                d.frames("the save", |s| s.saving.is_none());
                assert_eq!(d.told(), d.says(trouble));
            }
            "ai" => {
                let result = d.ai_save();
                let told = crate::left_out::told_in(&result.events);
                assert_eq!(told, d.says(trouble), "{result:?}");
                if let Some(told) = told {
                    assert!(result.message.contains(&told), "{result:?}");
                    let left = &result.events[0];
                    assert_eq!(left["plugins"][0]["name"], "Xirius Test Latency");
                }
                assert!(!d.s.song.unsaved());
            }
            _ => unreachable!(),
        }
        d.kept(&d.file_at(&saved), &before, trouble);
        d.end();
    }
}

#[test]
fn every_other_way_saves_the_song_with_a_slow_plugin() {
    every_other_way(Slow);
}
#[test]
fn every_other_way_saves_the_song_without_a_plugin_later_than_the_wait() {
    every_other_way(Late);
}
#[test]
fn every_other_way_saves_the_song_without_a_plugin_that_fails() {
    every_other_way(Fails);
}
#[test]
fn every_other_way_saves_the_song_without_a_plugin_whose_host_is_gone() {
    every_other_way(HostGone);
}

/// 「中止」 while the plug-ins are waited for: nothing is written, and the next save starts over.
#[test]
fn a_save_and_a_close_can_be_called_off_while_a_plugin_is_awaited() {
    let mut d = Desk::new("xirius-ui-save-cancel-");
    d.edited(Late);
    assert!(d.s.start_save());
    d.frames("the veil", |s| s.saving.as_ref().unwrap().veil());
    assert!(d.s.saving.as_ref().unwrap().cancellable());
    assert!(d.s.saving_key("escape"));
    d.frames("the end", |s| s.saving.is_none());
    assert!(d.s.song.unsaved() && d.s.keep.failed.is_none());

    d.s.window_ask = Some(WindowAsk::Quit);
    assert_eq!(d.s.take_window_ask(), Some(WindowAsk::Quit));
    assert!(!d.s.close_now());
    assert!(d.s.saving.as_ref().unwrap().cancellable());
    assert!(d.s.saving_key("escape"));
    d.frames("the end", |s| s.saving.is_none());
    assert!(
        d.s.unsaved.is_none() && d.s.window_ask.is_none(),
        "it stays"
    );
    d.end();
}

/// A plug-in that answers other bytes every time (PRJ-035): nobody edited it, so the song stays
/// as saved, no draft is made of it, and the close asks nothing. A change of its own is still
/// an edit: a parameter, or its window having been open.
#[test]
fn a_plugin_whose_bytes_change_by_themselves_makes_no_edit_and_no_draft() {
    let mut d = Desk::new("xirius-ui-save-volatile-");
    d.answers("volatile");
    let now = d.beats(xirius_core::store::now_ms(), 6);
    assert_eq!(d.s.keep.autosaves, 0, "no draft of nothing");
    assert!(!d.s.song.unsaved());
    let steps = d.s.song.steps();

    // A save writes what it holds then, as no step, and the song is saved after it.
    let before = d.file();
    d.save();
    assert_ne!(state(&d.file(), d.spoiled), state(&before, d.spoiled));
    assert!(!d.s.song.unsaved());
    assert_eq!(d.s.song.steps(), steps);
    let now = d.beats(now, 3);
    assert_eq!(d.s.keep.autosaves, 0);

    // One edit is one draft, not one every 30 s from then on.
    d.turn(d.spoiled, "Gain", 0.5);
    let now = d.beats(now, 5);
    assert!(d.s.song.unsaved(), "a parameter moved is an edit");
    assert_eq!(d.s.keep.autosaves, 1);
    d.save();

    // What it says it changed itself (a gesture, as its editor sends) is one too.
    {
        let host = d.s.transport.host().unwrap();
        let link = host.plugins().link(d.spoiled).unwrap();
        let server = host.plugins().server_of(d.spoiled).unwrap();
        server.simulate_edit(&link, xirius_test_vst3::GAIN_PARAMETER, &[0.25]);
    }
    let end = Instant::now() + Duration::from_millis(500);
    d.frames("the gesture and its state", |_| Instant::now() >= end);
    let now = d.beats(now, 3);
    assert!(d.s.song.unsaved(), "it said a parameter moved");
    assert_eq!(d.s.keep.autosaves, 2);
    d.save();

    // Its window open and shut without a word (PLG-057): what differs then is an edit.
    {
        let host = d.s.transport.host().unwrap();
        let link = host.plugins().link(d.spoiled).unwrap();
        let server = host.plugins().server_of(d.spoiled).unwrap();
        // The record of its window alone: none comes on the screen.
        server.open_editor_later(&link, "Test", None);
        server.close_editor(&link);
    }
    d.beats(now, 3);
    assert!(d.s.song.unsaved(), "its window was open");
    assert_eq!(d.s.keep.autosaves, 3);
    d.save();
    assert!(d.close(), "the close asks nothing: {}", d.question());
    d.s.transport.reset();
}

/// Issue #280: a lane on a plug-in whose bytes are never twice the same. The value heard at the
/// position is not the song's, and a save must not take it for a change of the song's: the
/// plug-in answers every save, however many follow, and a patch chosen in its window without a
/// word (PLG-057) is in the next one.
fn a_lane_leaves_every_save_its_answer(answers: &str, base: bool, playing: bool) {
    let mut d = Desk::new("xirius-ui-save-lane-");
    if base {
        assert!(d.s.run_command(
            "plugin.param.set",
            json!({ "id": d.spoiled.to_string(), "param": "Gain", "value": 0.9 })
        ));
    }
    let track =
        d.s.project()
            .tracks
            .values()
            .find(|t| t.name == "Vocal")
            .unwrap()
            .id;
    for (at, value) in [(0, 0.25), (7680, 0.75)] {
        assert!(d.s.run_command(
            "auto.point.add",
            json!({ "track": track.to_string(), "target": format!("param:{}:Gain", d.spoiled),
                "at": at, "value": value })
        ));
    }
    d.answers(answers);
    if !playing {
        assert!(d.s.toggle_play());
    }
    let mut last = state(&d.s.project(), d.spoiled);
    for n in 1..=10 {
        d.s.toast = None;
        d.save();
        assert_eq!(d.told(), None, "save {n} left it out");
        let now = state(&d.file(), d.spoiled);
        assert_ne!(now, last, "save {n} has what it holds");
        last = now;
    }
    for patch in [77u32, 78] {
        d.answers(&format!("patch={patch}"));
        d.save();
        assert_eq!(d.told(), None, "the save after its patch changed");
        let saved = xirius_plugins::decode_state(&state(&d.file(), d.spoiled).unwrap()).unwrap();
        assert_eq!(saved.component[..4], patch.to_le_bytes());
    }
    d.end();
}

#[test]
fn a_lane_on_a_plugin_leaves_every_save_its_answer() {
    a_lane_leaves_every_save_its_answer("volatile", true, false);
}
#[test]
fn a_lane_without_a_value_of_the_songs_leaves_every_save_its_answer() {
    a_lane_leaves_every_save_its_answer("volatile", false, false);
}
#[test]
fn a_lane_on_a_plugin_that_tells_of_each_value_leaves_every_save_its_answer() {
    a_lane_leaves_every_save_its_answer("volatile tells", true, false);
}
#[test]
fn a_lane_that_plays_leaves_every_save_its_answer() {
    a_lane_leaves_every_save_its_answer("volatile tells", true, true);
}

/// Saves until the new mix a change asked for plays, and three times more, with a patch no word
/// was said of: every save has it (PLG-057).
fn the_new_mix_leaves_every_save_its_answer(mut d: Desk, gain: Option<f64>) {
    d.step();
    d.frames("the new mix", |s| {
        !s.input_blocked() && !s.transport.host().unwrap().swap_pending()
    });
    let host = d.s.transport.host().unwrap();
    assert!(!host.has_failed_graph(), "{:?}", d.s.error);
    assert_eq!(d.s.error, None);
    for patch in [77u32, 78, 79] {
        d.answers(&format!("patch={patch}"));
        d.save();
        assert_eq!(d.told(), None, "the save of patch {patch}");
        let song = d.file();
        let saved = xirius_plugins::decode_state(&state(&song, d.spoiled).unwrap()).unwrap();
        assert_eq!(saved.component[..4], patch.to_le_bytes());
        let x = song
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == d.spoiled)
            .unwrap();
        // The plug-in keeps it as an `f32`.
        let kept = x.params.get("Gain").map(|v| *v as f32);
        assert_eq!(kept, gain.map(|v| v as f32));
    }
    d.end();
}

/// A value and a plug-in more in the same step: the new mix is made with the value, and the
/// plug-in still answers.
#[test]
fn a_value_that_comes_with_a_new_mix_leaves_every_save_its_answer() {
    let mut d = Desk::new("xirius-ui-save-value-mix-");
    let song = d.s.project();
    let (track, sound) = song
        .tracks
        .iter()
        .find_map(|(id, t)| {
            let x = t.inserts.iter().find(|x| x.id == d.sound)?;
            Some((*id, x.clone()))
        })
        .unwrap();
    assert!(d.s.run_command(
        "ai.batch",
        json!({ "commands": [
            { "command": "plugin.param.set",
              "args": { "id": d.spoiled.to_string(), "param": "Gain", "value": 0.9 } },
            { "command": "plugin.add",
              "args": { "track": track.to_string(), "name": sound.name, "kind": "effect",
                "format": "clap", "uid": sound.uid } },
        ] })
    ));
    the_new_mix_leaves_every_save_its_answer(d, Some(0.9));
}

/// The song's first value for a parameter, undone: the song names none, so the plug-in is
/// opened again without it.
#[test]
fn a_first_value_undone_leaves_every_save_its_answer() {
    let mut d = Desk::new("xirius-ui-save-value-undone-");
    assert!(d.s.run_command(
        "plugin.param.set",
        json!({ "id": d.spoiled.to_string(), "param": "Gain", "value": 0.9 })
    ));
    d.step();
    let g = d.s.geometry(1600.0, 1000.0);
    d.s.undo(&g);
    the_new_mix_leaves_every_save_its_answer(d, None);
}

/// A write that failed before (UI-288) does not hold the close back either: the usual question
/// comes, 「保存」 tries again, and closes once the disk takes it. While it does not, the window
/// stays and says so each time, and 「保存しない」 asks once more, as the edits may be lost.
#[test]
fn a_close_after_a_failed_write_tries_the_disk_again() {
    let root = crate::shot::TestFolder::new("xirius-ui-save-disk-");
    let dir = root.path().join("song");
    let mut s = Studio::new(crate::song::Song::empty());
    s.song.save_as(&dir).unwrap();
    s.transport.bind_window();
    assert!(s.run_command("track.add.audio", json!({ "name": "Kept" })));
    let full = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (denied, on) = (dir.clone(), full.clone());
    let _observe = xirius_core::io_test::observe(std::sync::Arc::new(move |op, path| {
        if op == "write"
            && path.starts_with(&denied)
            && on.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }));
    let close = |s: &mut Studio| {
        s.window_ask = Some(WindowAsk::Quit);
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "the close neither ended nor asked");
            s.idle();
            s.poll_saving();
            if s.take_window_ask() == Some(WindowAsk::Quit) && s.close_now() {
                return true;
            }
            if s.unsaved.is_some() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for _ in 0..2 {
        assert!(!close(&mut s));
        assert!(s.save_question().is_some(), "the usual question");
        s.answer_save(Choice::Save);
        s.wait_for_save();
        assert!(
            s.keep.failed.is_some() && s.window_ask.is_none(),
            "it stays"
        );
        assert!(s.toast.take().is_some_and(|t| t.alert), "and says so");
    }
    full.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(!close(&mut s));
    s.answer_save(Choice::Save);
    s.wait_for_save();
    assert!(close(&mut s), "saved, it closes");
    assert!(s.keep.failed.is_none());
}

/// The answers came but could not go in the song: every plug-in asked is named, and may hold an
/// edit the question before a close is for.
#[test]
fn answers_that_do_not_go_in_the_song_are_named() {
    let mut d = Desk::new("xirius-ui-save-not-taken-");
    d.turn_both();
    let mut pull = d.s.transport.host_mut().unwrap().begin_pull_states();
    let end = Instant::now() + Duration::from_secs(10);
    while (!pull.ready() || d.s.transport.host().unwrap().ask_stale_again(&mut pull))
        && Instant::now() < end
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut left = d.s.settle_states(&pull, Duration::ZERO);
    assert!(left.is_empty(), "{left:?}");
    let taken: xirius_core::CmdResult<()> = Err(xirius_core::error::CmdError::io("disk"));
    left.taken(&pull, &taken, Duration::ZERO);
    let told = left.told(true).unwrap();
    assert!(
        told.contains("「Xirius Test Latency」") && told.contains("最新の設定を取れない"),
        "{told}"
    );
    assert!(left.may_hold_edits());
    d.s.transport.reset();
}

/// Another PC takes the song of `d` over, as one that could not reach this PC does.
fn taken_by_another(d: &Desk) -> xirius_core::Session {
    use xirius_core::session::holder::{Pc, PcId};
    let laptop = Pc::new(PcId::parse("00000b00000b").unwrap(), "ノート PC");
    let opening = d.s.song.session().opening().unwrap().to_string();
    let registry = xirius_session::commands::shared_registry();
    let dir = d.root.path().join("song");
    xirius_core::Session::open_as(dir, registry, laptop.into(), Some(&opening)).unwrap()
}

/// What the versions of the song hold of the spoiled plug-in.
fn patches(d: &Desk) -> Vec<Option<String>> {
    let store = xirius_core::store::Store::new(d.root.path().join("song"));
    let all = store.list_versions().unwrap();
    let songs = all.iter().map(|v| store.read_listed_version(v).unwrap());
    // The first versions are from before it was added.
    let has = |p: &Project| {
        let mut all = p.tracks.values().flat_map(|t| &t.inserts);
        all.any(|x| x.id == d.spoiled)
    };
    songs.filter(has).map(|p| state(&p, d.spoiled)).collect()
}

/// Another PC has the song now, and a plug-in here holds an edit it cannot say: the song stays,
/// the person is told once which plug-in, and it goes with the edit once that is said (PRJ-036).
fn a_song_taken_waits_for_an_edit_in_a_plugin(trouble: Trouble) {
    let mut d = Desk::new("xirius-ui-taken-held-");
    let before = patches(&d);
    d.edited(trouble);
    let _laptop = taken_by_another(&d);
    d.frames("tried", |s| s.handing.failed.is_some() || s.home.is_some());
    assert!(d.s.home.is_none(), "{trouble:?}: the song went without it");
    assert!(d.s.song.dir().is_some());
    let told = d.told().unwrap();
    assert!(told.contains("「Xirius Test Latency」"), "{told}");
    assert!(told.contains("ノート PC"), "{told}");

    // Tried again after a while, and not said again.
    d.s.toast = None;
    d.s.handing.failed = None;
    if trouble == Late {
        // It was asked and has not answered: the person works on meanwhile.
        for _ in 0..40 {
            d.step();
            assert!(d.s.saving.is_none(), "asked again while it does not answer");
        }
    } else {
        d.frames("tried again", |s| s.handing.failed.is_some());
    }
    assert_eq!(d.told(), None);
    assert!(d.s.song.dir().is_some());

    d.held = None;
    d.answers("");
    if trouble == HostGone {
        let host = d.s.transport.host().unwrap();
        let server = host.plugins().server_of(d.spoiled).unwrap();
        server.restart().unwrap();
    }
    let end = Instant::now() + Duration::from_secs(40);
    while d.s.home.is_none() || d.s.opening.is_some() {
        assert!(Instant::now() < end, "{trouble:?}: the song did not go");
        d.s.handing.failed = None;
        d.step();
    }
    assert!(
        d.told()
            .unwrap()
            .ends_with("ノート PC で開いたため、閉じました")
    );
    let after = patches(&d);
    assert!(
        after.iter().any(|p| !before.contains(p)),
        "{trouble:?}: the edit is in no version"
    );
    d.end();
}

#[test]
fn a_song_taken_waits_for_the_edit_in_a_plugin_that_does_not_answer() {
    a_song_taken_waits_for_an_edit_in_a_plugin(Late);
}
#[test]
fn a_song_taken_waits_for_the_edit_in_a_plugin_that_cannot_say_its_state() {
    a_song_taken_waits_for_an_edit_in_a_plugin(Fails);
}
#[test]
fn a_song_taken_waits_for_the_edit_in_a_plugin_whose_host_is_gone() {
    a_song_taken_waits_for_an_edit_in_a_plugin(HostGone);
}

/// A plug-in nothing touched holds no edit, whatever it would answer: the song goes (PRJ-036).
#[test]
fn a_song_taken_goes_though_a_plugin_nothing_touched_does_not_answer() {
    for trouble in [Late, Fails] {
        let mut d = Desk::new("xirius-ui-taken-untouched-");
        assert!(d.s.run_command("track.add.audio", json!({ "name": "Kept" })));
        d.spoil(trouble);
        let _laptop = taken_by_another(&d);
        d.frames("let go", |s| s.home.is_some() && s.opening.is_none());
        assert!(d.s.handing.failed.is_none(), "{trouble:?}");
        d.end();
    }
}

/// Asked by another PC, this one says why it keeps the song, and has it still (PRJ-036).
#[test]
fn a_song_asked_for_is_not_handed_over_without_the_edit_in_a_plugin() {
    use crate::elsewhere::{UNCOLLECTED, device_mark};
    use crate::remote::net::Ended;
    use crate::remote::tests::{net_at, register};

    let mut d = Desk::new("xirius-ui-asked-held-");
    let mut laptop = Studio::new(crate::song::Song::empty());
    net_at(&mut d.s, d.root.path(), "studio");
    net_at(&mut laptop, d.root.path(), "laptop");
    register(&mut d.s, &mut laptop);
    d.edited(Fails);
    let dir = d.root.path().join("song");
    let marks = xirius_core::session::holder::Marks::read(&dir).unwrap();
    let mut mark = marks.holder().unwrap().clone();
    let pc = xirius_core::session::holder::PcId::parse("00000b00000b").unwrap();
    mark.device = Some(device_mark(&d.s.remote.device().unwrap().id()));
    let asking = laptop.remote.ask_to_close(&dir, &mark, pc).unwrap();
    let end = Instant::now() + Duration::from_secs(40);
    let ended = loop {
        assert!(Instant::now() < end, "no answer");
        d.s.remote_step(Instant::now(), false);
        laptop.remote_step(Instant::now(), false);
        d.step();
        if let Ok(ended) = asking.end.try_recv() {
            break ended;
        }
    };
    assert!(
        matches!(&ended, Ended::Refused(why) if why == UNCOLLECTED),
        "the song went without the edit"
    );
    assert!(d.s.home.is_none() && d.s.song.dir().is_some());
    assert_eq!(d.told(), None, "nobody took it: the one that asked is told");
    assert!(!dir.join(pc.folder()).join("received.json").exists());
    d.end();
}
