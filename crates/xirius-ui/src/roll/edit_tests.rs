use super::*;
use crate::{
    studio::{Geometry, Studio},
    tools::{Mods, Tool},
};

fn fixture() -> (Studio, Geometry) {
    let mut s = Studio::sample();
    let g = s.geometry(1440.0, 820.0);
    let c = s.roll_ctx(&g).unwrap();
    s.song
        .run("note.delete", json!({"ids":[c.clip.id.to_string()]}))
        .unwrap();
    s.song.run("note.put",json!({"clip":c.clip.id.to_string(),"notes":[{"at":960,"pitch":60,"length":960,"velocity":70},{"at":1920,"pitch":60,"length":960,"velocity":90}]})).unwrap();
    s.resized(&g);
    s.roll.center(&s.roll_ctx(&g).unwrap());
    (s, g)
}

fn gesture(
    s: &mut Studio,
    g: &Geometry,
    from: (f32, f32),
    to: (f32, f32),
    mods: Mods,
    clicks: u32,
) {
    let c = s.roll_ctx(g).unwrap();
    let out = s.roll.down(&c, from.0, from.1, mods, clicks);
    s.apply_roll(g, out);
    let c = s.roll_ctx(g).unwrap();
    let out = s.roll.moved(&c, to.0, to.1, mods);
    s.apply_roll(g, out);
    let c = s.roll_ctx(g).unwrap();
    let out = s.roll.up(&c, to.0, to.1, mods);
    s.apply_roll(g, out);
    assert!(s.error.is_none(), "{:?}", s.error);
}

#[test]
fn low_notes_and_basic_arrow_disable_vertical_zones_but_keep_edges() {
    let (mut s, g) = fixture();
    for (height, extended) in [(10.0, true), (24.0, false)] {
        s.roll.row_h = height;
        s.roll.extended = extended;
        s.roll.center(&s.roll_ctx(&g).unwrap());
        let c = s.roll_ctx(&g).unwrap();
        let v = s.roll.view(&c);
        let n = c.notes()[0];
        for y in [v.y(n.pitch) + 1.0, v.y(n.pitch) + height - 1.0] {
            assert_eq!(
                s.roll
                    .hit_note(&c, &v, v.x(n.start) + v.px(n.length) / 2.0, y),
                Some((n.id, Zone::Body))
            );
        }
        assert_eq!(
            s.roll
                .hit_note(&c, &v, v.x(n.start) + 1.0, v.y(n.pitch) + height / 2.0),
            Some((n.id, Zone::EdgeL))
        );
    }
}

#[test]
fn velocities_move_relatively_and_become_the_next_drawn_velocity() {
    let (mut s, g) = fixture();
    s.roll.extended = true;
    let c = s.roll_ctx(&g).unwrap();
    s.roll.selected = c.notes().iter().map(|n| n.id).collect();
    let v = s.roll.view(&c);
    let from = (v.x(1440), v.y(60) + 1.0);
    gesture(&mut s, &g, from, (from.0, from.1 - 10.0), Mods::NONE, 1);
    let c = s.roll_ctx(&g).unwrap();
    assert_eq!(
        c.notes().iter().map(|n| n.velocity).collect::<Vec<_>>(),
        [81, 101]
    );
    assert_eq!(s.roll.next_vel, 81);
    let from = (v.x(1440), v.y(60) + 7.0);
    gesture(
        &mut s,
        &g,
        from,
        (from.0, from.1 + 10.0),
        Mods {
            ctrl: true,
            alt: true,
            ..Mods::NONE
        },
        1,
    );
    assert_eq!(
        s.roll_ctx(&g)
            .unwrap()
            .notes()
            .iter()
            .map(|n| n.velocity)
            .collect::<Vec<_>>(),
        [70, 90]
    );
    // The next drawn velocity is the one of the note the drag held, not the first selected.
    let from = (v.x(2400), v.y(60) + 1.0);
    gesture(&mut s, &g, from, (from.0, from.1 - 10.0), Mods::NONE, 1);
    assert_eq!(s.roll.next_vel, 101);
}

