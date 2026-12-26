//! `--script remote` (taken at `--size 1280,800`) and `--script remote-narrow` (at
//! `--size 960,640`): every state of the remote control screens the approved mock draws, with
//! made-up PCs, songs and a made-up pairing code ([`super::stage`]). Nothing is sent and no key
//! is made; the sign-in switch is the stand-in's own.

use std::time::{Duration, Instant};

use super::home::Part;
use super::settings::Act;
use super::stage::{self, LAPTOP, LIVING, STUDIO, Stage};
use crate::remote::update::FarUpdate;
use crate::remote::{LinkState, OfflineReason, Opening, Question, RemoteError};
use crate::settings::Section;
use crate::shot::{Act as Do, Play, Shot};
use crate::studio::{Geometry, Hit, Studio};
use xirius_remote::{CodeError, Hello, PairError};

const fn staged(n: u8) -> Do {
    Do::Stage(Play::Laid(play), n)
}

macro_rules! shots {
    ($($name:literal => $n:literal),* $(,)?) => {
        &[$(Shot { name: $name, acts: &[staged($n)] }),*]
    };
}

pub const SHOTS: &[Shot] = shots![
    "1-01-home-0" => 0,
    "1-02-home-1" => 1,
    "1-03-home-studio" => 2,
    "1-04-home-connecting" => 3,
    "1-05-home-unreach" => 4,
    "1-06-home-revoked" => 5,
    "2-07-add-empty" => 6,
    "2-08-add-busy" => 7,
    "2-09-add-wrong" => 8,
    "2-10-add-old" => 9,
    "2-11-add-far" => 10,
    "2-12-add-done" => 11,
    "3-13-edit-ok" => 12,
    "3-14-edit-menu" => 13,
    "3-16-edit-drop" => 14,
    "3-17-edit-back" => 15,
    "3-18-edit-lost" => 16,
    "3-18-edit-lost-unsent" => 49,
    "3-19-edit-taken" => 17,
    "4-21-pw-list" => 36,
    "4-22-pw-search" => 37,
    "4-23-pw-nohit" => 38,
    "4-24-pw-load" => 39,
    "4-25-pw-none" => 40,
    "4-26-pw-cut" => 41,
    "5-27-set-off" => 18,
    "5-28-set-on" => 19,
    "5-29-set-code" => 20,
    "5-30-set-old" => 21,
    "5-31-set-devs" => 22,
    "5-32-set-ask" => 23,
    "5-33-host-on" => 24,
    "5-34-host-back" => 25,
    "6-35-ver-this" => 26,
    "6-35-ver-this-beta" => 50,
    "6-35-ver-this-beta-set" => 51,
    "6-36-ver-far" => 27,
    "6-37-ver-cannot" => 48,
    "6-37-ver-checking" => 43,
    "6-37-ver-download" => 44,
    "6-37-ver-failed" => 46,
    "6-37-ver-gone" => 47,
    "6-37-ver-restart" => 45,
    "6-37-ver-update" => 42,
    "7-37-far-ask" => 29,
    "7-38-far-open" => 30,
    "7-39-start-fail" => 31,
    "8-40-far-wave" => 32,
    "8-41-far-meters" => 33,
    "8-42-far-plugins" => 34,
    "8-43-latency" => 35,
];

pub const NARROW: &[Shot] = shots![
    "1-03-home-studio-narrow" => 2,
    "3-16-edit-drop-narrow" => 14,
    "3-20-edit-narrow" => 28,
];

/// The stand-in, put in on first use.
fn on(s: &mut Studio) -> &mut Stage {
    s.remote_view.stage.get_or_insert_with(Stage::on)
}

/// The studio PC, registered here (`studio`), and the laptop too (`both`).
fn hosts(s: &mut Studio, studio: bool) {
    let st = on(s);
    st.hosts.clear();
    if studio {
        st.hosts.push(stage::sample_peer(0, STUDIO, Some(0)));
    }
    st.songs = stage::sample_songs();
}

/// The start screen with this PC's songs and, when `studio`, the studio PC.
fn home(s: &mut Studio, g: &Geometry, studio: bool) {
    crate::startup_shots::home(s, g, crate::startup_shots::RIG, true);
    hosts(s, studio);
    s.home_tick();
}

/// The start screen with the studio PC chosen and its link in `state` (`None`: not answered).
fn chosen(s: &mut Studio, g: &Geometry, state: Option<LinkState>) {
    home(s, g, true);
    s.remote_home_press(Part::Pc(Some(stage::sample_id(0))));
    if let Some(state) = state {
        on(s).linked(stage::sample_id(0), state);
    }
    settle(s, g);
}

/// 「ほかの PC を追加」 open over a start screen without other PCs, `code` pasted.
fn adding(s: &mut Studio, g: &Geometry, code: &str) {
    home(s, g, false);
    s.remote_home_press(Part::Add);
    if !code.is_empty() {
        s.remote_paste(code);
    }
    settle(s, g);
}

/// What a frame does: the rows follow the link, the toasts and the cards come.
fn settle(s: &mut Studio, g: &Geometry) {
    let _ = s.remote_tick();
    s.home_tick();
    let _ = s.home_layout(g);
}

