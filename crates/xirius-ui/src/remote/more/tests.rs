//! A host and the device operating it, linked in memory with 100 ms each way: the peaks, the
//! meters, the lists and the plugins of [`super`], and what is asked or answered wrong.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xirius_core::id::ClipId;
use xirius_core::model::{ClipBody, PluginKind};
use xirius_plugins::{Catalog, Entry};
use xirius_remote::more::{Ask, MASTER, METERS_MAX, Meters, PEAKS_AT_ONCE, Told};
use xirius_remote::proto::{self, Datagram, ToHost, ToNear};
use xirius_session::host::Strip;
use xirius_session::peaks::Peaks;

use super::near::{Answer, NO_FILES};
use crate::remote::wire::{self, Frame};
use crate::studio::Studio;
use crate::wave::Look;

/// Each way, as the request asks for.
const ONE_WAY: Duration = Duration::from_millis(100);

struct Pair {
    host: Studio,
    near: Studio,
    now: Instant,
}

type Heard = crate::remote::wire::Heard;

impl Pair {
    fn new() -> Pair {
        Pair::start(|_| {}).0
    }

    /// Links the two, `first` done on the host as the session opens; with what the near side's
    /// end receives as datagrams.
    fn start(first: impl FnOnce(&mut Studio)) -> (Pair, Heard) {
        let (h, n) = wire::pair(ONE_WAY);
        let heard = n.heard();
        let now = Instant::now();
        let mut host = Studio::sample();
        let mut near = Studio::sample();
        let id = crate::remote::view::stage::sample_id(0);
        host.host_linked(vec![Box::new(h)], now);
        near.remote.view = Some(crate::remote::LinkView {
            host: id,
            state: crate::remote::LinkState::Ready,
            retry_at: None,
            route: None,
            dropped: 0,
            rtt: None,
            silent_since: None,
        });
        near.near_linked(Box::new(n), id);
        let mut pair = Pair { host, near, now };
        first(&mut pair.host);
        // The song open on the host is used as it is.
        pair.near.remote.ask(ToHost::Resend).unwrap();
        pair.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
        (pair, heard)
    }

    fn step(&mut self) {
        self.now += crate::remote::STEP;
        self.host.remote_step(self.now, false);
        self.near.remote_step(self.now, false);
    }

    /// Steps until `done`, for at most a minute on the test's clock.
    fn until(&mut self, mut done: impl FnMut(&mut Pair) -> bool) {
        for _ in 0..6_000 {
            if done(self) {
                return;
            }
            self.step();
        }
        panic!("not done in a minute of steps");
    }

    /// Steps until `done` where something runs in its own time (peaks being made, the host's
    /// player): each step waits a millisecond, for at most a minute.
    fn until_real(&mut self, mut done: impl FnMut(&mut Pair) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if done(self) {
                return;
            }
            self.step();
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("not done in a minute");
    }

    fn steps(&mut self, n: usize) {
        for _ in 0..n {
            self.step();
        }
    }

    fn near_sends(&mut self, ask: &ToHost) {
        let now = self.now;
        let link = self.near.remote.near.as_mut().unwrap();
        link.wire.send(Frame::Op(proto::encode(ask)), now);
    }

    fn host_sends(&mut self, frame: Frame) {
        let now = self.now;
        let link = self.host.remote.host.as_mut().unwrap();
        link.wire.send(frame, now);
    }

    /// The near side's list as it reads it now (asking when it is old).
    fn query(&mut self, name: &str, args: Value) -> Answer {
        self.near
            .far_query(name, &args)
            .expect("the song is the host's")
    }

    /// Steps until the list has an answer, which it gives.
    fn answered(&mut self, name: &str, args: Value) -> Answer {
        let mut got = Answer::Waiting;
        self.until(|p| {
            got = p.query(name, args.clone());
            got != Answer::Waiting
        });
        got
    }
}

