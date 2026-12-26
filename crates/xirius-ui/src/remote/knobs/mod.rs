//! A list of an external plugin's knobs in place of its window, while a song of another PC is
//! operated (PLG-080). The plugin runs on the host; its window cannot be shown here, so a press
//! that would open it opens this list: each knob by its name, its value as the plugin writes it,
//! a knob to drag, a switch for one that is on or off, a menu for one of named choices.
//!
//! - [`near`]: the list's state here, what is asked of the host and how a value is changed (as
//!   any other edit, `plugin.param.set`: in the song, undone in one step).
//! - [`host`]: the host's side, which reads the plugin and trusts nothing it is asked.
//! - [`view`]: where the parts are, the presses and the drawing.
//!
//! A plugin of thousands of knobs is drawn by the rows that show and found by the search
//! alone; only the rows that show are watched for their values.

pub(crate) mod host;
pub(crate) mod near;
#[cfg(test)]
mod tests;
pub(crate) mod view;

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

use xirius_core::id::{PluginId, TrackId};
use xirius_remote::knobs::{CHOICES_MAX, Knob};

use crate::settings::FieldId;
use crate::settings::field::Field;

/// What the list says when a plugin has no knobs, and when the search finds none.
pub const NONE: &str = "パラメーターがありません";
pub const NO_HIT: &str = "見つかりません";
/// The search field's words.
pub const SEARCH: &str = "検索";
pub const SEARCH_LABEL: &str = "パラメーターを検索";
/// The tip of the (i): the plugin's own window shows on the host alone.
pub const ONLY_THERE: &str = "でだけ開きます";
pub const ONLY_THERE_LEAD: &str = "プラグインの画面は";

/// The body's size taken before the list is first drawn.
const W_DEFAULT: f32 = 1280.0;
const H_DEFAULT: f32 = 760.0;

/// How a knob is moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Turned, gliding.
    Glide,
    /// Turned, in steps.
    Steps,
    /// On or off.
    Switch,
    /// One of its named choices, from a menu.
    Choice,
}

/// One knob of the list and what is known of its value.
#[derive(Clone, Debug)]
pub struct Row {
    pub knob: Knob,
    /// The name, lower case, for the search.
    lower: String,
    /// The value the host read last, and the plugin's text for it.
    pub value: Option<f64>,
    pub text: Option<String>,
}

impl Row {
    pub fn new(knob: Knob) -> Row {
        Row {
            lower: knob.name.to_lowercase(),
            knob,
            value: None,
            text: None,
        }
    }

    pub fn kind(&self) -> Kind {
        let k = &self.knob;
        match k.steps {
            0 => Kind::Glide,
            1 => Kind::Switch,
            n if k.list && n < CHOICES_MAX => Kind::Choice,
            _ => Kind::Steps,
        }
    }

    /// Whether every word of the search is in the name (any case).
    pub fn found(&self, words: &[String]) -> bool {
        words.iter().all(|w| self.lower.contains(w.as_str()))
    }
}

/// A value on a knob's steps.
pub fn snap(v: f64, steps: u32) -> f64 {
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if steps == 0 {
        v
    } else {
        (v * f64::from(steps)).round() / f64::from(steps)
    }
}

/// A value as the list writes it: the plugin's text with the knob's unit after it (a VST3
/// plugin leaves the unit out of its text), or a number when the plugin has no text: the step
/// of a knob in steps, the value 0..1 of one that glides.
pub fn shown(knob: &Knob, value: f64, text: Option<&str>) -> String {
    match text {
        Some(t) => {
            let unit = knob.unit.trim();
            if unit.is_empty() || t.ends_with(unit) {
                t.to_string()
            } else {
                format!("{t} {unit}")
            }
        }
        None if knob.steps > 1 => format!("{}", (value * f64::from(knob.steps)).round() as i64),
        None => format!("{value:.3}"),
    }
}

/// A number typed for a knob the plugin cannot read text for, as [`shown`] writes it.
pub fn typed(knob: &Knob, text: &str) -> Option<f64> {
    let n: f64 = text
        .trim()
        .trim_end_matches(knob.unit.trim())
        .trim()
        .parse()
        .ok()?;
    if !n.is_finite() {
        return None;
    }
    Some(if knob.steps > 1 {
        snap(n / f64::from(knob.steps), knob.steps)
    } else {
        n.clamp(0.0, 1.0)
    })
}