/// A song of the studio PC being edited here: the link was ready.
fn editing(s: &mut Studio, g: &Geometry) {
    *s = Studio::sample();
    let _ = s.run_command("project.rename", serde_json::json!({ "name": "夜の散歩" }));
    s.resized(g);
    hosts(s, true);
    on(s).linked(stage::sample_id(0), LinkState::Ready);
    settle(s, g);
}

/// The link of [`editing`] lost `ago`, now in `state`.
fn lost(s: &mut Studio, g: &Geometry, state: LinkState, ago: Duration) {
    editing(s, g);
    on(s).linked(stage::sample_id(0), state);
    settle(s, g);
    s.remote_view.lost_since = Some(Instant::now() - ago);
}

/// 設定 › 一般, scrolled to 「ほかの PC」.
fn settings(s: &mut Studio, g: &Geometry, accepting: bool) {
    *s = Studio::sample();
    let _ = s.run_command("project.rename", serde_json::json!({ "name": "夜の散歩" }));
    s.resized(g);
    on(s).accepting = accepting;
    s.open_settings(Section::General);
}

fn devices(s: &mut Studio) {
    on(s).devices = vec![
        stage::sample_peer(1, LAPTOP, Some(0)),
        stage::sample_peer(2, LIVING, Some(3)),
    ];
    on(s).operator = None;
}

/// [`editing`], the song shown as the studio PC's: what the near side shows of the host.
fn far_song(s: &mut Studio, g: &Geometry) {
    editing(s, g);
    s.song.show_remote(Instant::now());
    s.far_settle();
}

/// A made-up take of `secs` seconds: phrases that swell and fall.
fn take(secs: f32, seed: u32) -> xirius_session::peaks::Peaks {
    let rate = 48_000u32;
    let n = (secs * rate as f32) as usize;
    let phrase = 1.6 + (seed % 3) as f32 * 0.4;
    let wave: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let at = (t % phrase) / phrase;
            let swell =
                (at * std::f32::consts::PI).sin().powf(1.5) * if at > 0.85 { 0.2 } else { 1.0 };
            let body = (t * 220.0 * std::f32::consts::TAU).sin() * 0.6
                + (t * (331.0 + seed as f32) * std::f32::consts::TAU).sin() * 0.3;
            swell * body * 0.8
        })
        .collect();
    xirius_session::peaks::Peaks::from_samples(rate, &wave, &wave)
}

/// The audio clips' peaks as they came from the host; the last one still on its way.
fn far_waves(s: &mut Studio) {
    let now = Instant::now();
    let clips: Vec<_> = s
        .project()
        .tracks
        .values()
        .flat_map(|t| &t.clips)
        .filter_map(|c| match &c.body {
            xirius_core::model::ClipBody::Audio { file, .. } => Some((c.id, file.clone())),
            _ => None,
        })
        .collect();
    for (id, file) in &clips {
        let _ = s.far_peaks(*id, file);
    }
    s.far_send(&mut Vec::new(), now);
    let last = clips.len().saturating_sub(1);
    for (i, (id, _)) in clips.iter().enumerate().take(last) {
        s.far_peaks_came(&id.to_string(), &take(60.0, i as u32).to_bytes());
    }
}

/// The host's levels at the moment heard here, as its meters' datagrams carry them.
fn far_meters(s: &mut Studio) {
    use xirius_remote::more::{MASTER, Meters};
    let mut strips: Vec<(u32, [u8; 4])> = s
        .project()
        .tracks
        .keys()
        .filter(|t| t.0 != 0)
        .zip(
            [
                [200u8, 196, 170, 166],
                [176, 182, 150, 154],
                [150, 140, 120, 112],
                [188, 180, 160, 150],
            ]
            .into_iter()
            .cycle(),
        )
        .filter_map(|(t, b)| Some((u32::try_from(t.0).ok()?, b)))
        .collect();
    strips.push((MASTER, [206, 204, 180, 178]));
    let meters = Meters {
        at: s.playhead,
        playing: true,
        strips,
    };
    let now = Instant::now();
    for d in meters.encode(xirius_remote::proto::Datagram::Meters as u8) {
        s.far_meters(&d[1..], now);
    }
    // Heard now: the meters show them as the frame does while it plays.
    s.transport.playing = true;
    let levels = s.remote_levels(Default::default());
    s.transport.playing = false;
    s.mixer.meters.feed(&levels);
}

/// The plugins the studio PC has, as it told them: made-up names.
fn far_plugins(s: &mut Studio) {
    use xirius_remote::more::{Plugin, Told};
    let plugin = |name: &str, vendor: &str, kind: &str, id: &str| Plugin {
        name: name.into(),
        vendor: vendor.into(),
        kind: kind.into(),
        id: id.into(),
    };
    let plugins = vec![
        plugin("Glass Comp", "Northwind Audio", "effect", "vst3:6A1F00C2"),
        plugin("Plate 140", "Northwind Audio", "effect", "vst3:6A1F00C7"),
        plugin("Tape Echo", "Harbor DSP", "effect", "clap:harbor.tape-echo"),
        plugin("Air EQ", "Harbor DSP", "effect", "vst3:9B20011E"),
        plugin("Soft Clip", "Lumen Tools", "effect", "clap:lumen.soft-clip"),
        plugin("Analog Poly", "Harbor DSP", "instrument", "vst3:9B200201"),
    ];
    s.far_told(Told::Plugins { plugins }, Instant::now());
}