/// The audio clip of the near side's song on the track named `track`: its id and file.
fn audio_clip(s: &Studio, track: &str) -> (ClipId, String) {
    let p = s.project();
    let t = p.tracks.values().find(|t| t.name == track).unwrap();
    t.clips
        .iter()
        .find_map(|c| match &c.body {
            ClipBody::Audio { file, .. } => Some((c.id, file.clone())),
            _ => None,
        })
        .unwrap()
}

fn is_ready(l: Option<Look>) -> bool {
    matches!(l, Some(Look::Ready(_)))
}

fn is_missing(l: Option<Look>) -> bool {
    matches!(l, Some(Look::Missing))
}

fn is_making(l: Option<Look>) -> bool {
    matches!(l, Some(Look::Making))
}

#[test]
fn a_clip_s_peaks_come_by_its_id_once_and_are_drawn_as_this_pc_s_are() {
    let folder = tempfile::tempdir().unwrap();
    let wav = folder.path().join("take.wav");
    xirius_session::export::write_wav(&wav, &[0.5; 9_600], &[0.25; 9_600], 48_000, 16).unwrap();
    let file = wav.to_string_lossy().into_owned();
    let (mut p, _) = Pair::start(|host| {
        let t = host
            .song
            .run("track.add.audio", json!({"name": "Take"}))
            .unwrap()["id"]
            .clone();
        host.song
            .run(
                "clip.add.audio",
                json!({"track": t, "at": 0, "length": 1_920, "file": file}),
            )
            .unwrap();
    });
    p.until(|p| p.near.project().tracks.values().any(|t| t.name == "Take"));
    let (clip, shown) = audio_clip(&p.near, "Take");
    // Drawn as being made until they come, as this PC's own peaks are.
    assert!(is_making(p.near.far_peaks(clip, &shown)));
    assert!(is_making(p.near.far_peaks(clip, &shown)));
    p.until_real(|p| is_ready(p.near.far_peaks(clip, &shown)));
    let Some(Look::Ready(peaks)) = p.near.far_peaks(clip, &shown) else {
        unreachable!()
    };
    assert_eq!((peaks.rate, peaks.frames), (48_000, 9_600));
    assert!(peaks.levels[0].iter().all(|pk| pk.max > 0));
    // Drawn many times, asked for once.
    p.steps(50);
    for _ in 0..10 {
        assert!(is_ready(p.near.far_peaks(clip, &shown)));
        p.step();
    }
    assert_eq!(p.near.remote.far.peaks_asked(), 1);
    assert_eq!(p.host.remote.served.making(), 0, "nothing left being made");
}

#[test]
fn a_clip_the_host_has_not_or_peaks_that_come_broken_are_drawn_missing() {
    let mut p = Pair::new();
    // No such clip on the host.
    let unknown = ClipId(987_654);
    assert!(is_making(p.near.far_peaks(unknown, "none.wav")));
    p.until(|p| is_missing(p.near.far_peaks(unknown, "none.wav")));
    // A clip that is not a sound.
    let midi = p
        .host
        .project()
        .tracks
        .values()
        .flat_map(|t| &t.clips)
        .find(|c| !matches!(c.body, ClipBody::Audio { .. }))
        .map(|c| c.id)
        .expect("a clip of notes in the sample song");
    assert!(is_making(p.near.far_peaks(midi, "notes")));
    p.until(|p| is_missing(p.near.far_peaks(midi, "notes")));
    // Broken peaks for a clip asked for: missing, no panic.
    let lost = ClipId(424_242);
    p.near.far_peaks(lost, "b.wav");
    p.step();
    p.near
        .far_peaks_came(&lost.to_string(), b"XPK1\x01\x00broken");
    assert!(is_missing(p.near.far_peaks(lost, "b.wav")));
    // Peaks nobody asked for are not kept.
    let good = Peaks::from_samples(48_000, &[0.1; 1_024], &[0.1; 1_024]).to_bytes();
    let unasked = ClipId(515_151);
    p.near.far_peaks_came(&unasked.to_string(), &good);
    p.near.far_peaks_came("not a clip", &good);
    assert!(is_making(p.near.far_peaks(unasked, "c.wav")));
    // Peaks of no rate are not drawn.
    let flat = ClipId(616_161);
    p.near.far_peaks(flat, "d.wav");
    p.step();
    let mut none = Peaks::from_samples(48_000, &[0.1; 1_024], &[0.1; 1_024]);
    none.rate = 0;
    p.near.far_peaks_came(&flat.to_string(), &none.to_bytes());
    assert!(is_missing(p.near.far_peaks(flat, "d.wav")));
}

