//! The mark of the PC being operated on the top bar, and the cards over a song whose link is
//! cut (UI-391).
//!
//! On the PC that operates another: 「[icon] スタジオの PC ⌄」 between the song's name and its
//! saved state, with a menu (「切断」); in a narrow window only the icon, its name in a tip. While
//! the link is cut the mark takes no press and a card covers the body: 「つなぎ直しています」
//! (after a second), then 「つながりません」 (after half a minute, or at once when the host is
//! off or refuses), or 「〈名前〉 で操作しています」 when another PC took the song. The card's
//! 「もう一度」 and 「ここで操作する」 cover the song at once (the veil, and the card a second
//! later, counted from the press); that attempt failing says 「つながりません」 again. A link
//! that is up while the host has said nothing for some seconds is covered too: 「〈名前〉 から
//! 応答がありません」 (ARC-065).
//!
//! On the host: 「〈名前〉 で操作しています」 while another PC operates it, and every other press
//! and key waits for 「ここで操作する」.

use std::time::Instant;

use xirius_design::{FontSize, Layout, Radius, Space, Weight};

use super::{CARD_AFTER, GIVE_UP, Phase};
use crate::draw::{Align, Pen};
use crate::popup::{Cell, Look};
use crate::studio::{Geometry, Hit, Rect, Studio};
use crate::topbar::BarLayout;

pub const CUT: &str = "切断";
pub const LATENCY: &str = "遅延";
pub const TAKE: &str = "ここで操作する";
pub const AGAIN: &str = "もう一度";
pub const NO_EDIT: &str = "つながるまで編集できません";
pub const KEPT: &str = "変更は、相手の PC に残っています";
pub const RECONNECTING: &str = "につなぎ直しています";
pub const SILENT: &str = "から応答がありません";
pub const NO_EDIT_SILENT: &str = "応答があるまで編集できません";
pub const UNREACHABLE: &str = "につながりません";
pub const OPERATING: &str = "で操作しています";

/// The mark: its height is the bar's buttons', its name at most this wide.
const TAG_NAME_MAX: f32 = 140.0;
const TAG_PAD_L: f32 = 8.0;
const TAG_PAD_R: f32 = 6.0;
const TAG_GAP: f32 = 6.0;
const CHEVRON: f32 = 14.0;
/// The menu under the mark.
const MENU_W: f32 = 232.0;
const MENU_ROW: f32 = Layout::MENU_ROW_H;
/// The cards.
const CARD_W: f32 = 360.0;
const CARD_H: f32 = 160.0;
const BUTTON_H: f32 = 28.0;

/// A part of what remote control puts on the song's screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// The mark on the top bar.
    Tag,
    /// 「切断」 in the mark's menu.
    MenuCut,
    /// The menu's other rows (they say, they do nothing).
    Menu,
    /// 「遅延」 in the mark's menu: the round trip to the host (it says, it does nothing).
    MenuLatency,
    /// A button of the card.
    Button(Button),
    /// Anywhere else while a card covers the screen, or the menu is open: a press there does
    /// nothing (it closes the menu).
    Away,
    /// A part of the list of a plugin's knobs (PLG-080).
    Knobs(crate::remote::knobs::view::Part),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Cut,
    Again,
    /// 「ここで操作する」 on the PC that operates.
    Take,
    /// 「ここで操作する」 on the host.
    TakeBack,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Button::Cut => CUT,
            Button::Again => AGAIN,
            Button::Take | Button::TakeBack => TAKE,
        }
    }
}

/// Said of edits made here that the host never answered.
pub(crate) fn unsent_text(unsent: usize) -> String {
    format!("最後の変更 {unsent} 件は届いていないかもしれません")
}

/// What a card says.
#[derive(Clone, Debug, PartialEq)]
pub enum Card {
    /// The card's button asked for the link a moment ago: only the veil, so a link made at once
    /// flashes no card, and the song takes nothing.
    Veil,
    /// Trying again: how long it has been.
    Again { name: String, secs: u64 },
    /// The link is up and the host says nothing: how long it has been.
    Silent { name: String, secs: u64 },
    /// Not trying any more; `retry` when trying again can help. `unsent`: edits made here
    /// (the history's moves too) that were not answered when the link was cut, and may not
    /// have reached the host.
    Lost {
        name: String,
        retry: bool,
        unsent: usize,
    },
    /// Another PC operates the host (`who`), or operates this one (on the host).
    Using {
        who: String,
        song: String,
        host: bool,
    },
}

