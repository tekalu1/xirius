//! The note grid, keyboard and controller lanes, including drag previews.
use super::lanes::y_of;
use super::{Ctx, LaneKind, NoteView, Roll};
use crate::draw::{Align, Pen};
use crate::studio::{Rect, Studio};
use gpui::Hsla;
use xirius_core::model::CtrlShape;
use xirius_core::model::Note;
use xirius_core::time::Tick;
use xirius_design::{FontSize, Radius, Weight};

/// The spinner in a lit key whose instrument is not ready yet (ENG-064).
const WAIT_SPINNER: f32 = 12.0;

/// Place compact drum names: the hovered row first, rows with notes next
/// (those may shift by up to 3 px), then the remaining rows. Positions are row
/// centers, clamped 5 px inside the keys column.
pub(crate) fn compact_drum_name_positions(
    rows: &[(u8, f32)],
    used: &std::collections::HashSet<i32>,
    hover_pitch: Option<i32>,
    low: f32,
    high: f32,
) -> Vec<(u8, f32)> {
    fn put(
        pitch: u8,
        center: f32,
        slack: f32,
        low: f32,
        high: f32,
        placed: &mut Vec<(u8, f32)>,
    ) -> bool {
        let free = |at: f32| placed.iter().all(|(_, q)| (at - q).abs() >= 9.99);
        let mut d = 0.0;
        while d <= slack + 0.01 {
            for off in if d == 0.0 { vec![0.0] } else { vec![-d, d] } {
                let at = (center + off).clamp(low, high);
                if (at - center).abs() <= slack.max(5.0) && free(at) {
                    placed.push((pitch, at));
                    return true;
                }
            }
            d += 0.5;
        }
        false
    }
    let mut placed = Vec::new();
    if let Some(h) = hover_pitch {
        for (pitch, center) in rows.iter().copied() {
            if i32::from(pitch) == h {
                put(pitch, center, 0.0, low, high, &mut placed);
            }
        }
    }
    for (pitch, center) in rows.iter().copied() {
        if used.contains(&i32::from(pitch)) && hover_pitch != Some(i32::from(pitch)) {
            put(pitch, center, 3.0, low, high, &mut placed);
        }
    }
    for (pitch, center) in rows.iter().copied() {
        if !placed.iter().any(|(p, _)| *p == pitch) {
            put(pitch, center, 0.0, low, high, &mut placed);
        }
    }
    placed
}

