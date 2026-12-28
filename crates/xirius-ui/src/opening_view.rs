//! The approved 2026-10-24 loading card (proposal B), painted through Pen.
use crate::draw::{Align, Pen};
use crate::studio::{Geometry, Rect, Studio};
use gpui::{accesskit, div, prelude::*, px};
use std::{cell::RefCell, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;
use xirius_design::{FontSize, Layout, Radius, Weight};

pub fn card(g: &Geometry) -> Rect {
    let w = 360.0_f32.min((g.size.0 - 24.0).max(0.0));
    Rect::new((g.size.0 - w) / 2.0, (g.size.1 - 160.0) / 2.0, w, 160.0)
}
/// The room for a line of the card, as wide as it is made.
pub(crate) const CARD_TEXT_W: f32 = 360.0 - 32.0;
pub fn cancel_rect(g: &Geometry) -> Rect {
    crate::wait::cancel::rect(card(g))
}
pub fn confirm_card(g: &Geometry) -> Rect {
    let w = 330.0_f32.min((g.size.0 - 24.0).max(0.0));
    Rect::new((g.size.0 - w) / 2.0, (g.size.1 - 116.0) / 2.0, w, 116.0)
}
pub fn close_buttons(g: &Geometry) -> (Rect, Rect) {
    let r = confirm_card(g);
    (
        Rect::new(r.right() - 184.0, r.bottom() - 44.0, 48.0, 28.0),
        Rect::new(r.right() - 128.0, r.bottom() - 44.0, 112.0, 28.0),
    )
}
pub fn name_rect(g: &Geometry) -> Rect {
    let r = card(g);
    Rect::new(r.x + 16.0, r.y + 72.0, (r.w - 32.0).max(0.0), 20.0)
}
/// Remove parent components first, then the middle of the filename, preserving
/// extended grapheme clusters. Width always comes from the actual text shaper.
pub fn shorten(full: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> String {
    if width <= 0.0 {
        return String::new();
    }
    if measure(full) <= width {
        return full.into();
    }
    let normalized = full.replace('\\', "/");
    let parts: Vec<_> = normalized.split('/').collect();
    for i in 1..parts.len() {
        let candidate = format!("…/{}", parts[i..].join("/"));
        if measure(&candidate) <= width {
            return candidate;
        }
    }
    let name = parts.last().copied().unwrap_or(full);
    let gs: Vec<_> = name.graphemes(true).collect();
    // A very long name must not cause one full shaping call per removed
    // grapheme on every frame of the preparation/failure card.
    let (mut low, mut high) = (0, gs.len());
    let mut fitted = String::new();
    while low < high {
        let keep = low + (high - low) / 2;
        let left = keep.div_ceil(2);
        let candidate = format!(
            "{}…{}",
            gs[..left].concat(),
            gs[gs.len() - (keep / 2)..].concat()
        );
        if measure(&candidate) <= width {
            fitted = candidate;
            low = keep + 1;
        } else {
            high = keep;
        }
    }
    fitted
}

fn text(pen: &mut Pen, s: &str, r: Rect, title: bool) {
    pen.text(
        s,
        if title {
            FontSize::Lead
        } else {
            FontSize::Small
        },
        if title {
            Weight::Medium
        } else {
            Weight::Regular
        },
        if title { pen.c.ink_strong } else { pen.c.ink },
        r,
        Align::Left,
    );
}
/// The card's face: the spinner, the title, what it says and the name it opens, the name cut
/// to its line. Gives the name as cut. This PC's opening and a song of the PC it operates
/// (UI-391) both show it.
pub(crate) fn paint_face(
    pen: &mut Pen,
    s: &Studio,
    g: &Geometry,
    title: &str,
    detail: &str,
    name: &str,
) -> String {
    let r = card(g);
    pen.floating(r, pen.c.surface_2, Radius::M);
    pen.icon_turned(
        "spinner",
        Rect::new(r.x + 16.0, r.y + 23.0, 14.0, 14.0),
        pen.c.ink_strong,
        s.spin(),
    );
    text(
        pen,
        title,
        Rect::new(r.x + 38.0, r.y + 16.0, r.w - 54.0, 28.0),
        true,
    );
    pen.text(
        detail,
        FontSize::Body,
        Weight::Regular,
        pen.c.ink,
        Rect::new(r.x + 16.0, r.y + 48.0, r.w - 32.0, 24.0),
        Align::Left,
    );
    let nr = name_rect(g);
    let fitted = shorten(name, nr.w, |t| {
        pen.measure(t, FontSize::Small, Weight::Regular)
    });
    text(pen, &fitted, nr, false);
    fitted
}

pub fn paint(pen: &mut Pen, s: &Studio, g: &Geometry) -> bool {
    let Some(open) = &s.opening else {
        // A song of the PC this one operates (UI-391).
        return crate::remote::view::far_open::paint(pen, s, g);
    };
    if !open.visible(crate::wait::now()) {
        return true;
    }
    #[cfg(feature = "loading-probe")]
    font_tests::verify_widths(pen);
    crate::cleanup_dialog::paint_veil(pen, g);
    let r = if open.confirm_close {
        confirm_card(g)
    } else {
        card(g)
    };
    if open.confirm_close {
        // The same confirmation surface, cells and two-button composition as cleanup.
        use crate::popup::{Cell, Look, PopupLayout};
        let (back, close) = close_buttons(g);
        let cells = vec![
            Cell::new(
                Rect::new(r.x + 16.0, r.y + 16.0, r.w - 32.0, 28.0),
                Look::Clean(crate::cleanup_dialog::CleanLook::Title),
            )
            .text(open.close_title()),
            Cell::new(back, Look::Button).text("戻る"),
            Cell::new(close, Look::Danger).text(open.close_action()),
        ];
        crate::popup::paint(
            pen,
            &PopupLayout {
                rect: r,
                cells,
                panels: Vec::new(),
            },
            None,
        );
        pen.outline(
            if open.close_focus { close } else { back },
            pen.c.ring,
            Radius::S,
            2.0,
        );
        return true;
    }
    let full = open.status.current.to_string_lossy();
    let detail = match open.ahead.line() {
        // The PC's name is cut, never what is done there.
        Some((pc, rest)) if !open.cancelled => {
            crate::draw::around("", pc, rest, card(g).w - 32.0, |t| {
                pen.measure(t, FontSize::Body, Weight::Regular)
            })
        }
        _ => open.detail(),
    };
    let fitted = paint_face(pen, s, g, open.title(), &detail, &full);
    let nr = name_rect(g);
    if (open.full_name || open.name_focus) && fitted != full {
        let lines = wrap(&full, nr.w, |t| {
            pen.measure(t, FontSize::Small, Weight::Regular)
        });
        let tip = Rect::new(
            nr.x,
            nr.bottom() + 4.0,
            nr.w,
            lines.len() as f32 * 20.0 + 16.0,
        );
        pen.floating(tip, pen.c.surface_3, Radius::S);
        for (i, line) in lines.iter().enumerate() {
            text(
                pen,
                line,
                Rect::new(
                    tip.x + 8.0,
                    tip.y + 8.0 + i as f32 * 20.0,
                    tip.w - 16.0,
                    20.0,
                ),
                false,
            );
        }
    }
    if open.can_cancel() {
        crate::wait::cancel::paint(pen, cancel_rect(g), open.cancel_hover);
    }
    true
}
pub(crate) fn wrap(full: &str, w: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = vec![String::new()];
    for g in full.graphemes(true) {
        if g == "\n" || g == "\r\n" {
            lines.push(String::new());
            continue;
        }
        let last = lines.last_mut().unwrap();
        if !last.is_empty() && measure(&format!("{last}{g}")) > (w - 16.0).max(0.0) {
            lines.push(g.into());
        } else {
            last.push_str(g);
        }
    }
    lines
}

/// Real actionable accessibility controls over the canvas, plus a polite status
/// whose contents are throttled independently from the painted filename.
pub(crate) fn accessible(s: Rc<RefCell<Studio>>, g: &Geometry) -> impl IntoElement {
    let mut root = div().id("opening-accessible").absolute();
    let borrowed = s.borrow();
    if borrowed.sound_preparing() {
        return root;
    }
    let Some(open) = &borrowed.opening else {
        // A song of the PC this one operates (UI-391): the dialog and what it says, nothing to
        // press.
        let Some((name, detail)) = borrowed.remote_opening_card(crate::wait::now()) else {
            return root;
        };
        let r = card(g);
        let said = format!("{detail} {name}");
        return root
            .left(px(r.x))
            .top(px(r.y + Layout::TOP_BAR_H))
            .w(px(r.w))
            .h(px(r.h))
            .role(gpui::Role::Dialog)
            .aria_label(crate::opening::TITLE)
            .a11y_synthetic_children(move |tree| {
                let mut status = accesskit::Node::new(accesskit::Role::Status);
                status.set_label(said.clone());
                status.set_live(accesskit::Live::Polite);
                tree.push_child(tree.synthetic_node_id("open-status"), status);
            });
    };
    if !open.visible(crate::wait::now()) {
        return root;
    }
    let r = if open.confirm_close {
        confirm_card(g)
    } else {
        card(g)
    };
    let title = if open.confirm_close {
        open.close_title()
    } else {
        open.title()
    };
    let full = open.status.current.to_string_lossy().into_owned();
    let announce = open.announcement.clone();
    let confirmed = open.confirm_close;
    let close_action = open.close_action();
    let cancellable = open.can_cancel();
    root = root
        .left(px(r.x))
        .top(px(r.y + Layout::TOP_BAR_H))
        .w(px(r.w))
        .h(px(r.h))
        .role(gpui::Role::Dialog)
        .aria_label(title)
        .a11y_synthetic_children(move |tree| {
            let mut status = accesskit::Node::new(accesskit::Role::Status);
            status.set_label(announce.clone());
            status.set_live(accesskit::Live::Polite);
            tree.push_child(tree.synthetic_node_id("open-status"), status);
        });
    drop(borrowed);
    let mut buttons = Vec::new();
    if confirmed {
        let (a, b) = close_buttons(g);
        buttons.push(("戻る", a, 0));
        buttons.push((close_action, b, 1));
    } else if cancellable {
        buttons.push(("中止", cancel_rect(g), 2));
    }
    for (label, b, action) in buttons {
        let studio = s.clone();
        root = root.child(
            div()
                .id(label)
                .absolute()
                .left(px(b.x - r.x))
                .top(px(b.y - r.y))
                .w(px(b.w))
                .h(px(b.h))
                .role(gpui::Role::Button)
                .aria_label(label)
                .on_a11y_action(accesskit::Action::Click, move |_, window, _| {
                    let mut s = studio.borrow_mut();
                    match action {
                        1 => s.accept_open_close(),
                        2 => s.cancel_opening(),
                        _ => s.keep_open_window(),
                    }
                    window.refresh();
                }),
        );
    }
    if !confirmed {
        let studio = s.clone();
        root = root.child(
            div()
                .id("opening-current-file")
                .absolute()
                .left(px(16.0))
                .top(px(72.0))
                .w(px(r.w - 32.0))
                .h(px(20.0))
                .role(gpui::Role::Label)
                .aria_label(full)
                .on_a11y_action(accesskit::Action::Focus, move |_, window, _| {
                    if let Some(open) = &mut studio.borrow_mut().opening {
                        open.name_focus = true;
                    }
                    window.refresh();
                }),
        );
    }
    root
}

#[cfg(feature = "loading-probe")]
#[path = "opening_font_tests.rs"]
mod font_tests;

#[cfg(test)]
mod shortening_tests {
    use super::*;

    #[test]
    fn very_long_unicode_names_fit_with_a_bounded_number_of_font_measurements() {
        let full = "か\u{3099}👨‍👩‍👧‍👦🇯🇵".repeat(4096);
        let mut measured = 0;
        let fitted = shorten(&full, 24.0, |s| {
            measured += 1;
            s.graphemes(true).count() as f32
        });
        assert!(measured <= 16, "font measurements: {measured}");
        assert!(fitted.graphemes(true).count() <= 24);
        let (left, right) = fitted.split_once('…').unwrap();
        assert!(full.grapheme_indices(true).any(|(i, _)| &full[..i] == left));
        assert!(
            full.grapheme_indices(true)
                .any(|(i, _)| &full[i..] == right)
        );
    }
}
