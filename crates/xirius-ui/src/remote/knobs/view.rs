//! Where the list's parts are, what a press, a key or the wheel does on them, and how it is
//! drawn. The list floats over the song's screen, 560 × 640 at most: the bar of a device's
//! window (power, «track › plugin», the presets, the channel, the pin, the close), the search
//! with its count and the (i), then a row of 28 for each knob. Only the rows that show are
//! drawn and asked for.

use serde_json::json;
use xirius_design::{FontSize, Layout as L, Radius, Weight};

use super::{Focus, Kind, NO_HIT, NONE, ONLY_THERE, ONLY_THERE_LEAD, Panel, Phase, shown};
use crate::draw::{Align, Pen};
use crate::remote::view::Phase as LinkPhase;
use crate::remote::view::bar::{RECONNECTING, Spot};
use crate::studio::{Geometry, Hit, Rect, Studio};
use crate::title_bar::{self, BAR_H, Seats};
use crate::tools::Mods;

/// The list's size at most, and its rows' height.
pub const W: f32 = 560.0;
pub const H: f32 = 640.0;
pub const ROW: f32 = 28.0;
/// From the list's top: the search's row, and the rows'.
const SEARCH_Y: f32 = 44.0;
const LIST_Y: f32 = 80.0;
const SIDE: f32 = 8.0;
/// The count's room right of the search, and the (i).
const COUNT_W: f32 = 52.0;
const INFO: f32 = 28.0;
/// In a row: the name's indent, the knob's or switch's column from the right, and the value's
/// right end.
const NAME_X: f32 = 16.0;
const DIAL_R: f32 = 24.0;
const DIAL_W: f32 = 34.0;
const KNOB: f32 = 20.0;
const VALUE_R: f32 = 78.0;
const VALUE_PAD: f32 = 6.0;
const VALUE_MIN: f32 = 40.0;
const VALUE_MAX: f32 = 180.0;
const CHEV: f32 = 12.0;
/// The scroll bar.
const BAR_W: f32 = 4.0;
/// The card over a list whose link is cut.
const CUT_W: f32 = 300.0;
const CUT_H: f32 = 60.0;
const CUT_Y: f32 = 290.0;
/// The rows drawn while the list loads, and the widths of their bars.
const SKELETON: usize = 20;
const NAME_BARS: [f32; 10] = [62.0, 74.0, 70.0, 64.0, 72.0, 60.0, 82.0, 66.0, 78.0, 58.0];
const VALUE_BARS: [f32; 5] = [28.0, 34.0, 40.0, 30.0, 36.0];

/// A part of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Power,
    Prev,
    Preset,
    Next,
    Channel,
    Pin,
    Close,
    /// The bar's empty stretch and the name: the list moves by it.
    Head,
    Search,
    SearchClear,
    Info,
    /// A knob's row: its name, its value (typed, or a menu of choices), its knob or switch.
    Name(u32),
    Value(u32),
    Dial(u32),
    Switch(u32),
    /// The scroll bar.
    Track,
    /// Anywhere else on the list.
    Body,
}

impl Part {
    /// What the pointer shows over it.
    pub fn want(self) -> crate::want::Want {
        use crate::want::Want;
        match self {
            Part::Head | Part::Body | Part::Name(_) | Part::Track => Want::Plain,
            Part::Search => Want::Text,
            Part::Dial(_) => Want::DragV,
            Part::Power
            | Part::Prev
            | Part::Preset
            | Part::Next
            | Part::Channel
            | Part::Pin
            | Part::Close
            | Part::SearchClear
            | Part::Info
            | Part::Value(_)
            | Part::Switch(_) => Want::Press,
        }
    }
}

/// Where the list's parts lie on the body.
pub struct Layout {
    pub panel: Rect,
    pub bar: Rect,
    pub title: title_bar::Bar,
    pub search: Rect,
    pub count: Rect,
    pub info: Rect,
    pub list: Rect,
}

impl Layout {
    /// The rect of row `n` of the rows found.
    pub fn row(&self, n: usize, scroll: f32) -> Rect {
        Rect::new(
            self.panel.x,
            self.list.y + n as f32 * ROW - scroll,
            self.panel.w,
            ROW,
        )
    }

    pub fn dial(&self, row: Rect, kind: Kind) -> Rect {
        let right = self.panel.right() - DIAL_R;
        match kind {
            Kind::Switch => Rect::new(right - DIAL_W, row.y + (ROW - 20.0) / 2.0, DIAL_W, 20.0),
            _ => Rect::new(
                right - DIAL_W / 2.0 - KNOB / 2.0,
                row.y + (ROW - KNOB) / 2.0,
                KNOB,
                KNOB,
            ),
        }
    }