#[test]
fn too_many_clips_and_ids_that_are_not_ids_are_refused_without_a_panic() {
    let mut p = Pair::new();
    let before = p.host.project().content_hash();
    let mut clips = vec![
        "x".repeat(10_000),
        "clp_".into(),
        "clp_99999999999999999999999999".into(),
        "../../etc/passwd".into(),
        String::new(),
    ];
    clips.extend((0..500).map(|i| format!("clp_{i}")));
    p.near_sends(&ToHost::More(Ask::Peaks { clips }));
    p.near_sends(&ToHost::Peaks {
        clip: "C:/Users/someone/take.wav".into(),
    });
    p.steps(100);
    assert!(p.host.remote.served.making() <= PEAKS_AT_ONCE);
    assert!(p.host.remote.host.is_some(), "still linked");
    assert_eq!(p.host.project().content_hash(), before);
}

/// The meters sent while the host plays: whole, small enough for a relay, in the song's order,
/// with the master; none once it stopped.
#[test]
fn the_host_s_meters_reach_the_near_side_while_it_plays_and_stop_with_it() {
    use xirius_session::output::OutputMode;
    let (mut p, heard) = Pair::start(|_| {});
    p.near.transport.mode = OutputMode::Silent { paced: true };
    p.near.toggle_play();
    let meters = |heard: &Heard| -> Vec<(usize, Meters)> {
        heard
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d[0] == Datagram::Meters as u8)
            .map(|d| (d.len(), Meters::decode(&d[1..]).expect("whole meters")))
            .collect()
    };
    // The first ones may go before the engine measured anything (a loaded PC starts late).
    let master = |got: &[(usize, Meters)]| {
        got.iter()
            .any(|(_, m)| m.strips.iter().any(|(id, _)| *id == MASTER))
    };
    p.until_real(|_| {
        let got = meters(&heard);
        got.len() > 20 && master(&got)
    });
    let got = meters(&heard);
    assert!(got.iter().all(|(len, _)| *len <= METERS_MAX));
    assert!(got.iter().all(|(_, m)| m.playing));
    assert!(got.windows(2).all(|w| w[0].1.at <= w[1].1.at), "in order");
    assert!(master(&got), "the master");
    // About 25 a second on the link's clock, not one a step.
    let before = got.len();
    let steps = 100;
    p.steps(steps);
    let took = crate::remote::STEP * steps as u32;
    let came = meters(&heard).len() - before;
    let most = (took.as_millis() / super::host::METERS_EVERY.as_millis()) as usize + 3;
    assert!(
        (1..=most).contains(&came),
        "{came} meters in {took:?} (at most {most})"
    );
    p.near.toggle_play();
    p.until_real(|p| !p.host.transport.playing);
    p.steps(10);
    let after = meters(&heard).len();
    p.steps(50);
    assert_eq!(meters(&heard).len(), after, "none while the song is still");
}

