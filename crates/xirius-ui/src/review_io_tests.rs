//! PRJ-031 review: exercise dispatchers and their continuations, not just helpers.
use crate::{
    browser_io_tests::Release,
    song::Song,
    studio::{Rect, Studio},
    wait::TestClock,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use xirius_core::{
    CmdError,
    session::{RunOptions, RunResult},
};
use xirius_mcp::Host;

fn setup() -> (crate::shot::TestFolder, Studio) {
    let root = crate::shot::TestFolder::new("xirius-ui-review-");
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    let file = s.song.places_file.as_ref().unwrap();
    let mut prefs = xirius_session::places::Prefs::first_run(None);
    prefs.places.push(xirius_session::places::Place {
        name: "Existing".into(),
        path: root.path().into(),
    });
    xirius_session::places::save(file, &prefs).unwrap();
    s.song.load_settings(&root.path().join("settings"));
    (root, s)
}

#[test]
fn a_closed_menu_snapshot_does_not_keep_external_reads_busy() {
    let (_root, mut s) = setup();
    let g = s.geometry(880.0, 600.0);
    s.open_context(
        vec![crate::context::Item::ask(
            "Rename",
            "track.rename",
            json!({}),
            "name",
            "",
        )],
        10.0,
        10.0,
    );
    assert!(s.human_interaction_active());
    assert!(s.key(&g, "escape", false, false));
    assert!(s.ctx.is_some(), "the closed menu keeps only a snapshot");
    assert!(!s.context_open());
    assert!(!s.human_interaction_active());
    s.bind_window_io();
    let call = request(&mut s, "track.list", json!({}), RunOptions::human());
    finish(&mut s);
    call.join().unwrap().unwrap();
}

#[test]
fn idle_surfaces_allow_edits_and_held_pointers_wait_while_looks_answer() {
    type Case = (&'static str, fn(&mut Studio));
    let cases: &[Case] = &[
        ("browser search", |s| s.browser.typing = true),
        ("inspector value", |s| {
            s.inspector.field = Some(Default::default())
        }),
        ("tempo focus", |s| s.bar_edit.focus_tempo()),
        ("record value", |s| {
            s.rec_panel.focus = Some(crate::rec_panel::RecPart::CountBars)
        }),
        ("popup", |s| {
            s.open_popup(crate::popup::PopupKind::Quantize, Rect::default())
        }),
        ("settings", |s| {
            s.open_settings(crate::settings::Section::Audio)
        }),
        ("file request", |s| {
            s.file_request = Some(crate::studio::FileRequest::Place)
        }),
        ("native picker", |s| {
            s.begin_picker();
        }),
        ("branch value", |s| {
            use crate::branch_value::{Entry, Focus, Place, Which};
            // A real branch: the mixer lets go of an entry whose branch is gone.
            s.song
                .run("track.add.audio", json!({"name":"Vocal"}))
                .unwrap();
            let track = s.project().tracks.keys().next().copied().unwrap();
            s.song
                .run("rack.split.add", json!({"track":track.to_string()}))
                .unwrap();
            let node = match s.project().tracks[&track].rack.as_ref().unwrap().fx.last() {
                Some(xirius_core::rack::RackNode::Split(x)) => x.branches[0].id,
                other => panic!("{other:?}"),
            };
            s.mixer.value_entry = Some(Entry {
                focus: Focus {
                    track,
                    node,
                    which: Which::Gain,
                    place: Place::Strip,
                },
                field: crate::settings::field::Field::new(
                    crate::settings::FieldId::Value,
                    "-3".into(),
                ),
                fresh: false,
            })
        }),
        ("pointer", |s| s.pointer_held = true),
        ("external drag", |s| s.drop_over = true),
        ("mixer scroll", |s| s.mixer.bar_grab = Some(0.0)),
        ("pan origin", |s| {
            s.input_map.middle_origin = Some((0.0, 0.0))
        }),
        ("wheel callback", |s| s.wheel_running = true),
        ("browser file", |s| {
            s.browser.file_drag = Some(crate::browser_pick::FileDrag {
                path: "fixture.wav".into(),
                name: "fixture".into(),
                from: (0.0, 0.0),
                at: (1.0, 1.0),
                moved: true,
            })
        }),
    ];
    for (name, begin) in cases {
        let (_root, mut s) = setup();
        assert!(!s.human_interaction_active(), "idle: {name}");
        begin(&mut s);
        s.bind_window_io();
        assert!(s.human_interaction_active(), "{name}");
        assert!(s.other_busy(), "{name}");
        let active = matches!(
            *name,
            "pointer" | "mixer scroll" | "pan origin" | "wheel callback" | "browser file"
        );
        assert_eq!(s.gesture_active(), active, "{name}");
        held(&mut s);
        assert!(s.human_interaction_active(), "preserved: {name}");
    }
}

#[test]
fn external_reads_preserve_settings_pick_search_and_inline_rename_composition() {
    for target in 0..3 {
        let (_root, mut s) = setup();
        match target {
            0 => {
                s.open_settings(crate::settings::Section::Keys);
                s.settings.as_mut().unwrap().field = Some(crate::settings::Field::new(
                    crate::settings::FieldId::Search,
                    String::new(),
                ));
            }
            1 => s.open_popup(crate::popup::PopupKind::RecQuantize, Rect::default()),
            2 => {
                let track = *s.project().tracks.keys().next().unwrap();
                s.input_map.name = Some(crate::track_name::Name {
                    track,
                    field: crate::settings::Field::new(
                        crate::settings::FieldId::Search,
                        String::new(),
                    ),
                });
            }
            _ => unreachable!(),
        }
        s.ime_replace(None, "held", false);
        s.ime_replace(None, "未確定", true);
        let snapshot = |s: &Studio| s.ime_field().cloned().unwrap();
        let before = snapshot(&s);
        assert_eq!(before.marked, "未確定");
        s.bind_window_io();
        held(&mut s);
        assert_eq!(snapshot(&s), before);
        s.settings = None;
        s.popup = None;
        s.input_map.name = None;
        assert!(!s.human_interaction_active());
        let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        finish(&mut s);
        retry.join().unwrap().unwrap();
    }
}

#[test]
fn external_reads_preserve_a_detached_devices_committed_and_marked_text() {
    use crate::{instrument::window::Part, tools::Mods};
    let (_root, mut s) = setup();
    let g = s.geometry(1600.0, 1000.0);
    assert!(s.run_command("track.add.audio", json!({})));
    let t = *s.project().tracks.keys().next().unwrap();
    assert!(s.run_command(
        "plugin.add",
        json!({ "track": t.to_string(), "name": "Delay" }),
    ));
    let fx = s.project().tracks[&t].inserts[0].clone();
    let (k, _) = fx.builtin().unwrap().param("feedback").unwrap();
    s.show_instrument(t, fx.id);
    s.instruments.detached_target = Some(fx.id);
    let (x, y) = s.instrument_center(&g, fx.id, Part::Knob(k)).unwrap();
    for clicks in [1, 2] {
        assert!(s.instrument_press(&g, x, y, clicks, Mods::NONE));
        s.instrument_up();
    }
    assert_eq!(s.ime_target(), Some(crate::interaction::ImeTarget::Device));
    s.ime_replace(None, "held", false);
    s.ime_replace(None, "未確定", true);
    let before = s.ime_field().cloned().unwrap();
    assert_eq!(before.marked, "未確定");
    // Outside its callback the detached surface restores the main surface's scope.
    s.instruments.detached_target = None;
    s.bind_window_io();
    held(&mut s);
    assert_eq!(s.ime_field().cloned().unwrap(), before);
    s.instruments.entry = None;
    s.instruments.open.clear();
    assert!(!s.human_interaction_active());
    let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
    finish(&mut s);
    retry.join().unwrap().unwrap();
}

#[test]
fn a_detached_channel_keeps_its_view_until_the_person_closes_it() {
    let (_root, mut s) = setup();
    assert!(s.run_command("track.add.audio", json!({})));
    let track = *s.project().tracks.keys().next().unwrap();
    s.open_channel(track);
    s.bind_window_io();
    held(&mut s);
    assert_eq!(s.channel.as_ref().unwrap().track, track);
    s.channel = None;
    assert!(!s.human_interaction_active());
    let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
    finish(&mut s);
    retry.join().unwrap().unwrap();
}

#[test]
fn an_open_plugin_window_answers_looks_and_accepts_edits() {
    for windowed in [true, false] {
        let (_root, mut s) = setup();
        let t: xirius_core::id::TrackId = s.song.run("track.add.audio", json!({})).unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(s.run_command(
            "plugin.add",
            json!({ "track": t.to_string(), "name": "Delay" }),
        ));
        finish(&mut s);
        let fx = s.project().tracks[&t].inserts[0].id;
        s.show_instrument(t, fx);
        assert!(!s.instruments.open.is_empty());
        if windowed {
            s.bind_window_io();
        }
        let tracks = s.project().tracks.len();
        let open = s.instruments.open.clone();
        for name in ["plugin.status", "track.list", "ops.list", "ops.schema"] {
            look_beside(&mut s, name);
            assert_eq!(s.instruments.open, open, "{name}");
        }
        assert!(s.ai.last.is_none(), "a look beside the person is not told");
        if !windowed {
            s.bind_window_io();
        }
        let call = request(
            &mut s,
            "track.duplicate",
            json!({"ids":[t]}),
            RunOptions::human(),
        );
        finish(&mut s);
        call.join().unwrap().unwrap();
        assert_eq!(s.project().tracks.len(), tracks + 1);
        assert_eq!(s.instruments.open, open);
        let call = request(
            &mut s,
            "track.delete",
            json!({"ids":[t]}),
            RunOptions::human(),
        );
        finish(&mut s);
        call.join().unwrap().unwrap();
        assert!(s.instruments.open.is_empty());
    }
}

#[test]
fn every_look_answered_beside_the_person_is_a_read() {
    let registry = xirius_session::commands::shared_registry();
    for name in crate::ai::LOOKS_ONLY {
        let d = registry
            .get(name)
            .unwrap_or_else(|| panic!("{name} is a command"));
        assert_eq!(d.risk, xirius_core::Risk::Read, "{name}");
    }
}

#[test]
fn external_reads_preserve_a_value_typed_in_a_track_head_fader() {
    let (_root, mut s) = setup();
    assert!(s.run_command("track.add.audio", json!({})));
    let t = *s.project().tracks.keys().next().unwrap();
    s.head_fader_type(t);
    assert_eq!(s.ime_target(), Some(crate::interaction::ImeTarget::Head));
    s.ime_replace(None, "-3", false);
    s.ime_replace(None, "未確定", true);
    let before = s.ime_field().cloned().unwrap();
    assert_eq!(before.marked, "未確定");
    s.bind_window_io();
    held(&mut s);
    assert_eq!(s.ime_field().cloned().unwrap(), before);
    s.head_fader.entry = None;
    assert!(!s.human_interaction_active());
    let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
    finish(&mut s);
    retry.join().unwrap().unwrap();
}

#[test]
fn external_reads_preserve_palette_search_forms_and_menu_composition() {
    use crate::tools::Mods;
    for target in 0..4 {
        let (_root, mut s) = setup();
        let g = s.geometry(880.0, 600.0);
        match target {
            0 => {
                assert!(s.palette_key(&g, "k", Mods::ctrl()));
            }
            1 => {
                assert!(s.open_palette_form("track.rename", json!({})));
            }
            2 | 3 => {
                let row =
                    crate::context::Item::ask("Rename", "track.rename", json!({}), "name", "");
                s.open_context(vec![row; if target == 3 { 12 } else { 1 }], 10.0, 10.0);
                if target == 2 {
                    assert!(s.context_choose(&g, "Rename"));
                } else {
                    s.context_search();
                }
            }
            _ => unreachable!(),
        }
        s.ime_replace(None, "held", false);
        s.ime_replace(None, "未確定", true);
        let snapshot = |s: &Studio| {
            if let Some(p) = &s.palette {
                (p.field.value.clone(), p.field.marked.clone())
            } else {
                let f = s.ask_field().unwrap();
                (f.value.clone(), f.marked.clone())
            }
        };
        let before = snapshot(&s);
        assert_eq!(before.1, "未確定");
        s.bind_window_io();
        assert!(s.human_interaction_active());
        assert!(s.other_busy());
        held(&mut s);
        assert_eq!(snapshot(&s), before);
        s.ime_unmark();
        // Esc empties the words first, then closes.
        if target < 2 {
            assert!(s.palette_key(&g, "escape", Mods::NONE));
            assert!(s.palette_key(&g, "escape", Mods::NONE));
        } else {
            for _ in 0..3 {
                if s.ask_field().is_some() {
                    assert_eq!(s.ask_key("escape"), Some(true));
                }
            }
        }
        assert!(!s.human_interaction_active());
        let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        finish(&mut s);
        retry.join().unwrap().unwrap();
    }
}

#[test]
fn external_reads_preserve_note_move_and_resize_until_mouse_up_and_undo() {
    use crate::tools::Mods;
    for resize in [false, true] {
        let root = crate::shot::TestFolder::new("xirius-ui-review-");
        let mut s = Studio::sample();
        s.song.save_as(&root.path().join("song")).unwrap();
        let g = s.geometry(1440.0, 820.0);
        s.roll.center(&s.roll_ctx(&g).unwrap());
        let ctx = s.roll_ctx(&g).unwrap();
        let n = ctx.notes()[0];
        let original = (n.id, n.start, n.length, n.pitch);
        let v = s.roll.view(&ctx);
        let from = (
            v.x(n.start)
                + if resize {
                    v.px(n.length) - 1.0
                } else {
                    v.px(n.length) / 2.0
                },
            v.y(n.pitch) + v.row_h / 2.0,
        );
        let to = (from.0 + v.px(i64::from(ctx.project.ppq)), from.1);
        s.bind_window_io();
        let out = s.roll.down(&ctx, from.0, from.1, Mods::NONE, 1);
        s.apply_roll(&g, out);
        let out = s.roll.moved(&ctx, to.0, to.1, Mods::NONE);
        s.apply_roll(&g, out);
        assert!(s.roll.drag.is_some());
        let preview = s.roll.preview.changed[&original.0];
        let queued = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        assert!(!queued.is_finished());
        assert!(s.saving.is_none());
        s.browser.track_library = None;
        s.save_test_delay = crate::wait::OVERLAY_AFTER + Duration::from_millis(50);
        let look = request(&mut s, "track.list", json!({}), RunOptions::human());
        finish(&mut s);
        look.join().unwrap().unwrap();
        assert!(s.browser.track_library.is_none());
        assert!(s.roll.drag.is_some());
        let current = s.roll.preview.changed[&original.0];
        assert_eq!(
            (current.start, current.length, current.pitch),
            (preview.start, preview.length, preview.pitch)
        );
        s.save_test_delay = Duration::ZERO;
        let ctx = s.roll_ctx(&g).unwrap();
        let out = s.roll.up(&ctx, to.0, to.1, Mods::NONE);
        s.apply_roll(&g, out);
        let ctx = s.roll_ctx(&g).unwrap();
        let edited = ctx.notes().iter().find(|n| n.id == original.0).unwrap();
        assert_eq!(
            (edited.start, edited.length, edited.pitch),
            (preview.start, preview.length, preview.pitch)
        );
        assert_ne!((edited.start, edited.length), (original.1, original.2));
        s.idle();
        finish(&mut s);
        queued.join().unwrap().unwrap();
        // The queued edit and the person's drag are separate steps.
        s.run_command("history.undo", json!({}));
        finish(&mut s);
        assert!(
            s.roll_ctx(&g)
                .unwrap()
                .notes()
                .iter()
                .any(|n| n.id == original.0
                    && n.start == preview.start
                    && n.length == preview.length)
        );
        s.run_command("history.undo", json!({}));
        finish(&mut s);
        let ctx = s.roll_ctx(&g).unwrap();
        let restored = ctx.notes().iter().find(|n| n.id == original.0).unwrap();
        assert_eq!(
            (restored.start, restored.length, restored.pitch),
            (original.1, original.2, original.3)
        );
        let retry = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        finish(&mut s);
        retry.join().unwrap().unwrap();
    }
}

/// A look from outside in the middle of a drag (MCP-009) leaves the saved mark as it was.
#[test]
fn a_look_in_the_middle_of_a_drag_leaves_the_saved_mark_alone() {
    use crate::tools::Mods;
    let root = crate::shot::TestFolder::new("xirius-ui-review-");
    let mut s = Studio::sample();
    s.song.save_as(&root.path().join("song")).unwrap();
    let g = s.geometry(1440.0, 820.0);
    s.roll.center(&s.roll_ctx(&g).unwrap());
    let ctx = s.roll_ctx(&g).unwrap();
    let n = ctx.notes()[0];
    let v = s.roll.view(&ctx);
    let from = (
        v.x(n.start) + v.px(n.length) / 2.0,
        v.y(n.pitch) + v.row_h / 2.0,
    );
    let to = (from.0 + v.px(i64::from(ctx.project.ppq)), from.1);
    s.bind_window_io();
    let out = s.roll.down(&ctx, from.0, from.1, Mods::NONE, 1);
    s.apply_roll(&g, out);
    let out = s.roll.moved(&ctx, to.0, to.1, Mods::NONE);
    s.apply_roll(&g, out);
    assert!(s.roll.drag.is_some());
    looks_leave_the_saved_mark_alone(&mut s, "a drag");
    assert!(s.roll.drag.is_some(), "the drag goes on");
}

/// The window's close pressed while a look from outside runs on the worker beside a drag
/// (MCP-009) waits for it, and goes on once it is done, answered or refused (UI-282): the look
/// does not lose it.
#[test]
fn a_close_pressed_during_a_look_goes_on_once_the_look_is_done() {
    use crate::context::key_more::WindowAsk;
    use crate::tools::Mods;
    for (name, raw) in [
        ("track.list", json!({})),
        ("plugin.param.list", json!({"id": "plg_999999"})),
    ] {
        let root = crate::shot::TestFolder::new("xirius-ui-review-");
        let mut s = Studio::sample();
        s.song.save_as(&root.path().join("song")).unwrap();
        let g = s.geometry(1440.0, 820.0);
        s.roll.center(&s.roll_ctx(&g).unwrap());
        let ctx = s.roll_ctx(&g).unwrap();
        let n = ctx.notes()[0];
        let v = s.roll.view(&ctx);
        let from = (
            v.x(n.start) + v.px(n.length) / 2.0,
            v.y(n.pitch) + v.row_h / 2.0,
        );
        let to = (from.0 + v.px(i64::from(ctx.project.ppq)), from.1);
        s.bind_window_io();
        let out = s.roll.down(&ctx, from.0, from.1, Mods::NONE, 1);
        s.apply_roll(&g, out);
        let out = s.roll.moved(&ctx, to.0, to.1, Mods::NONE);
        s.apply_roll(&g, out);
        assert!(s.roll.drag.is_some());
        let _clock = TestClock::stopped();
        let call = request(&mut s, name, raw, RunOptions::human());
        assert!(s.saving.is_some(), "{name}: the look runs on the worker");
        s.close_knock.set(true);
        assert_eq!(s.take_window_ask(), Some(WindowAsk::Quit));
        assert!(!s.close_now(), "{name}: the close waits for the look");
        s.wait_for_save();
        let answered = call.join().unwrap();
        assert_eq!(answered.is_ok(), name == "track.list", "{name}");
        assert_eq!(
            s.window_ask,
            Some(WindowAsk::Quit),
            "{name}: the close goes on"
        );
    }
}

/// A look from outside answered on the worker while something else holds the song goes no
/// further than the AI: answered or refused, it says neither that the song could not be saved
/// nor that it was. Only a write says either (a refused look said 「保存できません」).
pub(crate) fn looks_leave_the_saved_mark_alone(s: &mut Studio, during: &str) {
    let mark = |s: &Studio| {
        (
            s.keep.failed.clone(),
            s.toast.as_ref().map(|t| (t.text.clone(), t.alert)),
            s.error.clone(),
        )
    };
    let ask = |s: &mut Studio, name: &str, raw: Value| {
        let _clock = TestClock::stopped();
        let call = request(s, name, raw, RunOptions::human());
        s.wait_for_save();
        call.join().unwrap()
    };
    // A save that failed before is still said to have failed after a look is answered.
    s.save_failed(&CmdError::io("ディスクがいっぱいです"));
    let before = mark(s);
    assert!(before.0.is_some() && before.1.is_some());
    let answered = ask(s, "track.list", json!({}));
    assert!(answered.is_ok(), "{during}: {:?}", answered.err());
    assert_eq!(mark(s), before, "{during}: an answered look");
    // Nothing failed: a refused look does not say the song could not be saved.
    s.keep.failed = None;
    s.toast = None;
    let before = mark(s);
    let refused = ask(s, "plugin.param.list", json!({"id": "plg_999999"}));
    assert!(refused.is_err(), "{during}: a look at no plugin is refused");
    assert_eq!(mark(s), before, "{during}: a refused look");
}

/// The AI's save refused before anything is written (its permission is 編集): the AI is told
/// why, and the screen's save is as it was. The song is not said to be unsaveable, and a close
/// asks whether to save it, the person able to (a refused save said 「保存できません」 and a
/// close offered only to go on without saving).
#[test]
fn the_ai_s_save_refused_by_its_permission_leaves_the_screen_s_save_alone() {
    let root = crate::shot::TestFolder::new("xirius-ui-review-");
    let mut s = Studio::sample();
    s.song.save_as(&root.path().join("song")).unwrap();
    s.bind_window_io();
    assert_eq!(
        s.song.session().ai_permission(),
        xirius_core::AiPermission::Edit
    );
    s.song
        .run("track.add.audio", json!({"name": "Unsaved"}))
        .unwrap();
    s.after_edit();
    assert_eq!(s.save_mark(), crate::keep::SaveMark::Unsaved);
    let call = request(&mut s, "project.save", json!({}), RunOptions::ai("AI"));
    s.wait_for_save();
    let refused = call.join().unwrap().expect_err("編集 does not save");
    assert_eq!(refused.code, xirius_core::error::ErrorCode::Denied);
    assert!(s.song.session().is_dirty());
    assert_eq!(s.keep.failed, None, "not said to be unsaveable");
    assert!(
        s.toast.as_ref().is_none_or(|t| !t.alert),
        "{:?}",
        s.toast.as_ref().map(|t| &t.text)
    );
    assert_eq!(s.save_mark(), crate::keep::SaveMark::Unsaved);
    // The close asks whether to save, and saving is there to choose.
    assert!(!s.request_close());
    let ask = s.save_question().expect("変更を保存しますか");
    assert!(!ask.new_song);

    // Allowed to save, and the write fails: said as for any save.
    let root = crate::shot::TestFolder::new("xirius-ui-review-");
    let mut s = Studio::sample();
    s.song.save_as(&root.path().join("song")).unwrap();
    s.bind_window_io();
    s.song
        .session_mut()
        .set_ai_permission(xirius_core::AiPermission::Save)
        .unwrap();
    s.song
        .run("track.add.audio", json!({"name": "Unsaved"}))
        .unwrap();
    s.after_edit();
    s.save_test_failure = true;
    let call = request(&mut s, "project.save", json!({}), RunOptions::ai("AI"));
    s.wait_for_save();
    assert!(call.join().unwrap().is_err());
    assert!(s.keep.failed.is_some(), "a write that failed is said");
    assert_eq!(s.save_mark(), crate::keep::SaveMark::Failed);
}

/// The window's close pressed while the AI's save runs on the worker waits for it, and goes on
/// once the save is refused (UI-282): the close asks whether to save, and is not lost.
#[test]
fn a_close_pressed_during_the_ai_s_refused_save_goes_on_to_ask_whether_to_save() {
    use crate::context::key_more::WindowAsk;
    let root = crate::shot::TestFolder::new("xirius-ui-review-");
    let mut s = Studio::sample();
    s.song.save_as(&root.path().join("song")).unwrap();
    s.bind_window_io();
    s.song
        .run("track.add.audio", json!({"name": "Unsaved"}))
        .unwrap();
    s.after_edit();
    let _clock = TestClock::stopped();
    let call = request(&mut s, "project.save", json!({}), RunOptions::ai("AI"));
    assert!(s.saving.is_some(), "the AI's save runs on the worker");
    s.close_knock.set(true);
    assert_eq!(s.take_window_ask(), Some(WindowAsk::Quit));
    assert!(!s.request_close(), "the close waits for the save");
    s.wait_for_save();
    let refused = call.join().unwrap().expect_err("編集 does not save");
    assert_eq!(refused.code, xirius_core::error::ErrorCode::Denied);
    assert_eq!(s.window_ask, Some(WindowAsk::Quit), "the close goes on");
    assert_eq!(s.take_window_ask(), Some(WindowAsk::Quit));
    assert!(!s.request_close());
    let ask = s.save_question().expect("変更を保存しますか");
    assert!(!ask.new_song);
}

#[test]
fn external_reads_and_automatic_adoption_preserve_held_pc_keys() {
    let (_root, mut s) = setup();
    let track = *s.project().tracks.keys().next().unwrap();
    s.pc_keys.down.push(("a".into(), track, 60, 60));
    s.bind_window_io();
    assert!(s.other_busy());
    held(&mut s);
    assert_eq!(s.pc_keys.down.len(), 1);
}

#[test]
fn picker_answers_keep_their_own_reservation_and_cannot_cross_songs() {
    let (_root, mut s) = setup();
    s.bind_window_io();
    let old = s.begin_picker();
    let current = s.begin_picker();
    assert!(!s.accept_picker(old));
    assert!(s.other_busy());
    held(&mut s);
    assert!(s.accept_picker(current));
    assert!(!s.human_interaction_active());
    let old_song = s.begin_picker();
    s.song = Song::empty();
    assert!(!s.accept_picker(old_song));
    assert!(!s.human_interaction_active());
}

#[test]
fn late_groove_results_cannot_replace_later_choices_or_editor_intent() {
    use crate::quantize_panel::QAct;
    for choice in 0..7 {
        let root = crate::shot::TestFolder::new("xirius-ui-review-");
        let mut s = Studio::sample();
        s.song.save_as(&root.path().join("song")).unwrap();
        s.song.load_settings(&root.path().join("settings"));
        let clip = s.selected_clip.unwrap().1;
        s.drawer_open = true;
        s.tab = crate::studio::DrawerTab::Roll;
        s.focus_arrange(false);
        let file = root.path().join("groove.mid");
        let mut midi = b"MThd".to_vec();
        midi.extend([0, 0, 0, 6, 0, 0, 0, 1, 0, 96]);
        midi.extend(b"MTrk");
        midi.extend([
            0, 0, 0, 12, 0, 0x90, 60, 80, 96, 0x80, 60, 0, 0, 0xff, 0x2f, 0,
        ]);
        std::fs::write(
            &file,
            if choice == 6 {
                b"invalid midi".to_vec()
            } else {
                midi
            },
        )
        .unwrap();
        s.quant.groove_on = true;
        s.bind_window_io();
        let (release, entered, _observe) = gate("groove_read", root.path());
        let _ui = xirius_core::io_test::forbid_ui_io();
        s.import_groove(&file).unwrap();
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        let g = s.geometry(880.0, 600.0);
        match choice {
            0 => {
                s.quant_action(&g, QAct::Groove(false));
            }
            1 => {
                s.quant_action(&g, QAct::Clip(clip));
            }
            2 => {
                s.quant_action(&g, QAct::Preset(0));
            }
            3 => {
                s.quant_action(&g, QAct::External);
            }
            4 => {
                s.quant_action(&g, QAct::Groove(false));
                s.quant_action(&g, QAct::Groove(true)); // Same value again still has newer intent.
            }
            5 => {
                s.focus_arrange(true);
                s.focus_arrange(false);
            }
            _ => {
                s.quant_action(&g, QAct::Groove(false));
            }
        }
        let latest = s.quant;
        let saved = s.song.session().state.view.roll.quantize.clone();
        let external = s.song.session().state.view.roll.external_groove.clone();
        let error = s.error.clone();
        release.release();
        let end = Instant::now() + Duration::from_secs(30);
        while s.view_read.groove.is_some() {
            s.poll_groove_import();
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        assert_eq!(s.quant, latest);
        assert_eq!(s.song.session().state.view.roll.quantize, saved);
        assert_eq!(s.song.session().state.view.roll.external_groove, external);
        assert_eq!(
            s.error, error,
            "stale failures do not replace newer feedback"
        );
    }
}

fn gate(
    operation: &'static str,
    source: &Path,
) -> (
    Release,
    mpsc::Receiver<()>,
    xirius_core::io_test::Observation,
) {
    let release = Release::new();
    let held = release.0.clone();
    let source = source.to_owned();
    let ui = std::thread::current().id();
    let (tx, entered) = mpsc::channel();
    let observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == operation && path.starts_with(&source) {
            assert_ne!(std::thread::current().id(), ui);
            let _ = tx.send(());
            drop(
                held.1
                    .wait_while(held.0.lock().unwrap(), |go| !*go)
                    .unwrap(),
            );
        }
        Ok(())
    }));
    (release, entered, observe)
}