impl Card {
    /// The buttons, from the left; the last has the keys first.
    pub fn buttons(&self) -> Vec<Button> {
        match self {
            Card::Veil => Vec::new(),
            Card::Again { .. } | Card::Silent { .. } => vec![Button::Cut],
            Card::Lost { retry: true, .. } => vec![Button::Cut, Button::Again],
            Card::Lost { retry: false, .. } => vec![Button::Cut],
            Card::Using { host: false, .. } => vec![Button::Cut, Button::Take],
            Card::Using { host: true, .. } => vec![Button::TakeBack],
        }
    }

    /// The title: its icon, the name (it gives way) and the end.
    fn title(&self) -> (&'static str, &str, &'static str) {
        match self {
            // Nothing is said, nothing drawn but the veil.
            Card::Veil => ("spinner", "", ""),
            Card::Again { name, .. } => ("spinner", name, RECONNECTING),
            Card::Silent { name, .. } => ("spinner", name, SILENT),
            Card::Lost { name, .. } => ("alert", name, UNREACHABLE),
            Card::Using { who, .. } => ("cable", who, OPERATING),
        }
    }

    pub fn title_text(&self) -> String {
        let (_, name, end) = self.title();
        format!("{name} {end}")
    }

    pub fn body(&self) -> String {
        match self {
            Card::Veil => String::new(),
            Card::Again { .. } => NO_EDIT.into(),
            Card::Silent { .. } => NO_EDIT_SILENT.into(),
            Card::Lost { unsent: 0, .. } => KEPT.into(),
            Card::Lost { unsent, .. } => unsent_text(*unsent),
            Card::Using { song, .. } => song.clone(),
        }
    }
}

/// The mark on the top bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    /// In the top bar's coordinates.
    pub r: Rect,
    pub name: String,
    pub phase: Phase,
    /// Only the icon (a narrow window).
    pub narrow: bool,
    /// Trying again went on too long: the card lets the person choose.
    pub given_up: bool,
    /// The host does not answer, the link up.
    pub silent: bool,
    /// The round trip to the host in milliseconds, when the connection measured one.
    pub rtt_ms: Option<u64>,
}

impl Tag {
    /// What the menu's 「遅延」 row says on its right.
    pub fn latency(&self) -> Option<String> {
        self.rtt_ms.map(|ms| format!("{ms} ms"))
    }
}

impl Tag {
    /// The link is cut: the mark takes no press.
    pub fn cut(&self) -> bool {
        self.phase.cut()
    }

    pub fn icon(&self) -> &'static str {
        match self.phase {
            Phase::Ready if self.silent => "spinner",
            // Taken: the link is there, another PC has the song.
            Phase::Ready | Phase::Taken => "cable",
            Phase::Connecting | Phase::Again if !self.given_up => "spinner",
            _ => "unlink",
        }
    }
}

fn tag_width(name: &str, narrow: bool) -> f32 {
    if narrow {
        return Layout::ICON_BUTTON;
    }
    let text = crate::browser::text_width(name, FontSize::Small).min(TAG_NAME_MAX);
    TAG_PAD_L + Layout::ICON_SIZE + TAG_GAP + text + TAG_GAP + CHEVRON + TAG_PAD_R
}

/// The mark goes between the song's name and its saved state: they make room for it, the full
/// mark first, then only its icon, then a shorter name.
pub fn fit(s: &Studio, l: &mut BarLayout) {
    let Some((_, name)) = s.remote_tag_link() else {
        return;
    };
    if l.is_logo_only() {
        return;
    }
    let gap = Space::X1.px();
    let edge = l.tools.first().map_or(l.snap.x, |(_, r)| r.x) - Space::X2.px();
    let saved_w = l.saved.w;
    let mut narrow = false;
    let mut over = l.name.right() + gap + tag_width(&name, false) + gap + saved_w - edge;
    if over > 0.0 {
        narrow = true;
        over = l.name.right() + gap + tag_width(&name, true) + gap + saved_w - edge;
    }
    if over > 0.0 {
        let cut = over.min((l.name.w - crate::topbar::NAME_MIN_W).max(0.0));
        l.name.w -= cut;
    }
    let tag = Rect::new(
        l.name.right() + gap,
        l.name.y,
        tag_width(&name, narrow),
        Layout::ICON_BUTTON,
    );
    l.saved.x = tag.right() + gap;
    l.drag = l.drag_spans();
}

