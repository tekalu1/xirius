//! PRJ-035, PRJ-033: a song left and saved with a plug-in whose host has gone down: the
//! question before the close and the notice after the save name it. With
//! `XIRIUS_TEST_VST3_STATE_FILE` set, the host stays and the plug-in answers as that file says
//! (`slow=11500`): then the second picture is the save waiting, with 「中止」.

use serde_json::json;

use crate::context::key_more::WindowAsk;
use crate::shot::{Act, Play, Shot, Target, run_for};
use crate::studio::Studio;
use crate::topbar::BarButton;

pub const SHOTS: &[Shot] = &[
    Shot {
        name: "leftout01-close-question",
        acts: &[
            Act::Reset,
            Act::Stage(Play::Studio(crate::plugin_reload_shots::prepare), 0),
            Act::Stage(Play::Studio(stage), 0),
            Act::Press(Target::Top(BarButton::Play)),
            Act::Stage(Play::Studio(stage), 1),
        ],
    },
    Shot {
        name: "leftout02-saving",
        acts: &[Act::Stage(Play::Studio(stage), 2)],
    },
    Shot {
        name: "leftout03-saved",
        acts: &[Act::Stage(Play::Studio(stage), 3)],
    },
];

fn stage(s: &mut Studio, n: u8) {
    match n {
        0 => {
            let dir = crate::shot::script_dir(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
            })
            .join(format!("left-out-ui-{}", crate::shot::fixture_run_id()));
            run_for(s, 15.0, |s| !s.input_blocked());
            s.error = None;
            assert!(s.run_command("project.save-as", json!({ "path": dir })));
            run_for(s, 15.0, |s| !s.input_blocked());
            assert!(s.song.is_saved(), "{:?}", s.error);
            // The audio the sample's clips play, looked for beside the song now it has a folder.
            let silence = vec![0.0; 48_000];
            for name in ["vocal_take1.wav", "guitar_di.wav"] {
                let file = dir.join(name);
                xirius_session::export::write_wav(&file, &silence, &silence, 48_000, 16).unwrap();
            }
            s.error = None;
            s.prepare_song();
            run_for(s, 15.0, |s| !s.input_blocked());
            assert!(!s.input_blocked() && s.error.is_none(), "{:?}", s.error);
        }
        1 => {
            crate::plugin_reload_shots::ready(s);
            // The pointer has left the button it pressed: no balloon.
            s.hover = crate::studio::Hit::None;
            // A state of its own first, for the song to keep.
            save(s, 15.0);
            // An edit that builds no new mix: that would open the plug-in again as it crashes.
            let project = s.project();
            let track = project.tracks.values().find(|t| t.name != "Vocal").unwrap();
            let track = track.id.to_string();
            assert!(s.run_command("track.rename", json!({ "id": track, "name": "Lead" })));
            if std::env::var_os("XIRIUS_TEST_VST3_STATE_FILE").is_none() {
                crate::plugin_crash_shots::crash(s, 0);
            }
            s.window_ask = Some(WindowAsk::Quit);
            assert_eq!(s.take_window_ask(), Some(WindowAsk::Quit));
            assert!(!s.close_now());
            run_for(s, 15.0, |s| s.unsaved.is_some());
            assert!(s.save_question().is_some_and(|q| !q.left.is_empty()));
        }
        2 => {
            s.answer_save(crate::unsaved::Choice::Cancel);
            save(s, 1.2);
        }
        _ => {
            run_for(s, 15.0, |s| s.saving.is_none());
            assert!(s.saving.is_none() && s.toast.is_some(), "{:?}", s.error);
        }
    }
}

/// Ctrl+S, and the frames of `secs` or until it is done.
fn save(s: &mut Studio, secs: f32) {
    assert!(s.start_save());
    run_for(s, secs, |s| s.saving.is_none());
}