    /// The value's button, as wide as its text.
    pub fn value(&self, row: Rect, text: &str, kind: Kind) -> Rect {
        let chev = if kind == Kind::Choice {
            CHEV + 4.0
        } else {
            0.0
        };
        // The estimate is short of the digits and of `%`: room is left so no value is cut.
        let w = (crate::browser::text_width(text, FontSize::Body) * 1.3 + VALUE_PAD * 2.0 + chev)
            .clamp(VALUE_MIN, VALUE_MAX);
        let right = self.panel.right() - VALUE_R + VALUE_PAD;
        Rect::new(right - w, row.y + 2.0, w, ROW - 4.0)
    }

    /// How far the rows scroll at most.
    pub fn most(&self, rows: usize) -> f32 {
        (rows as f32 * ROW - self.list.h).max(0.0)
    }
}

/// The list's layout on a body of `size`, moved by `offset`.
pub fn layout(size: (f32, f32), k: &Panel, track: &str, device: &str) -> Layout {
    let w = W.min((size.0 - 16.0).max(200.0));
    let h = H.min((size.1 - 16.0).max(200.0));
    let x = ((size.0 - w) / 2.0 + k.offset.0).clamp(0.0, (size.0 - w).max(0.0));
    let y = (16.0 + k.offset.1).clamp(0.0, (size.1 - h).max(0.0));
    let panel = Rect::new(x.round(), y.round(), w, h);
    let bar = Rect::new(panel.x, panel.y, panel.w, BAR_H);
    let seats = Seats {
        power: true,
        sidechain: false,
        channel: true,
        source: "",
    };
    let title = title_bar::layout(bar, track, device, seats);
    let info = Rect::new(panel.right() - SIDE - INFO, panel.y + SEARCH_Y, INFO, INFO);
    let count = Rect::new(info.x - 8.0 - COUNT_W, panel.y + SEARCH_Y, COUNT_W, INFO);
    let search = Rect::new(
        panel.x + SIDE,
        panel.y + SEARCH_Y,
        (count.x - 8.0 - panel.x - SIDE).max(0.0),
        crate::search_box::HEIGHT,
    );
    let list = Rect::new(
        panel.x,
        panel.y + LIST_Y,
        panel.w,
        (panel.h - LIST_Y - 4.0).max(0.0),
    );
    Layout {
        panel,
        bar,
        title,
        search,
        count,
        info,
        list,
    }
}

impl Studio {
    /// The list and the names its bar shows, while it is open.
    fn knobs_shown(&self) -> Option<(&Panel, String, String)> {
        let k = self.remote.far.knobs.as_ref()?;
        self.song.shadow()?;
        let p = self.project();
        let t = p.tracks.get(&k.track)?;
        let x = t.inserts.iter().find(|x| x.id == k.plugin)?;
        Some((k, t.shown_name().to_string(), x.name.clone()))
    }

    pub(crate) fn knobs_layout(&self, g: &Geometry) -> Option<Layout> {
        let (k, track, device) = self.knobs_shown()?;
        Some(layout(g.size, k, &track, &device))
    }

    /// The host's name, as the top bar's mark says it.
    fn knobs_far_name(&self) -> String {
        self.remote_tag_link()
            .map(|(_, name)| name)
            .unwrap_or_default()
    }

    /// Whether the link to the host is cut, and the host's name.
    fn knobs_cut(&self) -> Option<String> {
        let (link, name) = self.remote_tag_link()?;
        LinkPhase::of(&link.state).cut().then_some(name)
    }

    /// Whether ‹ and › step through the host's presets of the plugin: not while the list
    /// loads or the link is cut, and only as far as the host's list goes (the same rule as a
    /// plugin's window). Until the host's list came, there is nothing to step through.
    pub(crate) fn knobs_steps(&self) -> (bool, bool) {
        let Some(k) = self.remote.far.knobs.as_ref() else {
            return (false, false);
        };
        if k.loading() || self.knobs_cut().is_some() {
            return (false, false);
        }
        let p = self.project();
        let Some(x) = p
            .tracks
            .get(&k.track)
            .and_then(|t| t.inserts.iter().find(|x| x.id == k.plugin))
        else {
            return (false, false);
        };
        let presets = &self.instruments.presets;
        let list = presets.external.get(&x.uid.to_ascii_lowercase());
        let known = presets
            .origin(x)
            .is_some_and(|o| list.is_some_and(|l| l.contains(&o)));
        xirius_vst3::preset_steps(list.map_or(0, Vec::len), known)
    }