pub fn paint(pen: &mut Pen, studio: &Studio, body: Rect) {
    let Some(target) = studio.roll_target() else {
        return;
    };
    let mut shown_clip = target.clip.clone();
    if let Some((_, end)) = studio.live_target_span(target.track.id, &target.clip) {
        shown_clip.length = end - shown_clip.start;
    }
    let (mousemap, prefs) = {
        let settings = studio
            .song
            .settings()
            // design-lint: allow(ui-blocking-io) PRJ-030/031: memory-only snapshot/queue; producers release this mutex before I/O.
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (settings.mousemap.clone(), settings.prefs.clone())
    };
    let ctx = Ctx {
        mousemap,
        prefs,
        maps: studio.meters.of(&studio.project(), studio.roll.beat_px),
        project: studio.project(),
        clip: shown_clip,
        tools: studio.roll_tools(),
        shape: studio.song.session().state.view.draw_shape,
        body,
        drum: studio.roll_drum(),
        drum_rows: studio.roll_drum_rows(),
        others: studio.roll_parts(),
    };
    let roll = &studio.roll;
    let f = roll.frame(body);
    let v = roll.view(&ctx);
    // The notes' grid and each lane's share the lines.
    let lines = grid_lines(roll, &ctx);
    super::ruler::paint_ruler(pen, studio, roll, &ctx, &f);
    let all_selected = roll.selected.len() == ctx.notes().len() && ctx.others.is_empty();
    let selected = |id| all_selected || roll.selected.contains(id);
    let color = pen.c.tracks[crate::draw::track_color(&target.track)];
    let live_notes = live_note_views(studio, target.track.id, &ctx, &v);
    pen.mask(f.grid, |pen| {
        for pitch in v.rows.pitches() {
            let y = v.y(pitch);
            if y + v.row_h < f.grid.y || y >= f.grid.bottom() {
                continue;
            }
            let black = if v.drums() {
                v.rows.rank(pitch) % 2 == 1
            } else {
                matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
            };
            pen.fill(
                Rect::new(f.grid.x, y, f.grid.w, v.row_h),
                if black { pen.c.surface_0 } else { pen.c.paper },
            );
        }
        let notes_grid = super::parts::edged(lines.clone(), &ctx);
        crate::grid_lines::paint(pen, &notes_grid, f.grid.y, f.grid.h, |t| v.x(t));
        super::ruler::paint_veil(pen, studio, roll, &ctx, &f);
        super::ruler::paint_shade(pen, studio, roll, &ctx, &f);
        super::parts::paint(pen, roll, &ctx, &v, &f);
        let started = std::time::Instant::now();
        let mut ends = [f32::NEG_INFINITY; 128];
        let ai = super::ai::Notes::new(studio, ctx.clip.id, ctx.ppq());
        // What can be on screen; a glide shows notes away from where the song has them.
        let shown: Vec<&Note> = if ai.moving() {
            ctx.notes().iter().collect()
        } else {
            roll.visible_notes(&ctx, &v)
        };
        let disjoint = roll.preview.ghosts.is_empty()
            && !ai.moving()
            && shown.iter().all(|n| {
                let n = roll.shown(n);
                let end = &mut ends[usize::from(n.pitch)];
                let r = super::notes::note_rect(&v, &n);
                let clear = r.x >= *end;
                *end = r.right();
                clear
            });
        let mute_target = roll.mute_target(&ctx);
        let paint_notes = |pen: &mut Pen| {
            for n in shown.iter().copied() {
                if roll.preview.erasing.contains(&n.id) {
                    continue;
                }
                let mut view = roll.shown(n);
                if mute_target == Some(n.id) {
                    view.muted = !view.muted;
                }
                ai.paint(pen, &v, n, view, note_face(selected(&n.id), color, pen.c));
            }
            for n in &roll.preview.ghosts {
                note(pen, &v, *n, pen.c.ring);
            }
            for n in &live_notes {
                note(pen, &v, *n, note_face(false, color, pen.c));
            }
        };
        if disjoint {
            pen.layer(f.grid, paint_notes);
        } else {
            paint_notes(pen);
        }
        roll.disjoint_notes.set(disjoint);
        if let Some((id, rel)) = roll.cut_line(&ctx)
            && let Some(n) = ctx.notes().iter().find(|n| n.id == id)
        {
            let r = super::notes::note_rect(&v, &roll.shown(n));
            let x = v.x(rel).round();
            let ink = pen.c.ink_strong;
            pen.mask(f.grid, |pen| {
                pen.fill(Rect::new(x, r.y - 3.0, 1.0, r.h + 6.0), ink);
            });
        }
        if let Some((_, band)) = roll.zone_band(&ctx) {
            let ring = pen.c.ring;
            pen.mask(f.grid, |pen| pen.round(band, ring, Radius::Pill));
        }
        roll.note_paint_us.set(started.elapsed().as_micros() as u64);
        if let Some((a, b)) = roll.preview.marquee {
            let a = v.screen_point(a.0, a.1);
            let b = v.screen_point(b.0, b.1);
            let mut tint = pen.c.ring;
            tint.a = 0.2;
            pen.fill(
                Rect::new(
                    a.0.min(b.0),
                    a.1.min(b.1),
                    (a.0 - b.0).abs(),
                    (a.1 - b.1).abs(),
                ),
                tint,
            );
        }
    });
    super::ruler::paint_playhead(pen, studio, roll, &ctx, &f);
    // The lit key's instrument is opening again (ENG-064).
    let waiting = studio.roll_key_waiting();
    let spin = studio.spin();
    let spinner = |pen: &mut Pen, face: Rect, color| {
        let d = WAIT_SPINNER.min(face.h);
        let r = Rect::new(
            face.x + (face.w - d) / 2.0,
            face.y + (face.h - d) / 2.0,
            d,
            d,
        );
        pen.icon_turned("spinner", r, color, spin);
    };
    pen.mask(f.keys, |pen| {
        pen.fill(f.keys, pen.c.surface_0);
        let mut key_labels = Vec::new();
        for pitch in v.rows.pitches() {
            let y = v.y(pitch);
            if y + v.row_h < f.keys.y || y >= f.keys.bottom() {
                continue;
            }
            if v.drums() {
                let hover = roll.pointer.is_some_and(|(x, py)| {
                    f.keys.contains(x, py) && v.pitch_at(py) == i32::from(pitch)
                });
                let lit = roll.audition == Some(pitch) || hover;
                let row = Rect::new(f.keys.x, y + 0.5, f.keys.w - 2.0, v.row_h - 1.0);
                pen.round(
                    row,
                    if lit { pen.c.sel } else { pen.c.surface_2 },
                    Radius::Xs,
                );
                let ink = if lit { pen.c.ink_strong } else { pen.c.ink };
                if v.row_h >= 10.0 {
                    pen.mask(row, |pen| {
                        pen.text(
                            &ctx.drum_name(pitch),
                            FontSize::Micro,
                            Weight::Medium,
                            ink,
                            Rect::new(row.x + 6.0, row.y, row.w - 8.0, row.h),
                            Align::Left,
                        );
                    });
                }
                if lit && waiting == Some(pitch) {
                    let end = Rect::new(row.right() - row.h - 2.0, row.y, row.h, row.h);
                    spinner(pen, end, ink);
                }
                continue;
            }
            let black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let hover = roll.pointer.is_some_and(|(x, py)| {
                f.keys.contains(x, py) && v.pitch_at(py) == i32::from(pitch)
            });
            let lit = roll.audition == Some(pitch) || hover;
            let face = if lit {
                pen.c.ring
            } else if black {
                pen.c.key_black
            } else {
                pen.c.key_white
            };
            let key_gap = if v.row_h >= 10.0 { 0.5 } else { 0.25 };
            let key = Rect::new(
                f.keys.x,
                y + key_gap,
                f.keys.w * if black { 0.62 } else { 0.97 },
                (v.row_h - key_gap * 2.0).max(0.5),
            );
            pen.round(key, face, Radius::Xs);
            if lit && waiting == Some(pitch) {
                spinner(pen, key, pen.c.on_fill);
            }
            if roll.in_scale(pitch) {
                pen.round(
                    if v.row_h >= 10.0 {
                        Rect::new(f.keys.x + f.keys.w - 9.0, y + v.row_h / 2.0 - 2.5, 5.0, 5.0)
                    } else {
                        Rect::new(f.keys.x + f.keys.w - 7.0, y + v.row_h / 2.0 - 1.5, 3.0, 3.0)
                    },
                    pen.c.ring,
                    Radius::Xs,
                );
            }
            if pitch % 12 == 0 {
                if v.row_h >= 10.0 {
                    pen.text(
                        &super::pitch_name(pitch),
                        FontSize::Micro,
                        Weight::Medium,
                        if lit {
                            pen.c.key_label_lit
                        } else {
                            pen.c.key_label
                        },
                        Rect::new(f.keys.x, y, f.keys.w - 5.0, v.row_h),
                        Align::Right,
                    );
                } else {
                    key_labels.push((pitch, y, lit));
                }
            }
        }
        if v.row_h < 10.0 && !v.drums() {
            let key_right = f.keys.x + f.keys.w * 0.97;
            for (pitch, y, lit) in key_labels {
                let name = super::pitch_name(pitch);
                let tw = pen.measure(&name, FontSize::Micro, Weight::Medium);
                let ty = (y + v.row_h / 2.0 - 5.0)
                    .clamp(f.keys.y, (f.keys.bottom() - 10.0).max(f.keys.y));
                let back = Rect::new(key_right - 3.0 - tw - 2.0, ty, tw + 5.0, 10.0);
                pen.fill(back, if lit { pen.c.ring } else { pen.c.key_white });
                pen.text(
                    &name,
                    FontSize::Micro,
                    Weight::Medium,
                    if lit {
                        pen.c.key_label_lit
                    } else {
                        pen.c.key_label
                    },
                    Rect::new(f.keys.x, ty, key_right - 3.0 - f.keys.x, 10.0),
                    Align::Right,
                );
            }
        }
        if v.drums() && v.row_h < 10.0 {
            let rows_h = v.rows.pitches().count() as f32 * v.row_h;
            pen.fill(
                Rect::new(f.keys.x, f.keys.y, f.keys.w - 2.0, f.keys.h.min(rows_h)),
                pen.c.surface_2,
            );
            let notes: std::collections::HashSet<i32> =
                ctx.notes().iter().map(|n| i32::from(n.pitch)).collect();
            let hover_pitch = roll
                .pointer
                .and_then(|(x, py)| (f.keys.contains(x, py)).then(|| v.pitch_at(py)));
            let rows: Vec<_> = v
                .rows
                .pitches()
                .map(|pitch| {
                    let center = v.y(pitch) + v.row_h / 2.0;
                    (pitch, center)
                })
                .filter(|(_, center)| *center > f.keys.y && *center < f.keys.bottom())
                .collect();
            for (pitch, center) in &rows {
                if hover_pitch == Some(i32::from(*pitch)) {
                    pen.fill(
                        Rect::new(f.keys.x, center - v.row_h / 2.0, f.keys.w - 2.0, v.row_h),
                        pen.c.surface_3,
                    );
                }
            }
            let low = f.keys.y + 5.0;
            let high = f.keys.bottom() - 5.0;
            let placed = compact_drum_name_positions(&rows, &notes, hover_pitch, low, high);
            for (pitch, center) in placed {
                let lit = hover_pitch == Some(i32::from(pitch));
                pen.text(
                    &ctx.drum_name(pitch),
                    FontSize::Micro,
                    Weight::Medium,
                    if lit { pen.c.ink_strong } else { pen.c.ink },
                    Rect::new(f.keys.x + 6.0, center - 6.0, f.keys.w - 8.0, 12.0),
                    Align::Left,
                );
            }
            for pitch in v.rows.pitches() {
                let y = v.y(pitch);
                if y + v.row_h < f.keys.y || y >= f.keys.bottom() {
                    continue;
                }
                let hover = roll.pointer.is_some_and(|(x, py)| {
                    f.keys.contains(x, py) && v.pitch_at(py) == i32::from(pitch)
                });
                if (roll.audition == Some(pitch) || hover) && waiting == Some(pitch) {
                    let row = Rect::new(f.keys.x, y + 0.5, f.keys.w - 2.0, v.row_h - 1.0);
                    let end = Rect::new(row.right() - row.h - 2.0, row.y, row.h, row.h);
                    spinner(pen, end, pen.c.ink);
                }
            }
        }
    });
    pen.fill(f.strip, pen.c.surface_1);
    if !roll.lanes_folded {
        pen.icon("plus", f.plus, pen.c.ink);
    }
    pen.icon(
        if roll.lanes_folded {
            "chevron-up"
        } else {
            "chevron-down"
        },
        f.fold,
        pen.c.ink,
    );
    crate::draw::toggle_button(pen, studio, f.follow, "follow", studio.follow.on, false);
    super::zoom::paint(pen, roll, &f);
    if !roll.lanes_folded {
        for (i, r) in f.tabs.iter().enumerate() {
            pen.mask(*r, |pen| {
                let ink = super::lanemark::tab(pen, *r, i == roll.active_lane);
                pen.text(
                    &roll.lanes[i].kind.name(),
                    FontSize::Caption,
                    Weight::Medium,
                    ink,
                    *r,
                    Align::Center,
                );
            });
        }
    }
    for lb in &f.lanes {
        let kind = roll.lanes[lb.index].kind;
        super::lanemark::head(pen, lb, roll.active_lane == lb.index);
        pen.fill(lb.plot, pen.c.surface_0);
        pen.icon(
            if lb.folded {
                "chevron-right"
            } else {
                "chevron-down"
            },
            lb.fold,
            pen.c.ink,
        );
        label(
            pen,
            &kind.name(),
            Rect::new(lb.head.x + 17.0, lb.head.y, lb.head.w - 17.0, lb.head.h),
        );
        if lb.folded {
            continue;
        }
        pen.mask(lb.plot, |pen| {
            crate::grid_lines::paint(pen, &lines, lb.plot.y, lb.plot.h, |t| v.x(t));
            match kind {
                LaneKind::Velocity => {
                    let mut painted = std::collections::HashSet::new();
                    for n in roll.visible_notes(&ctx, &v) {
                        let nview = roll.shown(n);
                        let x = v.x(nview.start);
                        if x < lb.plot.x || x > lb.plot.right() {
                            continue;
                        }
                        let y = y_of(kind, &lb.plot, i32::from(nview.velocity));
                        if !painted.insert((x.to_bits(), y.to_bits(), selected(&n.id))) {
                            continue;
                        }
                        let col = note_face(selected(&n.id), color, pen.c);
                        // design-lint: allow(one-sided-edge) ベロシティの棒は、ノートの値を表す線（面の端の帯ではない）
                        pen.fill(Rect::new(x, y, 2.0, lb.plot.bottom() - y - 3.0), col);
                        pen.round(Rect::new(x - 2.0, y - 2.0, 6.0, 4.0), col, Radius::Xs);
                    }
                    for n in &live_notes {
                        let x = v.x(n.start);
                        if x < lb.plot.x || x > lb.plot.right() {
                            continue;
                        }
                        let y = y_of(kind, &lb.plot, i32::from(n.velocity));
                        let col = note_face(false, color, pen.c);
                        // design-lint: allow(one-sided-edge) 録音中のベロシティの棒は、ノートの値を表す線
                        pen.fill(Rect::new(x, y, 2.0, lb.plot.bottom() - y - 3.0), col);
                        pen.round(Rect::new(x - 2.0, y - 2.0, 6.0, 4.0), col, Radius::Xs);
                    }
                    if let Some(h) = roll.velocity_handles(&ctx, &v, &lb.plot) {
                        let mut line = pen.c.ring;
                        line.a = 0.5;
                        let f = h.frame;
                        pen.fill(Rect::new(f.x, f.y, f.w, 1.0), line);
                        pen.fill(Rect::new(f.x, f.y, 1.0, f.h), line);
                        pen.fill(Rect::new(f.right() - 1.0, f.y, 1.0, f.h), line);
                        for handle in std::iter::once(h.scale).chain(h.tilt) {
                            pen.round(handle, pen.c.ring, Radius::Xs);
                        }
                    }
                }
                LaneKind::Ctrl(_) => {
                    let pts = roll.shown_points(&ctx, lb.index);
                    super::lanemark::under(pen, roll, &ctx, &v, lb, &pts, color);
                    for (i, p) in pts.iter().enumerate() {
                        let x = v.x(p.tick);
                        let y = y_of(kind, &lb.plot, p.value);
                        if let Some(next) = pts.get(i + 1) {
                            let to = (v.x(next.tick), y_of(kind, &lb.plot, next.value));
                            if super::lanemark::is_step(kind) || p.shape == CtrlShape::Step {
                                super::lanemark::step(pen, &lb.plot, (x, y), to, color);
                            } else {
                                segment(pen, (x, y), to, color, lb.plot);
                            }
                        }
                        if x >= lb.plot.x && x <= lb.plot.right() {
                            pen.round(
                                Rect::new(x - 2.0, y - 2.0, 4.0, 4.0),
                                note_face(roll.points.contains(&p.tick), color, pen.c),
                                Radius::Xs,
                            );
                        }
                    }
                }
            }
        });
    }
    if let Some((a, b)) = roll.preview.band {
        let mut tint = pen.c.ring;
        tint.a = 0.2;
        pen.fill(
            Rect::new(a.0, a.1, (b.0 - a.0).abs(), (b.1 - a.1).abs()),
            tint,
        );
    }
    if roll.menu.is_some() {
        let entries = roll.menu_entries();
        let r = roll.menu_rect(&f, entries.len());
        pen.floating(r, pen.c.surface_3, Radius::S);
        for (i, (name, _)) in entries.iter().enumerate() {
            label(pen, name, roll.menu_item_rect(r, i));
        }
    }
    if let Some(tip) = studio.roll_balloon() {
        let w = (tip.text.chars().count() as f32 * 9.0 + 16.0).min(body.w);
        let r = Rect::new(
            (tip.at.0 as f32).clamp(body.x, (body.right() - w).max(body.x)),
            (tip.at.1 as f32).max(body.y),
            w,
            24.0,
        );
        pen.floating(r, pen.c.surface_3, Radius::S);
        label(pen, &tip.text, Rect::new(r.x + 8.0, r.y, r.w - 16.0, r.h));
    }
}