/// Where the mark is on a bar laid out with [`fit`].
pub fn tag(s: &Studio, l: &BarLayout) -> Option<Tag> {
    let (link, name) = s.remote_tag_link()?;
    if l.is_logo_only() {
        return None;
    }
    let gap = Space::X1.px();
    let x = l.name.right() + gap;
    let w = l.saved.x - gap - x;
    let phase = Phase::of(&link.state);
    let given_up = phase == Phase::Again
        && (s.remote_view.asked
            || s.remote_view
                .lost_since
                .is_some_and(|t| Instant::now().saturating_duration_since(t) >= GIVE_UP));
    // A round trip under a millisecond still says 1 ms: the row says the link is measured.
    let rtt_ms = link
        .rtt
        .filter(|_| phase == Phase::Ready)
        .map(|d| (d.as_millis() as u64).max(1));
    Some(Tag {
        r: Rect::new(x, l.name.y, w, Layout::ICON_BUTTON),
        narrow: w <= Layout::ICON_BUTTON + 0.5,
        phase,
        name,
        given_up,
        silent: link.silent_since.is_some(),
        rtt_ms,
    })
}

/// The menu under the mark, in the body's coordinates: its box and its rows (the narrow
/// mark's name first, then 「遅延」 when the link measured it, then 「切断」).
pub fn menu(tag: &Tag) -> (Rect, Vec<(Spot, Rect)>) {
    let pad = Layout::POPUP_PAD;
    let mut rows = Vec::new();
    let x = tag.r.x;
    let top = (tag.r.bottom() - Layout::TOP_BAR_H + Space::X1.px()).max(0.0);
    let mut y = top + pad;
    if tag.narrow {
        rows.push((
            Spot::Menu,
            Rect::new(x + pad, y, MENU_W - pad * 2.0, MENU_ROW),
        ));
        y += MENU_ROW;
    }
    if tag.rtt_ms.is_some() {
        rows.push((
            Spot::MenuLatency,
            Rect::new(x + pad, y, MENU_W - pad * 2.0, MENU_ROW),
        ));
        y += MENU_ROW;
    }
    rows.push((
        Spot::MenuCut,
        Rect::new(x + pad, y, MENU_W - pad * 2.0, MENU_ROW),
    ));
    y += MENU_ROW;
    (Rect::new(x, top, MENU_W, y + pad - top), rows)
}

/// The card in the middle of the body, and its buttons from the left.
pub fn card_rects(g: &Geometry, card: &Card) -> (Rect, Vec<(Button, Rect)>) {
    let w = CARD_W.min((g.size.0 - 24.0).max(0.0));
    let r = Rect::new(
        ((g.size.0 - w) / 2.0).round(),
        ((g.size.1 - CARD_H) / 2.0).round(),
        w,
        CARD_H,
    );
    let mut x = r.right() - 16.0;
    let y = r.bottom() - 16.0 - BUTTON_H;
    let mut out: Vec<(Button, Rect)> = card
        .buttons()
        .into_iter()
        .rev()
        .map(|b| {
            let bw = crate::browser::text_width(b.label(), FontSize::Small) + 24.0;
            x -= bw;
            let br = Rect::new(x, y, bw, BUTTON_H);
            x -= 8.0;
            (b, br)
        })
        .collect();
    out.reverse();
    (r, out)
}

impl Studio {
    /// The link the mark stands for: one whose song is being edited here (it was ready once),
    /// while the song shows. This PC's own song never carries it, nor a card of the link's.
    pub(crate) fn remote_tag_link(&self) -> Option<(super::super::LinkView, String)> {
        let far = self.song.shadow().is_some() || self.remote_view.stage.is_some();
        if self.home_shown() || !self.remote_view.was_ready || !far {
            return None;
        }
        self.remote_link()
    }

    /// The link a card's button asked for is up and the host's song has not come over it yet:
    /// the song stays covered as it is from the press. The host may still close it then (its
    /// Xirius was closing as it took the link).
    pub(super) fn remote_asked_waits(&self) -> bool {
        self.remote_view.asked && self.song.shadow().is_some_and(|s| s.is_offline())
    }