    /// The part of the list at a point, when it is over one. A menu over it, or a card over
    /// the screen, has the press first.
    pub(crate) fn knobs_hit(&self, g: &Geometry, x: f32, y: f32) -> Option<Part> {
        if self.popup.is_some() {
            return None;
        }
        let l = self.knobs_layout(g)?;
        if !l.panel.contains(x, y) {
            return None;
        }
        let k = self.remote.far.knobs.as_ref()?;
        let b = &l.title;
        let bar = [
            (b.power, Part::Power),
            (b.prev, Part::Prev),
            (Some(b.tag), Part::Preset),
            (b.next, Part::Next),
            (b.channel, Part::Channel),
            (Some(b.pin), Part::Pin),
            (Some(b.close), Part::Close),
        ];
        let cut = self.knobs_cut().is_some();
        if l.bar.contains(x, y) {
            let part = bar
                .into_iter()
                .find(|(r, _)| r.is_some_and(|r| r.contains(x, y)))
                .map_or(Part::Head, |(_, p)| p);
            // While the list loads, or the link is cut, the presets do not step; nor past the
            // ends of the host's list.
            let (prev, next) = self.knobs_steps();
            let off = ((k.loading() || cut)
                && matches!(part, Part::Prev | Part::Next | Part::Preset | Part::Power))
                || (part == Part::Prev && !prev)
                || (part == Part::Next && !next);
            return Some(if off { Part::Head } else { part });
        }
        if cut {
            return Some(Part::Body);
        }
        let inert = k.loading() || matches!(k.phase, Phase::Cannot(_)) || k.rows.is_empty();
        if l.info.contains(x, y) {
            return Some(Part::Info);
        }
        if l.search.contains(x, y) {
            if inert {
                return Some(Part::Body);
            }
            if crate::search_box::clear_hit(
                l.search,
                crate::search_box::Spec::new(false).pad,
                &k.search,
                x,
                y,
            ) {
                return Some(Part::SearchClear);
            }
            return Some(Part::Search);
        }
        if !l.list.contains(x, y) || inert {
            return Some(Part::Body);
        }
        if x >= l.panel.right() - SIDE {
            return Some(Part::Track);
        }
        let n = ((y - l.list.y + k.scroll) / ROW).floor();
        if n < 0.0 {
            return Some(Part::Body);
        }
        let Some(row) = k.hits.get(n as usize).and_then(|i| k.rows.get(*i)) else {
            return Some(Part::Body);
        };
        let id = row.knob.id;
        let r = l.row(n as usize, k.scroll);
        let kind = row.kind();
        if l.dial(r, kind).contains(x, y) {
            match kind {
                Kind::Switch => return Some(Part::Switch(id)),
                Kind::Glide | Kind::Steps => return Some(Part::Dial(id)),
                Kind::Choice => {}
            }
        }
        if kind != Kind::Switch {
            let text = row_text(k, id);
            if l.value(r, &text, kind).contains(x, y) {
                return Some(Part::Value(id));
            }
        }
        Some(Part::Name(id))
    }

    /// A press on the body: the list takes it when it is over the list. A press anywhere else
    /// puts a value being typed in.
    pub(crate) fn knobs_down(
        &mut self,
        g: &Geometry,
        x: f32,
        y: f32,
        clicks: u32,
        _mods: Mods,
    ) -> bool {
        if self.remote.far.knobs.is_none() || self.remote_card().is_some() {
            return false;
        }
        let Some(part) = self.knobs_hit(g, x, y) else {
            if self.popup.is_none() {
                self.knobs_blur();
            }
            return false;
        };
        self.knobs_press(g, part, x, y, clicks);
        true
    }

