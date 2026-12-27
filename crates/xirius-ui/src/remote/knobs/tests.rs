//! The list of an external plugin's knobs between a host and the device operating it, linked in
//! memory with 100 ms each way: what the host tells and what is kept of it, what the host takes
//! and refuses, and the test plugins (VST3 and CLAP) read and turned through their own process.

use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::id::{PluginId, TrackId};
use xirius_plugins::Catalog;
use xirius_remote::knobs::{self as k, Ask, Knob, Told, WATCH_MAX};
use xirius_remote::more;
use xirius_remote::proto::{self, ToHost, ToNear};
use xirius_session::output::OutputMode;

use super::{Kind, Phase, shown};
use crate::remote::wire::{self, Frame};
use crate::settings::FieldId;
use crate::settings::field::Field;
use crate::song::Song;
use crate::studio::{Geometry, Studio};
use crate::tools::Mods;

/// Each way, as the request asks for.
const ONE_WAY: Duration = Duration::from_millis(100);

struct Pair {
    host: Studio,
    near: Studio,
    now: Instant,
}

impl Pair {
    /// Links `host` to a device that operates the song open on it.
    fn start(host: Studio) -> Pair {
        let (h, n) = wire::pair(ONE_WAY);
        let now = Instant::now();
        let mut host = host;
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
        pair.near.remote.ask(ToHost::Resend).unwrap();
        pair.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
        pair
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

    /// Steps until `done` where a plugin's process answers in its own time: each step waits a
    /// millisecond, for at most a minute.
    fn until_real(&mut self, what: &str, mut done: impl FnMut(&mut Pair) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if done(self) {
                return;
            }
            self.step();
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "not done in a minute: {what} (here: {:?}, host: {:?})",
            self.near.error, self.host.error
        );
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

    fn host_tells(&mut self, told: Told) {
        let now = self.now;
        let frame = Frame::Op(proto::encode(&ToNear::More(more::Told::Knobs(told))));
        let link = self.host.remote.host.as_mut().unwrap();
        link.wire.send(frame, now);
    }

    fn panel(&self) -> &super::Panel {
        self.near
            .remote
            .far
            .knobs
            .as_ref()
            .expect("the list is open")
    }

    fn row(&self, id: u32) -> &super::Row {
        self.panel().row(id).expect("the knob is listed")
    }

    /// The value the host's song keeps for knob `key` of `plugin`.
    fn host_kept(&self, plugin: PluginId, key: &str) -> Option<f64> {
        plugin_of(&self.host, plugin).params.get(key).copied()
    }
}

fn plugin_of(s: &Studio, id: PluginId) -> xirius_core::model::Plugin {
    s.project()
        .tracks
        .values()
        .flat_map(|t| &t.inserts)
        .find(|x| x.id == id)
        .cloned()
        .expect("the song has the plugin")
}

/// A track with `name`, and a plugin of `format` and `uid` on it.
fn add_plugin(s: &mut Studio, name: &str, format: &str, uid: &str) -> (TrackId, PluginId) {
    let t = s
        .song
        .run("track.add.audio", json!({"name": format!("{name} track")}))
        .unwrap()["id"]
        .clone();
    s.song
        .run(
            "plugin.add",
            json!({"track": t, "name": name, "kind": "effect", "format": format, "uid": uid}),
        )
        .unwrap();
    let p = s.project();
    let t: TrackId = t.as_str().unwrap().parse().unwrap();
    let id = p.tracks[&t].inserts.last().unwrap().id;
    (t, id)
}

fn geometry(s: &Studio) -> Geometry {
    s.geometry(
        1280.0,
        800.0 - xirius_design::Layout::TOP_BAR_H - xirius_design::Layout::BOTTOM_BAR_H,
    )
}

fn knob(id: u32, name: &str, unit: &str, steps: u32, list: bool) -> Knob {
    Knob {
        id,
        name: name.into(),
        unit: unit.into(),
        steps,
        list,
        default: 0.5,
        read_only: false,
    }
}

/// A host whose song has an external plugin it has not (its list of plugins is empty) and a
/// built-in one, linked to the device operating it.
fn far_pair() -> (Pair, TrackId, PluginId, PluginId) {
    let mut host = Studio::sample();
    host.use_plugins(Catalog::default());
    let (t, far) = add_plugin(&mut host, "Far Comp", "vst3", "C0FFEE");
    host.song
        .run(
            "plugin.add",
            json!({"track": t.to_string(), "name": "eq", "kind": "effect", "format": "builtin", "uid": "eq"}),
        )
        .unwrap();
    let eq = host.project().tracks[&t].inserts.last().unwrap().id;
    let mut p = Pair::start(host);
    p.until(|p| p.near.project().tracks.contains_key(&t));
    (p, t, far, eq)
}

#[test]
fn with_remote_control_off_no_list_opens_and_nothing_changes() {
    let mut s = Studio::sample();
    s.use_plugins(Catalog::default());
    let (t, id) = add_plugin(&mut s, "Far Comp", "vst3", "C0FFEE");
    let before = s.project().content_hash();
    let g = geometry(&s);
    assert!(!s.far_knobs_open(t, id));
    assert!(s.remote.far.knobs.is_none());
    assert!(s.remote.far.knobs_asks.is_empty());
    assert_eq!(s.knobs_hit(&g, 640.0, 300.0), None);
    assert!(!s.knobs_down(&g, 640.0, 300.0, 1, Mods::default()));
    assert!(!s.knobs_moved(&g, 640.0, 300.0, Mods::default()));
    assert!(!s.knobs_up());
    assert!(!s.knobs_wheel(&g, 640.0, 300.0, 1.0));
    assert!(!s.knobs_key("down", Mods::default()));
    assert!(s.knobs_field().is_none());
    assert!(super::view::marks(&s, &g).is_empty());
    let mut out = Vec::new();
    s.far_knobs_send(&mut out, Instant::now());
    assert!(out.is_empty());
    s.far_knobs_told(Told::Loading {
        plugin: id.to_string(),
    });
    assert!(s.remote.far.knobs.is_none());
    assert_eq!(s.project().content_hash(), before);
}

#[test]
fn a_plugin_the_host_has_not_says_why_and_a_built_in_one_opens_its_own_window() {
    let (mut p, t, far, eq) = far_pair();
    // The built-in effect's own window shows here, as it always did.
    assert!(!p.near.far_knobs_open(t, eq));
    assert!(p.near.open_plugin_from(t, eq, 0));
    assert!(p.near.instruments.is_open(eq));
    assert!(p.near.remote.far.knobs.is_none());
    // The external one: its list, loading until the host says why it cannot be shown.
    assert!(p.near.open_plugin_from(t, far, 0));
    assert!(p.panel().loading());
    assert!(p.near.mixer.editors.is_empty(), "no window of this PC");
    p.until(|p| matches!(p.panel().phase, Phase::Cannot(_)));
    let Phase::Cannot(why) = &p.panel().phase else {
        unreachable!()
    };
    assert_eq!(
        why,
        "Far Comp がこの PC に見つからないため、つまみの一覧を出せません"
    );
    assert!(p.host.remote.served.knobs.listed().is_none());
    // A list asked for a plugin the song has not, or a built-in one, is not read either.
    for plugin in [
        "123456789".to_string(),
        "not an id".to_string(),
        "9".repeat(10_000),
        eq.to_string(),
    ] {
        p.near_sends(&ToHost::More(more::Ask::Knobs(Ask::List { plugin })));
        p.steps(30);
        assert!(p.host.remote.served.knobs.listed().is_none());
        assert!(p.host.remote.host.is_some(), "still linked");
    }
    // The list shut, the host is told.
    p.near.far_knobs_close();
    assert!(p.near.remote.far.knobs.is_none());
    p.steps(30);
}

#[test]
fn the_list_comes_in_parts_is_searched_and_only_the_rows_that_show_are_watched() {
    let (mut p, t, far, _) = far_pair();
    assert!(p.near.far_knobs_open(t, far));
    p.until(|p| matches!(p.panel().phase, Phase::Cannot(_)));
    let plugin = far.to_string();
    // A plugin of thousands of knobs, as the host sends its list.
    let knobs: Vec<Knob> = (0..3_000)
        .map(|n| knob(n, &format!("Knob {n}"), "dB", 0, false))
        .collect();
    let parts = k::parts(&plugin, &knobs);
    assert!(parts.len() > 1);
    // Something about another plugin, or a broken part, is not kept.
    p.host_tells(Told::List {
        plugin: "1".into(),
        part: 0,
        parts: 1,
        knobs: vec![knob(1, "Other", "", 0, false)],
    });
    p.host_tells(Told::List {
        plugin: plugin.clone(),
        part: 3,
        parts: 2,
        knobs: vec![knob(1, "Broken", "", 0, false)],
    });
    for part in parts {
        p.host_tells(part);
    }
    p.until(|p| p.panel().phase == Phase::Ready);
    assert_eq!(p.panel().rows.len(), 3_000);
    assert!(
        p.panel()
            .rows
            .iter()
            .all(|r| r.knob.name.starts_with("Knob "))
    );
    // Only the rows that show (and a few past them) are watched.
    p.near.remote.far.knobs.as_ref().unwrap().shown.set((0, 20));
    p.steps(2);
    assert_eq!(p.panel().watched, (0..24).collect::<Vec<u32>>());
    // A search finds by every word, in any case; the watched rows follow it.
    p.near.remote.far.knobs.as_mut().unwrap().search =
        Field::new(FieldId::Search, "knob 299".into());
    p.steps(2);
    let found: Vec<u32> = p
        .panel()
        .hits
        .iter()
        .map(|i| p.panel().rows[*i].knob.id)
        .collect();
    assert_eq!(found.len(), 13, "Knob 299, 1299, 2299 and 2990..2999");
    assert_eq!(p.panel().watched, found);
    // Values: kept between 0 and 1, the plugin's text with its unit, nothing else kept.
    p.host_tells(Told::Values {
        plugin: plugin.clone(),
        values: vec![
            k::Value {
                id: 299,
                value: 0.25,
                text: Some("-6.0".into()),
            },
            k::Value {
                id: 2990,
                value: 7.0,
                text: None,
            },
            k::Value {
                id: 99_999,
                value: 0.5,
                text: None,
            },
        ],
    });
    p.host_tells(Told::Values {
        plugin: "1".into(),
        values: vec![k::Value {
            id: 2992,
            value: 0.75,
            text: None,
        }],
    });
    p.until(|p| p.row(299).value.is_some());
    p.steps(10);
    // JSON has no NaN; a value that is not a number is not kept however it comes.
    p.near.far_knobs_told(Told::Values {
        plugin: plugin.clone(),
        values: vec![k::Value {
            id: 2991,
            value: f64::NAN,
            text: Some("nan".into()),
        }],
    });
    let row = p.row(299);
    assert_eq!(shown(&row.knob, 0.25, row.text.as_deref()), "-6.0 dB");
    assert_eq!(p.row(2990).value, Some(1.0));
    assert_eq!(p.row(2991).value, None, "a value that is not a number");
    assert_eq!(p.row(2992).value, None, "another plugin's value");
    assert!(p.panel().row(99_999).is_none());
}

/// A request from outside while a person types in the list, in its search or in a value
/// (PRJ-031): a change is refused, a look is answered, and what is typed, the letters not yet
/// made too, stays as it was.
#[test]
fn a_request_from_outside_keeps_what_is_half_typed_in_the_list() {
    use crate::interaction::ImeTarget;
    let (mut p, t, far, _) = far_pair();
    assert!(p.near.far_knobs_open(t, far));
    p.host_tells(Told::List {
        plugin: far.to_string(),
        part: 0,
        parts: 1,
        knobs: vec![knob(1, "Gain", "dB", 0, false)],
    });
    p.until(|p| p.panel().phase == Phase::Ready);
    for value in [false, true] {
        if value {
            p.near.knobs_type(1);
        } else {
            p.near.remote.far.knobs.as_mut().unwrap().focus = super::Focus::Search;
        }
        assert_eq!(p.near.ime_target(), Some(ImeTarget::Remote));
        p.near.ime_replace(None, "12", false);
        p.near.ime_replace(None, "未確定", true);
        let before = p.near.ime_field().cloned().unwrap();
        assert_eq!(before.marked, "未確定");
        p.near.bind_window_io();
        crate::review_io_tests::held(&mut p.near);
        assert_eq!(p.near.ime_field().cloned().unwrap(), before);
        assert_eq!(
            p.panel().focus,
            if value {
                super::Focus::Value(1)
            } else {
                super::Focus::Search
            }
        );
    }
    // Once the keys left the field, nothing of the list holds a request back.
    p.near.remote.far.knobs.as_mut().unwrap().focus = super::Focus::None;
    assert!(!p.near.human_interaction_active());
}

#[test]
fn switches_choices_and_steps_move_as_their_knobs_do() {
    let (mut p, t, far, _) = far_pair();
    assert!(p.near.far_knobs_open(t, far));
    p.until(|p| matches!(p.panel().phase, Phase::Cannot(_)));
    let plugin = far.to_string();
    p.host_tells(Told::List {
        plugin: plugin.clone(),
        part: 0,
        parts: 1,
        knobs: vec![
            knob(1, "Cutoff", "Hz", 0, false),
            knob(2, "Bypass", "", 1, false),
            knob(3, "Mode", "", 2, true),
            knob(4, "Voices", "", 15, false),
            knob(5, "Table", "", 999, true),
        ],
    });
    p.until(|p| p.panel().phase == Phase::Ready);
    let kinds: Vec<Kind> = (1..=5).map(|id| p.row(id).kind()).collect();
    assert_eq!(
        kinds,
        [
            Kind::Glide,
            Kind::Switch,
            Kind::Choice,
            Kind::Steps,
            Kind::Steps
        ]
    );
    // The names of the choices come once asked; a wrong count is not kept.
    p.host_tells(Told::Choices {
        plugin: plugin.clone(),
        id: 3,
        names: vec!["Low Pass".into(), "Band Pass".into()],
    });
    p.host_tells(Told::Choices {
        plugin: plugin.clone(),
        id: 3,
        names: vec!["Low Pass".into(), "Band Pass".into(), "High Pass".into()],
    });
    p.until(|p| p.panel().choices.contains_key(&3));
    assert_eq!(p.panel().choices[&3][2], "High Pass");
    // A number typed for a knob the plugin cannot read: as the list writes it.
    let voices = p.row(4).knob.clone();
    assert_eq!(super::typed(&voices, "7"), Some(7.0 / 15.0));
    assert_eq!(super::typed(&voices, "NaN"), None);
    assert_eq!(super::typed(&voices, "99"), Some(1.0));
    assert_eq!(shown(&voices, 7.0 / 15.0, None), "7");
    assert_eq!(shown(&p.row(1).knob, 0.5, None), "0.500");
    assert_eq!(shown(&p.row(1).knob, 0.5, Some("440 Hz")), "440 Hz");
    assert_eq!(super::snap(0.49, 2), 0.5);
    assert_eq!(super::snap(f64::INFINITY, 2), 0.0);
}

#[test]
fn the_host_takes_an_edit_of_a_value_only_as_a_number_of_a_knob_it_knows() {
    let (mut p, _, far, eq) = far_pair();
    let id = far.to_string();
    p.host
        .song
        .run(
            "plugin.param.set",
            json!({"id": id, "param": "7", "value": 0.2}),
        )
        .unwrap();
    p.until(|p| p.near.project().content_hash() == p.host.project().content_hash());
    let check = |p: &Pair, args: serde_json::Value| {
        p.host
            .served_knobs_check("plugin.param.set", args.as_object().unwrap())
    };
    assert!(check(&p, json!({"id": id, "param": "7", "value": 0.5})).is_ok());
    for bad in [
        json!({"id": id, "param": "7", "value": "x"}),
        json!({"id": id, "param": "7", "value": null}),
        json!({"id": id, "param": "7"}),
        json!({"id": id, "param": "", "value": 0.5}),
        json!({"id": id, "param": "k".repeat(1_000), "value": 0.5}),
        json!({"id": id, "param": "Unknown", "value": 0.5}),
        json!({"id": id, "param": 7, "value": 0.5}),
        json!({"id": id, "param": "7", "plain": "-6"}),
        json!({"id": id, "param": "7", "value": 0.5, "also": [{"param": "8", "value": 1}]}),
    ] {
        assert!(check(&p, bad.clone()).is_err(), "{bad}");
    }
    // A built-in plugin's edits are its own commands' to check.
    assert!(
        check(
            &p,
            json!({"id": eq.to_string(), "param": "low.gain", "value": 0.5})
        )
        .is_ok()
    );
    // Over the link: a value past the end is kept at the end; one that is not a number, or of a
    // knob the plugin has not, changes nothing.
    let seen = p.host.remote.host.as_ref().unwrap().op.foreign();
    let song_mark = p.host.remote.song_mark.0;
    let run = |seq: u64, value: serde_json::Value, param: &str| ToHost::Run {
        copy: 1,
        song_mark,
        seq,
        seen,
        name: "plugin.param.set".into(),
        args: json!({"id": id, "param": param, "value": value})
            .as_object()
            .unwrap()
            .clone(),
    };
    p.near_sends(&run(1_000, json!(7.5), "7"));
    p.until(|p| p.host_kept(far, "7") == Some(1.0));
    let before = p.host.project().content_hash();
    p.near_sends(&run(1_001, json!("loud"), "7"));
    p.near_sends(&run(1_002, json!(0.5), "Unknown"));
    p.near_sends(&run(1_003, json!(-1e308), "nope"));
    p.steps(50);
    assert_eq!(p.host.project().content_hash(), before);
    assert!(p.host.remote.host.is_some(), "still linked");
    // Too many knobs watched, of a plugin not listed: nothing read.
    p.near_sends(&ToHost::More(more::Ask::Knobs(Ask::Watch {
        plugin: id.clone(),
        ids: (0..(WATCH_MAX as u32 * 4)).collect(),
    })));
    p.steps(30);
    assert!(p.host.remote.served.knobs.watching().is_empty());
    assert_eq!(p.host.remote.served.knobs.reading(), 0);
}

/// A host whose song has the test plugin at `path` on a track, playing it in its own process,
/// linked to the device operating it; the list of the plugin open there and filled.
fn real_pair(path: &std::path::Path, format: &str) -> (Pair, TrackId, PluginId) {
    let entries = xirius_plugins::probe(path).unwrap();
    let entry = entries[0].clone();
    let mut host = Studio::new(Song::empty());
    let (t, id) = add_plugin(&mut host, &entry.name, format, &entry.uid);
    host.use_plugins(Catalog {
        entries,
        failures: Vec::new(),
    });
    host.transport.mode = OutputMode::Silent { paced: true };
    host.transport.bind_window();
    host.prepare_song();
    let end = Instant::now() + Duration::from_secs(60);
    while host.preparing.is_some() {
        host.poll_preparing();
        assert!(Instant::now() < end, "the song never prepared");
        std::thread::yield_now();
    }
    assert!(host.transport.host().is_some());
    let mut p = Pair::start(host);
    p.until(|p| p.near.project().tracks.contains_key(&t));
    assert!(p.near.open_plugin_from(t, id, 0));
    assert!(p.near.mixer.editors.is_empty(), "no window of this PC");
    p.until_real("the list", |p| p.panel().phase == Phase::Ready);
    p.until_real("the values", |p| {
        p.panel().rows.iter().all(|r| r.value.is_some())
    });
    (p, t, id)
}

#[test]
fn a_clap_plugin_s_knobs_show_with_its_text_and_turn_on_the_host_in_one_step() {
    crate::plugin_reload_shots::require_plugin_host();
    let _records = crate::shot::CrashRecords::new();
    let path = crate::user_flow_tests::clap_fixture();
    let (mut p, _, id) = real_pair(&path, "clap");
    let gain = xirius_test_clap::GAIN;
    let latency = xirius_test_clap::LATENCY;
    let names: Vec<&str> = p
        .panel()
        .rows
        .iter()
        .map(|r| r.knob.name.as_str())
        .collect();
    assert_eq!(names, ["Gain", "Latency"]);
    assert_eq!(p.row(gain).kind(), Kind::Glide);
    assert_eq!(p.row(latency).kind(), Kind::Steps);
    assert_eq!(p.row(gain).text.as_deref(), Some("100.0 %"));
    assert_eq!(p.row(latency).text.as_deref(), Some("0 smp"));
    let key = gain.to_string();

    // A value set: in the host's song and in the plugin.
    p.near.knobs_set(gain, 0.9);
    p.until_real("set", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - 0.9).abs() < 1e-9)
            && p.row(gain).text.as_deref() == Some("90.0 %")
    });

    // A drag is heard on the host as it goes; the song keeps the old value until it is let go.
    let g = geometry(&p.near);
    p.near.knobs_grab(gain, 400.0, 1);
    assert!(p.near.knobs_moved(&g, 10.0, 460.0, Mods::default()));
    let dragged = p.panel().drag.unwrap().value;
    assert!((dragged - 0.6).abs() < 1e-6, "{dragged}");
    p.until_real("the drag heard", |p| {
        p.row(gain)
            .value
            .is_some_and(|v| (v - dragged).abs() < 1e-3)
    });
    assert_eq!(p.row(gain).text.as_deref(), Some("60.0 %"));
    assert_eq!(p.host_kept(id, &key), Some(0.9), "not in the song yet");
    assert!(p.near.knobs_up());
    p.until_real("let go", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - dragged).abs() < 1e-9)
    });
    // One undo puts the value before the drag back, in the song and in the plugin.
    assert!(p.near.song.undo());
    p.until_real("undone", |p| {
        p.host_kept(id, &key) == Some(0.9)
            && p.row(gain).value.is_some_and(|v| (v - 0.9).abs() < 1e-3)
    });

    // Changed on the host: the list follows.
    p.host
        .song
        .run(
            "plugin.param.set",
            json!({"id": id.to_string(), "param": key, "value": 0.25}),
        )
        .unwrap();
    p.host.after_edit();
    p.until_real("the host's edit", |p| {
        p.row(gain).text.as_deref() == Some("25.0 %")
    });

    // A value typed is read by the plugin.
    p.near.knobs_type(gain);
    if let Some(k) = p.near.remote.far.knobs.as_mut() {
        k.field = Field::selected(FieldId::Value, "40 %".into());
    }
    p.near.knobs_type_done();
    p.until_real("typed", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - 0.4).abs() < 1e-9)
            && p.row(gain).text.as_deref() == Some("40.0 %")
    });

    // Only knobs the plugin has are watched, however many are asked.
    let mut ids = vec![9_999, latency, latency];
    ids.extend(10_000..10_500);
    p.near_sends(&ToHost::More(more::Ask::Knobs(Ask::Watch {
        plugin: id.to_string(),
        ids,
    })));
    p.until(|p| p.host.remote.served.knobs.watching() == [latency]);

    // Shut: the host stops reading.
    p.near.far_knobs_close();
    p.until(|p| p.host.remote.served.knobs.listed().is_none());
    p.steps(20);
    assert_eq!(p.host.remote.served.knobs.reading(), 0);
    p.host.transport.reset();
}