    /// This PC's own song is on the screen (opened from a menu, a key or a file while another
    /// PC was chosen on the start screen): the link to that PC goes, unseen as it would be,
    /// and nothing of that PC comes over the song. True when it went.
    pub(super) fn remote_leave_unseen(&mut self) -> bool {
        let unseen = self.remote_view.stage.is_none()
            && self.home.is_none()
            && self.opening.is_none()
            && self.song.shadow().is_none()
            && self.remote.link().is_some()
            && self.remote.far_update().is_none();
        if unseen {
            self.remote_cut();
        }
        unseen
    }

    /// Edits made here (the history's moves too) not answered when the link was cut: they may
    /// not have reached the host. The stand-in of the pictures has no copy, and says its own.
    fn remote_unsent(&self) -> usize {
        match &self.remote_view.stage {
            Some(stage) => stage.unsent,
            None => self.song.shadow().map_or(0, |s| s.waiting()),
        }
    }

    /// The card that covers the screen now, if one does.
    pub fn remote_card(&self) -> Option<Card> {
        // The host: another PC operates the song.
        if let Some(who) = self.remote_src().operator() {
            return Some(Card::Using {
                who: who.name,
                song: self.project().name.clone(),
                host: true,
            });
        }
        let (link, name) = self.remote_tag_link()?;
        let lost = self.remote_view.lost_since?;
        let gone = Instant::now().saturating_duration_since(lost);
        match Phase::of(&link.state) {
            // Said at once: it has been some seconds already.
            Phase::Ready if link.silent_since.is_some() => Some(Card::Silent {
                name,
                secs: gone.as_secs(),
            }),
            Phase::Ready if !self.remote_asked_waits() => None,
            // Asked for on the card: covered from the press until the song has come, the card
            // after a second (a link made at once flashes none), and that attempt failing says
            // so at once.
            Phase::Connecting if !self.remote_view.asked => None,
            Phase::Connecting | Phase::Ready if gone < CARD_AFTER => Some(Card::Veil),
            Phase::Connecting | Phase::Ready => Some(Card::Again {
                name,
                secs: gone.as_secs(),
            }),
            Phase::Again if self.remote_view.asked => Some(Card::Lost {
                name,
                retry: true,
                unsent: self.remote_unsent(),
            }),
            Phase::Again if gone < CARD_AFTER => None,
            Phase::Again if gone < GIVE_UP => Some(Card::Again {
                name,
                secs: gone.as_secs(),
            }),
            Phase::Again | Phase::Unreachable => Some(Card::Lost {
                name,
                retry: true,
                unsent: self.remote_unsent(),
            }),
            Phase::Refused | Phase::OlderHere | Phase::OlderThere => Some(Card::Lost {
                name,
                retry: false,
                unsent: self.remote_unsent(),
            }),
            Phase::Taken => Some(Card::Using {
                who: name,
                song: self.project().name.clone(),
                host: false,
            }),
        }
    }

    /// What remote control has at a point (body coordinates; the top bar is above 0). Before
    /// anything else: a card covers the screen, the menu takes a press anywhere.
    pub(crate) fn remote_hit(&self, g: &Geometry, x: f32, y: f32) -> Option<Hit> {
        if let Some(card) = self.remote_card() {
            let host = matches!(card, Card::Using { host: true, .. });
            let (_, buttons) = card_rects(g, &card);
            if let Some((b, _)) = buttons.iter().find(|(_, r)| r.contains(x, y)) {
                return Some(Hit::Remote(Spot::Button(*b)));
            }
            // The host's card stops everything; the other cards leave the top bar.
            if host || (y >= 0.0 && y < g.size.1) {
                return Some(Hit::Remote(Spot::Away));
            }
        }
        // The list of a plugin's knobs floats over the song (PLG-080).
        if !self.remote_view.menu
            && let Some(part) = self.knobs_hit(g, x, y)
        {
            return Some(Hit::Remote(Spot::Knobs(part)));
        }
        let l = self.bar_layout(g.size.0);
        let tag = tag(self, &l)?;
        if self.remote_view.menu {
            let (r, rows) = menu(&tag);
            if r.contains(x, y) {
                let spot = rows
                    .iter()
                    .find(|(_, row)| row.contains(x, y))
                    .map_or(Spot::Menu, |(s, _)| *s);
                return Some(Hit::Remote(spot));
            }
        }
        let bar_y = y + Layout::TOP_BAR_H;
        if y < 0.0 && tag.r.contains(x, bar_y) {
            return Some(Hit::Remote(Spot::Tag));
        }
        self.remote_view.menu.then_some(Hit::Remote(Spot::Away))
    }