/// The knobs of a made-up synth, as the studio PC tells them: each knob, its value, the
/// plugin's text for it and, for one of named choices, their names.
fn synth() -> Vec<(xirius_remote::knobs::Knob, f64, String, Option<Vec<String>>)> {
    type Text = fn(f64) -> String;
    fn pct(v: f64) -> String {
        format!("{} %", (v * 100.0).round())
    }
    fn signed(v: f64, a: f64, unit: &str) -> String {
        let n = ((v * 2.0 - 1.0) * a).round() as i64;
        format!("{}{n}{unit}", if n > 0 { "+" } else { "" })
    }
    fn st(v: f64) -> String {
        signed(v, 24.0, " st")
    }
    fn ct(v: f64) -> String {
        signed(v, 100.0, " ct")
    }
    fn pan(v: f64) -> String {
        signed(v, 100.0, "")
    }
    fn amount(v: f64) -> String {
        signed(v, 100.0, " %")
    }
    fn hz(v: f64) -> String {
        let f = 20.0 * 1000f64.powf(v);
        if f < 1000.0 {
            format!("{} Hz", f.round())
        } else {
            format!("{:.1} kHz", f / 1000.0)
        }
    }
    fn ms(v: f64) -> String {
        let t = v.powi(3) * 10_000.0;
        if t < 1000.0 {
            format!("{} ms", t.round())
        } else {
            format!("{:.2} s", t / 1000.0)
        }
    }
    fn db(v: f64) -> String {
        if v <= 0.0 {
            "-∞ dB".into()
        } else {
            format!("{:.1} dB", (v * 2.0 - 1.0) * 24.0)
        }
    }
    fn degrees(v: f64) -> String {
        format!("{}°", (v * 360.0).round())
    }
    fn unison(v: f64) -> String {
        format!("{}", 1.0 + (v * 15.0).round())
    }
    fn rate(v: f64) -> String {
        format!("{:.2} Hz", 0.05 * 400f64.powf(v))
    }
    type Row = (xirius_remote::knobs::Knob, f64, String, Option<Vec<String>>);
    fn push(out: &mut Vec<Row>, name: String, steps: u32, list: bool, at: (f64, f64)) -> &mut Row {
        out.push((
            xirius_remote::knobs::Knob {
                id: 0,
                name,
                unit: String::new(),
                steps,
                list,
                default: at.1,
                read_only: false,
            },
            at.0,
            String::new(),
            None,
        ));
        out.last_mut().unwrap()
    }
    /// A knob that glides, its text by `f`, turning from `from`.
    fn k(out: &mut Vec<Row>, name: String, v: f64, f: Text, from: f64) {
        push(out, name, 0, false, (v, from)).2 = f(v);
    }
    /// A switch.
    fn t(out: &mut Vec<Row>, name: String, on: bool) {
        let v = if on { 1.0 } else { 0.0 };
        push(out, name, 1, false, (v, 0.0)).2 = if on { "On" } else { "Off" }.into();
    }
    /// One of `names`.
    fn c(out: &mut Vec<Row>, name: String, at: usize, names: &[&str]) {
        let steps = names.len() as u32 - 1;
        let row = push(out, name, steps, true, (at as f64 / f64::from(steps), 0.0));
        row.2 = names[at].to_string();
        row.3 = Some(names.iter().map(|s| s.to_string()).collect());
    }
    let mut out = Vec::new();
    let waves = ["Sine", "Triangle", "Saw", "Square", "Noise"];
    let curves = ["Linear", "Exp", "S-Curve"];
    for i in 1..=3 {
        let p = format!("Osc {i} ");
        t(&mut out, format!("{p}On"), i < 3);
        c(
            &mut out,
            format!("{p}Wave"),
            if i == 1 { 2 } else { 3 },
            &waves,
        );
        k(
            &mut out,
            format!("{p}Pitch"),
            if i == 2 { 0.75 } else { 0.5 },
            st,
            0.5,
        );
        k(
            &mut out,
            format!("{p}Fine"),
            if i == 2 { 0.56 } else { 0.5 },
            ct,
            0.5,
        );
        k(
            &mut out,
            format!("{p}Level"),
            0.8 - 0.1 * f64::from(i),
            pct,
            0.0,
        );
        k(&mut out, format!("{p}Pan"), 0.5, pan, 0.5);
        k(&mut out, format!("{p}Phase"), 0.0, degrees, 0.0);
        k(&mut out, format!("{p}Unison"), 0.3, unison, 0.0);
        k(&mut out, format!("{p}Detune"), 0.22, pct, 0.0);
        k(&mut out, format!("{p}Width"), 0.6, pct, 0.0);
    }
    for i in 1..=2 {
        let p = format!("Filter {i} ");
        t(&mut out, format!("{p}On"), i == 1);
        c(
            &mut out,
            format!("{p}Type"),
            0,
            &["Low Pass", "Band Pass", "High Pass", "Notch"],
        );
        k(
            &mut out,
            format!("{p}Cutoff"),
            if i == 1 { 0.62 } else { 0.4 },
            hz,
            0.0,
        );
        k(&mut out, format!("{p}Resonance"), 0.18, pct, 0.0);
        k(&mut out, format!("{p}Drive"), 0.1, pct, 0.0);
        k(&mut out, format!("{p}Key Track"), 0.5, pct, 0.0);
        k(&mut out, format!("{p}Env Amount"), 0.68, amount, 0.5);
        k(&mut out, format!("{p}Mix"), 1.0, pct, 0.0);
    }
    for i in 1..=4 {
        let p = format!("Env {i} ");
        k(&mut out, format!("{p}Attack"), 0.12, ms, 0.0);
        k(&mut out, format!("{p}Hold"), 0.0, ms, 0.0);
        k(&mut out, format!("{p}Decay"), 0.42, ms, 0.0);
        k(&mut out, format!("{p}Sustain"), 0.7, pct, 0.0);
        k(&mut out, format!("{p}Release"), 0.38, ms, 0.0);
        c(&mut out, format!("{p}Attack Curve"), 0, &curves);
        c(&mut out, format!("{p}Decay Curve"), 1, &curves);
        c(&mut out, format!("{p}Release Curve"), 1, &curves);
    }
    for i in 1..=6 {
        let p = format!("LFO {i} ");
        c(&mut out, format!("{p}Wave"), 0, &waves);
        k(&mut out, format!("{p}Rate"), 0.3, rate, 0.0);
        t(&mut out, format!("{p}Sync"), i % 2 == 0);
        k(
            &mut out,
            format!("{p}Depth"),
            if i == 1 { 0.35 } else { 0.0 },
            pct,
            0.0,
        );
        k(&mut out, format!("{p}Phase"), 0.0, degrees, 0.0);
        k(&mut out, format!("{p}Fade In"), 0.0, ms, 0.0);
        k(&mut out, format!("{p}Smooth"), 0.1, pct, 0.0);
    }
    for i in 1..=16 {
        let v = if i < 4 { 0.5 + 0.1 * f64::from(i) } else { 0.5 };
        k(&mut out, format!("Mod {i} Amount"), v, amount, 0.5);
        c(&mut out, format!("Mod {i} Curve"), 0, &curves);
    }
    for (name, on, knobs) in [
        (
            "Chorus",
            true,
            &[
                ("Rate", 0.25, rate as Text, 0.0),
                ("Depth", 0.4, pct, 0.0),
                ("Mix", 0.3, pct, 0.0),
            ][..],
        ),
        (
            "Delay",
            false,
            &[
                ("Time", 0.45, ms as Text, 0.0),
                ("Feedback", 0.35, pct, 0.0),
                ("Mix", 0.2, pct, 0.0),
            ][..],
        ),
        (
            "Reverb",
            true,
            &[
                ("Size", 0.55, pct as Text, 0.0),
                ("Decay", 0.6, ms, 0.0),
                ("Damping", 0.4, pct, 0.0),
                ("Pre-Delay", 0.14, ms, 0.0),
                ("Mix", 0.24, pct, 0.0),
            ][..],
        ),
        (
            "EQ",
            true,
            &[
                ("Low Gain", 0.5, db as Text, 0.5),
                ("Mid Gain", 0.46, db, 0.5),
                ("Mid Freq", 0.52, hz, 0.0),
                ("High Gain", 0.56, db, 0.5),
            ][..],
        ),
        (
            "Comp",
            false,
            &[
                ("Threshold", 0.4, db as Text, 0.0),
                (
                    "Ratio",
                    0.3,
                    (|v: f64| format!("{:.1} : 1", 1.0 + v * 19.0)) as Text,
                    0.0,
                ),
                ("Attack", 0.1, ms, 0.0),
                ("Release", 0.3, ms, 0.0),
                ("Gain", 0.5, db, 0.5),
            ][..],
        ),
    ] {
        t(&mut out, format!("{name} On"), on);
        for (i, (n, v, f, from)) in knobs.iter().enumerate() {
            k(&mut out, format!("{name} {n}"), *v, *f, *from);
            // The delay's sync sits after its feedback, as the plugin lists it.
            if name == "Delay" && i == 1 {
                t(&mut out, "Delay Sync".into(), true);
            }
        }
    }
    for i in 1..=8 {
        k(&mut out, format!("Macro {i}"), 0.0, pct, 0.0);
    }
    k(&mut out, "Volume".into(), 0.72, pct, 0.0);
    k(&mut out, "Pan".into(), 0.5, pan, 0.5);
    k(&mut out, "Tune".into(), 0.5, ct, 0.5);
    k(&mut out, "Transpose".into(), 0.5, st, 0.5);
    k(
        &mut out,
        "Voices".into(),
        0.5,
        |v| format!("{}", 1.0 + (v * 31.0).round()),
        0.0,
    );
    k(&mut out, "Glide Time".into(), 0.1, ms, 0.0);
    c(&mut out, "Glide Curve".into(), 0, &curves);
    k(
        &mut out,
        "Bend Up".into(),
        0.1,
        |v| format!("{} st", (v * 24.0).round()),
        0.0,
    );
    k(
        &mut out,
        "Bend Down".into(),
        0.1,
        |v| format!("{} st", (v * 24.0).round()),
        0.0,
    );
    c(&mut out, "Velocity Curve".into(), 0, &curves);
    k(&mut out, "Spread".into(), 0.4, pct, 0.0);
    c(&mut out, "Quality".into(), 1, &["標準", "高い", "最高"]);
    t(&mut out, "Limiter On".into(), true);
    k(&mut out, "Gain".into(), 0.5, db, 0.5);
    // Numbered in the order listed, as a plugin's ids are.
    for (n, row) in out.iter_mut().enumerate() {
        row.0.id = n as u32 + 1;
    }
    out
}