    /// The keys leave the list: a value typed goes in, the search keeps what it has.
    fn knobs_blur(&mut self) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        match k.focus {
            Focus::Value(_) => self.knobs_type_done(),
            Focus::Search | Focus::Knob(_) => k.focus = Focus::None,
            Focus::None => {}
        }
    }

    /// A press on a part of the list (by the pointer at `(x, y)`, or by a screen reader).
    pub(crate) fn knobs_press(&mut self, g: &Geometry, part: Part, x: f32, y: f32, clicks: u32) {
        let Some(k) = self.remote.far.knobs.as_ref() else {
            return;
        };
        if let Focus::Value(id) = k.focus
            && part != Part::Value(id)
        {
            self.knobs_type_done();
        }
        let Some(l) = self.knobs_layout(g) else {
            return;
        };
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let (plugin, track) = (k.plugin, k.track);
        match part {
            Part::Close => self.far_knobs_close(),
            Part::Head | Part::Body | Part::Info => {
                k.moving = (part == Part::Head && clicks < 2).then_some(((x, y), k.offset));
                if part != Part::Head {
                    k.focus = Focus::None;
                }
            }
            Part::Pin => k.pinned = !k.pinned,
            Part::Power => {
                let p = self.project();
                let off = p
                    .tracks
                    .get(&track)
                    .and_then(|t| t.inserts.iter().find(|x| x.id == plugin))
                    .is_some_and(|x| x.deactivated);
                let command = if off {
                    "plugin.activate"
                } else {
                    "plugin.bypass"
                };
                // design-lint: allow(ui-blocking-io) PLG-080: guarded UI dispatcher; the host's song takes the edit through the link.
                self.run_command(command, json!({ "ids": [plugin.to_string()] }));
            }
            Part::Prev | Part::Next => {
                self.step_device_preset(plugin, part == Part::Next);
            }
            Part::Preset => {
                let anchor = l.title.tag;
                self.open_inst_menu(crate::instrument::menu::Menu::Preset(track, plugin), anchor);
            }
            Part::Channel => self.open_channel_beside(track, plugin, Self::editor_foreground()),
            Part::Search => {
                k.focus = Focus::Search;
            }
            Part::SearchClear => {
                k.search.set(String::new());
                k.focus = Focus::Search;
                k.refind();
            }
            Part::Name(id) => {
                k.focus = Focus::Knob(id);
                if clicks >= 2 {
                    self.knobs_grab(id, y, clicks);
                }
            }
            Part::Value(id) => match k.row(id).map(super::Row::kind) {
                Some(Kind::Choice) => {
                    k.focus = Focus::Knob(id);
                    self.knobs_menu(id);
                }
                Some(_) if k.focus != Focus::Value(id) => self.knobs_type(id),
                Some(_) | None => {}
            },
            Part::Switch(id) => {
                k.focus = Focus::Knob(id);
                let on = k.value(id).is_some_and(|v| v >= 0.5);
                self.knobs_set(id, if on { 0.0 } else { 1.0 });
            }
            Part::Dial(id) => self.knobs_grab(id, y, clicks),
            Part::Track => {
                let total = k.hits.len();
                let most = l.most(total);
                if most > 0.0 {
                    let at = ((y - l.list.y) / l.list.h).clamp(0.0, 1.0);
                    k.scroll = (at * (most + l.list.h) - l.list.h / 2.0).clamp(0.0, most);
                    k.thumb = Some((y, k.scroll));
                }
            }
        }
    }

    /// The scroll bar held: the rows follow the pointer.
    pub(crate) fn knobs_thumb(&mut self, g: &Geometry, y: f32) -> bool {
        let Some(l) = self.knobs_layout(g) else {
            return false;
        };
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return false;
        };
        let Some((from, scroll)) = k.thumb else {
            return false;
        };
        let most = l.most(k.hits.len());
        let total = k.hits.len() as f32 * ROW;
        if total > 0.0 {
            k.scroll = (scroll + (y - from) * total / l.list.h).clamp(0.0, most);
        }
        true
    }

    /// The wheel over the list scrolls its rows. True when it was over the list.
    pub(crate) fn knobs_wheel(&mut self, g: &Geometry, x: f32, y: f32, dy: f32) -> bool {
        if self.popup.is_some() || self.remote_card().is_some() {
            return false;
        }
        let Some(l) = self.knobs_layout(g) else {
            return false;
        };
        if !l.panel.contains(x, y) {
            return false;
        }
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return false;
        };
        k.refind();
        let most = l.most(k.hits.len());
        k.scroll = (k.scroll - dy).clamp(0.0, most);
        true
    }

    /// The keys while the list has them: the search's and a value's editing keys, Enter puts a
    /// value in, Esc leaves a field (and then shuts the list), the arrows step the knob that has
    /// the keys. Ctrl's keys go on to the field's own and the key map. True when taken.
    pub(crate) fn knobs_key(&mut self, key: &str, mods: Mods) -> bool {
        if self.popup.is_some() || self.remote_card().is_some() || mods.ctrl || mods.alt {
            return false;
        }
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return false;
        };
        match (k.focus.clone(), key) {
            (Focus::Value(_), "enter") => self.knobs_type_done(),
            (Focus::Value(id), "escape") => k.focus = Focus::Knob(id),
            (Focus::Value(_), _) => {
                if k.field.marked.is_empty() {
                    k.field.key(key, mods.shift, false);
                }
            }
            (Focus::Search, "escape" | "enter") => k.focus = Focus::None,
            (Focus::Search, _) => {
                if k.search.marked.is_empty() {
                    k.search.key(key, mods.shift, false);
                    k.refind();
                }
            }
            (Focus::Knob(id), "up" | "right") => self.knobs_step(id, 1),
            (Focus::Knob(id), "down" | "left") => self.knobs_step(id, -1),
            (Focus::Knob(id), "enter") => self.knobs_type(id),
            (_, "escape") if !k.pinned => self.far_knobs_close(),
            _ => return false,
        }
        true
    }

    /// Where a knob's menu opens: under its value.
    pub(crate) fn knobs_anchor(&self, id: u32) -> (f32, f32) {
        let Some(k) = self.remote.far.knobs.as_ref() else {
            return (0.0, 0.0);
        };
        let (first, _) = k.shown.get();
        let size = k.size.get();
        let Some((_, track, device)) = self.knobs_shown() else {
            return (0.0, 0.0);
        };
        let l = layout(size, k, &track, &device);
        let n = k
            .hits
            .iter()
            .position(|i| k.rows[*i].knob.id == id)
            .unwrap_or(first);
        let r = l.row(n, k.scroll);
        let kind = k.row(id).map_or(Kind::Choice, super::Row::kind);
        let v = l.value(r, &row_text(k, id), kind);
        (v.x, v.bottom())
    }

    /// The field typed in the list, while one has the keys.
    pub(crate) fn knobs_field(&self) -> Option<&crate::settings::field::Field> {
        let k = self.remote.far.knobs.as_ref()?;
        self.song.shadow()?;
        match k.focus {
            Focus::Search => Some(&k.search),
            Focus::Value(_) => Some(&k.field),
            _ => None,
        }
    }

    pub(crate) fn knobs_field_mut(&mut self) -> Option<&mut crate::settings::field::Field> {
        self.knobs_field()?;
        let k = self.remote.far.knobs.as_mut()?;
        // The search finds again at the next step, with what was typed.
        if k.focus == Focus::Search {
            Some(&mut k.search)
        } else {
            Some(&mut k.field)
        }
    }

    pub(crate) fn knobs_field_rect(&self, g: &Geometry) -> Option<Rect> {
        let k = self.remote.far.knobs.as_ref()?;
        self.knobs_field()?;
        let l = self.knobs_layout(g)?;
        match k.focus {
            Focus::Search => Some(crate::search_box::text_rect(
                l.search,
                crate::search_box::Spec::new(true).pad,
            )),
            Focus::Value(id) => {
                let n = k.hits.iter().position(|i| k.rows[*i].knob.id == id)?;
                let r = l.row(n, k.scroll);
                Some(field_rect(&l, r))
            }
            _ => None,
        }
    }
}