    /// A card covers the screen and nothing is drawn over it: a question before the song is
    /// replaced, this PC's opening and a save's veil are drawn over the card, and take their
    /// own presses first.
    pub(crate) fn remote_card_holds(&self) -> bool {
        self.unsaved.is_none()
            && self.saving.is_none()
            && (self.opening.is_none() || self.sound_preparing())
            && self.remote_card().is_some()
    }

    /// What the card that covers the screen has at a point: one of its buttons, or the rest of
    /// it. The near side's cards leave the top bar to the near side. Every input asks this
    /// before the settings, the palette, the menus, the floating windows and the song.
    pub(crate) fn remote_card_at(&self, g: &Geometry, x: f32, y: f32) -> Option<Spot> {
        if !self.remote_card_holds() {
            return None;
        }
        match self.remote_hit(g, x, y)? {
            Hit::Remote(spot @ (Spot::Button(_) | Spot::Away)) => Some(spot),
            _ => None,
        }
    }

    /// A press where a card covers the screen: its button is pressed, anywhere else on it
    /// nothing is. True when the card took the press. It goes past [`Studio::press`], which
    /// takes nothing while another PC operates this one.
    pub(crate) fn remote_card_press(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        let Some(spot) = self.remote_card_at(g, x, y) else {
            return false;
        };
        self.remote_bar_press(g, spot);
        true
    }

    /// Remote control holds the windows of this one besides the main one (the device windows,
    /// the channel, the macros): another PC operates the song here, or a card covers the screen.
    pub(crate) fn remote_holds_windows(&self) -> bool {
        self.remote.operated() || self.remote_card().is_some()
    }

    /// Where a part is (body coordinates), for what presses it without the pointer.
    pub(crate) fn remote_rect(&self, g: &Geometry, spot: Spot) -> Option<Rect> {
        match spot {
            Spot::Button(b) => {
                let card = self.remote_card()?;
                card_rects(g, &card)
                    .1
                    .into_iter()
                    .find(|(x, _)| *x == b)
                    .map(|(_, r)| r)
            }
            Spot::Tag => {
                let t = tag(self, &self.bar_layout(g.size.0))?;
                Some(Rect::new(t.r.x, t.r.y - Layout::TOP_BAR_H, t.r.w, t.r.h))
            }
            Spot::MenuCut | Spot::Menu | Spot::MenuLatency => {
                let t = tag(self, &self.bar_layout(g.size.0))?;
                menu(&t)
                    .1
                    .into_iter()
                    .find(|(s, _)| *s == spot)
                    .map(|(_, r)| r)
            }
            Spot::Away | Spot::Knobs(_) => None,
        }
    }

    pub(crate) fn remote_bar_press(&mut self, g: &Geometry, spot: Spot) -> bool {
        match spot {
            Spot::Tag => {
                let cut = tag(self, &self.bar_layout(g.size.0)).is_none_or(|t| t.cut());
                if !cut {
                    self.popup = None;
                    self.remote_view.menu = !self.remote_view.menu;
                }
            }
            Spot::Menu | Spot::MenuLatency => {}
            Spot::MenuCut => self.remote_cut(),
            Spot::Away => self.remote_view.menu = false,
            Spot::Button(b) => self.remote_card_button(b),
            // A press by the pointer went to the list before; this one is a screen reader's.
            Spot::Knobs(part) => self.knobs_press(g, part, 0.0, 0.0, 1),
        }
        true
    }

    fn remote_card_button(&mut self, b: Button) {
        match b {
            Button::Cut => self.remote_cut(),
            Button::Again | Button::Take => {
                if let Some(id) = self.remote_src().link().map(|l| l.host) {
                    self.remote_connect(id);
                    // Asked: counted from now, and covered until it is made or fails.
                    if self
                        .remote_src()
                        .link()
                        .is_some_and(|l| Phase::of(&l.state) == Phase::Connecting)
                    {
                        self.remote_view.lost_since = Some(Instant::now());
                        self.remote_view.asked = true;
                    }
                }
            }
            Button::TakeBack => self.remote_src_mut().take_back(),
        }
        self.remote_view.focus = 0;
    }