fn callbacks(s: &mut Studio) {
    let _ui = xirius_core::io_test::forbid_ui_io();
    for _ in 0..4 {
        s.tick();
        s.idle();
        let g = s.geometry(880.0, 600.0);
        s.key(&g, "escape", false, false);
    }
}

/// A passive surface accepts edits. A held gesture keeps the job pending
/// while a look passes it. A remote copy still refuses the edit.
pub(crate) fn held(s: &mut Studio) {
    let call = request(s, "track.add.audio", json!({}), RunOptions::human());
    if s.song.shadow().is_some() {
        assert_eq!(
            call.join().unwrap().unwrap_err().message,
            crate::ai::FAR_EDIT
        );
    } else if s.gesture_active() {
        assert!(!call.is_finished());
        assert_eq!(s.song.waiting_ai.len(), 1);
        look_beside(s, "track.list");
        assert!(!call.is_finished());
        s.song.cancel_waiting_ai();
        assert!(call.join().unwrap().is_err());
        return;
    } else {
        finish(s);
        call.join().unwrap().unwrap();
    }
    look_beside(s, "track.list");
}

fn look_beside(s: &mut Studio, name: &str) -> RunResult {
    assert!(
        s.human_interaction_active(),
        "{name} is asked while the person works"
    );
    let _clock = TestClock::stopped();
    let call = request(s, name, json!({}), RunOptions::human());
    finish(s);
    let r = call.join().unwrap();
    r.unwrap_or_else(|e| panic!("{name} is answered while the person works: {e}"))
}

