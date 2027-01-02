//! The zoom-out limits approved in the zoom-record mock (UI-395..UI-397).
use crate::arrange::Arrange;
use crate::studio::RowParts;
use crate::tree::{Row, RowKind};
use xirius_core::id::TrackId;
use xirius_core::model::{Track, TrackKind};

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
