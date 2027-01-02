//! The zoom-out limits approved in the zoom-record mock (UI-395..UI-397).
use crate::arrange::Arrange;
use crate::studio::{CompactMark, Rect, RowParts, compact_track_marks};
use crate::tree::{Row, RowKind, one_line_rows};
use xirius_core::id::TrackId;
use xirius_core::model::{Track, TrackKind};

fn head_row(kind: RowKind, h: f32) -> Row {
    Row {
        kind,
        bus: None,
        depth: 0,
        parent: None,
        block: 0,
        y: 0.0,
        h,
        round_top: false,
        round_bottom: false,
        tall: false,
        lanes: 0,
        rec_h: 0.0,
        job_h: 0.0,
        head_w: 216.0,
    }
}

#[test]
fn track_height_steps_leave_the_new_floor_and_rejoin_the_old_ladder() {
    assert_eq!(Arrange::step_track_h(20.0, 1.0), 24.0);
    assert_eq!(Arrange::step_track_h(24.0, 1.0), 32.0);
    assert_eq!(Arrange::step_track_h(32.0, 1.0), 40.0);
    assert_eq!(Arrange::step_track_h(48.0, 1.0), 56.0);
    assert_eq!(Arrange::step_track_h(56.0, -1.0), 48.0);
    assert_eq!(Arrange::step_track_h(32.0, -1.0), 24.0);
    assert_eq!(Arrange::step_track_h(24.0, -1.0), 20.0);
    assert_eq!(Arrange::step_track_h(20.0, -1.0), 20.0);
}

#[test]
fn a_compact_track_head_keeps_only_the_one_line_controls() {
    let track = Track::new(TrackId(1), TrackKind::Audio, "Audio");
    let row = Row {
        kind: RowKind::Track(track.id),
        bus: None,
        depth: 0,
        parent: None,
        block: 0,
        y: 0.0,
        h: 20.0,
        round_top: false,
        round_bottom: false,
        tall: false,
        lanes: 0,
        rec_h: 0.0,
        job_h: 0.0,
        head_w: 216.0,
    };
    let p = RowParts::at(&row, 216.0);
    assert_eq!(p.mute.unwrap().w, 20.0);
    assert_eq!(p.mute.unwrap().h, 16.0);
    assert_eq!(p.icon.w, 16.0);
    assert_eq!(p.meter.unwrap().h, 14.0);
    assert!(p.keys.is_none() && p.widen.is_none() && p.output.is_none());
    assert!(p.auto.is_none() && p.freeze.is_none() && p.fader.is_none());
    assert_eq!(p.solo.unwrap().x, p.mute.unwrap().x + 23.0);
    assert_eq!(p.arm.unwrap().x, p.solo.unwrap().x + 23.0);
}

#[test]
fn ruler_numbers_continue_thinning_by_powers_of_two_past_sixteen_bars() {
    assert_eq!(crate::ruler::bar_every(1.0), 64);
    assert_eq!(crate::ruler::bar_every(0.5), 128);
    assert_eq!(crate::ruler::bar_every(0.2), 256);
    assert_eq!(crate::ruler::bar_every(0.125), 512);
}

#[test]
fn zoomed_out_bar_lines_keep_at_least_sixteen_pixels_and_match_numbered_bars() {
    use crate::tools::{Meter, Snap};
    let m = Meter::plain(960, 0.5);
    let lines = crate::grid_lines::lines(&Snap::default(), &m, 0, 960 * 4 * 130);
    let bars: Vec<_> = lines
        .iter()
        .filter(|l| l.tier == xirius_design::GridTier::Bar)
        .map(|l| l.tick)
        .collect();
    assert!(bars.len() > 2);
    for w in bars.windows(2) {
        let px = m.px((w[1] - w[0]) as f64);
        assert!(px >= 16.0, "{w:?}: {px}");
    }
    let tm = m.time.clone();
    let labels = crate::ruler::labels(&tm, 960, 0.5, false, 0, 960 * 4 * 130);
    for mark in labels.iter().filter(|m| m.bar) {
        assert!(bars.contains(&mark.tick), "{} not in {bars:?}", mark.tick);
    }
}

#[test]
fn the_new_minima_are_the_approved_values() {
    assert_eq!(Arrange::TRACK_H_MIN, 20.0);
    assert_eq!(crate::studio::Studio::BEAT_W_MIN, 0.5);
    assert_eq!(crate::roll::ROW_H_MIN, 4.0);
}

fn note(start: i64, length: i64, pitch: u8) -> xirius_core::model::Note {
    xirius_core::model::Note {
        id: xirius_core::id::NoteId(1),
        start,
        length,
        pitch,
        velocity: 100,
        muted: false,
        ai: false,
    }
}