#[test]
fn a_vst3_plugin_s_knobs_show_as_numbers_and_a_crash_says_why() {
    crate::plugin_reload_shots::require_plugin_host();
    let _records = crate::shot::CrashRecords::new();
    xirius_test_vst3::fixture_marker();
    let path = crate::plugin_fixture_shots::fixture_path();
    let (mut p, _, id) = real_pair(&path, "vst3");
    let (gain, mix, crash) = (
        xirius_test_vst3::GAIN_PARAMETER,
        xirius_test_vst3::MIX_PARAMETER,
        xirius_test_vst3::CRASH_PARAMETER,
    );
    let names: Vec<&str> = p
        .panel()
        .rows
        .iter()
        .map(|r| r.knob.name.as_str())
        .collect();
    assert_eq!(names, ["Latency", "Crash", "Mix", "Gain"]);
    assert_eq!(p.row(crash).kind(), Kind::Switch);
    assert_eq!(p.row(mix).kind(), Kind::Steps);
    assert_eq!(p.row(gain).kind(), Kind::Glide);
    // No text from the plugin: numbers.
    let row = p.row(gain);
    assert_eq!(row.text, None);
    assert_eq!(shown(&row.knob, row.value.unwrap(), None), "1.000");
    assert_eq!(row.knob.unit, "x");

    // A step of a knob in steps, and a number typed for it.
    p.near.knobs_step(mix, 3);
    let key = mix.to_string();
    p.until_real("stepped", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - 3.0 / 256.0).abs() < 1e-9)
            && p.row(mix)
                .value
                .is_some_and(|v| (v - 3.0 / 256.0).abs() < 1e-6)
    });
    p.near.knobs_type(mix);
    if let Some(k) = p.near.remote.far.knobs.as_mut() {
        k.field = Field::selected(FieldId::Value, "128".into());
    }
    p.near.knobs_type_done();
    p.until_real("typed", |p| p.host_kept(id, &key) == Some(0.5));
    p.until_real("typed, in the plugin", |p| {
        p.row(mix).value.is_some_and(|v| (v - 0.5).abs() < 1e-6)
    });

    // The plugin stops on the host: the list says why.
    p.near.knobs_set(crash, 1.0);
    p.until_real("the crash", |p| matches!(p.panel().phase, Phase::Cannot(_)));
    let Phase::Cannot(why) = &p.panel().phase else {
        unreachable!()
    };
    assert!(
        why.ends_with("が止まっているため、つまみの一覧を出せません"),
        "{why}"
    );
    p.host.transport.reset();
}