/// Where a value is typed in its row.
fn field_rect(l: &Layout, row: Rect) -> Rect {
    let right = l.panel.right() - VALUE_R + VALUE_PAD;
    Rect::new(right - 120.0, row.y + 2.0, 120.0, ROW - 4.0)
}

/// A knob's value as its row writes it; empty while it has not come.
fn row_text(k: &Panel, id: u32) -> String {
    let Some(row) = k.row(id) else {
        return String::new();
    };
    let Some(v) = k.value(id) else {
        return String::new();
    };
    // A choice set here is named at once; any other value keeps the host's text, which
    // follows a drag as the host reads it back.
    if row.kind() == Kind::Choice
        && let Some(name) = k
            .choices
            .get(&id)
            .and_then(|c| c.get((v * f64::from(row.knob.steps)).round() as usize))
    {
        return name.clone();
    }
    shown(&row.knob, v, row.text.as_deref())
}

/// What a screen reader is told of the list: a dialog named for the plugin, its search, its
/// close, and the rows that show (a slider, a switch or a menu each, with its value).
pub fn marks(s: &Studio, g: &Geometry) -> Vec<crate::a11y::Mark> {
    use gpui::accesskit::{self, Role, Toggled};
    let Some((k, _, device)) = s.knobs_shown() else {
        return Vec::new();
    };
    let l = layout(g.size, k, "", &device);
    let mark = |key: String, role, label: String, r: Rect, part: Option<Part>| {
        let mut node = accesskit::Node::new(role);
        node.set_label(label);
        node.set_bounds(crate::a11y::bounds(r));
        crate::a11y::Mark {
            key,
            children: Vec::new(),
            node,
            fold: None,
            pick: None,
            press: part.map(|p| Hit::Remote(Spot::Knobs(p))),
            turn: None,
            edge: None,
        }
    };
    let mut dialog = mark("knobs".into(), Role::Dialog, device.clone(), l.panel, None);
    if k.loading() {
        dialog.node.set_busy();
    }
    dialog.children.push(mark(
        "knobs-close".into(),
        Role::Button,
        "閉じる".into(),
        l.title.close,
        Some(Part::Close),
    ));
    let mut search = mark(
        "knobs-search".into(),
        Role::SearchInput,
        super::SEARCH_LABEL.into(),
        l.search,
        Some(Part::Search),
    );
    search.node.set_value(k.search.text());
    if k.loading() || k.rows.is_empty() {
        search.node.set_disabled();
    }
    dialog.children.push(search);
    let (first, count) = k.shown.get();
    for n in first..(first + count).min(k.hits.len()) {
        let Some(row) = k.rows.get(k.hits[n]) else {
            continue;
        };
        let id = row.knob.id;
        let r = l.row(n, k.scroll);
        let text = row_text(k, id);
        let (role, part) = match row.kind() {
            Kind::Switch => (Role::Switch, Part::Switch(id)),
            Kind::Choice => (Role::ComboBox, Part::Value(id)),
            Kind::Glide | Kind::Steps => (Role::Slider, Part::Dial(id)),
        };
        let mut m = mark(
            format!("knob-{id}"),
            role,
            row.knob.name.clone(),
            r,
            Some(part),
        );
        match row.kind() {
            Kind::Switch => m
                .node
                .set_toggled(if k.value(id).is_some_and(|v| v >= 0.5) {
                    Toggled::True
                } else {
                    Toggled::False
                }),
            _ => {
                if let Some(v) = k.value(id) {
                    m.node.set_numeric_value(v);
                    m.node.set_min_numeric_value(0.0);
                    m.node.set_max_numeric_value(1.0);
                }
                m.node.set_value(text);
            }
        }
        if row.knob.read_only {
            m.node.set_read_only();
        }
        dialog.children.push(m);
    }
    vec![dialog]
}