#[test]
fn compact_marks_follow_the_old_write_light_and_freezing() {
    use xirius_core::auto::AutoMode;
    use xirius_core::model::{Frozen, TrackKind};
    let mut tr = xirius_core::model::Track::new(xirius_core::id::TrackId(7), TrackKind::Audio, "T");
    let row = head_row(RowKind::Track(tr.id), 20.0);
    for mode in [AutoMode::Off, AutoMode::Read, AutoMode::Touch] {
        tr.auto_mode = mode;
        assert!(
            !compact_track_marks(&row, 200.0, &tr, false)
                .iter()
                .any(|(m, _)| *m == CompactMark::Write),
            "{mode:?} must not show write"
        );
    }
    for mode in [AutoMode::Latch, AutoMode::Write] {
        tr.auto_mode = mode;
        assert!(
            compact_track_marks(&row, 200.0, &tr, false)
                .iter()
                .any(|(m, _)| *m == CompactMark::Write),
            "{mode:?} must show write"
        );
    }
    tr.auto_mode = AutoMode::Read;
    tr.monitor = true;
    assert!(
        compact_track_marks(&row, 200.0, &tr, false)
            .iter()
            .any(|(m, _)| *m == CompactMark::Monitor)
    );
    tr.monitor = false;
    tr.frozen = Some(Frozen {
        file: "f.wav".into(),
        start: 0,
    });
    assert!(
        compact_track_marks(&row, 200.0, &tr, false)
            .iter()
            .any(|(m, _)| *m == CompactMark::Freeze)
    );
    assert!(compact_track_marks(&row, 200.0, &tr, true).is_empty());
}

#[test]
fn rows_at_56_and_64_keep_the_two_line_layout() {
    let id = xirius_core::id::TrackId(8);
    for h in [56.0, 64.0] {
        let row = head_row(RowKind::Track(id), h);
        assert!(!one_line_rows(row.h));
        let p = RowParts::of(&row);
        assert_eq!(p.icon, Rect::new(8.0, RowParts::LINE_1_Y, 24.0, 24.0));
        assert_eq!(p.mute.unwrap().y, RowParts::LINE_2_Y);
        assert_eq!(p.mute.unwrap().w, xirius_design::Layout::TOGGLE);
    }
}

#[test]
fn clip_names_leave_at_row_34_and_return_at_35() {
    for (row_h, want) in [(34.0, false), (35.0, true), (36.0, true)] {
        let r = Rect::new(0.0, 0.0, 120.0, row_h - 2.0);
        assert_eq!(crate::draw::clip_parts(row_h, r).0, want, "row {row_h}");
    }
}

#[test]
fn fractional_trackpad_steps_add_up_to_one_notch() {
    let one = crate::arrange::Arrange::step_track_h(20.0, 1.0);
    let mut h = 20.0;
    for _ in 0..4 {
        h = crate::arrange::Arrange::step_track_h(h, 0.25);
    }
    assert_eq!(h, one);
    assert_eq!(h, h.round());
}

#[test]
fn compact_drum_names_prioritize_notes_and_shift_by_half_pixels() {
    let rows: Vec<_> = (0..5)
        .map(|i| (40 + i as u8, 10.0 + i as f32 * 4.0))
        .collect();
    let used = [40, 41].into_iter().collect();
    let placed = crate::roll::paint::compact_drum_name_positions(&rows, &used, None, 5.0, 100.0);
    let at = |p: u8| placed.iter().find(|x| x.0 == p).map(|x| x.1);
    assert!(at(40).is_some(), "the first note row is placed");
    assert!(
        at(41).is_none(),
        "the next note row gives way when even 3 px cannot separate them"
    );
    let home = 10.0;
    assert!((at(40).unwrap() - home).abs() <= 3.0);
    assert!((at(40).unwrap() * 2.0).fract().abs() < 0.01);
    let hovered =
        crate::roll::paint::compact_drum_name_positions(&rows, &used, Some(43), 5.0, 100.0);
    assert_eq!(hovered.iter().find(|x| x.0 == 43).unwrap().1, 22.0);
    for (pitch, center) in hovered {
        if pitch != 43 && ![40, 41].contains(&pitch) {
            assert_eq!(center, 10.0 + f32::from(pitch - 40) * 4.0);
        }
    }
}