#[test]
fn the_bottom_of_a_note_boundary_joins_and_one_undo_restores_both() {
    let (mut s, g) = fixture();
    s.roll.extended = true;
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(1920), v.y(60) + v.row_h - 1.0);
    gesture(&mut s, &g, p, p, Mods::NONE, 1);
    let c = s.roll_ctx(&g).unwrap();
    assert_eq!(c.notes().len(), 1);
    assert_eq!(c.notes()[0].length, 1920);
    assert!(s.song.undo());
    assert_eq!(s.roll_ctx(&g).unwrap().notes().len(), 2);
}

#[test]
fn double_click_deletes_and_creates_at_the_quantize_length() {
    let (mut s, g) = fixture();
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(1440), v.y(60) + 7.0);
    gesture(&mut s, &g, p, p, Mods::NONE, 2);
    assert_eq!(s.roll_ctx(&g).unwrap().notes().len(), 1);
    let p = (v.x(3360), v.y(62) + 7.0);
    gesture(&mut s, &g, p, p, Mods::NONE, 2);
    let c = s.roll_ctx(&g).unwrap();
    assert!(
        c.notes()
            .iter()
            .any(|n| n.pitch == 62 && n.length == c.tools.snap.grid)
    );
}

#[test]
fn keyboard_shift_selects_pitch_without_audition_and_drag_tracks_pitch() {
    let (mut s, g) = fixture();
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let f = s.roll.frame(c.body);
    let p = (f.keys.x + 12.0, v.y(60) + 7.0);
    gesture(&mut s, &g, p, p, Mods::shift(), 1);
    assert_eq!(s.roll.selected.len(), 2);
    assert!(s.roll.audition.is_none());
    let out = s.roll.down(&c, p.0, p.1, Mods::NONE, 1);
    s.apply_roll(&g, out);
    assert_eq!(s.roll.audition, Some(60));
    let out = s.roll.moved(&c, p.0, p.1 - v.row_h * 2.0, Mods::NONE);
    s.apply_roll(&g, out);
    assert_eq!(s.roll.audition, Some(62));
    let out = s.roll.up(&c, p.0, p.1, Mods::NONE);
    s.apply_roll(&g, out);
    assert!(s.roll.audition.is_none());
}

/// The roll's part moved to bar 3 and the view scrolled back to the song's start, so there is
/// room before the part.
fn room_before(s: &mut Studio, g: &Geometry, tool: Tool) {
    let (_, id) = s.selected_clip.unwrap();
    s.song
        .run("clip.move", json!({"ids":[id.to_string()],"to":7680}))
        .unwrap();
    s.tool = tool;
    s.roll.beat_px = 24.0;
    let c = s.roll_ctx(g).unwrap();
    s.roll.sync(&c);
    s.roll.scroll.0 = -s.roll.view(&c).px(c.clip.start);
}

#[test]
fn the_pencil_dragged_before_a_part_creates_a_new_part_and_selects_it() {
    let (mut s, g) = fixture();
    let (track, old) = s.selected_clip.unwrap();
    room_before(&mut s, &g, Tool::Draw);
    let parts = s.project().tracks[&track].clips.len();
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(-1920), v.y(61) + 7.0);
    gesture(&mut s, &g, p, (v.x(-960), p.1), Mods::NONE, 1);
    assert_eq!(s.project().tracks[&track].clips.len(), parts + 1);
    assert_ne!(s.selected_clip.unwrap().1, old);
    let c = s.roll_ctx(&g).unwrap();
    assert!(c.notes().is_empty());
    assert_eq!((c.clip.start, c.clip.length), (7680 - 1920, 960));
}