#[test]
fn a_meter_shows_when_its_moment_is_heard_and_falls_when_the_song_stops() {
    let mut p = Pair::new();
    let kind = Datagram::Meters as u8;
    p.near.transport.playing = true;
    p.near.playhead = 0;
    let sent = super::reading_bytes(&xirius_engine::mixer::MeterReading {
        peak: [0.9, 0.6],
        rms: [0.3, 0.2],
    });
    let loud = Meters {
        at: 960,
        playing: true,
        strips: vec![(MASTER, sent), (7, [100, 0, 90, 0])],
    };
    // When they came, on the clock the screen reads them by (not the test's steps).
    let now = Instant::now();
    p.near.far_meters(&loud.encode(kind)[0][1..], now);
    assert!(
        p.near.remote_levels(BTreeMap::new()).is_empty(),
        "not yet: the sound of that moment is not heard"
    );
    p.near.playhead = 960;
    let shown = p.near.remote_levels(BTreeMap::new());
    let master = shown[&Strip::Master];
    // The same points of the meters' scale as the host's.
    assert_eq!(super::reading_bytes(&master), sent);
    assert!(master.peak[0] > master.peak[1] && master.peak[1] > master.rms[0]);
    assert!(master.rms[0] > 0.0);
    // Over full scale stays over (the clip light); silence stays silent.
    assert_eq!(super::level_byte(1.5), xirius_remote::more::OVER);
    assert!(super::byte_level(xirius_remote::more::OVER) > 1.0);
    assert!(super::byte_level(super::level_byte(1.0)) <= 1.0);
    assert_eq!(super::byte_level(super::level_byte(0.0)), 0.0);
    assert_eq!(super::level_byte(f32::NAN), 0);
    assert_eq!(
        shown[&Strip::Track(xirius_core::id::TrackId(7))].peak[1],
        0.0
    );
    // A song of many tracks comes in parts; each part is shown.
    let many = Meters {
        at: 1_000,
        playing: true,
        strips: (1..=400).map(|i| (i, [120, 120, 100, 100])).collect(),
    };
    let parts = many.encode(kind);
    assert!(parts.len() >= 3);
    for d in &parts {
        p.near.far_meters(&d[1..], now);
    }
    p.near.playhead = 1_000;
    assert_eq!(p.near.remote_levels(BTreeMap::new()).len(), 400);
    // Broken or stopped ones are not kept.
    p.near.far_meters(b"", now);
    p.near.far_meters(&[1, 2, 3], now);
    p.near.far_meters(&vec![0; 5_000], now);
    let still = Meters {
        playing: false,
        ..loud.clone()
    };
    p.near.far_meters(&still.encode(kind)[0][1..], now);
    assert_eq!(p.near.remote.far.meters_waiting(), 0);
    // Stopped: what waits is dropped and the meters fall.
    p.near.far_meters(&loud.encode(kind)[0][1..], now);
    p.near.transport.playing = false;
    assert!(p.near.remote_levels(BTreeMap::new()).is_empty());
    assert_eq!(p.near.remote.far.meters_waiting(), 0);
}

#[test]
fn a_list_read_again_behind_its_answer_shows_no_loading_line() {
    let mut p = Pair::new();
    let clock = |p: &Pair| crate::wait::script_time(Some(p.now));
    clock(&p);
    assert_eq!(p.query("version.list", Value::Null), Answer::Waiting);
    assert!(crate::wait::view().line, "the first ask shows the line");
    p.until(|p| {
        clock(p);
        p.query("version.list", Value::Null) != Answer::Waiting
    });
    assert!(!crate::wait::view().line);
    // Old: asked again while the last answer shows, with no line.
    p.now += Duration::from_secs(3);
    clock(&p);
    assert!(matches!(
        p.query("version.list", Value::Null),
        Answer::Ready(_)
    ));
    assert_eq!(p.near.remote.far.lists_asked(), 1, "asked again");
    assert!(!crate::wait::view().line, "read again behind the answer");
    p.until(|p| {
        clock(p);
        p.near.remote.far.lists_asked() == 0
    });
    assert!(!crate::wait::view().line);
    crate::wait::script_time(None);
}