/// Where the list stands with the host.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Asked, nothing back yet (or the host is still loading the plugin).
    Loading,
    /// Parts came; the rest are on their way.
    Parts {
        got: Vec<bool>,
    },
    Ready,
    /// The list cannot be shown: why.
    Cannot(String),
}

/// What has the keys in the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Focus {
    None,
    Search,
    /// A knob (its id): the arrows step it.
    Knob(u32),
    /// A value being typed.
    Value(u32),
}

/// A knob being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drag {
    pub id: u32,
    /// Where the pointer started and the value then.
    pub y: f32,
    pub from: f64,
    pub value: f64,
    pub moved: bool,
}

/// The list's state here, while it shows.
pub struct Panel {
    pub plugin: PluginId,
    pub track: TrackId,
    pub phase: Phase,
    pub rows: Vec<Row>,
    /// Row by knob id.
    pub at: HashMap<u32, usize>,
    pub search: Field,
    /// The rows the search finds (all of them without one), for the query they were found for.
    pub hits: Vec<usize>,
    hits_for: Option<String>,
    /// How far the list is scrolled, in pixels.
    pub scroll: f32,
    pub focus: Focus,
    /// The value typed, while one is.
    pub field: Field,
    pub drag: Option<Drag>,
    /// Values set here the host has not shown back yet: a value it reads meanwhile is the old
    /// one, and does not move the knob back.
    pub held: HashMap<u32, (f64, Instant)>,
    /// The names of knobs' choices, once they came.
    pub choices: HashMap<u32, Vec<String>>,
    /// The menu of this knob opens once its choices came.
    pub menu_wanted: Option<u32>,
    pub pinned: bool,
    /// How far the list was moved from its place.
    pub offset: (f32, f32),
    /// The bar is held: where the pointer took it, and the offset then.
    pub moving: Option<((f32, f32), (f32, f32))>,
    /// The scroll bar is held: where the pointer took it, and the scroll then.
    pub thumb: Option<(f32, f32)>,
    /// The rows the screen showed last: the first and how many; and the body's size then.
    pub shown: Cell<(usize, usize)>,
    pub size: Cell<(f32, f32)>,
    /// What was asked of the host and when.
    pub asked: Option<Instant>,
    pub watched: Vec<u32>,
    pub watched_at: Option<Instant>,
    pub choices_asked: Vec<u32>,
}

impl Panel {
    pub fn new(plugin: PluginId, track: TrackId) -> Panel {
        Panel {
            plugin,
            track,
            phase: Phase::Loading,
            rows: Vec::new(),
            at: HashMap::new(),
            search: Field::new(FieldId::Search, String::new()),
            hits: Vec::new(),
            hits_for: None,
            scroll: 0.0,
            focus: Focus::None,
            field: Field::new(FieldId::Value, String::new()),
            drag: None,
            held: HashMap::new(),
            choices: HashMap::new(),
            menu_wanted: None,
            pinned: false,
            offset: (0.0, 0.0),
            moving: None,
            thumb: None,
            shown: Cell::new((0, 0)),
            size: Cell::new((W_DEFAULT, H_DEFAULT)),
            asked: None,
            watched: Vec::new(),
            watched_at: None,
            choices_asked: Vec::new(),
        }
    }

    pub fn loading(&self) -> bool {
        matches!(self.phase, Phase::Loading | Phase::Parts { .. })
    }

    /// The rows the search finds, found again only when the query changed.
    pub fn refind(&mut self) {
        let query = self.search.text();
        if self.hits_for.as_deref() == Some(query.as_str()) {
            return;
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.hits = (0..self.rows.len())
            .filter(|i| self.rows[*i].found(&words))
            .collect();
        if self.hits_for.is_some() {
            self.scroll = 0.0;
        }
        self.hits_for = Some(query);
    }

    /// The rows changed: they are found again.
    pub fn rows_changed(&mut self) {
        self.at = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.knob.id, i))
            .collect();
        self.hits_for = None;
        let scroll = self.scroll;
        self.refind();
        self.scroll = scroll;
    }

    /// Whether a search is typed.
    pub fn searching(&self) -> bool {
        !self.search.text().trim().is_empty()
    }

    pub fn row(&self, id: u32) -> Option<&Row> {
        self.rows.get(*self.at.get(&id)?)
    }

    /// The value the knob shows: one set here and not yet shown back, else the host's.
    pub fn value(&self, id: u32) -> Option<f64> {
        if let Some(d) = self.drag.filter(|d| d.id == id) {
            return Some(d.value);
        }
        if let Some((v, _)) = self.held.get(&id) {
            return Some(*v);
        }
        self.row(id)?.value
    }
}