#[test]
fn the_presets_step_through_the_host_s_list_and_what_cannot_go_there_is_off() {
    use crate::instrument::menu::{Menu, OFF, OPEN, SAVE, SAVE_AS};
    // A uid of this test's own, so the presets it saves are not another test's.
    const UID: &str = "5E7A0C80";
    let mut host = Studio::sample();
    host.use_plugins(Catalog::default());
    let (t, id) = add_plugin(&mut host, "Step Comp", "vst3", UID);
    for name in ["Bright", "Dark"] {
        host.song
            .run(
                "preset.save",
                json!({"track": t.to_string(), "kind": "fx", "of": id.to_string(),
                       "name": name, "overwrite": true}),
            )
            .unwrap();
    }
    host.song
        .run(
            "preset.load",
            json!({"track": t.to_string(), "of": id.to_string(), "preset": "Bright"}),
        )
        .unwrap();
    let mut p = Pair::start(host);
    p.until(|p| p.near.project().tracks.contains_key(&t));
    assert!(p.near.far_knobs_open(t, id));
    // Until the host's list came there is nothing to step through.
    assert_eq!(p.near.knobs_steps(), (false, false));
    // The window's tick asks the host while the list shows (its half second is the wall
    // clock's; the test's clock is not, so it reads the answer itself after).
    p.near.poll_presets();
    p.until(|p| {
        p.near.refresh_presets();
        p.near.knobs_steps() == (true, true)
    });
    let listed = &p.near.instruments.presets.external[&UID.to_ascii_lowercase()];
    assert!(listed.iter().any(|n| n == "Dark"), "{listed:?}");

    // › loads the next preset of the host's list there, in one step to take back.
    let g = geometry(&p.near);
    p.near.knobs_press(&g, super::view::Part::Next, 0.0, 0.0, 1);
    p.until(|p| plugin_of(&p.host, id).preset.as_deref() == Some("Dark"));
    p.until(|p| plugin_of(&p.near, id).preset.as_deref() == Some("Dark"));

    // The menu loads from the host's list; saving and a file of this PC cannot go there.
    let (rows, now) = p.near.inst_menu_view(Menu::Preset(t, id));
    assert_eq!(now, format!("{}Dark", crate::instrument::menu::LOAD));
    for off in [SAVE, SAVE_AS, OPEN] {
        assert!(
            rows.iter().any(|r| r.to == format!("{OFF}{off}")),
            "{off} is off: {rows:?}"
        );
        assert!(!rows.iter().any(|r| r.to == off), "{off}: {rows:?}");
    }
    assert!(rows.iter().any(|r| r.to.ends_with("load:Bright")));
    // On the host itself, the rows are as they always were.
    let (rows, _) = p.host.inst_menu_view(Menu::Preset(t, id));
    assert!(rows.iter().any(|r| r.to == SAVE_AS));
    assert!(rows.iter().any(|r| r.to == OPEN));

    // The link cut, as the screen reads it: ‹ and › do not step.
    use crate::remote::view::stage;
    let seen = |state| {
        let mut st = stage::Stage {
            hosts: vec![stage::sample_peer(0, stage::STUDIO, Some(0))],
            ..stage::Stage::default()
        };
        st.linked(stage::sample_id(0), state);
        st
    };
    p.near.remote_view.was_ready = true;
    p.near.remote_view.stage = Some(seen(crate::remote::LinkState::Ready));
    assert_eq!(p.near.knobs_steps(), (true, true));
    p.near.remote_view.stage = Some(seen(crate::remote::LinkState::Reconnecting { attempt: 1 }));
    assert_eq!(p.near.knobs_steps(), (false, false));
    p.near.remote_view.stage = None;
    for name in ["Bright", "Dark"] {
        let _ = p.host.song.run(
            "preset.remove",
            json!({"preset": name, "device": UID, "kind": "fx"}),
        );
    }
}