#[test]
fn the_arrow_dragged_outside_a_part_selects_notes_and_makes_no_part() {
    // EDT-141: only the pencil makes a part. Before the part or past its end, the arrow's drag
    // is a marquee over the notes and the history does not move.
    let (mut s, g) = fixture();
    let (track, id) = s.selected_clip.unwrap();
    room_before(&mut s, &g, Tool::Select);
    let parts = s.project().tracks[&track].clips.len();
    let steps = s.song.steps();
    let len = s.roll_ctx(&g).unwrap().clip.length;
    for (from, to) in [(-1920, -960), (len + 960, len + 1920)] {
        let c = s.roll_ctx(&g).unwrap();
        let v = s.roll.view(&c);
        let p = (v.x(from), v.y(61) + 7.0);
        let out = s.roll.down(&c, p.0, p.1, Mods::NONE, 1);
        s.apply_roll(&g, out);
        assert_eq!(s.roll.drag.as_ref().map(|d| d.mode), Some(Mode::Marquee));
        let c = s.roll_ctx(&g).unwrap();
        let out = s.roll.moved(&c, v.x(to), p.1, Mods::NONE);
        s.apply_roll(&g, out);
        let c = s.roll_ctx(&g).unwrap();
        let out = s.roll.up(&c, v.x(to), p.1, Mods::NONE);
        s.apply_roll(&g, out);
        assert!(s.error.is_none(), "{:?}", s.error);
    }
    assert_eq!(s.project().tracks[&track].clips.len(), parts);
    assert_eq!(s.song.steps(), steps);
    assert_eq!(s.selected_clip, Some((track, id)));
}

#[test]
fn empty_click_switches_to_the_part_under_the_pointer() {
    let (mut s, g) = fixture();
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let track = s.selected_clip.unwrap().0;
    let id = s
        .song
        .run(
            "clip.add.midi",
            json!({"track":track.to_string(),"at":c.clip.start+2400,"length":960}),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p = (v.x(2500), v.y(63) + 7.0);
    assert!(s.roll_press(&g, p.0, p.1, Mods::NONE, 1));
    // Overlapping parts prefer the active one; an adjacent part is unambiguous.
    s.song
        .run(
            "clip.move",
            json!({"ids":[id],"to":c.clip.start+c.clip.length}),
        )
        .unwrap();
    s.roll.beat_px = 24.0;
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(c.clip.length + 240), v.y(63) + 7.0);
    assert!(s.roll_press(&g, p.0, p.1, Mods::NONE, 1));
    assert_eq!(s.selected_clip.unwrap().1.to_string(), id);
    assert!(s.roll.selected.is_empty());
}