#[test]
fn the_history_the_versions_and_the_presets_come_from_the_host_without_its_paths() {
    use crate::popup::PopupKind;
    use crate::studio::Rect;
    let mut p = Pair::new();
    p.host.song.run("marker.add", json!({"at": 960})).unwrap();
    p.host.song.run("marker.add", json!({"at": 1_920})).unwrap();
    p.until(|p| p.near.project().markers.len() == p.host.project().markers.len());
    // Asked without waiting: nothing yet.
    assert_eq!(p.query("history.list", Value::Null), Answer::Waiting);
    let Answer::Ready(history) = p.answered("history.list", Value::Null) else {
        panic!("refused")
    };
    let host_rows = p.host.song.history();
    assert_eq!(history["rows"].as_array().unwrap().len(), host_rows.len());
    // The popover shows the host's rows once they come.
    p.near
        .open_popup(PopupKind::History, Rect::new(0.0, 0.0, 10.0, 10.0));
    p.until(|p| {
        p.near.refresh_popup();
        p.near
            .popup
            .as_ref()
            .is_some_and(|x| x.history.len() == host_rows.len())
    });
    let labels: Vec<_> = p
        .near
        .popup
        .as_ref()
        .unwrap()
        .history
        .iter()
        .map(|h| h.label.clone())
        .collect();
    let host_labels: Vec<_> = host_rows.iter().map(|h| h.label.clone()).collect();
    assert_eq!(labels, host_labels);
    // The versions.
    let Answer::Ready(versions) = p.answered("version.list", Value::Null) else {
        panic!("refused")
    };
    assert_eq!(
        versions["versions"].as_array().unwrap().len(),
        p.host.song.versions().len()
    );
    // The presets: by name, no folder of the host.
    let Answer::Ready(presets) = p.answered("preset.list", json!({"values": true})) else {
        panic!("refused")
    };
    assert!(presets.get("dir").is_none());
    for row in presets["presets"].as_array().into_iter().flatten() {
        if let Some(file) = row.get("file") {
            assert_eq!(file, &row["name"]);
        }
    }
    let text = presets.to_string();
    for part in [std::env::temp_dir(), dirs_home()] {
        let part = part.to_string_lossy().replace('\\', "/");
        assert!(!text.replace("\\\\", "/").contains(&part), "{part} sent");
    }
}

fn dirs_home() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(Into::into)
        .unwrap_or_else(|| "/nonexistent-home".into())
}

#[test]
fn a_list_the_host_may_not_answer_says_why_and_a_stray_answer_is_dropped() {
    let mut p = Pair::new();
    let before = p.host.project().content_hash();
    let refused = [
        ("project.save", json!({})),
        ("app.quit", json!({})),
        ("preset.list", json!({"query": "x".repeat(8_000)})),
        ("preset.list", json!({"path": "C:/"})),
    ];
    for (name, args) in refused {
        let Answer::Failed(why) = p.answered(name, args) else {
            panic!("{name} answered")
        };
        assert!(!why.is_empty());
        assert!(p.near.error.is_some(), "the reason shows");
        p.near.error = None;
    }
    assert_eq!(p.host.project().content_hash(), before);
    // An answer to nothing asked, and a list's answer twice: nothing changes, no panic.
    for id in [0, 999_999, u64::MAX] {
        let told = ToNear::More(Told::Answer {
            id,
            result: Ok(json!({"rows": "not rows"})),
        });
        p.host_sends(Frame::Op(proto::encode(&told)));
    }
    p.steps(20);
    assert!(p.near.error.is_none());
    // A popover reading a broken answer shows nothing rather than failing.
    let told = ToNear::More(Told::Plugins {
        plugins: vec![xirius_remote::more::Plugin {
            name: "Odd".into(),
            vendor: "".into(),
            kind: "neither".into(),
            id: "no-colon".into(),
        }],
    });
    p.host_sends(Frame::Op(proto::encode(&told)));
    p.until(|p| p.near.remote.far.plugins().is_some());
    p.steps(20);
    assert!(
        p.near.remote.far.plugins().unwrap().entries.is_empty(),
        "a plugin that is not one is not listed"
    );
}