#[test]
fn note_bodies_keep_normal_size_and_shrink_only_below_ten() {
    use crate::roll::{Rows, View};
    let v = |rows, row_h| View {
        grid: Rect::new(0.0, 0.0, 100.0, 100.0),
        ppq: 960.0,
        beat_px: 16.0,
        row_h,
        scroll: (0.0, 0.0),
        rows,
    };
    for row_h in [14.0, 10.0] {
        let key =
            crate::roll::paint::note_body(&v(Rows::KEYS, row_h), Rect::new(0.0, 0.0, 20.0, row_h));
        assert_eq!(key.h, row_h - 2.0);
        let drum = crate::roll::paint::note_body(
            &v(Rows::ordered([36]), row_h),
            Rect::new(0.0, 0.0, row_h, row_h),
        );
        assert_eq!((drum.w, drum.h), (row_h, row_h - 2.0));
    }
    let key = crate::roll::paint::note_body(&v(Rows::KEYS, 4.0), Rect::new(0.0, 0.0, 20.0, 4.0));
    assert_eq!((key.y, key.h), (0.5, 3.0));
    let drum =
        crate::roll::paint::note_body(&v(Rows::ordered([36]), 4.0), Rect::new(0.0, 0.0, 8.0, 4.0));
    assert_eq!((drum.w, drum.h), (8.0, 5.0));
}

#[test]
fn miniature_notes_join_only_later_notes_even_when_unsorted() {
    let ppq = 960;
    let beat = 0.5;
    let notes = vec![
        note(960, 900, 60),
        note(0, 900, 60),
        note(480, 900, 61),
        note(0, 900, 62),
    ];
    let w = crate::draw::mini_note_widths(&notes, ppq, beat);
    assert!(w[1] <= 0.5 + 0.001, "pitch 60 joins its later note");
    assert!(w[2] > 0.5, "different pitches do not join");
    assert!(w[3] > 0.5, "same-start notes do not become width zero");
}

#[test]
fn recording_clips_and_takes_keep_valid_compact_geometry_at_the_zoom_limits() {
    for row_h in [20.0, 28.0, 40.0] {
        for beat_w in [0.5, 2.76] {
            let r = Rect::new(0.0, 0.0, 160.0, row_h - 2.0);
            let (named, name_h, inner) = crate::draw::clip_parts(row_h, r);
            for v in [
                r.x, r.y, r.w, r.h, name_h, inner.x, inner.y, inner.w, inner.h,
            ] {
                assert!(v.is_finite(), "row {row_h} beat {beat_w}: {v}");
            }
            assert!(inner.w >= 0.0 && inner.h >= 0.0);
            assert!(inner.y + inner.h <= r.bottom() + 0.01);
            if row_h < 35.0 {
                assert!(!named, "row {row_h} keeps the name and recording dot off");
            }
            let notes = vec![
                note(0, 120, 60),
                note(240, 240, 64),
                note(300, 120, 60),
                note(960, 480, 67),
            ];
            let widths = crate::draw::mini_note_widths(&notes, 960, beat_w);
            assert_eq!(widths.len(), notes.len());
            for w in widths {
                assert!(w.is_finite() && w > 0.0, "row {row_h} beat {beat_w}: {w}");
            }
        }
    }
}

#[test]
fn numbered_bars_have_lines_in_a_mixed_meter_and_thinning_is_capped() {
    use crate::tools::{Meter as ViewMeter, Snap};
    use std::sync::Arc;
    use xirius_core::tempo::TempoMap;
    use xirius_core::time::{Meter, TimeMap};
    let time = Arc::new(TimeMap::new(
        960,
        &[(1, Meter { num: 4, den: 4 }), (9, Meter { num: 2, den: 4 })],
    ));
    for beat_px in [0.5, 1.0, 2.76, 8.0, 16.0] {
        let m = ViewMeter {
            ppq: 960,
            time: time.clone(),
            tempo: Arc::new(TempoMap::new(960, &[])),
            beat_px,
        };
        let last = time.bar_start(20);
        let lines = crate::grid_lines::lines(&Snap::default(), &m, 0, last);
        let bars: Vec<_> = lines
            .iter()
            .filter(|l| l.tier == xirius_design::GridTier::Bar)
            .map(|l| l.tick)
            .collect();
        let labels = crate::ruler::labels(&time, 960, beat_px, false, 0, last);
        for mark in labels.iter().filter(|m| m.bar) {
            assert!(
                bars.contains(&mark.tick),
                "beat {beat_px}: label {} has no line in {bars:?}",
                mark.tick
            );
        }
    }
    assert_eq!(crate::ruler::bar_every(0.0), 1 << 30);
    assert_eq!(crate::ruler::power_two_step(f32::NAN, 16.0), 1 << 30);
}
