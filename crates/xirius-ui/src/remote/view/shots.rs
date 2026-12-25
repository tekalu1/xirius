//! `--script remote` (taken at `--size 1280,800`) and `--script remote-narrow` (at
//! `--size 960,640`): every state of the remote control screens the approved mock draws, with
//! made-up PCs, songs and a made-up pairing code ([`super::stage`]). Nothing is sent and no key
//! is made; the sign-in switch is the stand-in's own.

use std::time::{Duration, Instant};

use super::home::Part;
use super::settings::Act;
use super::stage::{self, LAPTOP, LIVING, STUDIO, Stage};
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
    "3-19-edit-taken" => 17,
    "5-27-set-off" => 18,
    "5-28-set-on" => 19,
    "5-29-set-code" => 20,
    "5-30-set-old" => 21,
    "5-31-set-devs" => 22,
    "5-32-set-ask" => 23,
    "5-33-host-on" => 24,
    "5-34-host-back" => 25,
    "6-35-ver-this" => 26,
    "6-36-ver-far" => 27,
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
            on(s).paired = Some(Err(RemoteError::Pair(PairError::Refused)));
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
            s.remote_view.expired = true;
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
    }
}