#[test]
fn a_broken_ask_or_answer_closes_the_link_without_a_panic() {
    let mut p = Pair::new();
    let before = p.host.project().content_hash();
    p.host_sends(Frame::Op(
        b"{\"t\":\"more\",\"m\":\"answer\",\"id\":\"x\"}".to_vec(),
    ));
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed));
    let mut p2 = Pair::new();
    let now = p2.now;
    p2.near.remote.near.as_mut().unwrap().wire.send(
        Frame::Op(
            b"{\"t\":\"more\",\"m\":\"query\",\"id\":1,\"name\":\"preset.list\",\"args\":[]}"
                .to_vec(),
        ),
        now,
    );
    p2.until(|p| p.host.remote.host.is_none());
    assert_eq!(p.host.project().content_hash(), before);
}

fn far_plugins(path: &std::path::Path) -> Catalog {
    let entry = |uid: &str, name: &str, kind| Entry {
        uid: uid.into(),
        name: name.into(),
        vendor: "Acme".into(),
        kind,
        format: "vst3".into(),
        category: "Dynamics".into(),
        version: "1.2.3".into(),
        path: path.join(format!("{name}.vst3")),
        ara: false,
        requires_process_main: false,
    };
    Catalog {
        entries: vec![
            entry("C0FFEE", "Far Comp", PluginKind::Effect),
            entry("BEEF01", "Far Synth", PluginKind::Instrument),
        ],
        failures: Vec::new(),
    }
}

#[test]
fn the_browser_shows_the_host_s_plugins_without_paths_and_none_of_this_pc_s_files() {
    let folder = tempfile::tempdir().unwrap();
    let catalog = far_plugins(folder.path());
    let (mut p, _) = Pair::start(|host| host.use_plugins(catalog));
    p.until(|p| p.near.remote.far.plugins().is_some());
    let shown = p.near.mixer.catalog.clone().unwrap();
    let mut names: Vec<_> = shown.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Far Comp", "Far Synth"]);
    for e in &shown.entries {
        assert_eq!(e.path, std::path::PathBuf::new(), "no path of the host");
        assert!(e.version.is_empty());
        assert_eq!((e.vendor.as_str(), e.format.as_str()), ("Acme", "vst3"));
    }
    assert!(p.near.browser.far);
    // The effects tab lists the host's plugin.
    p.near.browser.open = true;
    p.near.browser.tab = crate::browser::RailTab::Effects;
    p.near.browser.effect_view = crate::browser::View::Name;
    let listed =
        p.near.browser.rows().iter().any(
            |r| matches!(r, crate::browser::BRow::Item { item, .. } if item.name == "Far Comp"),
        );
    assert!(listed, "the host's plugin in the browser");
    // This PC's files cannot go to the host: the list says so.
    let files = p.near.browser.file_rows();
    assert!(matches!(files.as_slice(), [crate::browser::BRow::Note(n)] if *n == NO_FILES));
    // The song back on this PC: its own plugins and files again.
    p.near.song = Studio::sample().song;
    p.near.far_settle();
    assert!(!p.near.browser.far);
    assert!(
        p.near
            .mixer
            .catalog
            .as_ref()
            .is_none_or(|c| !Arc::ptr_eq(c, &shown))
    );
}

use std::sync::Arc;