/// The list over the song's screen.
pub fn paint(pen: &mut Pen, s: &Studio, g: &Geometry) {
    let Some((k, track, device)) = s.knobs_shown() else {
        return;
    };
    k.size.set(g.size);
    let c = pen.c;
    let l = layout(g.size, k, &track, &device);
    let p = s.project();
    let plugin = p
        .tracks
        .get(&k.track)
        .and_then(|t| t.inserts.iter().find(|x| x.id == k.plugin));
    let hover = match s.hover {
        Hit::Remote(Spot::Knobs(part)) => Some(part),
        _ => None,
    };
    let cut = s.knobs_cut();
    pen.floating(l.panel, c.paper, Radius::M);
    pen.mask(l.panel, |pen| {
        let loading = k.loading();
        let instrument =
            plugin.is_some_and(|x| x.kind == xirius_core::model::PluginKind::Instrument);
        title_bar::paint_with(
            pen,
            l.bar,
            &l.title,
            &title_bar::View {
                track: &track,
                device: &device,
                icon: if instrument { "piano" } else { "ins" },
                powered: plugin.is_some_and(|x| x.runs()),
                preset: if loading {
                    ""
                } else {
                    plugin.and_then(|x| x.preset.as_deref()).unwrap_or("")
                },
                modified: false,
                steps: s.knobs_steps(),
                pinned: k.pinned,
                keyed: false,
                seats: Seats {
                    power: true,
                    sidechain: false,
                    channel: true,
                    source: "",
                },
            },
        );
        paint_search(pen, s, k, &l, hover, cut.as_deref());
        pen.mask(l.list, |pen| paint_rows(pen, k, &l, hover));
        if let Some(name) = &cut {
            paint_cut(pen, s, &l, name);
        }
    });
}

fn paint_search(
    pen: &mut Pen,
    s: &Studio,
    k: &Panel,
    l: &Layout,
    hover: Option<Part>,
    cut: Option<&str>,
) {
    let c = pen.c;
    let spec = crate::search_box::Spec {
        placeholder: super::SEARCH,
        ..crate::search_box::Spec::new(k.focus == Focus::Search)
    };
    crate::search_box::paint(pen, l.search, &k.search, &spec);
    if k.loading() {
        let r = Rect::new(
            l.count.right() - L::ICON_SIZE,
            l.count.y + (l.count.h - L::ICON_SIZE) / 2.0,
            L::ICON_SIZE,
            L::ICON_SIZE,
        );
        pen.icon_turned("spinner", r, c.ink, s.spin());
    } else if !k.rows.is_empty() {
        let total = k.rows.len();
        let count = if k.searching() {
            format!("{} / {total}", k.hits.len())
        } else {
            format!("{total}")
        };
        pen.digits(
            &count,
            FontSize::Small,
            Weight::Regular,
            c.ink,
            l.count,
            Align::Right,
        );
    }
    if hover == Some(Part::Info) {
        pen.round(l.info, c.hover, Radius::S);
    }
    let icon = Rect::new(
        l.info.x + (l.info.w - L::ICON_SIZE) / 2.0,
        l.info.y + (l.info.h - L::ICON_SIZE) / 2.0,
        L::ICON_SIZE,
        L::ICON_SIZE,
    );
    pen.icon("info", icon, c.ink);
    if hover == Some(Part::Info) && cut.is_none() {
        let far = s.knobs_far_name();
        let tip = format!("{ONLY_THERE_LEAD}{far} {ONLY_THERE}");
        let body = Rect::new(0.0, 0.0, l.panel.right() + 200.0, l.panel.bottom());
        crate::hover_tip::balloon(pen, &tip, l.info, body);
    }
}