/// The value the plugin on the host plays with, read by the list opened again.
fn heard_again(p: &mut Pair, t: TrackId, id: PluginId, knob: u32, want: f64, what: &str) {
    p.near.far_knobs_close();
    assert!(p.near.open_plugin_from(t, id, 0));
    p.until_real("the list again", |p| p.panel().phase == Phase::Ready);
    p.until_real(what, |p| {
        p.row(knob).value.is_some_and(|v| (v - want).abs() < 1e-3)
    });
}

/// A drag let go of by shutting the list (Esc, 「閉じる」) never went into the song: the host
/// plays the song's value again, not the one the drag had reached.
#[test]
fn a_drag_left_by_shutting_the_list_gives_the_host_the_song_s_sound_back() {
    crate::plugin_reload_shots::require_plugin_host();
    let _records = crate::shot::CrashRecords::new();
    let path = crate::user_flow_tests::clap_fixture();
    let (mut p, t, id) = real_pair(&path, "clap");
    let gain = xirius_test_clap::GAIN;
    let key = gain.to_string();
    p.near.knobs_set(gain, 0.9);
    p.until_real("set", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - 0.9).abs() < 1e-9)
    });
    for shut in ["escape", "close"] {
        let g = geometry(&p.near);
        p.near.knobs_grab(gain, 400.0, 1);
        assert!(p.near.knobs_moved(&g, 10.0, 460.0, Mods::default()));
        p.until_real("the drag heard", |p| {
            p.row(gain).value.is_some_and(|v| (v - 0.6).abs() < 1e-3)
        });
        if shut == "escape" {
            assert!(p.near.knobs_key("escape", Mods::default()));
        } else {
            p.near.far_knobs_close();
        }
        assert!(p.near.remote.far.knobs.is_none(), "{shut}");
        // The button let go afterwards changes nothing.
        assert!(!p.near.knobs_up());
        p.steps(20);
        assert_eq!(p.host_kept(id, &key), Some(0.9), "not in the song");
        heard_again(&mut p, t, id, gain, 0.9, "the song's sound");
    }
}