pub(crate) fn request(
    s: &mut Studio,
    name: &str,
    raw: Value,
    opts: RunOptions,
) -> std::thread::JoinHandle<Result<RunResult, CmdError>> {
    request_with_save(s, name, raw, opts, false)
}

pub(crate) fn request_with_save(
    s: &mut Studio,
    name: &str,
    raw: Value,
    opts: RunOptions,
    save: bool,
) -> std::thread::JoinHandle<Result<RunResult, CmdError>> {
    let (bridge, mut jobs) = xirius_mcp::bridge(xirius_session::commands::shared_registry());
    let name = name.to_owned();
    let call = std::thread::spawn(move || bridge.run(&name, raw.as_object().unwrap(), &opts, save));
    let end = Instant::now() + Duration::from_secs(30);
    let job = loop {
        if let Ok(job) = jobs.try_recv() {
            break job;
        }
        assert!(Instant::now() < end, "MCP receipt watchdog");
        std::thread::yield_now();
    };
    let _ui = xirius_core::io_test::forbid_ui_io();
    s.ai_job(job);
    call
}

pub(crate) fn finish(s: &mut Studio) {
    let end = Instant::now() + Duration::from_secs(30);
    while s.saving.is_some() || s.macro_run.is_some() {
        s.tick();
        s.idle();
        assert!(Instant::now() < end, "completion watchdog: {:?}", s.error);
        std::thread::yield_now();
    }
}