fn paint_rows(pen: &mut Pen, k: &Panel, l: &Layout, hover: Option<Part>) {
    let c = pen.c;
    // What the list says instead of rows sits where the first row's name would, as the
    // other lists' notes do (the browser's, a menu's 「見つかりません」).
    let note = |pen: &mut Pen, text: &str| {
        let w = pen.fit(
            text,
            FontSize::Body,
            Weight::Regular,
            l.list.w - 2.0 * NAME_X,
        );
        pen.text(
            &w,
            FontSize::Body,
            Weight::Regular,
            c.ink,
            Rect::new(
                l.list.x + NAME_X,
                l.list.y + 8.0,
                l.list.w - 2.0 * NAME_X,
                ROW,
            ),
            Align::Left,
        );
    };
    if let Phase::Cannot(why) = &k.phase {
        note(pen, why);
        return;
    }
    if k.rows.is_empty() {
        if k.loading() {
            for n in 0..SKELETON {
                let r = l.row(n, 0.0);
                let bar_h = 10.0;
                let y = r.y + (ROW - bar_h) / 2.0;
                pen.round(
                    Rect::new(r.x + NAME_X, y, NAME_BARS[n % 10], bar_h),
                    c.surface_3,
                    Radius::Xs,
                );
                let vw = VALUE_BARS[n % 5];
                let right = l.panel.right() - VALUE_R;
                pen.round(Rect::new(right - vw, y, vw, bar_h), c.surface_3, Radius::Xs);
                crate::mixer::paint::knob_track(pen, l.dial(r, Kind::Glide), 2.0);
            }
        } else {
            note(pen, NONE);
        }
        return;
    }
    if k.hits.is_empty() {
        note(pen, NO_HIT);
        return;
    }
    let first = (k.scroll / ROW).floor().max(0.0) as usize;
    let count = (l.list.h / ROW).ceil() as usize + 1;
    k.shown.set((first, count));
    let query = k.search.text();
    for n in first..(first + count).min(k.hits.len()) {
        let row = &k.rows[k.hits[n]];
        let id = row.knob.id;
        let r = l.row(n, k.scroll);
        let kind = row.kind();
        let focused = matches!(k.focus, Focus::Knob(f) | Focus::Value(f) if f == id);
        let ink = if row.knob.read_only {
            c.ink
        } else {
            c.ink_strong
        };
        let value_text = row_text(k, id);
        let v = if kind == Kind::Switch {
            Rect::new(l.dial(r, kind).x, r.y, 0.0, ROW)
        } else {
            l.value(r, &value_text, kind)
        };
        // The name gives way to the value.
        let name_w = (v.x - 8.0 - (r.x + NAME_X)).max(0.0);
        let word = query.split_whitespace().next().unwrap_or("");
        let name = pen.fit(&row.knob.name, FontSize::Body, Weight::Regular, name_w);
        crate::search_box::paint_matched(
            pen,
            &name,
            word,
            FontSize::Body,
            Weight::Regular,
            ink,
            Rect::new(r.x + NAME_X, r.y, name_w, ROW),
        );
        let value = k.value(id);
        match kind {
            Kind::Switch => {
                let d = l.dial(r, kind);
                let on = value.is_some_and(|v| v >= 0.5);
                let hot = hover == Some(Part::Switch(id));
                let (face, knob) = if on {
                    (if hot { c.fill_hover } else { c.fill }, c.on_fill)
                } else {
                    c.switch_off[usize::from(hot)]
                };
                pen.round(d, face, Radius::Pill);
                let kx = if on {
                    d.right() - 3.0 - 14.0
                } else {
                    d.x + 3.0
                };
                pen.round(Rect::new(kx, d.y + 3.0, 14.0, 14.0), knob, Radius::Pill);
                if focused {
                    pen.outline(d, c.ring, Radius::Pill, 2.0);
                }
            }
            Kind::Choice => {
                if hover == Some(Part::Value(id)) {
                    pen.round(v, c.hover, Radius::S);
                }
                let text = Rect::new(
                    v.x + VALUE_PAD,
                    v.y,
                    v.w - VALUE_PAD * 2.0 - CHEV - 4.0,
                    v.h,
                );
                let t = pen.fit(&value_text, FontSize::Body, Weight::Regular, text.w);
                pen.text(&t, FontSize::Body, Weight::Regular, ink, text, Align::Right);
                let chev = Rect::new(
                    v.right() - VALUE_PAD - CHEV,
                    v.y + (v.h - CHEV) / 2.0,
                    CHEV,
                    CHEV,
                );
                pen.icon("chevron-down", chev, ink);
                if focused {
                    pen.outline(v, c.ring, Radius::S, 2.0);
                }
            }
            Kind::Glide | Kind::Steps => {
                if k.focus == Focus::Value(id) {
                    let f = field_rect(l, r);
                    pen.round(f, c.field, Radius::S);
                    pen.outline(f, c.ring, Radius::S, 2.0);
                    k.field.paint(
                        pen,
                        Rect::new(f.x + VALUE_PAD, f.y, f.w - VALUE_PAD * 2.0, f.h),
                        crate::settings::field::Look {
                            size: FontSize::Body,
                            weight: Weight::Regular,
                            ink: c.ink_strong,
                            placeholder: "",
                            placeholder_ink: c.ink,
                            focused: true,
                        },
                    );
                } else {
                    if hover == Some(Part::Value(id)) && !row.knob.read_only {
                        pen.round(v, c.hover, Radius::S);
                    }
                    let text = Rect::new(v.x + VALUE_PAD, v.y, v.w - VALUE_PAD * 2.0, v.h);
                    let t = pen.fit(&value_text, FontSize::Body, Weight::Regular, text.w);
                    pen.digits(&t, FontSize::Body, Weight::Regular, ink, text, Align::Right);
                }
                let d = l.dial(r, kind);
                match value {
                    Some(v) => {
                        // A knob that starts in the middle (a pan, a pitch) turns from there.
                        let from = if (row.knob.default - 0.5).abs() < 1e-6 {
                            0.5
                        } else {
                            0.0
                        };
                        crate::mixer::paint::knob(pen, d, v as f32, from, 2.0, false);
                    }
                    None => crate::mixer::paint::knob_track(pen, d, 2.0),
                }
                if focused && k.focus != Focus::Value(id) {
                    pen.outline(
                        Rect::new(d.x - 3.0, d.y - 3.0, d.w + 6.0, d.h + 6.0),
                        c.ring,
                        Radius::Pill,
                        2.0,
                    );
                }
            }
        }
    }
    // The scroll bar, while the rows are more than show.
    let total = k.hits.len() as f32 * ROW;
    if total > l.list.h {
        let h = (l.list.h * l.list.h / total).max(24.0);
        let most = l.most(k.hits.len());
        let y = l.list.y + (l.list.h - h) * (k.scroll / most).clamp(0.0, 1.0);
        let hot = hover == Some(Part::Track) || k.thumb.is_some();
        pen.round(
            Rect::new(
                l.panel.right() - SIDE / 2.0 - BAR_W / 2.0 - 2.0,
                y,
                BAR_W,
                h,
            ),
            c.scroll_thumb[usize::from(hot)],
            Radius::Pill,
        );
    }
}