/// What the list of [`far_knobs`] shows.
#[derive(Clone, Copy, PartialEq)]
enum Knobs {
    Listed,
    Loading,
    None,
}

/// A song of the studio PC, its synth (a made-up plugin) opened from here: its list of knobs in
/// place of its window, as the studio PC tells it.
fn far_knobs(s: &mut Studio, g: &Geometry, shown: Knobs) {
    use xirius_remote::knobs::{self, Told, Value};
    editing(s, g);
    let keys = s
        .project()
        .tracks
        .values()
        .find(|t| t.name == "Keys")
        .map(|t| t.id)
        .expect("the sample has its keys");
    let _ = s.run_command(
        "plugin.add",
        serde_json::json!({
            "track": keys.to_string(), "name": "Synth", "kind": "instrument",
            "format": "vst3", "uid": "9B200201"
        }),
    );
    let id = s.project().tracks[&keys]
        .inserts
        .iter()
        .find(|x| x.name == "Synth")
        .map(|x| x.id)
        .expect("the synth was added");
    s.song.show_remote(Instant::now());
    s.far_settle();
    // The browser lists the studio PC's plugins, as once they came.
    far_plugins(s);
    assert!(s.far_knobs_open(keys, id));
    let plugin = id.to_string();
    match shown {
        Knobs::Loading => {}
        Knobs::None => s.far_knobs_told(Told::List {
            plugin,
            part: 0,
            parts: 1,
            knobs: Vec::new(),
        }),
        Knobs::Listed => {
            let rows = synth();
            let list: Vec<_> = rows.iter().map(|r| r.0.clone()).collect();
            for part in knobs::parts(&plugin, &list) {
                s.far_knobs_told(part);
            }
            s.far_knobs_told(Told::Values {
                plugin: plugin.clone(),
                values: rows
                    .iter()
                    .map(|(k, v, text, _)| Value {
                        id: k.id,
                        value: *v,
                        text: Some(text.clone()),
                    })
                    .collect(),
            });
            for (k, _, _, names) in rows {
                if let Some(names) = names {
                    s.far_knobs_told(Told::Choices {
                        plugin: plugin.clone(),
                        id: k.id,
                        names,
                    });
                }
            }
        }
    }
}