#[test]
fn places_commands_from_mcp_return_callbacks_while_reads_and_writes_are_held() {
    for name in xirius_session::places::NAMES {
        for operation in ["prefs_read", "prefs_write"] {
            if name == "location.list" && operation == "prefs_write" {
                continue;
            }
            let (root, mut s) = setup();
            let file = s.song.places_file.clone().unwrap();
            let raw = match name {
                "location.add" => json!({"path":root.path().join("song"),"name":"Added"}),
                "location.rename" => json!({"location":"Existing","name":"Renamed"}),
                "location.remove" => json!({"location":"Existing"}),
                "browser.favorite" | "browser.hide" => json!({"item":"Fixture","on":true}),
                "view.browser.hidden" => json!({"on":true}),
                _ => json!({}),
            };
            s.song
                .run(
                    "ai.permission.set",
                    json!({"level":if name=="location.list" {"read"} else {"save"}}),
                )
                .unwrap();
            s.bind_window_io();
            let (release, entered, _observe) = gate(operation, &file);
            let call = request(&mut s, name, raw, RunOptions::ai("fixture"));
            entered.recv_timeout(Duration::from_secs(30)).unwrap();
            callbacks(&mut s);
            assert!(
                !call.is_finished(),
                "no persistence receipt before I/O completes"
            );
            release.release();
            finish(&mut s);
            assert!(call.join().unwrap().is_ok(), "{name}");
        }
    }
}