#[test]
fn the_host_adds_only_a_plugin_it_has() {
    let folder = tempfile::tempdir().unwrap();
    let catalog = far_plugins(folder.path());
    let (mut p, _) = Pair::start(|host| host.use_plugins(catalog));
    let track = p.host.project().tracks.keys().nth(1).unwrap().to_string();
    let args = |format: &str, uid: &str| {
        json!({"track": track, "format": format, "uid": uid, "name": "x"})
            .as_object()
            .unwrap()
            .clone()
    };
    for name in ["plugin.add", "plugin.replace", "track.add.with-effect"] {
        assert!(
            p.host
                .served_plugin_check(name, &args("vst3", "C0FFEE"))
                .is_ok()
        );
        assert!(
            p.host
                .served_plugin_check(name, &args("", "c0ffee"))
                .is_ok()
        );
        assert!(
            p.host
                .served_plugin_check(name, &args("vst3", "DEADBEEF"))
                .is_err()
        );
        assert!(
            p.host
                .served_plugin_check(name, &args("clap", "C0FFEE"))
                .is_err()
        );
        assert!(
            p.host
                .served_plugin_check(name, &args("builtin", "compressor"))
                .is_ok()
        );
    }
    // Other commands, and a plugin named by its name only, are the session's to check.
    assert!(
        p.host
            .served_plugin_check("marker.add", &args("vst3", "DEADBEEF"))
            .is_ok()
    );
    // Over the link: the host's song does not take a plugin it has not.
    let before = p.host.project().content_hash();
    let song_mark = p.host.remote.song_mark.0;
    p.near_sends(&ToHost::Run {
        copy: 1,
        song_mark,
        seq: 1_000,
        seen: 0,
        name: "plugin.add".into(),
        args: args("vst3", "DEADBEEF"),
    });
    p.steps(50);
    assert_eq!(p.host.project().content_hash(), before);
    assert!(p.host.remote.host.is_some(), "still linked");
}

#[test]
fn with_remote_control_off_nothing_of_this_is_made_or_changed() {
    let mut s = Studio::sample();
    let clip = ClipId(1);
    assert!(s.far_peaks(clip, "a.wav").is_none());
    assert!(s.far_query("preset.list", &Value::Null).is_none());
    assert!(s.far_popup_lists().is_none());
    let mut levels = BTreeMap::new();
    levels.insert(Strip::Master, xirius_engine::mixer::MeterReading::default());
    assert_eq!(s.remote_levels(levels.clone()), levels);
    let browser = s.browser.clone();
    s.far_settle();
    assert_eq!(s.browser, browser);
    assert!(!s.browser.far);
    assert_eq!(s.remote.far.peaks_asked(), 0);
    assert_eq!(s.remote.far.meters_waiting(), 0);
    assert!(s.remote.far.plugins().is_none());
}

/// Files of this PC dragged from another app onto the host's song: no place shows for them,
/// and the drop is refused, saying why. Nothing of them reaches the host.
#[test]
fn a_file_of_this_pc_dropped_on_the_host_s_song_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    crate::import_shots::make_place(folder.path());
    let mid = folder.path().join("a.mid");
    std::fs::write(&mid, b"MThd").unwrap();
    let files = [
        folder.path().join("Drums/kick_01.wav"),
        mid,
        folder.path().join("b.dawproject"),
    ];
    let mut p = Pair::new();
    let g = p.near.geometry(1440.0, 860.0);
    let before = p.host.project().content_hash();
    let (x, y) = (g.size.0 / 2.0, g.size.1 / 3.0);
    for file in files {
        p.near.toast = None;
        p.near.error = None;
        p.near
            .files_moved(&g, x, y, std::slice::from_ref(&file), false);
        assert!(
            p.near.arrange.clip_drop.paths.is_empty(),
            "{file:?}: no place shows"
        );
        p.near
            .files_landed(&g, x, y, std::slice::from_ref(&file), false);
        assert!(
            p.near.saving.is_none() && p.near.opening.is_none(),
            "{file:?}"
        );
        let said = p.near.toast.as_ref().map(|t| t.text.clone());
        assert_eq!(said.as_deref(), Some(NO_FILES), "{file:?}");
        p.steps(50);
        assert!(p.near.song.shadow().is_some());
        assert_eq!(p.host.project().content_hash(), before, "{file:?}");
    }
}