/// The search of the list of [`far_knobs`], typed.
fn knobs_search(s: &mut Studio, query: &str) {
    if let Some(k) = s.remote.far.knobs.as_mut() {
        k.search =
            crate::settings::field::Field::new(crate::settings::FieldId::Search, query.into());
        k.focus = crate::remote::knobs::Focus::Search;
        k.refind();
    }
}

/// Why remote control could not start, as the link says it.
const FAILED: &str = "ほかの Xirius が遠隔の接続を使っています";

fn version(app: &str) -> Hello {
    Hello {
        protocol: 1,
        format: 1,
        app: app.into(),
    }
}

/// Plays stage `n` of [`SHOTS`] and [`NARROW`].
fn play(s: &mut Studio, g: &Geometry, n: u8) {
    match n {
        // The start screen without other PCs: 「ほかの PC を追加…」 only.
        0 => home(s, g, false),
        // One other PC, this one chosen: the switch over the columns.
        1 => home(s, g, true),
        // The studio PC chosen: its songs; 「開く…」 and 「DAWproject」 are this PC's only.
        2 => chosen(s, g, Some(LinkState::Ready)),
        // Being reached: rows stand where its songs will.
        3 => chosen(s, g, None),
        // Not reached: why, 「もう一度」 and 「一覧から外す」.
        4 => chosen(s, g, Some(LinkState::Offline(OfflineReason::Stopped))),
        // This PC was taken off its list: a new code is needed.
        5 => chosen(s, g, Some(LinkState::Refused)),
        // The card, before a code is in.
        6 => adding(s, g, ""),
        // Checking: one line, its start; 「追加」 says so.
        7 => {
            adding(s, g, stage::SAMPLE_CODE);
            s.remote_home_press(Part::Submit);
        }
        // A code cut short, the expired one, the PC that cannot be reached.
        8 => {
            adding(s, g, &stage::SAMPLE_CODE[..34]);
            on(s).paired = Some(Err(RemoteError::Code(CodeError::Malformed)));
            settle(s, g);
        }
        9 => {
            adding(s, g, stage::SAMPLE_CODE);
            on(s).paired = Some(Err(RemoteError::Pair(PairError::Expired)));
            settle(s, g);
        }
        10 => {
            adding(s, g, stage::SAMPLE_CODE);
            on(s).paired = Some(Err(RemoteError::Pair(PairError::Unreachable)));
            settle(s, g);
        }
        // Added: its songs, and the toast.
        11 => {
            adding(s, g, stage::SAMPLE_CODE);
            s.remote_home_press(Part::Submit);
            let peer = stage::sample_peer(0, STUDIO, Some(0));
            on(s).hosts = vec![peer.clone()];
            on(s).songs = stage::sample_songs();
            on(s).paired = Some(Ok(peer));
            settle(s, g);
            on(s).linked(stage::sample_id(0), LinkState::Ready);
            settle(s, g);
        }
        // Editing the studio PC's song: the mark, and its menu.
        12 => editing(s, g),
        13 => {
            editing(s, g);
            s.press(g, Hit::Remote(super::bar::Spot::Tag));
        }
        // Lost twelve seconds ago, trying again.
        14 => lost(
            s,
            g,
            LinkState::Reconnecting { attempt: 3 },
            Duration::from_secs(12),
        ),
        // Back: the toast.
        15 => {
            lost(
                s,
                g,
                LinkState::Reconnecting { attempt: 3 },
                Duration::from_secs(12),
            );
            on(s).linked(stage::sample_id(0), LinkState::Ready);
            settle(s, g);
        }
        // Half a minute without it: the choice.
        16 => lost(
            s,
            g,
            LinkState::Reconnecting { attempt: 8 },
            Duration::from_secs(31),
        ),
        // The choice, with twelve edits not answered when the link was cut.
        49 => {
            lost(
                s,
                g,
                LinkState::Reconnecting { attempt: 8 },
                Duration::from_secs(31),
            );
            on(s).unsent = 12;
        }
        // Another PC took the song.
        17 => lost(
            s,
            g,
            LinkState::Offline(OfflineReason::Busy),
            Duration::from_secs(2),
        ),
        // 設定 › 一般 › ほかの PC: off, on, a code, an expired code, PCs allowed, the question.
        18 => settings(s, g, false),
        19 => settings(s, g, true),
        20 => {
            settings(s, g, true);
            s.remote_settings_do(Act::MakeCode);
        }
        21 => {
            settings(s, g, true);
            devices(s);
            s.remote_view.code_end = Some(super::CodeEnd::Expired);
        }
        22 | 23 => {
            settings(s, g, true);
            devices(s);
            if n == 23 {
                s.remote_settings_do(Act::AskRevoke(stage::sample_id(1)));
            }
        }
        // The host while the laptop operates it, and after 「ここで操作する」.
        24 | 25 => {
            *s = Studio::sample();
            let _ = s.run_command("project.rename", serde_json::json!({ "name": "夜の散歩" }));
            s.resized(g);
            on(s).accepting = true;
            on(s).operator = Some(stage::operator(1, LAPTOP));
            if n == 25 {
                s.remote_bar_key("enter");
            }
        }
        // The versions differ: this PC's is older, the studio PC's is.
        26 => chosen(
            s,
            g,
            Some(LinkState::Version {
                host: version("1.2.0"),
                local: version("1.1.0"),
            }),
        ),
        27 => chosen(
            s,
            g,
            Some(LinkState::Version {
                host: version("1.1.0"),
                local: version("1.2.0"),
            }),
        ),
        // The studio PC runs a newer beta and this PC does not take them (ARC-066): what
        // 「この PC を更新…」 opens once asked, and the settings it leads to.
        50 | 51 => {
            let state = LinkState::Version {
                host: version("1.2.0-beta.1"),
                local: version(xirius_session::update::CURRENT),
            };
            chosen(s, g, Some(state));
            s.update.check = crate::about::CheckState::Latest;
            s.remote_update_here(g, Part::UpdateHere);
            if n == 51 {
                s.about_action(crate::about::Act::BetaSwitch);
            }
        }
        // The studio PC's is older and can be updated from here (ARC-066): the offer, its
        // steps as the card follows them, one that did not take, one that did not come back,
        // and the studio PC busy with a recording.
        42..=48 => {
            chosen(
                s,
                g,
                Some(LinkState::Version {
                    host: version("1.1.0"),
                    local: version("1.2.0"),
                }),
            );
            let st = on(s);
            st.offer = Some(xirius_remote::update::Offer {
                cannot: (n == 48).then(|| crate::remote::update::host::CANNOT_RECORDING.into()),
                ..Default::default()
            });
            st.far_update = match n {
                43 => Some(FarUpdate::Checking),
                44 => Some(FarUpdate::Downloading(42)),
                45 => Some(FarUpdate::Restarting),
                46 => Some(FarUpdate::Failed(
                    crate::remote::update::near::NOT_TAKEN.into(),
                )),
                47 => Some(FarUpdate::Gone),
                _ => None,
            }
            .map(|u| (("1.2.0".into(), "1.1.0".into()), u));
            settle(s, g);
        }
        // A narrow window: the mark is only its icon.
        28 => editing(s, g),
        // The studio PC's song has changes not saved: asked here, saying whose song it is.
        29 => {
            editing(s, g);
            on(s).question = Some(Question::Unsaved {
                name: "夜の散歩".into(),
                new_song: false,
            });
            settle(s, g);
        }
        // A song of the studio PC asked from the start screen, on its way.
        30 => {
            chosen(s, g, Some(LinkState::Ready));
            s.remote_asked_open(stage::sample_songs()[1].name.clone());
            on(s).opening = Some(Opening::Song {
                received: 3_400_000,
                total: 8_700_000,
            });
            settle(s, g);
            if let Some(far) = s.remote_view.far_open.as_mut() {
                far.since = Some(crate::wait::now() - crate::wait::OVERLAY_AFTER);
            }
        }
        // Remote control on but not started: why, on the start screen.
        31 => {
            home(s, g, false);
            on(s).available = false;
            on(s).failure = Some(FAILED.into());
            settle(s, g);
        }
        // The studio PC's song: its clips' peaks as they came, one still on its way.
        32 => {
            far_song(s, g);
            far_waves(s);
            // The audio tracks in view.
            s.drawer_open = false;
            s.scroll.1 = 420.0;
        }
        // Its meters, where the sound is.
        33 => {
            far_song(s, g);
            s.press(g, Hit::Tab(crate::studio::DrawerTab::Mixer));
            far_meters(s);
        }
        // Its plugins in the browser.
        34 => {
            far_song(s, g);
            far_plugins(s);
            s.browser.open = true;
            s.browser.tab = crate::browser::RailTab::Effects;
            s.browser.effect_view = crate::browser::View::Vendor;
        }
        // The menu of the mark, with the round trip the link measured.
        35 => {
            far_song(s, g);
            far_plugins(s);
            if let Some(link) = on(s).link.as_mut() {
                link.rtt = Some(Duration::from_millis(38));
            }
            settle(s, g);
            s.press(g, Hit::Remote(super::bar::Spot::Tag));
        }
        // A plugin of the studio PC's song: its knobs in place of its window. 200 of them, a
        // search, a search that finds none, loading, none at all, the link cut.
        36 => far_knobs(s, g, Knobs::Listed),
        37 => {
            far_knobs(s, g, Knobs::Listed);
            knobs_search(s, "filter cut");
        }
        38 => {
            far_knobs(s, g, Knobs::Listed);
            knobs_search(s, "shimmer");
        }
        39 => far_knobs(s, g, Knobs::Loading),
        40 => far_knobs(s, g, Knobs::None),
        // Cut a moment ago: the list's own veil; the song's card comes after a second.
        41 => {
            far_knobs(s, g, Knobs::Listed);
            on(s).linked(stage::sample_id(0), LinkState::Reconnecting { attempt: 1 });
            settle(s, g);
            s.remote_view.lost_since = Some(Instant::now() + Duration::from_secs(60));
        }
        _ => {}
    }
    // The pictures hold still: no tip from where the pointer was.
    s.hover = Hit::None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(s: &Studio, w: f32, h: f32) -> Geometry {
        s.geometry(
            w,
            h - xirius_design::Layout::TOP_BAR_H - xirius_design::Layout::BOTTOM_BAR_H,
        )
    }

    /// Every stage shows what it is for, without a window.
    #[test]
    fn each_stage_shows_its_part() {
        let _folder = crate::shot::TestFolder::lent("xirius-startup-shots-");
        let mut s = Studio::sample();
        let g = geometry(&s, 1280.0, 800.0);
        play(&mut s, &g, 0);
        let l = s.home_layout(&g).unwrap();
        assert!(l.remote.as_ref().unwrap().pcs.is_empty());
        assert!(l.remote.as_ref().unwrap().add.w > 0.0);
        play(&mut s, &g, 1);
        assert_eq!(s.home_layout(&g).unwrap().remote.unwrap().pcs.len(), 2);
        play(&mut s, &g, 2);
        let l = s.home_layout(&g).unwrap();
        assert!(l.off(crate::home::Button::Open).is_some());
        assert_eq!(s.home.as_ref().unwrap().pick.nav().len(), 5);
        play(&mut s, &g, 3);
        assert!(s.home.as_ref().unwrap().placeholder());
        play(&mut s, &g, 4);
        let parts = s.home_layout(&g).unwrap().remote.unwrap();
        assert_eq!(parts.message.len(), 2);
        play(&mut s, &g, 7);
        assert!(s.remote_src().pairing());
        play(&mut s, &g, 8);
        assert_eq!(
            s.remote_view.add.as_ref().unwrap().error,
            Some((super::super::home::WRONG, true))
        );
        play(&mut s, &g, 11);
        assert!(s.remote_view.add.is_none());
        assert_eq!(s.home.as_ref().unwrap().host, Some(stage::sample_id(0)));
        play(&mut s, &g, 12);
        assert!(super::super::bar::tag(&s, &s.bar_layout(g.size.0)).is_some());
        assert!(s.remote_card().is_none());
        play(&mut s, &g, 13);
        assert!(s.remote_view.menu);
        play(&mut s, &g, 14);
        assert!(matches!(
            s.remote_card(),
            Some(super::super::bar::Card::Again { secs: 12, .. })
        ));
        play(&mut s, &g, 16);
        assert!(matches!(
            s.remote_card(),
            Some(super::super::bar::Card::Lost { retry: true, .. })
        ));
        play(&mut s, &g, 49);
        assert!(matches!(
            s.remote_card(),
            Some(super::super::bar::Card::Lost { unsent: 12, .. })
        ));
        play(&mut s, &g, 17);
        assert!(matches!(
            s.remote_card(),
            Some(super::super::bar::Card::Using { host: false, .. })
        ));
        play(&mut s, &g, 20);
        assert!(s.settings_scene(&g).has_text("コピー"));
        play(&mut s, &g, 23);
        assert!(s.settings.as_ref().unwrap().remote_ask.is_some());
        play(&mut s, &g, 24);
        assert!(matches!(
            s.remote_card(),
            Some(super::super::bar::Card::Using { host: true, .. })
        ));
        play(&mut s, &g, 25);
        assert!(s.remote_card().is_none());
        let narrow = geometry(&s, 960.0, 640.0);
        play(&mut s, &narrow, 28);
        assert!(super::super::bar::tag(&s, &s.bar_layout(narrow.size.0)).is_some_and(|t| t.narrow));
        play(&mut s, &g, 29);
        assert!(s.save_question().is_some_and(|a| matches!(
            &a.after,
            crate::unsaved::After::Remote { pc } if pc == STUDIO
        )));
        play(&mut s, &g, 30);
        assert!(s.remote_opening_card(crate::wait::now()).is_some());
        assert!(s.input_blocked());
        play(&mut s, &g, 31);
        assert!(!s.remote_shown());
        assert!(
            s.toast
                .as_ref()
                .is_some_and(|t| t.alert && t.text.ends_with(FAILED))
        );
        play(&mut s, &g, 32);
        let looks: Vec<_> = s
            .project()
            .tracks
            .values()
            .flat_map(|t| &t.clips)
            .filter_map(|c| match &c.body {
                xirius_core::model::ClipBody::Audio { file, .. } => s.far_peaks(c.id, file),
                _ => None,
            })
            .collect();
        let ready = looks
            .iter()
            .filter(|l| matches!(l, crate::wave::Look::Ready(_)))
            .count();
        let making = looks
            .iter()
            .filter(|l| matches!(l, crate::wave::Look::Making))
            .count();
        assert!(
            ready >= 1 && making == 1,
            "{ready} ready, {making} on the way"
        );
        play(&mut s, &g, 33);
        let master = s.mixer.meters.get(xirius_session::host::Strip::Master);
        assert!(master.level[0] > 0.0);
        play(&mut s, &g, 34);
        assert!(s.browser.far);
        assert_eq!(s.mixer.catalog.as_ref().unwrap().entries.len(), 6);
        assert!(s.browser.file_rows().len() == 1);
        play(&mut s, &g, 35);
        assert!(s.remote_view.menu);
        let tag = super::super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
        assert_eq!(tag.latency().as_deref(), Some("38 ms"));
        // The list of a plugin's knobs, as the mock draws it.
        use crate::remote::knobs::{Kind, Phase};
        fn knobs(s: &Studio) -> &crate::remote::knobs::Panel {
            s.remote.far.knobs.as_ref().unwrap()
        }
        play(&mut s, &g, 36);
        assert_eq!(knobs(&s).rows.len(), 200);
        assert_eq!(knobs(&s).phase, Phase::Ready);
        let first: Vec<(&str, Kind)> = knobs(&s).rows[..3]
            .iter()
            .map(|r| (r.knob.name.as_str(), r.kind()))
            .collect();
        assert_eq!(
            first,
            [
                ("Osc 1 On", Kind::Switch),
                ("Osc 1 Wave", Kind::Choice),
                ("Osc 1 Pitch", Kind::Glide)
            ]
        );
        assert!(s.knobs_layout(&g).is_some());
        assert!(s.remote_card().is_none());
        play(&mut s, &g, 37);
        assert!(!knobs(&s).hits.is_empty());
        assert!(knobs(&s).hits.len() < 200);
        play(&mut s, &g, 38);
        assert!(knobs(&s).hits.is_empty());
        play(&mut s, &g, 39);
        assert!(knobs(&s).loading());
        play(&mut s, &g, 40);
        assert!(knobs(&s).rows.is_empty() && knobs(&s).phase == Phase::Ready);
        play(&mut s, &g, 41);
        assert!(s.remote_card().is_none(), "the song's card comes later");
        assert_eq!(
            s.knobs_hit(&g, 640.0, 400.0),
            Some(crate::remote::knobs::view::Part::Body),
            "the veil takes the press"
        );
    }
}