/// The plugin taken out on the host while a knob of it is dragged here: its sound goes with it,
/// the drag ends here, and put back it plays the song's value.
#[test]
fn a_plugin_taken_out_on_the_host_during_a_drag_comes_back_with_the_song_s_value() {
    crate::plugin_reload_shots::require_plugin_host();
    let _records = crate::shot::CrashRecords::new();
    let path = crate::user_flow_tests::clap_fixture();
    let (mut p, t, id) = real_pair(&path, "clap");
    let gain = xirius_test_clap::GAIN;
    let key = gain.to_string();
    p.near.knobs_set(gain, 0.9);
    p.until_real("set", |p| {
        p.host_kept(id, &key)
            .is_some_and(|v| (v - 0.9).abs() < 1e-9)
    });
    let g = geometry(&p.near);
    p.near.knobs_grab(gain, 400.0, 1);
    assert!(p.near.knobs_moved(&g, 10.0, 460.0, Mods::default()));
    p.until_real("the drag heard", |p| {
        p.row(gain).value.is_some_and(|v| (v - 0.6).abs() < 1e-3)
    });
    p.host
        .song
        .run("plugin.remove", json!({"ids": [id.to_string()]}))
        .unwrap();
    p.host.after_edit();
    p.until_real("gone here too", |p| {
        !p.near
            .project()
            .tracks
            .values()
            .any(|tr| tr.inserts.iter().any(|x| x.id == id))
    });
    p.until_real("the list says so", |p| p.panel().drag.is_none());
    // Let go afterwards: nothing goes into the song.
    p.near.knobs_up();
    assert!(p.host.song.undo());
    p.host.after_edit();
    p.until_real("back here", |p| {
        p.near
            .project()
            .tracks
            .values()
            .any(|tr| tr.inserts.iter().any(|x| x.id == id))
    });
    assert_eq!(p.host_kept(id, &key), Some(0.9));
    heard_again(&mut p, t, id, gain, 0.9, "the song's sound");
}