/// The link is cut: a veil under the bar, and a card in the middle.
fn paint_cut(pen: &mut Pen, s: &Studio, l: &Layout, name: &str) {
    let c = pen.c;
    // The bar stays clear; the veil's bottom corners follow the panel's.
    pen.shape(
        Rect::new(l.panel.x, l.bar.bottom(), l.panel.w, l.panel.h - l.bar.h),
        c.veil,
        Radius::M,
        crate::draw::Round::rows(false, true),
    );
    let w = CUT_W.min(l.panel.w - 24.0);
    let card = Rect::new(
        l.panel.x + (l.panel.w - w) / 2.0,
        l.panel.y + CUT_Y.min(l.panel.h - CUT_H - 12.0),
        w,
        CUT_H,
    );
    pen.floating(card, c.paper, Radius::M);
    let tail = format!(" {RECONNECTING}");
    let tail_w = pen.measure(&tail, FontSize::Small, Weight::Medium);
    let room = card.w - 32.0 - L::ICON_SIZE - 8.0;
    let name = pen.fit(
        name,
        FontSize::Small,
        Weight::Medium,
        (room - tail_w).max(0.0),
    );
    let text = format!("{name}{tail}");
    let tw = pen.measure(&text, FontSize::Small, Weight::Medium);
    let x = card.x + (card.w - (L::ICON_SIZE + 8.0 + tw)) / 2.0;
    let icon = Rect::new(
        x,
        card.y + (card.h - L::ICON_SIZE) / 2.0,
        L::ICON_SIZE,
        L::ICON_SIZE,
    );
    pen.icon_turned("spinner", icon, c.ink_strong, s.spin());
    pen.text(
        &text,
        FontSize::Small,
        Weight::Medium,
        c.ink_strong,
        Rect::new(icon.right() + 8.0, card.y, tw + 4.0, card.h),
        Align::Left,
    );
}