/// The grid's lines across the roll, found in song time (they count from the
/// start of each bar) and given from the clip's head.
pub fn grid_lines(roll: &Roll, ctx: &Ctx) -> Vec<crate::grid_lines::Line> {
    let v = roll.view(ctx);
    let start = ctx.clip.start;
    crate::grid_lines::lines(
        &ctx.tools.snap,
        &ctx.meter(roll.beat_px),
        v.tick(v.grid.x) + start,
        v.tick(v.grid.right()) + start,
    )
    .into_iter()
    .map(|l| crate::grid_lines::Line {
        tick: l.tick - start,
        ..l
    })
    .collect()
}

/// The notes being recorded into the clip on screen, in clip time (REC-027). They are only
/// painted: they are not in the roll's selection or hit data.
fn live_note_views(
    studio: &Studio,
    track: xirius_core::id::TrackId,
    ctx: &Ctx,
    v: &super::frame::View,
) -> Vec<NoteView> {
    if studio.live_target_span(track, &ctx.clip).is_none() {
        return Vec::new();
    }
    let pad = 2.0;
    let from = ctx.clip.start + v.tick_f(v.grid.x - pad).floor() as Tick - 1;
    let to = ctx.clip.start + v.tick_f(v.grid.right() + pad).ceil() as Tick + 1;
    let transpose = ctx.clip.transpose();
    studio
        .transport
        .live_notes
        .visible(from, to, studio.recording_port(track))
        .into_iter()
        .map(|n| NoteView {
            start: n.start - ctx.clip.start,
            length: n.length,
            pitch: (i32::from(n.pitch) - i32::from(transpose)).clamp(0, 127) as u8,
            velocity: n.velocity,
            muted: false,
        })
        .collect()
}