#[test]
fn command_and_browser_writer_rebase_under_one_transaction_in_both_orders() {
    for command_first in [false, true] {
        let (_root, mut s) = setup();
        let file = s.song.places_file.clone().unwrap();
        let mut base = xirius_session::places::load(&file).unwrap();
        base.favourites.insert("Shared".into());
        xirius_session::places::save(&file, &base).unwrap();
        let mut next = base.clone();
        next.hidden.insert("Browser edit".into());
        next.favourites.remove("Shared");
        s.bind_window_io();
        let (release, entered, _observe) = gate("prefs_write", &file);
        let mut call = None;
        let mut ticket = None;
        if command_first {
            call = Some(request(
                &mut s,
                "browser.favorite",
                json!({"item":"Shared","on":true}),
                RunOptions::human(),
            ));
        } else {
            ticket = Some(crate::browser_prefs_save::submit(
                &file,
                base.clone(),
                next.clone(),
                None,
                Default::default(),
            ));
        }
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        if command_first {
            ticket = Some(crate::browser_prefs_save::submit(
                &file,
                base,
                next,
                None,
                Default::default(),
            ));
        } else {
            call = Some(request(
                &mut s,
                "browser.favorite",
                json!({"item":"Shared","on":true}),
                RunOptions::human(),
            ));
        }
        callbacks(&mut s);
        release.release();
        finish(&mut s);
        call.unwrap().join().unwrap().unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        while ticket.as_ref().unwrap().result().is_none() {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        assert!(ticket.unwrap().result().unwrap().is_ok());
        let disk = xirius_session::places::load(&file).unwrap();
        assert!(disk.hidden.contains("Browser edit"));
        assert_eq!(disk.favourites.contains("Shared"), !command_first);
    }
}

#[test]
fn batch_and_palette_reads_use_the_owner_and_failed_batches_revert() {
    for palette in [false, true] {
        let (root, mut s) = setup();
        s.bind_window_io();
        let (release, entered, _observe) = gate("pool_read_dir", root.path());
        let call = if palette {
            let g = s.geometry(880.0, 600.0);
            let _ui = xirius_core::io_test::forbid_ui_io();
            assert!(s.palette_query(&g, "file.list", json!({})));
            None
        } else {
            Some(request(
                &mut s,
                "ai.batch",
                json!({"commands":[
                    {"command":"file.list","args":{}},
                    {"command":"track.add.audio","args":{"name":"Must revert"}},
                    {"command":"no.such.command","args":{}}
                ]}),
                RunOptions::human(),
            ))
        };
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        callbacks(&mut s);
        release.release();
        finish(&mut s);
        if let Some(call) = call {
            assert!(call.join().unwrap().is_err());
        } else {
            assert!(
                s.palette
                    .as_ref()
                    .and_then(|p| p.form.as_ref())
                    .is_some_and(|f| f.output)
            );
        }
        assert!(!s.project().tracks.values().any(|t| t.name == "Must revert"));
    }
}

#[test]
fn macros_resume_on_the_real_session_and_close_the_group_after_async_steps() {
    for before in [false, true] {
        let (root, mut s) = setup();
        let mut steps = vec![
            "version.list".into(),
            "track.add.audio --name MacroTrack".into(),
        ];
        if before {
            steps.insert(0, "track.add.audio --name BeforeAsync".into());
        }
        s.song.settings().lock().unwrap().macros.set("Async", steps);
        s.bind_window_io();
        let (release, entered, _observe) = gate("store_version_list", root.path());
        let g = s.geometry(880.0, 600.0);
        {
            let _ui = xirius_core::io_test::forbid_ui_io();
            assert!(s.run_macro(&g, "Async"));
        }
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        callbacks(&mut s);
        assert!(!s.project().tracks.values().any(|t| t.name == "MacroTrack"));
        {
            let _ui = xirius_core::io_test::forbid_ui_io();
            assert!(
                s.song
                    .run("track.add.audio", json!({"name":"Forbidden preview"}))
                    .is_err()
            );
        }
        release.release();
        finish(&mut s);
        assert!(
            s.project().tracks.values().any(|t| t.name == "MacroTrack"),
            "{:?}",
            s.error
        );
        s.run_command("track.add.audio", json!({"name":"After"}));
        s.run_command("history.undo", json!({}));
        finish(&mut s);
        assert!(!s.project().tracks.values().any(|t| t.name == "After"));
        assert!(s.project().tracks.values().any(|t| t.name == "MacroTrack"));
        s.run_command("history.undo", json!({}));
        finish(&mut s);
        assert!(!s.project().tracks.values().any(|t| t.name == "MacroTrack"));
        assert!(!s.project().tracks.values().any(|t| t.name == "BeforeAsync"));
    }
}

#[test]
fn cancelled_cleanup_receives_its_cache_without_replacing_a_later_popup() {
    let (root, mut s) = setup();
    for dir in xirius_session::record::take_folders(&s.project().media, &s.song.dir().unwrap()) {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("unused.wav"), b"fixture").unwrap();
    }
    s.bind_window_io();
    let (release, entered, _observe) = gate("cleanup_list", root.path());
    let _ui = xirius_core::io_test::forbid_ui_io();
    assert!(s.open_cleanup());
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    let g = s.geometry(880.0, 600.0);
    s.key(&g, "escape", false, false);
    s.open_popup(crate::popup::PopupKind::Grid, Rect::default());
    let id = s.popup.as_ref().unwrap().intent_id;
    release.release();
    let end = Instant::now() + Duration::from_secs(30);
    while s.view_read.cleanup.job.is_some() {
        s.tick();
        s.idle();
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
    assert_eq!(s.popup.as_ref().unwrap().intent_id, id);
}

#[test]
fn accepted_and_refused_tokens_keep_permission_and_one_use_rules_on_the_worker() {
    for yes in [false, true] {
        let (root, mut s) = setup();
        let source = root.path().join("song/spare.wav");
        std::fs::write(&source, b"fixture").unwrap();
        s.song
            .run("ai.permission.set", json!({"level":"edit"}))
            .unwrap();
        s.song
            .session_mut()
            .set_confirm(xirius_core::session::Confirm {
                save: true,
                ..Default::default()
            });
        let held = s
            .ai_run(
                "file.rename",
                json!({"path":"spare.wav","name":"renamed.wav"})
                    .as_object()
                    .unwrap(),
                &RunOptions::ai("fixture"),
            )
            .unwrap();
        let token = held.decision.expect("file changes require approval").token;
        s.bind_window_io();
        let (release, entered, _observe) = gate("file_rename", root.path());
        let raw = json!({"token":token,"answer":if yes {"yes"}else{"no"}});
        let call = request(&mut s, "ai.decide", raw.clone(), RunOptions::human());
        if yes {
            entered.recv_timeout(Duration::from_secs(30)).unwrap();
            callbacks(&mut s);
        }
        release.release();
        finish(&mut s);
        call.join().unwrap().unwrap();
        assert_eq!(source.exists(), !yes);
        assert_eq!(root.path().join("song/renamed.wav").exists(), yes);
        let repeated = request(&mut s, "ai.decide", raw, RunOptions::human());
        finish(&mut s);
        assert!(repeated.join().unwrap().is_err());
    }
}

#[test]
fn a_failed_macro_step_stops_the_tail_and_closes_the_real_group() {
    let (root, mut s) = setup();
    s.song.settings().lock().unwrap().macros.set(
        "Failure",
        vec![
            "track.add.audio --name BeforeFailure".into(),
            "version.list".into(),
            "track.add.audio --name MustNotRun".into(),
        ],
    );
    s.bind_window_io();
    let (release, entered, _gate) = gate("store_version_list", root.path());
    let source = root.path().to_owned();
    let _fail = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "store_version_list" && path.starts_with(&source) {
            return Err(std::io::Error::other("fixture read refused"));
        }
        Ok(())
    }));
    let g = s.geometry(880.0, 600.0);
    s.run_macro(&g, "Failure");
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    callbacks(&mut s);
    release.release();
    finish(&mut s);
    assert!(s.error.is_some());
    assert!(
        s.project()
            .tracks
            .values()
            .any(|t| t.name == "BeforeFailure")
    );
    assert!(!s.project().tracks.values().any(|t| t.name == "MustNotRun"));
    s.run_command("track.add.audio", json!({"name":"AfterFailure"}));
    s.run_command("history.undo", json!({}));
    finish(&mut s);
    assert!(
        s.project()
            .tracks
            .values()
            .any(|t| t.name == "BeforeFailure")
    );
    assert!(
        !s.project()
            .tracks
            .values()
            .any(|t| t.name == "AfterFailure")
    );
}