    /// 「切断」: the link ends here.
    pub(crate) fn remote_cut(&mut self) {
        self.remote_view.menu = false;
        self.remote_view.lost_since = None;
        self.remote_view.was_ready = false;
        self.remote_view.asked = false;
        self.remote_view.focus = 0;
        self.remote_view.far_open = None;
        self.remote_src_mut().disconnect();
    }

    /// The keys while a card covers the screen (all of them: the song cannot be edited), or the
    /// mark's menu is open (Esc closes it, Enter cuts). True when they were taken.
    pub(crate) fn remote_bar_key(&mut self, key: &str) -> bool {
        if let Some(card) = self.remote_card() {
            let buttons = card.buttons();
            let n = buttons.len().max(1);
            // The keys start on the last button (the one to press).
            let at = (n - 1 + self.remote_view.focus) % n;
            match key {
                "tab" | "right" => self.remote_view.focus = (self.remote_view.focus + 1) % n,
                "left" => self.remote_view.focus = (self.remote_view.focus + n - 1) % n,
                "enter" | "space" => {
                    if let Some(b) = buttons.get(at) {
                        self.remote_card_button(*b);
                    }
                }
                _ => {}
            }
            return true;
        }
        if self.remote_view.menu {
            match key {
                "escape" => self.remote_view.menu = false,
                "enter" | "space" => self.remote_cut(),
                _ => return false,
            }
            return true;
        }
        false
    }

    /// The button of the card the keys are on.
    pub fn remote_card_focus(&self, card: &Card) -> Option<Button> {
        let buttons = card.buttons();
        let n = buttons.len();
        (n > 0).then(|| buttons[(n - 1 + self.remote_view.focus) % n])
    }
}

/// The mark, on the top bar (its own coordinates).
pub fn paint_tag(pen: &mut Pen, s: &Studio, l: &BarLayout) {
    let Some(tag) = tag(s, l) else {
        return;
    };
    let c = pen.c;
    let hot = !tag.cut() && s.hover == Hit::Remote(Spot::Tag);
    let face = if s.remote_view.menu || hot {
        c.thumb
    } else {
        c.surface_3
    };
    pen.round(tag.r, face, Radius::S);
    let ink = if tag.cut() { c.ink } else { c.ink_strong };
    let icon_ink = if tag.icon() == "unlink" {
        c.ink_alert
    } else {
        ink
    };
    let x = if tag.narrow {
        tag.r.x + (tag.r.w - Layout::ICON_SIZE) / 2.0
    } else {
        tag.r.x + TAG_PAD_L
    };
    let icon = Rect::new(
        x,
        tag.r.y + (tag.r.h - Layout::ICON_SIZE) / 2.0,
        Layout::ICON_SIZE,
        Layout::ICON_SIZE,
    );
    if tag.icon() == "spinner" {
        pen.icon_turned("spinner", icon, icon_ink, s.spin());
    } else {
        pen.icon(tag.icon(), icon, icon_ink);
    }
    if tag.narrow {
        return;
    }
    let tx = icon.right() + TAG_GAP;
    let chevron = Rect::new(
        tag.r.right() - TAG_PAD_R - CHEVRON,
        tag.r.y + (tag.r.h - CHEVRON) / 2.0,
        CHEVRON,
        CHEVRON,
    );
    let room = (chevron.x - TAG_GAP - tx).max(0.0);
    let name = pen.fit(&tag.name, FontSize::Small, Weight::Medium, room);
    pen.text(
        &name,
        FontSize::Small,
        Weight::Medium,
        ink,
        Rect::new(tx, tag.r.y, room, tag.r.h),
        Align::Left,
    );
    pen.icon("chevron-down", chevron, ink);
}

fn hovered(s: &Studio) -> Option<Spot> {
    match s.hover {
        Hit::Remote(spot) => Some(spot),
        _ => None,
    }
}

/// The card that stops the screen, over everything (the settings too).
pub fn paint_cards(pen: &mut Pen, s: &Studio, g: &Geometry) {
    if let Some(card) = s.remote_card() {
        paint_card(pen, s, g, &card, hovered(s));
    }
}