fn label(pen: &mut Pen, text: &str, r: Rect) {
    pen.mask(r, |pen| {
        pen.text(
            text,
            FontSize::Caption,
            Weight::Medium,
            pen.c.ink,
            r,
            Align::Left,
        );
    });
}

/// What a note, its velocity stem or a controller point is painted with: the track's colour,
/// or the strong ink (white in the dark theme, dark navy in the light one) while it is selected,
/// so a selection reads whatever colour the track has.
pub(crate) fn note_face(selected: bool, track: Hsla, c: &crate::paint::Colors) -> Hsla {
    if selected { c.ink_strong } else { track }
}

/// The visible body inside a note's hit rectangle. Below 10 px the keyboard
/// notes close to 0.5 px and the drum diamonds keep the mock's smallest shape.
pub(crate) fn note_body(v: &super::frame::View, r: Rect) -> Rect {
    if v.drums() {
        if v.row_h < 10.0 {
            let w = v.row_h.max(8.0);
            let h = (v.row_h - 2.0).max(5.0);
            return Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h);
        }
    } else if v.row_h < 10.0 {
        return Rect::new(r.x, r.y + 0.5, r.w, (r.h - 1.0).max(0.5));
    }
    Rect::new(r.x, r.y + 1.0, r.w, r.h - 2.0)
}

/// A note's body: a rounded bar, or a diamond in the drum view.
pub(super) fn blob(pen: &mut Pen, v: &super::frame::View, r: Rect, color: Hsla) {
    if v.drums() {
        pen.diamond(r, color);
    } else {
        pen.round(r, color, Radius::Xs);
    }
}

pub(super) fn note(pen: &mut Pen, v: &super::frame::View, n: NoteView, color: Hsla) {
    let r = super::notes::note_rect(v, &n);
    if r.right() < v.grid.x
        || r.x >= v.grid.right()
        || r.bottom() < v.grid.y
        || r.y >= v.grid.bottom()
    {
        return;
    }
    blob(
        pen,
        v,
        note_body(v, r),
        if n.muted { pen.c.surface_3 } else { color },
    );
}

fn segment(pen: &mut Pen, a: (f32, f32), b: (f32, f32), color: Hsla, clip: Rect) {
    let left = a.0.max(clip.x);
    let right = b.0.min(clip.right());
    for x in (left as i32..=right as i32).step_by(2) {
        let t = (x as f32 - a.0) / (b.0 - a.0).max(1.0);
        pen.fill(Rect::new(x as f32, a.1 + (b.1 - a.1) * t, 2.0, 1.5), color);
    }
}