#[test]
fn inline_helpers_and_session_dry_runs_cannot_reintroduce_file_io() {
    let (_root, mut s) = setup();
    s.bind_window_io();
    let _ui = xirius_core::io_test::forbid_ui_io();
    for name in ["location.list", "file.list", "ai.batch", "version.list"] {
        assert!(s.song.run(name, json!({})).is_err(), "{name}");
    }
    assert!(s.song.check("location.list", json!({})).unwrap());
    assert!(s.song.check("file.list", json!({})).unwrap());
}

#[test]
fn edits_resume_in_order_after_composition_and_only_deleted_targets_close() {
    let (_root, mut s) = setup();
    let track = s
        .song
        .run("track.add.audio", json!({"name":"Original"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    s.bind_window_io();
    s.input_map.name = Some(crate::track_name::Name {
        track,
        field: crate::settings::Field::new(crate::settings::FieldId::Search, "unfinished".into()),
    });
    s.ime_replace(None, "未確定", true);
    let add = |s: &mut Studio, name: &str| {
        request(
            s,
            "track.add.audio",
            json!({"name":name}),
            RunOptions::human(),
        )
    };
    let first = add(&mut s, "First");
    look_beside(&mut s, "track.list");
    assert!(!first.is_finished());
    s.ime_unmark();
    let before = s.ime_field().unwrap().clone();
    let second = add(&mut s, "Second");
    assert_eq!(s.song.waiting_ai.len(), 2);
    s.idle();
    let third = add(&mut s, "Third");
    drain(&mut s);
    for call in [first, second, third] {
        call.join().unwrap().unwrap();
    }
    let p = s.project();
    let names: Vec<_> = p
        .tracks
        .values()
        .filter(|t| matches!(t.name.as_str(), "First" | "Second" | "Third"))
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(names, ["First", "Second", "Third"]);
    assert_eq!(s.ime_field().unwrap(), &before);
    s.open_channel(track);
    s.open_popup(crate::popup::PopupKind::Color(track), Rect::default());
    let delete = request(
        &mut s,
        "track.delete",
        json!({"ids":[track]}),
        RunOptions::human(),
    );
    finish(&mut s);
    delete.join().unwrap().unwrap();
    assert!(s.channel.is_none() && s.input_map.name.is_none() && s.popup.is_none());
}

fn drain(s: &mut Studio) {
    let end = Instant::now() + Duration::from_secs(15);
    while !s.song.waiting_ai.is_empty() || s.saving.is_some() {
        s.idle();
        assert!(Instant::now() < end);
    }
}

#[test]
fn queued_edits_end_when_the_song_or_window_goes() {
    for close in [true, false] {
        let (_root, mut s) = setup();
        s.pointer_held = true;
        let edit = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        assert_eq!(s.song.waiting_ai.len(), 1);
        if close {
            s.request_close();
        } else {
            s.song = Song::empty();
        }
        assert!(edit.join().unwrap().is_err());
        s.pointer_held = false;
        drain(&mut s);
        assert_eq!(s.project().tracks.len(), 1);
    }
}

#[test]
fn questions_and_real_saves_still_refuse_edits() {
    for state in 0..3 {
        let (_root, mut s) = setup();
        s.bind_window_io();
        let mut save = None;
        match state {
            0 => s.ask_save(crate::unsaved::After::Close, false, Default::default()),
            1 => {
                s.recovery = Some(crate::recovery_card::Card {
                    steps: 3,
                    last: None,
                    at_ms: 0,
                    draft: false,
                    hover: None,
                })
            }
            _ => {
                save = Some(request(
                    &mut s,
                    "project.save",
                    json!({}),
                    RunOptions::human(),
                ));
                assert!(s.saving.is_some());
            }
        }
        let edit = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
        assert!(s.song.waiting_ai.is_empty());
        finish(&mut s);
        assert!(edit.join().unwrap().is_err());
        if let Some(save) = save {
            save.join().unwrap().unwrap();
        }
        assert_eq!(s.project().tracks.len(), 1);
    }
}

#[test]
fn pending_receipts_finish_in_screen_delivery_order_without_retries() {
    let (_root, mut s) = setup();
    s.bind_window_io();
    s.pointer_held = true;
    let (bridge, mut jobs) = xirius_mcp::bridge(xirius_session::commands::shared_registry());
    let gateway =
        xirius_mcp::Gateway::hosted(bridge, "test", xirius_mcp::Scope::Edit).with_save(false);
    for name in ["z", "a", "z"] {
        let args = json!({"name":name,"request_key":name,"wait_ms":1});
        let (value, error) = gateway
            .call("track_add_audio", args.as_object().unwrap())
            .unwrap();
        assert!(!error);
        assert_eq!(value["pending"], true);
        assert_eq!(value["receipt"]["state"], "accepted");
    }
    while let Ok(job) = jobs.try_recv() {
        s.ai_job(job);
    }
    assert_eq!(s.song.waiting_ai.len(), 2);
    look_beside(&mut s, "track.list");
    s.pointer_held = false;
    drain(&mut s);
    let end = Instant::now() + Duration::from_secs(10);
    for id in ["z", "a"] {
        while gateway.receipt(id).unwrap()["receipt"]["state"] != "completed" {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
    }
    let p = s.project();
    let names: Vec<_> = p
        .tracks
        .values()
        .filter(|t| matches!(t.name.as_str(), "a" | "z"))
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(names, ["z", "a"]);
}

#[test]
fn a_clip_menu_stays_until_the_clip_is_deleted() {
    let mut s = Studio::sample();
    let g = s.geometry(1440., 880.);
    let (track, clip) = s.selected_clip.unwrap();
    assert!(s.clip_context(&g, track, clip, 350., 230.));
    s.bind_window_io();
    let add = request(&mut s, "track.add.audio", json!({}), RunOptions::human());
    finish(&mut s);
    add.join().unwrap().unwrap();
    assert!(s.context_open());
    assert_eq!(s.selected_clip, Some((track, clip)));
    let delete = request(
        &mut s,
        "clip.delete",
        json!({"ids":[clip]}),
        RunOptions::human(),
    );
    finish(&mut s);
    delete.join().unwrap().unwrap();
    assert!(!s.context_open());
    assert!(s.selected_clip.is_none() && !s.arrange.clips.contains(&(track, clip)));
}

#[test]
fn reads_that_change_selection_or_playback_wait_for_release() {
    for name in ["select.all", "transport.play"] {
        let mut s = Studio::sample();
        s.bind_window_io();
        s.pointer_held = true;
        let call = request(&mut s, name, json!({}), RunOptions::human());
        assert_eq!(s.song.waiting_ai.len(), 1);
        s.pointer_held = false;
        drain(&mut s);
        let result = call.join().unwrap();
        if name == "transport.play" {
            // The test has no audio output. Only the player can return this error.
            assert!(result.unwrap_err().message.contains("オーディオ出力"));
        } else {
            result.unwrap();
        }
    }
}

pub(crate) type EditCall = std::thread::JoinHandle<Result<RunResult, CmdError>>;

pub(crate) fn queue_edits(s: &mut Studio) -> Vec<EditCall> {
    queue_many(s, 50)
}

pub(crate) fn queue_many(s: &mut Studio, count: usize) -> Vec<EditCall> {
    s.bind_window_io();
    s.save_test_delay = crate::wait::OVERLAY_AFTER + Duration::from_millis(50);
    let calls = (0..count)
        .map(|_| request(s, "track.add.audio", json!({}), RunOptions::human()))
        .collect();
    assert_eq!(s.song.waiting_ai.len(), count - 1);
    calls
}

pub(crate) fn check_drag_priority(s: &mut Studio, calls: Vec<EditCall>) {
    assert!(s.gesture_active());
    s.poll_saving();
    assert!(s.saving.is_none());
    assert_eq!(s.song.waiting_ai.len(), 49);
    s.song.cancel_waiting_ai();
    for (i, call) in calls.into_iter().enumerate() {
        assert_eq!(call.join().unwrap().is_ok(), i == 0);
    }
}

#[test]
fn main_drag_runs_after_the_first_of_fifty_ai_edits() {
    use crate::side_shots::{at, button, mid, moved};
    let desk = crate::save_flow_tests::Desk::new();
    let win = desk.open(Studio::new(Song::empty()));
    let (x, y, calls) = {
        let mut s = win.studio.borrow_mut();
        let g = s.geometry(
            1280.,
            800. - xirius_design::Layout::TOP_BAR_H - xirius_design::Layout::BOTTOM_BAR_H,
        );
        let (x, y) = mid(s.side_edge(&g, crate::side_edge::Side::Head).unwrap());
        (x, y, queue_edits(&mut s))
    };
    win.window.dispatch(button(true, at(x, y), 1));
    win.window.dispatch(moved(at(x + 30., y), true));
    {
        let mut s = win.studio.borrow_mut();
        s.wait_for_save();
        assert!(s.input_pending());
        s.poll_saving();
        assert!(s.saving.is_none());
    }
    win.window.draw();
    {
        let mut s = win.studio.borrow_mut();
        assert!(!s.input_pending());
        assert!(s.side_size.drag.is_some());
        check_drag_priority(&mut s, calls);
    }
    win.window.dispatch(button(false, at(x + 30., y), 1));
    assert!(win.studio.borrow().side_size.drag.is_none());
}