/// The mark's menu and the narrow mark's tip, over the body; nothing while a card shows.
pub fn paint(pen: &mut Pen, s: &Studio, g: &Geometry) {
    if s.remote_card().is_some() {
        return;
    }
    let c = pen.c;
    let hover = hovered(s);
    let Some(tag) = tag(s, &s.bar_layout(g.size.0)) else {
        return;
    };
    let body = Rect::new(0.0, 0.0, g.size.0, g.size.1);
    if s.remote_view.menu {
        let (r, rows) = menu(&tag);
        pen.floating(r, c.paper, Radius::M);
        for (spot, row) in rows {
            match spot {
                Spot::Menu => {
                    pen.text(
                        &tag.name,
                        FontSize::Small,
                        Weight::Semibold,
                        c.ink_strong,
                        Rect::new(row.x + 8.0, row.y, row.w - 16.0, row.h),
                        Align::Left,
                    );
                }
                Spot::MenuLatency => {
                    let icon = Rect::new(
                        row.x + 8.0,
                        row.y + (row.h - Layout::ICON_SIZE) / 2.0,
                        Layout::ICON_SIZE,
                        Layout::ICON_SIZE,
                    );
                    pen.icon("latency", icon, c.ink);
                    pen.text(
                        LATENCY,
                        FontSize::Small,
                        Weight::Regular,
                        c.ink,
                        Rect::new(icon.right() + 8.0, row.y, row.w - 40.0, row.h),
                        Align::Left,
                    );
                    if let Some(ms) = tag.latency() {
                        pen.digits(
                            &ms,
                            FontSize::Small,
                            Weight::Regular,
                            c.ink,
                            Rect::new(row.x + 8.0, row.y, row.w - 16.0, row.h),
                            Align::Right,
                        );
                    }
                }
                _ => {
                    if hover == Some(spot) {
                        pen.round(row, c.hover, Radius::S);
                    }
                    let icon = Rect::new(
                        row.x + 8.0,
                        row.y + (row.h - Layout::ICON_SIZE) / 2.0,
                        Layout::ICON_SIZE,
                        Layout::ICON_SIZE,
                    );
                    pen.icon("unlink", icon, c.ink_strong);
                    pen.text(
                        CUT,
                        FontSize::Small,
                        Weight::Regular,
                        c.ink_strong,
                        Rect::new(icon.right() + 8.0, row.y, row.w - 40.0, row.h),
                        Align::Left,
                    );
                }
            }
        }
        return;
    }
    if tag.narrow && !tag.cut() && hover == Some(Spot::Tag) {
        let at = Rect::new(tag.r.x, tag.r.y - Layout::TOP_BAR_H, tag.r.w, tag.r.h);
        crate::hover_tip::balloon(pen, &tag.name, at, body);
    }
}

fn paint_card(pen: &mut Pen, s: &Studio, g: &Geometry, card: &Card, hover: Option<Spot>) {
    let c = pen.c;
    crate::cleanup_dialog::paint_veil(pen, g);
    if *card == Card::Veil {
        return;
    }
    let (r, buttons) = card_rects(g, card);
    pen.floating(r, c.paper, Radius::M);
    let (icon_name, name, end) = card.title();
    let icon = Rect::new(
        r.x + 16.0,
        r.y + 16.0 + 6.0,
        Layout::ICON_SIZE,
        Layout::ICON_SIZE,
    );
    let ink = match card {
        Card::Lost { .. } => c.ink_alert,
        _ => c.ink_strong,
    };
    if icon_name == "spinner" {
        pen.icon_turned("spinner", icon, ink, s.spin());
    } else {
        pen.icon(icon_name, icon, ink);
    }
    // The name gives way; the end of the sentence stays.
    let x = icon.right() + 8.0;
    let room = r.right() - 16.0 - x;
    let tail = format!(" {end}");
    let tail_w = pen.measure(&tail, FontSize::Lead, Weight::Semibold);
    let name = pen.fit(
        name,
        FontSize::Lead,
        Weight::Semibold,
        (room - tail_w).max(0.0),
    );
    pen.text(
        &format!("{name}{tail}"),
        FontSize::Lead,
        Weight::Semibold,
        c.ink_strong,
        Rect::new(x, r.y + 16.0, room, 28.0),
        Align::Left,
    );
    let body = Rect::new(r.x + 16.0, r.y + 52.0, r.w - 32.0, 20.0);
    let text = pen.fit(&card.body(), FontSize::Body, Weight::Regular, body.w);
    pen.text(
        &text,
        FontSize::Body,
        Weight::Regular,
        c.ink,
        body,
        Align::Left,
    );
    if let Card::Again { secs, .. } | Card::Silent { secs, .. } = card {
        pen.digits(
            &format!("{secs} 秒経過"),
            FontSize::Small,
            Weight::Regular,
            c.ink,
            Rect::new(body.x, body.bottom() + 6.0, body.w, 16.0),
            Align::Left,
        );
    }
    let focus = s.remote_card_focus(card);
    for (b, br) in buttons {
        let primary = b != Button::Cut;
        let look = if primary { Look::Primary } else { Look::Button };
        let cell = Cell::new(br, look).text(b.label());
        crate::popup::paint_cell(pen, &cell, hover == Some(Spot::Button(b)));
        // The ring is on the button to press; 「切断」 alone gets it once the keys move.
        if focus == Some(b) && (primary || s.remote_view.focus != 0) {
            pen.outline(br, c.ring, Radius::S, 2.0);
        }
    }
}