#[test]
fn an_empty_click_on_overlapping_parts_switches_to_the_one_on_top() {
    // Either order in the track's list: the part added last is painted over the other, and the
    // roll moves to it (UI-375).
    for later_first in [false, true] {
        let (mut s, g) = fixture();
        s.roll.beat_px = 24.0;
        let c = s.roll_ctx(&g).unwrap();
        let track = s.selected_clip.unwrap().0;
        let end = c.clip.start + c.clip.length;
        let mut add = |at: i64| {
            s.song
                .run(
                    "clip.add.midi",
                    json!({"track":track.to_string(),"at":at,"length":1920}),
                )
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let (early, late) = if later_first {
            let late = add(end + 1920);
            (add(end + 960), late)
        } else {
            let early = add(end + 960);
            (early, add(end + 1920))
        };
        let top = if later_first { early } else { late };
        let c = s.roll_ctx(&g).unwrap();
        let v = s.roll.view(&c);
        let p = (v.x(end + 2400 - c.clip.start), v.y(63) + 7.0);
        assert!(s.roll_press(&g, p.0, p.1, Mods::NONE, 1));
        assert_eq!(s.selected_clip.unwrap().1.to_string(), top);
    }
}

#[test]
fn shift_q_restores_timing_after_q_and_alt_q() {
    let (mut s, g) = fixture();
    let c = s.roll_ctx(&g).unwrap();
    let id = c.notes()[0].id;
    s.song
        .run(
            "note.set",
            json!({"notes":[{"id":id.to_string(),"start":977}]}),
        )
        .unwrap();
    s.roll.selected = std::collections::BTreeSet::from([id]);
    for m in [Mods::alt(), Mods::NONE, Mods::shift()] {
        assert!(s.edit_key(&g, "q", m));
    }
    assert_eq!(s.roll_ctx(&g).unwrap().note(id).unwrap().start, 977);
}

/// The arrow starts basic (2026-10-21). The key "1" on the arrow and the setting both switch it
/// between basic and extended, the setting follows the key, and only extended puts the velocity
/// strip on the top of a note. "1" with another tool picked takes the arrow back without
/// switching it. Each step is a row, on one studio.
#[test]
fn the_arrow_key_and_setting_switch_basic_and_extended_and_the_velocity_strip_follows() {
    type Step = fn(&mut Studio, &Geometry);
    fn set(s: &mut Studio, mode: &str) {
        s.rec_set(
            "prefs.set",
            json!({"key": "edit.arrow.mode", "value": mode}),
        );
        s.apply_edit_prefs();
    }
    let (mut s, g) = fixture();
    s.roll.row_h = 24.0;
    s.roll.center(&s.roll_ctx(&g).unwrap());
    let rows: [(&str, Step, bool); 7] = [
        (
            "as it starts",
            |s, _| {
                s.apply_edit_prefs();
            },
            false,
        ),
        (
            "key 1",
            |s, g| assert!(s.edit_key(g, "1", Mods::NONE)),
            true,
        ),
        (
            "key 1 again",
            |s, g| assert!(s.edit_key(g, "1", Mods::NONE)),
            false,
        ),
        ("the setting to extended", |s, _| set(s, "extended"), true),
        ("the setting to basic", |s, _| set(s, "basic"), false),
        (
            "key 1 once more",
            |s, g| assert!(s.edit_key(g, "1", Mods::NONE)),
            true,
        ),
        (
            "key 1 with the pencil picked",
            |s, g| {
                s.tool = Tool::Draw;
                s.edit_key(g, "1", Mods::NONE);
            },
            true,
        ),
    ];
    let mut failures = Vec::new();
    for (row, step, extended) in rows {
        step(&mut s, &g);
        let mode = s
            .song
            .settings()
            .lock()
            .unwrap()
            .prefs
            .text("edit.arrow.mode");
        let c = s.roll_ctx(&g).unwrap();
        let v = s.roll.view(&c);
        let n = c.notes()[0];
        let top = s
            .roll
            .hit_note(
                &c,
                &v,
                v.x(n.start) + v.px(n.length) / 2.0,
                v.y(n.pitch) + 1.0,
            )
            .map(|(_, z)| z);
        let want = (
            extended,
            if extended { "extended" } else { "basic" },
            Some(if extended { Zone::Velocity } else { Zone::Body }),
        );
        let got = (s.roll.extended, mode.as_str(), top);
        if got != want {
            failures.push(format!("{row}: {got:?}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "the arrow's mode: {failures:#?}");
}

#[test]
fn mousemap_file_changes_the_temporary_eraser_without_changing_the_picked_tool() {
    let (mut s, g) = fixture();
    let dir_tmp = tempfile::Builder::new()
        .prefix("xirius-edit3-mousemap-")
        .tempdir()
        .unwrap();
    let dir = dir_tmp.path().join("edit3-mousemap");
    std::fs::create_dir_all(&dir).unwrap();
    let mut map = xirius_prefs::Mousemap::default();
    map.set("roll.select.hold", "Alt", "tool:erase").unwrap();
    std::fs::write(dir.join("mousemap.toml"), map.to_toml()).unwrap();
    s.song.load_settings(&dir);
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(1440), v.y(60) + 7.0);
    gesture(&mut s, &g, p, p, Mods::alt(), 1);
    assert_eq!(s.roll_ctx(&g).unwrap().notes().len(), 1);
    assert_eq!(s.tool, Tool::Select);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn both_editor_settings_and_quantize_panels_remain_independent() {
    use crate::{
        popup::{Action, PopupKind},
        quantize_panel::{Field, QAct},
        studio::Rect,
        tools::SnapMode,
    };
    let (mut s, g) = fixture();
    s.open_popup(PopupKind::Grid, Rect::default());
    s.popup_action(&g, Action::GridValue("1/8"));
    s.popup_action(&g, Action::Snap(false));
    s.popup = None;
    assert_eq!(s.song.grid_for("arrange"), "1/16");
    assert!(s.song.snap_for("arrange"));
    s.quant_action(&g, QAct::Step(Field::Start, false));
    assert_eq!(s.quant.start, 95);
    s.save_quant_settings();
    s.arrange.focus = true;
    s.open_popup(PopupKind::Grid, Rect::default());
    s.popup_action(&g, Action::GridValue("1/4"));
    s.quant_action(&g, QAct::Step(Field::End, true));
    assert_eq!(s.quant.start, 100);
    assert_eq!(s.quant.end, 5);
    s.popup = None;
    s.arrange.focus = false;
    s.choose_editor();
    assert_eq!(s.quant.start, 95);
    assert_eq!(s.quant.end, 0);
    assert_eq!(s.song.grid_for("roll"), "1/8");
    assert_eq!(s.roll_grid_mode(), SnapMode::Quantize);
}

#[test]
fn scale_marks_follow_the_selected_root_and_mode() {
    let (mut s, _) = fixture();
    s.run_command("view.scale", json!({"root":2,"scale":"minor"}));
    assert!(s.roll.in_scale(62));
    assert!(s.roll.in_scale(65));
    assert!(!s.roll.in_scale(66));
    s.run_command("view.scale", json!({"scale":"off"}));
    assert!(!s.roll.in_scale(62));
}

#[test]
fn keyboard_hover_requests_redraw_when_the_pitch_changes() {
    let (mut s, g) = fixture();
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let x = s.roll.frame(c.body).keys.x + 10.0;
    assert!(s.roll.moved(&c, x, v.y(60) + 7.0, Mods::NONE).redraw);
    assert!(s.roll.moved(&c, x, v.y(61) + 7.0, Mods::NONE).redraw);
}

#[test]
fn imported_midi_groove_and_panel_settings_survive_save_and_open() {
    use crate::quantize_panel::{Field, QAct};
    let (mut s, g) = fixture();
    let root_tmp = tempfile::Builder::new()
        .prefix("xirius-ui-groove-")
        .tempdir()
        .unwrap();
    let root = root_tmp.path().join("ui-groove");
    std::fs::create_dir_all(&root).unwrap();
    let mut bytes = b"MThd".to_vec();
    bytes.extend([0, 0, 0, 6, 0, 0, 0, 1, 0, 96]);
    bytes.extend(b"MTrk");
    bytes.extend([
        0, 0, 0, 12, 0, 0x90, 60, 80, 96, 0x80, 60, 0, 0, 0xff, 0x2f, 0,
    ]);
    let file = root.join("groove.mid");
    std::fs::write(&file, bytes).unwrap();
    s.import_groove(&file).unwrap();
    s.quant_action(&g, QAct::Step(Field::End, true));
    let expected = s.quant;
    s.song.save_as(&root.join("song")).unwrap();
    s.song.open(&root.join("song")).unwrap();
    s.choose_editor();
    assert_eq!(s.quant, expected);
    assert_eq!(
        s.song
            .session()
            .state
            .view
            .roll
            .external_groove
            .as_ref()
            .unwrap()
            .hits,
        [(0, 80)]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_velocity_setting_is_what_the_pencil_draws_and_last_keeps_the_edited_one() {
    let (mut s, g) = fixture();
    s.rec_set(
        "prefs.set",
        json!({"key": "edit.draw.velocity-value", "value": "64"}),
    );
    s.apply_edit_prefs();
    assert_eq!(s.roll.next_vel, 64);
    s.tool = Tool::Draw;
    let c = s.roll_ctx(&g).unwrap();
    let v = s.roll.view(&c);
    let p = (v.x(3360), v.y(62) + 7.0);
    gesture(&mut s, &g, p, p, Mods::NONE, 1);
    let c = s.roll_ctx(&g).unwrap();
    let drawn: Vec<u8> = c
        .notes()
        .iter()
        .filter(|n| n.pitch == 62)
        .map(|n| n.velocity)
        .collect();
    assert_eq!(drawn, [64]);
    // 「前回の値」: a new value in the settings leaves the velocity used last.
    s.rec_set(
        "prefs.set",
        json!({"key": "edit.draw.velocity", "value": "last"}),
    );
    s.rec_set(
        "prefs.set",
        json!({"key": "edit.draw.velocity-value", "value": "30"}),
    );
    s.apply_edit_prefs();
    assert_eq!(s.roll.next_vel, 64);
}