/// What a screen reader is told: the mark (a button with a menu, off while the link is cut),
/// the menu, and the card as a dialog with its buttons.
pub fn marks(s: &Studio, g: &Geometry) -> Vec<crate::a11y::Mark> {
    use gpui::accesskit;
    let mark = |key: &str, role, label: String, r: Rect, spot: Option<Spot>| {
        let mut node = accesskit::Node::new(role);
        node.set_label(label);
        node.set_bounds(crate::a11y::bounds(r));
        crate::a11y::Mark {
            key: key.into(),
            children: Vec::new(),
            node,
            fold: None,
            pick: None,
            press: spot.map(Hit::Remote),
            turn: None,
            edge: None,
        }
    };
    let mut out = Vec::new();
    if let Some(card) = s.remote_card() {
        // The veil says nothing yet, and nothing under it can be reached.
        if card == Card::Veil {
            return out;
        }
        let (r, buttons) = card_rects(g, &card);
        let mut dialog = mark(
            "remote-card",
            accesskit::Role::AlertDialog,
            card.title_text(),
            r,
            None,
        );
        dialog.node.set_description(card.body());
        let focus = s.remote_card_focus(&card);
        for (b, br) in buttons {
            let mut m = mark(
                &format!("remote-card-{b:?}"),
                accesskit::Role::Button,
                b.label().into(),
                br,
                Some(Spot::Button(b)),
            );
            if focus == Some(b) {
                m.node.set_selected(true);
            }
            dialog.children.push(m);
        }
        out.push(dialog);
        return out;
    }
    // The list of a plugin's knobs (PLG-080).
    out.extend(crate::remote::knobs::view::marks(s, g));
    let Some(tag) = tag(s, &s.bar_layout(g.size.0)) else {
        return out;
    };
    let r = Rect::new(tag.r.x, tag.r.y - Layout::TOP_BAR_H, tag.r.w, tag.r.h);
    let mut m = mark(
        "remote-tag",
        accesskit::Role::Button,
        tag.name.clone(),
        r,
        Some(Spot::Tag),
    );
    m.node.set_has_popup(accesskit::HasPopup::Menu);
    if tag.cut() {
        m.node.set_disabled();
    } else if s.remote_view.menu {
        m.node.set_expanded(true);
    } else {
        m.node.set_expanded(false);
    }
    out.push(m);
    if s.remote_view.menu {
        let (mr, rows) = menu(&tag);
        let mut list = mark(
            "remote-menu",
            accesskit::Role::Menu,
            tag.name.clone(),
            mr,
            None,
        );
        for (spot, row) in rows {
            if spot == Spot::MenuCut {
                list.children.push(mark(
                    "remote-menu-cut",
                    accesskit::Role::MenuItem,
                    CUT.into(),
                    row,
                    Some(spot),
                ));
            } else if let (Spot::MenuLatency, Some(ms)) = (spot, tag.latency()) {
                let mut m = mark(
                    "remote-menu-latency",
                    accesskit::Role::MenuItem,
                    LATENCY.into(),
                    row,
                    None,
                );
                m.node.set_value(ms);
                m.node.set_disabled();
                list.children.push(m);
            }
        }
        out.push(list);
    }
    out
}
