//! The window of a built-in plug-in (UI-098, PLG-045): the shared title bar
//! (UI-322) over its knobs, floating over the screen. The keys button at the
//! head of an instrument track opens an instrument's, and the plug-in's row
//! in the mixer opens an instrument's or an effect's. A plug-in of its own
//! (VST3) opens its own window instead.
//!
//! The controls are the built-in's parameters as `xirius-params` lists them,
//! where the device's layout puts them (`device::layout`): a parameter added
//! there gets its control here. A knob turns while it is dragged and goes into
//! the song when it is let go (`plugin.param.set`, 0..1, one step); the other
//! ways a control moves are `device::input`'s (UI-324). A preset sets the device as its
//! file holds it, the knobs and the samples (`preset.load`, one step).

use std::collections::HashMap;

use gpui::{Bounds, Corners, point, px, size};
use serde_json::json;
use xirius_core::id::{PluginId, TrackId};
use xirius_core::model::{Plugin, PluginKind, Project, Track, TrackKind};
use xirius_design::{FontSize, Radius, Weight};
use xirius_engine::NoteKind;
use xirius_engine::stock::{VoiceStage, VoiceView};
use xirius_params::{BuiltinDef, ParamSpec};

use super::menu::Menu;
use crate::context::{Act, Item};
use crate::device::control::{self, KnobView, Look};
use crate::device::delay;
use crate::device::dynamics::{self, Dynamics};
use crate::device::eq;
use crate::device::graph::{self, Point};
use crate::device::layout::{self, Body, Mark, Slot};
use crate::device::play;
use crate::device::sampler;
use crate::draw::{Align, Pen};
use crate::mixer::meters::Meter;
use crate::popup::PopupKind;
use crate::studio::{Geometry, Rect, Studio};
use crate::title_bar;

/// The preset that is the device's own defaults (PLG-063).
pub const DEFAULT: &str = xirius_core::xpreset::DEFAULT_PRESET;

/// A built-in's presets: its Default first, then its factory presets (PLG-064). The
/// Sampler and the Drum Kit have only their Default.
pub fn presets(def: &BuiltinDef) -> Vec<&'static str> {
    let mut names = xirius_params::factory_names(def);
    // By name, as the session lists the files.
    names.sort_unstable();
    let mut v = vec![DEFAULT];
    v.extend(names);
    v
}

/// The knobs' values (0..1) of a preset: [`DEFAULT`] is the defaults, the rest are the
/// factory presets `xirius-params` ships (PLG-064), which leave the knobs they do not
/// name at their defaults.
pub fn preset_values(def: &BuiltinDef, preset: &str) -> Option<Vec<f64>> {
    if preset == DEFAULT {
        return Some(def.params.iter().map(|p| p.default_norm()).collect());
    }
    xirius_params::factory_presets(def)
        .into_iter()
        .find(|(name, _)| *name == preset)
        .map(|(_, values)| values)
}

/// The knobs' values (0..1) of a built-in plugin: what it keeps, else the
/// default. Empty for any other plugin.
pub fn values(plugin: &Plugin) -> Vec<f64> {
    plugin.builtin().map_or_else(Vec::new, |def| {
        def.params
            .iter()
            .map(|p| {
                plugin
                    .params
                    .get(p.id)
                    .copied()
                    .unwrap_or_else(|| p.default_norm())
            })
            .collect()
    })
}

/// The values (0..1) of `def`'s parameters as `plugin` keeps them, else their
/// defaults: a Sampler's zone's and a Drum Kit's pad's under their keys (UI-333,
/// UI-334), as [`sampler::scoped`] gives them.
pub fn values_of(plugin: &Plugin, def: &BuiltinDef) -> Vec<f64> {
    def.params
        .iter()
        .map(|p| {
            plugin
                .params
                .get(p.id)
                .copied()
                .unwrap_or_else(|| p.default_norm())
        })
        .collect()
}

/// The preset of the factory set (`Default` among them) the knobs a preset
/// sets are at, if any. The window's tag reads the files instead
/// ([`super::presets`]).
pub fn preset_of(plugin: &Plugin) -> Option<&'static str> {
    let def = plugin.builtin()?;
    let now = values(plugin);
    presets(def).into_iter().find(|p| {
        preset_values(def, p).is_some_and(|v| {
            def.params
                .iter()
                .zip(v.iter().zip(&now))
                .all(|(s, (a, b))| !s.preset || (a - b).abs() < 1e-6)
        })
    })
}

/// A knob's value as it reads (`-12.0 dB`, `1.20 kHz`, `付点`).
pub fn text(spec: &ParamSpec, norm: f64) -> String {
    control::text(spec, norm)
}

/// Does this plugin open in the window here (a built-in instrument or effect)?
pub fn is_built_in(plugin: &Plugin) -> bool {
    plugin.builtin().is_some()
}

/// An open window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Win {
    pub track: TrackId,
    pub plugin: PluginId,
    /// How many controls it has.
    pub knobs: usize,
    /// Its body's size, as the device's layout wants it.
    pub body: (f32, f32),
    /// The pin is down: the window stays when another device opens. An
    /// unpinned one takes the next device in (UI-323).
    pub pinned: bool,
    /// Its place in the cascade of the first positions of the independent windows: the count
    /// of windows open when it came, so a window keeps its place when another device fills it.
    pub seat: usize,
    /// A Sampler's zone (its file) or a Drum Kit's pad the window shows, and the
    /// pad's layer (UI-333, UI-334).
    pub pick: usize,
    pub layer: usize,
    /// The Drum Kit's bank whose pads show while it is not the chosen pad's: a bank
    /// tab shows its pads and leaves the pad chosen (UI-334, the mock's).
    pub bank: Option<usize>,
    /// It had samples when it was last laid out: it takes its size again once its
    /// files come or all go.
    pub filled: bool,
}

/// What a press in a window took hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Grab {
    /// The corner (UI-331): the body's size when it was taken.
    Size {
        plugin: PluginId,
        from: (f32, f32),
        pointer: (f32, f32),
    },
    /// A knob: its value (0..1) while it turns.
    Knob {
        plugin: PluginId,
        k: usize,
        start: f64,
        y: f32,
        value: f64,
    },
    /// A graph's point (UI-325): the parameters its x and y move, each with
    /// its value when it was taken and now (0..1).
    Point {
        plugin: PluginId,
        graph: usize,
        i: usize,
        pointer: (f32, f32),
        x: Option<(usize, f64, f64)>,
        y: Option<(usize, f64, f64)>,
        /// An EQ band's on (UI-326): let go before the pointer goes [`TAP`] from where it
        /// was pressed, the press on the chosen point switches the band and moves nothing.
        tap: Option<usize>,
    },
    /// A key or a pad (PLG-066): its note sounds while it is held and the pointer stays on it.
    Note { plugin: PluginId, pitch: u8 },
    /// The edge after the `j`th velocity layer of the chosen pad (UI-334): where it ended
    /// when it was taken and now, how far it may go, where the pointer was and the strip's
    /// width (all 128 velocities across it).
    Edge {
        plugin: PluginId,
        /// The pad whose layers it parts, as it was chosen at the press.
        pad: usize,
        j: usize,
        from: u8,
        now: u8,
        range: (u8, u8),
        x: f32,
        w: f32,
    },
}

impl Grab {
    pub(crate) fn plugin(&self) -> PluginId {
        match *self {
            Grab::Size { plugin, .. }
            | Grab::Knob { plugin, .. }
            | Grab::Point { plugin, .. }
            | Grab::Note { plugin, .. }
            | Grab::Edge { plugin, .. } => plugin,
        }
    }

    /// The point held: its plug-in, its graph and its index.
    fn point(&self) -> Option<(PluginId, usize, usize)> {
        match *self {
            Grab::Point {
                plugin, graph, i, ..
            } => Some((plugin, graph, i)),
            _ => None,
        }
    }
}

/// A part of a window: the title bar's seats first (UI-322), then the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The bar's drag handle: the name's band and the empty stretch.
    Head,
    Power,
    /// The tag «▾ name ●»: opens the preset list.
    Preset,
    /// The ‹ › stepping the presets (gone while the bar is narrow).
    PrevPreset,
    NextPreset,
    /// The side-chain seat's on button: the device's key on or off (UI-336).
    Sidechain,
    /// The seat's source button «name ▾»: opens the source list.
    Sources,
    /// The channel editor's button: a seat until MIX-042 opens its window.
    Channel,
    Pin,
    Close,
    /// The bottom right corner: the window's size (UI-331).
    Resize,
    Knob(usize),
    /// The `i`th point of the `graph`th graph (UI-325).
    Point(usize, usize),
    /// A graph's plane away from its points: a press there does nothing.
    Graph(usize),
    /// A tab of a narrow EQ choosing the band it shows (UI-326).
    Tab(usize),
    /// The button choosing what an EQ's analyser shows.
    Spectrum,
    /// The readout under a dynamics device's `i`th meter: a press clears
    /// the most it shows (UI-327).
    Readout(usize),
    /// A key of a Sampler's keyboard and a pad of a Drum Kit, by the note it plays (PLG-066).
    Key(u8),
    Pad(u8),
    /// A Sampler's or a Drum Kit's part that is not a parameter (UI-333, UI-334): a
    /// zone, a bank, a layer, a pad's M and S, the ‹ › of a sample, Browse.
    Spot(usize),
    Body,
}

/// The note a window's key or pad sounds (PLG-066).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Held {
    pub plugin: PluginId,
    pub track: TrackId,
    pub direct: bool,
    /// The key's own note, as it lights.
    pub pitch: u8,
    /// The note sent, after the track's transpose: `None` when that took it off the keyboard.
    pub heard: Option<u8>,
}

/// What an EQ's analyser shows and last heard (UI-326, ENG-073).
#[derive(Debug, Default)]
pub(crate) struct Analyser {
    pub tap: xirius_engine::stock::Tap,
    /// The samples gathered since the last look, the input's and the output's.
    gathered: [Vec<f32>; 2],
    /// The levels (dB at log-spaced frequencies) last worked out.
    pub levels: [Vec<f32>; 2],
    /// When they were.
    last: Option<std::time::Instant>,
}

impl Analyser {
    /// How often the levels are worked out again.
    const EVERY: std::time::Duration = std::time::Duration::from_millis(33);
    /// How many levels a line has.
    const POINTS: usize = 200;

    /// Takes what the probe gathered and, 30 times a second, works the
    /// levels out from the last of it. False for a device with no analyser.
    pub(crate) fn feed(&mut self, probe: &xirius_engine::stock::Probe, rate: f64) -> bool {
        use xirius_engine::analyzer;
        probe.set_tap(self.tap);
        let [input, output] = &mut self.gathered;
        if !probe.take_samples(input, output) {
            return false;
        }
        for buf in &mut self.gathered {
            let extra = buf.len().saturating_sub(analyzer::FFT_LEN);
            buf.drain(..extra);
        }
        let now = std::time::Instant::now();
        if self.last.is_some_and(|t| now - t < Self::EVERY) {
            return true;
        }
        self.last = Some(now);
        let wanted = [self.tap.input(), self.tap.output()];
        for ((levels, buf), on) in self.levels.iter_mut().zip(&self.gathered).zip(wanted) {
            *levels = if on && !buf.is_empty() {
                analyzer::spectrum(buf, rate, Self::POINTS)
            } else {
                Vec::new()
            };
        }
        true
    }
}

/// The Drum Kit pads chosen together (UI-357): a bit per pad, and the pad a Shift press
/// reaches from.
#[derive(Debug, Clone)]
pub(crate) struct PadSel {
    pub set: u128,
    pub anchor: usize,
    /// The chosen pads in the order they were chosen: the title lists them so.
    pub order: Vec<usize>,
}

/// The open windows, the last on top.
#[derive(Debug, Default)]
pub struct Windows {
    pub(crate) sample_intake: Option<super::sample_status::Intake>,
    pub(crate) sample_starting: Option<(PluginId, Vec<Option<usize>>)>,
    pub(crate) sample_failures: HashMap<(PluginId, Option<usize>), Vec<String>>,
    pub(crate) keyboard_drag: Option<(PluginId, play::ScrollDrag)>,
    pub(crate) midi_pressed: HashMap<PluginId, Vec<u8>>,
    pub(crate) multi_pressed: HashMap<TrackId, Vec<u8>>,
    pub(crate) keyboard_scroll: HashMap<PluginId, f32>,
    pub(crate) positions: crate::device_window::Positions,
    /// A detached view still owns the same Win and PluginId; only its surface changes.
    pub(crate) detached: std::collections::HashSet<PluginId>,
    pub(crate) detached_target: Option<PluginId>,
    pub(crate) activate_device: Option<(PluginId, u64)>,
    pub(crate) detached_channel: bool,
    /// The Macro Controls' own window is the surface now (UI-337).
    pub(crate) detached_macros: bool,
    pub open: Vec<Win>,
    pub(crate) pending: std::collections::HashSet<PluginId>,
    pub(crate) grab: Option<Grab>,
    /// The control the keys move (UI-324): its plug-in and its parameter.
    pub focus: Option<(PluginId, usize)>,
    /// The edge between two velocity layers that ← and → move, once pressed (UI-334).
    pub edge: Option<(PluginId, usize)>,
    /// The value being typed in a knob.
    pub entry: Option<crate::device::input::Entry>,
    /// A control the wheel or a controller's knob is turning (one step once
    /// it is still).
    pub(crate) sweep: Option<crate::device::input::Sweep>,
    /// Where the open instrument menu hangs, for the menu a row opens next.
    pub menu_at: Option<Rect>,
    /// The part under the pointer, while nothing is held (a point grows).
    pub hot: Option<(PluginId, Part)>,
    /// The point chosen on each device's graph: its graph and its index.
    pub chosen: HashMap<PluginId, (usize, usize)>,
    /// The Drum Kit pads chosen together, by Ctrl and Shift (UI-357); a kit not here has
    /// only the pad its window shows.
    pub(crate) pads: HashMap<PluginId, PadSel>,
    /// The point last pressed (UI-326): a second press on it within [`DOUBLE`] types its
    /// value, putting back the band the first one switched.
    pub(crate) pressed: Option<Pressed>,
    /// The graph's point that has the keys (UI-326): pressed on the graph, and nothing
    /// pressed or reached by Tab since. Only then do Space and a press on it switch its band;
    /// a point chosen in its column, on a tab, by its menu or by Tab is only chosen.
    pub(crate) on_point: Option<(PluginId, (usize, usize))>,
    /// Each open EQ's analyser.
    pub(crate) analysers: HashMap<PluginId, Analyser>,
    /// Each open window's output meter (ENG-072).
    pub(crate) meters: HashMap<PluginId, Meter>,
    /// Each open dynamics device's levels and their history (UI-327).
    pub(crate) dynamics: HashMap<PluginId, Dynamics>,
    /// Four seconds of Pitch Correction probe values, with audible timestamps (UI-359).
    pub(crate) pitch: HashMap<PluginId, crate::device::pitch::History>,
    /// Each open Delay's or Reverb's onsets: its repeats or reflections
    /// light from the last (UI-329, UI-330).
    pub(crate) echoes: HashMap<PluginId, delay::Echo>,
    /// Each open Sampler's or Drum Kit's newest voice while it sounds (UI-333, UI-334).
    pub(crate) voices: HashMap<PluginId, Sounding>,
    /// The devices whose probes write for a window, so a closed one stops.
    watched: Vec<PluginId>,
    /// The preset files the tags and their lists read (UI-332).
    pub(crate) presets: super::presets::Presets,
    /// The window a device last opened in and when: its frame lights a
    /// moment so the eye finds it (UI-323).
    pub(crate) flash: Option<(PluginId, std::time::Instant)>,
    /// The body's size each kind of device was last left at: its next
    /// window opens so (UI-331).
    pub(crate) sizes: HashMap<&'static str, (f32, f32)>,
    /// The note a key or a pad sounds (PLG-066).
    pub(crate) note: Option<Held>,
    /// Shift is held over a drop of files: a Drum Kit takes them as the layers of one pad
    /// (UI-334).
    pub(crate) drop_layers: bool,
    /// The keys left the window by Esc: the next Tab past the screen's last place goes on
    /// round, not back into it (L2-ui-5).
    pub(crate) passed: bool,
    /// The pad last pressed and when: it stays lit [`HIT`] after a short press (UI-334).
    pub(crate) hit: Option<(PluginId, u8, std::time::Instant)>,
    /// What files dragged over a Drum Kit would do there (UI-334), and the files.
    pub(crate) preview: Option<super::kit_drag::Preview>,
    pub(crate) dragged: super::kit_drag::Held,
    /// Where files held over a Sampler's or a Drum Kit's window would go, and the place
    /// that lights for it (the mock's `drop-over`).
    pub(crate) drop_on: Option<(PluginId, sampler::DropOn, Rect)>,
    /// A pad pressed on a Drum Kit's window, and when: the window chooses the layer that
    /// sounded once its probe hears the voice (the mock's `hitPad`).
    pub(crate) followed: Option<(PluginId, u8, std::time::Instant)>,
    /// How far each window's cut was turned over when it was last drawn ([`turn_of`]): its
    /// loop's ends are taken where they were drawn while Reverse turns it (the sixth
    /// review's low 2).
    pub(crate) turns: std::cell::RefCell<HashMap<PluginId, f64>>,
}

/// How far the pointer goes on a pressed point before the press moves it, not switches
/// its band (UI-326).
pub(crate) const TAP: f32 = 4.0;
/// [`TAP`] for a finger or a pen, which tremble more as they lift.
pub(crate) const TAP_COARSE: f32 = 10.0;

/// How soon a second press on a point is a double one (UI-326).
pub(crate) const DOUBLE: std::time::Duration = std::time::Duration::from_millis(400);

/// A press on a graph's point (UI-326): the point (its plug-in, its graph and its index),
/// when, and the band's on it switched with the value it had.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pressed {
    pub plugin: PluginId,
    pub at: (usize, usize),
    pub when: std::time::Instant,
    /// The band it switched: the parameter, its value before, and the step of the history
    /// the switch was (a double press takes that step back).
    pub flip: Option<Flip>,
}

/// A band a press switched: the parameter, its value before, and the step of the history the
/// switch was (none when the song did not take it).
pub(crate) type Flip = (usize, f64, Option<u64>);

/// How long a pad pressed waits for its voice to be heard.
const FOLLOW: std::time::Duration = std::time::Duration::from_millis(500);

/// A Sampler's or a Drum Kit's newest voice as its window last read it (UI-333, UI-334),
/// and when its stage began.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sounding {
    pub voice: VoiceView,
    pub since: std::time::Instant,
}

/// How long a pressed pad stays lit, however short the press (UI-334).
pub const HIT: std::time::Duration = std::time::Duration::from_millis(120);

/// The velocity of a press `y` down a pad `h` tall (UI-334): 127 at its top, 1 at its foot.
pub fn pad_velocity(y: f32, h: f32) -> u8 {
    let up = 1.0 - (y / h.max(1.0)).clamp(0.0, 1.0);
    ((up * 126.0).round() + 1.0).clamp(1.0, 127.0) as u8
}

/// How long an opened window's frame lights.
pub const FLASH: std::time::Duration = std::time::Duration::from_millis(500);
/// How wide the ring of an opened window is.
const FLASH_W: f32 = 3.0;
/// The square in the bottom right corner that takes the window's size.
pub const GRIP: f32 = 14.0;

/// The corner of the window whose frame is `r` that takes its size.
pub fn grip(r: Rect) -> Rect {
    Rect::new(r.right() - GRIP, r.bottom() - GRIP, GRIP, GRIP)
}

/// The body's size of `def` at about `want`: no narrower than the device
/// goes, no shorter than its controls need at that width (UI-331).
pub fn fit(def: &BuiltinDef, want: (f32, f32)) -> (f32, f32) {
    fit_of(def, want, None)
}

/// [`fit`] for `plugin`: a Sampler's and a Drum Kit's need follows their files.
pub fn fit_of(def: &BuiltinDef, want: (f32, f32), plugin: Option<&Plugin>) -> (f32, f32) {
    let (w, h) = layout::size_of(def, want.0.max(layout::min_w(def)), plugin);
    (w, want.1.max(h))
}

impl Windows {
    pub fn is_open(&self, id: PluginId) -> bool {
        self.open.iter().any(|w| w.plugin == id)
    }

    /// The value a control shows while it is dragged or swept.
    pub(crate) fn turning(&self, id: PluginId, k: usize) -> Option<f64> {
        match self.grab {
            Some(Grab::Knob {
                plugin,
                k: at,
                value,
                ..
            }) if plugin == id && at == k => Some(value),
            Some(Grab::Point { plugin, x, y, .. })
                if plugin == id && [x, y].iter().flatten().any(|(at, ..)| *at == k) =>
            {
                [x, y]
                    .into_iter()
                    .flatten()
                    .find(|(at, ..)| *at == k)
                    .map(|(.., now)| now)
            }
            _ => self
                .sweep
                .as_ref()
                .filter(|s| s.plugin == id && s.k == k)
                .map(|s| s.value),
        }
    }

    /// What is turning now, not yet in the song (M-ui-1): a knob dragged or swept, both
    /// values of a point dragged. Each is its plug-in, the index in its window's parameters
    /// and the value (0..1).
    pub(crate) fn turned(&self) -> Vec<(PluginId, usize, f64)> {
        let mut out = Vec::new();
        match self.grab {
            Some(Grab::Knob {
                plugin, k, value, ..
            }) => out.push((plugin, k, value)),
            Some(Grab::Point { plugin, x, y, .. }) => {
                out.extend(
                    [x, y]
                        .into_iter()
                        .flatten()
                        .map(|(k, _, now)| (plugin, k, now)),
                );
            }
            _ => {}
        }
        if let Some(s) = &self.sweep {
            out.push((s.plugin, s.k, s.value));
        }
        out
    }

    /// A device's values (0..1) as its window shows them: a control that is
    /// dragged or swept where it is turning to.
    pub(crate) fn shown(&self, plugin: &Plugin) -> Vec<f64> {
        let mut v = self
            .def_of(plugin)
            .map_or_else(Vec::new, |def| values_of(plugin, def));
        for (k, x) in v.iter_mut().enumerate() {
            if let Some(t) = self.turning(plugin.id, k) {
                *x = t;
            }
        }
        v
    }

    /// The window of `plugin`, if it is open.
    pub(crate) fn win_of(&self, id: PluginId) -> Option<&Win> {
        self.open.iter().find(|w| w.plugin == id)
    }

    /// The parameters the window of `plugin` shows: a Sampler's zone's, a Drum Kit's
    /// pad's (UI-333, UI-334), else the device's.
    pub(crate) fn def_of(&self, plugin: &Plugin) -> Option<&'static BuiltinDef> {
        sampler::scoped(plugin, self.win_of(plugin.id).map_or(0, |w| w.pick))
    }

    /// The band an EQ's window shows (the point chosen on its graph).
    pub fn band(&self, id: PluginId) -> usize {
        self.chosen
            .get(&id)
            .filter(|c| c.0 == 0)
            .map_or(eq::FIRST_BAND, |c| c.1.min(eq::NAMES.len() - 1))
    }

    /// What an EQ's analyser shows.
    pub fn tap(&self, id: PluginId) -> xirius_engine::stock::Tap {
        self.analysers.get(&id).map(|a| a.tap).unwrap_or_default()
    }

    /// Chooses what the analyser of an open EQ's window shows.
    pub fn set_tap(&mut self, id: PluginId, tap: xirius_engine::stock::Tap) -> bool {
        if !self.open.iter().any(|w| w.plugin == id) {
            return false;
        }
        let a = self.analysers.entry(id).or_default();
        if a.tap != tap {
            a.tap = tap;
            a.levels = Default::default();
        }
        true
    }

    /// The body of the window whose frame is `r`, on the screen, for the
    /// values it shows and the band chosen.
    pub(crate) fn body(&self, r: Rect, plugin: &Plugin, def: &BuiltinDef) -> Body {
        self.body_named(r, plugin, def, None)
    }

    pub(crate) fn body_named(
        &self,
        r: Rect,
        plugin: &Plugin,
        def: &BuiltinDef,
        output_name: Option<&str>,
    ) -> Body {
        let w = self.win_of(plugin.id);
        // A layer's edge dragged shows where it goes before the song takes it.
        let moved;
        let plugin = match (self.grab, w) {
            (
                Some(Grab::Edge {
                    plugin: id,
                    pad,
                    j,
                    now,
                    ..
                }),
                Some(w),
            ) if id == plugin.id && pad == w.pick.min(xirius_params::PADS - 1) => {
                let files = sampler::pad_files(def, plugin, pad);
                let mut x = plugin.clone();
                x.params
                    .extend(sampler::tops_with(def, plugin, &files, j, now));
                moved = x;
                &moved
            }
            _ => plugin,
        };
        let mut b = body_of(
            r,
            def,
            &self.shown(plugin),
            self.band(plugin.id),
            Some(plugin),
            w.map_or((0, 0, None), |w| (w.pick, w.layer, w.bank)),
            output_name,
        );
        if let Some(keyboard) = &mut b.keyboard {
            *keyboard = play::Keyboard::new(
                keyboard.view,
                self.keyboard_scroll
                    .get(&plugin.id)
                    .copied()
                    .unwrap_or((14.0 * play::Keyboard::PITCH - keyboard.view.w / 2.0).max(0.0)),
                keyboard.spec,
            );
            b.keys = keyboard.keys.clone();
            crate::device::sampler::place_zones(&mut b, &plugin.samples, w.map_or(0, |w| w.pick));
        }
        // Every pad chosen together wears the outline of the one shown (UI-357).
        if def.uid == "drum-kit" {
            let set = self.pads_of(plugin.id);
            for s in &mut b.spots {
                if let Mark::Pad(n) = s.mark {
                    s.on = 1u128
                        .checked_shl(n as u32)
                        .is_some_and(|bit| set & bit != 0);
                }
            }
            // Several chosen: the title is their names in the order chosen, without the
            // one pad's sample and note (the mock's "A2 A3 A4").
            if set.count_ones() > 1 {
                let names: Vec<&str> = self
                    .pad_order(plugin.id)
                    .into_iter()
                    .map(|n| xirius_params::PAD_NAMES[n.min(xirius_params::PADS - 1)])
                    .collect();
                if let Some(t) = b.spots.iter_mut().find(|s| s.mark == layout::Mark::Title) {
                    t.text = names.join(" ");
                    t.sub.clear();
                    t.note = None;
                }
            }
        }
        // The edge held or moved by the keys shows it.
        for s in &mut b.spots {
            if let layout::Mark::Edge(j) = s.mark {
                let held = matches!(self.grab, Some(Grab::Edge { plugin: id, j: at, .. }) if id == plugin.id && at == j);
                s.on = held || self.edge == Some((plugin.id, j));
            }
        }
        // The Compressor's Gain drives its key while a sidechain feeds it,
        // else its input (PLG-071).
        if def.uid == "compressor"
            && let Some((k, _)) = def.param("gain")
            && let Some(slot) = b.slots.iter_mut().find(|s| s.k == k)
        {
            let side = plugin.sidechain.as_ref().is_some_and(|s| s.on);
            slot.label = Some(if side { "Side Gain" } else { "Input Gain" });
        }
        b
    }

    /// The controls of the window whose frame is `r`, on the screen.
    pub(crate) fn slots(&self, r: Rect, plugin: &Plugin, def: &BuiltinDef) -> Vec<Slot> {
        self.body(r, plugin, def).slots
    }

    /// The points of the `n`th graph of the window whose frame is `r`.
    pub(crate) fn points_of(
        &self,
        r: Rect,
        plugin: &Plugin,
        def: &BuiltinDef,
        n: usize,
    ) -> Vec<Point> {
        let now = self.shown(plugin);
        self.body(r, plugin, def)
            .graphs
            .get(n)
            .map_or_else(Vec::new, |&g| self.points_in(def, n, g, &now, plugin.id))
    }

    /// The points of the `n`th graph `plane` of `id`'s window, where they were last drawn.
    fn points_in(
        &self,
        def: &BuiltinDef,
        n: usize,
        plane: Rect,
        values: &[f64],
        id: PluginId,
    ) -> Vec<Point> {
        let turn = self.turns.borrow().get(&id).copied();
        graph::points_turned(def, n, plane, values, turn)
    }

    /// The analyser's button of an EQ's window whose body is `b`.
    fn spectrum_of(&self, b: &Body, id: PluginId) -> Option<Rect> {
        b.spectrum.map(|at| eq::spectrum_rect(at, self.tap(id)))
    }

    /// Where a part sits in the window whose frame is `r`.
    pub fn part_rect(
        &self,
        r: Rect,
        p: &Project,
        track: &Track,
        plugin: &Plugin,
        def: &BuiltinDef,
        part: Part,
    ) -> Rect {
        let bar = bar(r, p, track, plugin, def);
        let body = || self.body(r, plugin, def);
        match part {
            Part::Head => bar.space,
            Part::Power => bar.power.unwrap_or_default(),
            Part::Preset => bar.tag,
            Part::PrevPreset => bar.prev.unwrap_or_default(),
            Part::NextPreset => bar.next.unwrap_or_default(),
            Part::Sidechain => bar.sidechain_on.unwrap_or_default(),
            Part::Sources => bar.sidechain_list.unwrap_or_default(),
            Part::Channel => bar.channel.unwrap_or_default(),
            Part::Pin => bar.pin,
            Part::Close => bar.close,
            Part::Resize => grip(r),
            Part::Knob(k) => body().slot(k).map(|s| s.hit(def)).unwrap_or_default(),
            Part::Point(n, i) => self
                .points_of(r, plugin, def, n)
                .get(i)
                .map(|p| {
                    let d = graph::POINT;
                    Rect::new(p.at.0 - d / 2.0, p.at.1 - d / 2.0, d, d)
                })
                .unwrap_or_default(),
            Part::Graph(n) => body().graphs.get(n).copied().unwrap_or_default(),
            Part::Tab(t) => body().tabs.get(t).map(|t| t.r).unwrap_or_default(),
            Part::Spectrum => self.spectrum_of(&body(), plugin.id).unwrap_or_default(),
            Part::Readout(i) => body().levels.get(i).map(|l| l.readout).unwrap_or_default(),
            Part::Key(pitch) => key_rect(&body().keys, pitch),
            Part::Pad(pitch) => key_rect(&body().pads, pitch),
            Part::Spot(n) => body().spots.get(n).map(|s| s.r).unwrap_or_default(),
            // The empty rest under the controls (a press in a gap is Body
            // too; the strip is where a point of it always is).
            Part::Body => Rect::new(r.x, r.bottom() - layout::PAD, r.w, layout::PAD),
        }
    }

    /// Whether the chosen point of the graph `n` of `plugin` wears the ring of the keys: the
    /// keys are on one of its values. A point that switches a band (an EQ's, UI-326) wears it
    /// only while it has the keys, pressed on the graph: then a press on it and Space switch
    /// the band; chosen in its column, on a tab, by its menu or by Tab, it is only chosen.
    pub(crate) fn point_ringed(
        &self,
        plugin: PluginId,
        def: &BuiltinDef,
        n: usize,
        plane: Rect,
        values: &[f64],
    ) -> bool {
        let Some(c) = self.chosen.get(&plugin).filter(|c| c.0 == n).map(|c| c.1) else {
            return false;
        };
        if graph::switch(def, n, c).is_some() && self.on_point != Some((plugin, (n, c))) {
            return false;
        }
        self.focus.is_some_and(|(id, k)| {
            id == plugin
                && graph::points(def, n, plane, values)
                    .get(c)
                    .is_some_and(|pt| pt.params().any(|x| x == k))
        })
    }

    /// The point a graph draws as hot: the one held, else the one under the
    /// pointer.
    fn hot_point(&self, plugin: PluginId, n: usize) -> Option<usize> {
        match (self.grab, self.hot) {
            (Some(g), _) => g
                .point()
                .filter(|(id, graph, _)| (*id, *graph) == (plugin, n))
                .map(|(.., i)| i),
            (None, Some((id, Part::Point(graph, i)))) if (id, graph) == (plugin, n) => Some(i),
            _ => None,
        }
    }

    /// Is the surface one of the independent windows (a device's, the Channel Editor's or the
    /// Macro Controls'), not the main window?
    pub(crate) fn own_surface(&self) -> bool {
        self.detached_target.is_some() || self.detached_channel || self.detached_macros
    }

    /// The local frame of this surface's device; other surfaces have no frame here.
    pub fn frame(&self, i: usize, _g: &Geometry) -> Rect {
        if self.detached_channel || self.detached_macros {
            return Rect::default();
        }
        let id = self.open[i].plugin;
        if let Some(target) = self.detached_target {
            return if id == target {
                Rect::new(
                    0.0,
                    0.0,
                    self.open[i].body.0,
                    self.open[i].body.1 + title_bar::BAR_H,
                )
            } else {
                Rect::default()
            };
        }
        // Built-in device faces belong to their independent surface only.
        Rect::default()
    }

    /// The title bar of the window this surface is (an independent window shows one device),
    /// with its index and rect.
    pub(crate) fn surface_bar(
        &self,
        p: &Project,
        g: &Geometry,
    ) -> Option<(usize, Rect, title_bar::Bar)> {
        let i = self
            .open
            .iter()
            .position(|w| Some(w.plugin) == self.detached_target)?;
        let r = self.frame(i, g);
        if r.w <= 0.0 {
            return None;
        }
        let (track, plugin, def) = live(p, &self.open[i])?;
        Some((i, r, bar(r, p, track, plugin, def)))
    }

    /// The parts of this surface's bar that move its window: what [`Self::at`] calls the head
    /// (UI-337).
    pub(crate) fn drag_rects(&self, p: &Project, g: &Geometry) -> Vec<Rect> {
        let Some((i, r, b)) = self.surface_bar(p, g) else {
            return Vec::new();
        };
        title_bar::drag_rects(Rect::new(r.x, r.y, r.w, title_bar::BAR_H), &b, |x, y| {
            self.at(p, g, x, y) == Some((i, Part::Head))
        })
    }

    /// The top window under a point, and the part of it. The face in the
    /// mixer's drawer is under every window. `p` is the song as the windows draw
    /// it ([`Studio::auto_shown`]): a switch a lane turns lays them out (AUT-016).
    pub fn at(&self, p: &Project, g: &Geometry, x: f32, y: f32) -> Option<(usize, Part)> {
        (0..self.open.len()).rev().find_map(|i| {
            let r = self.frame(i, g);
            if r.w <= 0.0 || !r.contains(x, y) {
                return None;
            }
            let w = self.open[i];
            // A window whose device is gone is not drawn, and takes no pointer until it is
            // forgotten (L-ui-2): what is under it does.
            let (track, plugin, def) = live(p, &w)?;
            if y < r.y + title_bar::BAR_H {
                let b = bar(r, p, track, plugin, def);
                let (previous, next) = self.presets.steps(plugin, def);
                let part = [
                    (b.power, Part::Power),
                    (
                        b.prev,
                        if previous {
                            Part::PrevPreset
                        } else {
                            Part::Body
                        },
                    ),
                    (Some(b.tag), Part::Preset),
                    (b.next, if next { Part::NextPreset } else { Part::Body }),
                    (b.sidechain_on, Part::Sidechain),
                    (b.sidechain_list, Part::Sources),
                    (b.channel, Part::Channel),
                    (Some(b.pin), Part::Pin),
                    (Some(b.close), Part::Close),
                ]
                .into_iter()
                .find(|(q, _)| q.is_some_and(|q| q.contains(x, y)))
                .map_or(Part::Head, |(_, part)| part);
                return Some((i, part));
            }
            if grip(r).contains(x, y) {
                return Some((i, Part::Resize));
            }
            let now = self.shown(plugin);
            let b = self.body(r, plugin, def);
            if self
                .spectrum_of(&b, plugin.id)
                .is_some_and(|s| s.contains(x, y))
            {
                return Some((i, Part::Spectrum));
            }
            if let Some(n) = sampler::spot_at(&b, x, y) {
                return Some((i, Part::Spot(n)));
            }
            if let Some(pitch) = b.keyboard.as_ref().and_then(|k| k.key_at(x, y)) {
                return Some((i, Part::Key(pitch)));
            }
            if def.uid == "pitch-correction"
                && let Some(pitch) = play::key_at(&b.keys, x, y)
            {
                return Some((i, Part::Key(pitch)));
            }
            if let Some(pitch) = play::key_at(&b.pads, x, y) {
                return Some((i, Part::Pad(pitch)));
            }
            let planes = &b.graphs;
            let point = planes.iter().enumerate().find_map(|(n, &plane)| {
                graph::point_at(&self.points_in(def, n, plane, &now, plugin.id), x, y)
                    .map(|at| Part::Point(n, at))
            });
            let part = point
                .or_else(|| {
                    b.slots
                        .iter()
                        .find(|s| s.hit(def).contains(x, y))
                        .map(|s| Part::Knob(s.k))
                })
                .or_else(|| {
                    b.tabs
                        .iter()
                        .position(|t| t.r.contains(x, y))
                        .map(Part::Tab)
                })
                .or_else(|| {
                    b.levels
                        .iter()
                        .position(|l| l.readout.contains(x, y))
                        .map(Part::Readout)
                })
                .or_else(|| {
                    planes
                        .iter()
                        .position(|g| g.contains(x, y))
                        .map(Part::Graph)
                })
                .unwrap_or(Part::Body);
            Some((i, part))
        })
    }

    /// Is a window's corner held, or the pointer on it (UI-331)?
    pub fn sizing(&self) -> bool {
        match self.grab {
            Some(g) => matches!(g, Grab::Size { .. }),
            None => self.hot.is_some_and(|(_, part)| part == Part::Resize),
        }
    }

    /// How lit the frame of `id` is at `now`: 1 as it opens, 0 after
    /// [`FLASH`].
    pub fn lit(&self, id: PluginId, now: std::time::Instant) -> f32 {
        match self.flash {
            Some((at, since)) if at == id => {
                let t = now.saturating_duration_since(since).as_secs_f32() / FLASH.as_secs_f32();
                (1.0 - t.min(1.0)).powi(2)
            }
            _ => 0.0,
        }
    }

    /// The pads of `id` lit at `now`: the one held, and the one pressed in the last
    /// [`HIT`] (UI-334).
    pub fn lit_pads(&self, id: PluginId, now: std::time::Instant) -> Vec<u8> {
        let held = self.note.filter(|n| n.plugin == id).map(|n| n.pitch);
        let hit = self
            .hit
            .filter(|&(at, _, since)| at == id && now.saturating_duration_since(since) < HIT)
            .map(|h| h.1);
        held.into_iter().chain(hit).collect()
    }

    /// Brings the `i`th window to the top; returns its new index.
    pub(crate) fn raise(&mut self, i: usize) -> usize {
        let w = self.open.remove(i);
        self.open.push(w);
        self.open.len() - 1
    }

    /// Another song is open (M-par-2): its devices' ids are counted afresh, so nothing a
    /// window held (a grab, a sweep, a typed value, a note) or showed may reach one of the
    /// new song's. The windows close; the preset list and the sizes stay.
    pub(crate) fn forget_song(&mut self) {
        let presets = std::mem::take(&mut self.presets);
        let sizes = std::mem::take(&mut self.sizes);
        *self = Windows {
            presets,
            sizes,
            ..Windows::default()
        };
        graph::forget(|_| false);
    }

    /// Forgets the windows whose plugin is gone or is no longer built in.
    pub(crate) fn prune(&mut self, p: &Project) {
        self.open.retain(|w| live(p, w).is_some());
        self.refit(p);
        if self.grab.is_some_and(|g| !self.is_open(g.plugin())) {
            self.grab = None;
        }
        // A sweep of a device that went has nothing to go into (L2-ui-1).
        let gone = |id| {
            !p.tracks
                .values()
                .any(|t| t.inserts.iter().any(|x| x.id == id))
        };
        if self.sweep.is_some_and(|s| gone(s.plugin)) {
            self.sweep = None;
        }
        let open: Vec<PluginId> = self.open.iter().map(|w| w.plugin).collect();
        self.detached.retain(|id| open.contains(id));
        self.pending.retain(|id| open.contains(id));
        self.chosen.retain(|id, _| open.contains(id));
        self.pads.retain(|id, _| open.contains(id));
        self.analysers.retain(|id, _| open.contains(id));
        self.meters.retain(|id, _| open.contains(id));
        self.dynamics.retain(|id, _| open.contains(id));
        self.pitch.retain(|id, _| open.contains(id));
        self.echoes.retain(|id, _| open.contains(id));
        self.voices.retain(|id, _| open.contains(id));
        if self.hot.is_some_and(|(id, _)| !open.contains(&id)) {
            self.hot = None;
        }
        graph::forget(|id| open.contains(&id));
        if self.focus.is_some_and(|(id, _)| !self.is_open(id)) {
            self.focus = None;
        }
        if self.entry.as_ref().is_some_and(|e| !self.is_open(e.plugin)) {
            self.entry = None;
        }
    }

    /// A Sampler's or a Drum Kit's window whose files came or all went takes the size
    /// its body now needs, and a Sampler's zone comes back to the first (UI-333); a Drum
    /// Kit's pad stays, chosen in the empty kit too (UI-334).
    /// One whose files were taken away keeps to the ones still there.
    pub(crate) fn refit(&mut self, p: &Project) {
        for n in 0..self.open.len() {
            let w = self.open[n];
            let Some((_, plugin, def)) = live(p, &w) else {
                continue;
            };
            if !sampler::has_files(def) {
                continue;
            }
            let filled = !plugin.samples.is_empty();
            if filled != w.filled {
                let kit = def.uid == "drum-kit";
                let need = layout::size_of(def, w.body.0, Some(plugin));
                // A Drum Kit's need does not change with its files, so what the window was
                // made taller by stays. A Sampler's does, and takes its new size.
                let body = if kit {
                    (need.0, need.1.max(w.body.1))
                } else {
                    need
                };
                self.open[n] = Win {
                    body,
                    pick: if kit { w.pick } else { 0 },
                    layer: 0,
                    filled,
                    ..w
                };
                if self.focus.is_some_and(|(id, _)| id == w.plugin) {
                    self.focus = None;
                }
                self.chosen.remove(&w.plugin);
            } else if def.uid == "sampler" && w.pick >= plugin.samples.len().max(1) {
                self.open[n].pick = plugin.samples.len().saturating_sub(1);
            }
        }
    }

    /// Shows the zone (a Sampler's file) or the pad (a Drum Kit's) `pick` in the window
    /// of `id`, and its `layer`. What was chosen and focused there was the other one's.
    pub(crate) fn pick(&mut self, id: PluginId, pick: usize, layer: usize) -> bool {
        let Some(w) = self.open.iter_mut().find(|w| w.plugin == id) else {
            return false;
        };
        if (w.pick, w.layer) == (pick, layer) {
            return false;
        }
        let moved = w.pick != pick;
        w.pick = pick;
        w.layer = layer;
        if moved {
            w.bank = None;
        }
        if moved {
            if self.focus.is_some_and(|(at, _)| at == id) {
                self.focus = None;
            }
            self.entry = self.entry.take().filter(|e| e.plugin != id);
            self.chosen.remove(&id);
        }
        true
    }

    /// The pads of the Drum Kit `id` that are chosen: the ones pressed with Ctrl or Shift,
    /// or the one its window shows (UI-357). A bit per pad.
    pub(crate) fn pads_of(&self, id: PluginId) -> u128 {
        let Some(w) = self.open.iter().find(|w| w.plugin == id) else {
            return 0;
        };
        let one = 1u128.checked_shl(w.pick as u32).unwrap_or(0);
        self.pads
            .get(&id)
            .map(|s| s.set)
            .filter(|set| set & one != 0)
            .unwrap_or(one)
    }

    /// The chosen pads of the Drum Kit `id` in the order they were chosen (UI-357).
    pub(crate) fn pad_order(&self, id: PluginId) -> Vec<usize> {
        let set = self.pads_of(id);
        match self.pads.get(&id) {
            Some(s) if s.set == set => s.order.clone(),
            _ => (0..128).filter(|n| set & (1u128 << n) != 0).collect(),
        }
    }

    /// A press on pad `pad` of the Drum Kit `id` with `mods` (UI-357), as the track
    /// list's: Ctrl turns the pad in or out (the last one stays), Shift chooses the run
    /// from the one pressed before, and both add the run. The pad pressed is the one the
    /// window shows. True when the press only chose (it does not sound).
    pub(crate) fn choose_pad(
        &mut self,
        id: PluginId,
        pad: usize,
        mods: crate::tools::Mods,
    ) -> bool {
        let Some(shown) = self.open.iter().find(|w| w.plugin == id).map(|w| w.pick) else {
            return false;
        };
        let bit = |n: usize| 1u128.checked_shl(n as u32).unwrap_or(0);
        let had = self.pads_of(id);
        let anchor = self.pads.get(&id).map_or(shown, |s| s.anchor);
        let (set, anchor, show) = if mods.shift {
            let (lo, hi) = (anchor.min(pad), anchor.max(pad));
            let run = (lo..=hi).fold(0u128, |a, n| a | bit(n));
            (if mods.ctrl { had | run } else { run }, anchor, pad)
        } else if mods.ctrl {
            if had & bit(pad) == 0 {
                (had | bit(pad), pad, pad)
            } else if had == bit(pad) {
                (had, anchor, shown)
            } else {
                let rest = had & !bit(pad);
                let show = if shown != pad {
                    shown
                } else if rest & bit(anchor) != 0 {
                    anchor
                } else {
                    rest.trailing_zeros() as usize
                };
                (rest, if anchor == pad { show } else { anchor }, show)
            }
        } else {
            (bit(pad), pad, pad)
        };
        if set == bit(show) {
            self.pads.remove(&id);
        } else {
            let old = self
                .pads
                .get(&id)
                .map_or_else(|| vec![shown], |s| s.order.clone());
            let mut order: Vec<usize> = if mods.shift && !mods.ctrl {
                Vec::new()
            } else {
                old.into_iter().filter(|n| set & bit(*n) != 0).collect()
            };
            for n in (0..128).filter(|n| set & bit(*n) != 0) {
                if !order.contains(&n) {
                    order.push(n);
                }
            }
            self.pads.insert(id, PadSel { set, anchor, order });
        }
        // `pick` forgets what the other pad had; the chosen pads are kept.
        let keep = self.pads.get(&id).cloned();
        self.pick(id, show, 0);
        if let Some(k) = keep {
            self.pads.insert(id, k);
        }
        mods.ctrl || mods.shift
    }

    /// The Drum Kit's window of `id` shows the pads of the bank `b`; the pad chosen stays
    /// (UI-334).
    pub(crate) fn show_bank(&mut self, id: PluginId, b: usize) -> bool {
        let Some(w) = self.open.iter_mut().find(|w| w.plugin == id) else {
            return false;
        };
        let bank = (b != w.pick / play::PADS).then_some(b);
        if w.bank == bank {
            return false;
        }
        w.bank = bank;
        true
    }

    /// One frame of the probes `probe_of` finds: see [`Studio::poll_probes`].
    pub(crate) fn poll_with(
        &mut self,
        p: &Project,
        rate: f64,
        now: std::time::Instant,
        playing: bool,
        probe_of: impl Fn(PluginId) -> Option<std::sync::Arc<xirius_engine::stock::Probe>>,
    ) -> bool {
        let open: Vec<PluginId> = self.open.iter().map(|w| w.plugin).collect();
        for id in self.watched.iter().filter(|id| !open.contains(id)) {
            if let Some(probe) = probe_of(*id) {
                probe.watch(false);
            }
        }
        self.watched.clear();
        let mut moving = false;
        for w in self.open.clone() {
            let id = w.plugin;
            let Some(probe) = probe_of(id) else {
                continue;
            };
            probe.watch(true);
            self.watched.push(id);
            let (input, out) = probe.take_peaks();
            if let Some((_, plugin, def)) = live(p, &w)
                && def.uid == "pitch-correction"
            {
                let history = self.pitch.entry(id).or_default();
                if playing {
                    let range = def.params[6].to_plain(
                        *plugin
                            .params
                            .get("range")
                            .unwrap_or(&def.params[6].default_norm()),
                    );
                    history.feed(
                        probe.pitch_view(),
                        now,
                        crate::device::pitch::latency(rate, range),
                    );
                    moving = true;
                } else {
                    history.clear();
                }
            }
            let m = self.meters.entry(id).or_default();
            m.step(xirius_engine::mixer::MeterReading {
                peak: out,
                rms: out.map(|v| v * std::f32::consts::FRAC_1_SQRT_2),
            });
            moving |= m.level.iter().chain(&m.hold).any(|v| *v > 0.0);
            if let Some((span, pre)) = live(p, &w)
                .and_then(|(_, x, d)| Some((dynamics::span(d)?, dynamics::pre(d, &values(x)))))
            {
                let d = self.dynamics.entry(id).or_default();
                d.feed((input.map(|v| v * pre), out), probe.gr_db(), now, span);
                moving |= d.moving();
            }
            if live(p, &w).is_some_and(|(_, _, d)| matches!(d.uid, "delay" | "reverb")) {
                let e = self.echoes.entry(id).or_default();
                moving |= e.feed(probe.onsets(), now);
            }
            if live(p, &w).is_some_and(|(_, _, d)| matches!(d.uid, "sampler" | "drum-kit")) {
                moving |= self.hear(id, probe.voice(), now);
                if let Some((_, x, d)) = live(p, &w) {
                    self.follow(x, d, now);
                }
            }
            let a = self.analysers.entry(id).or_default();
            if a.feed(&probe, rate) {
                moving |= a.levels.iter().any(|l| !l.is_empty());
            }
        }
        moving
    }

    /// What `id`'s probe read of its newest voice at `now`: kept, with when its stage began
    /// (its dot moves on the envelope by the time since). True while one sounds.
    pub(crate) fn hear(
        &mut self,
        id: PluginId,
        voice: Option<VoiceView>,
        now: std::time::Instant,
    ) -> bool {
        let Some(v) = voice.filter(|v| v.file && v.stage != VoiceStage::Fade) else {
            self.voices.remove(&id);
            return false;
        };
        let since = match self.voices.get(&id) {
            // The same key played again is another voice: its dot starts over (low 22).
            Some(s)
                if (s.voice.pitch, s.voice.source, s.voice.stage, s.voice.born)
                    == (v.pitch, v.source, v.stage, v.born) =>
            {
                s.since
            }
            _ => now,
        };
        self.voices.insert(id, Sounding { voice: v, since });
        true
    }

    /// A pad pressed on `plugin`'s window, once its voice is heard: the window chooses the
    /// layer that sounded (by velocity, in turn or at random). A pad that stacks its layers
    /// keeps the first, as on the mock. True when the layer chosen changed.
    pub(crate) fn follow(
        &mut self,
        plugin: &Plugin,
        def: &BuiltinDef,
        now: std::time::Instant,
    ) -> bool {
        let Some((_, pitch, at)) = self.followed.filter(|f| f.0 == plugin.id) else {
            return false;
        };
        if now.saturating_duration_since(at) > FOLLOW {
            self.followed = None;
            return false;
        }
        let Some(source) = self
            .voices
            .get(&plugin.id)
            .filter(|s| s.voice.pitch == pitch)
            .map(|s| usize::from(s.voice.source))
        else {
            return false;
        };
        self.followed = None;
        let pad = play::pad_of(pitch);
        if sampler::pad_mode(def, plugin, pad) == 3 {
            return false;
        }
        let files = sampler::pad_files(def, plugin, pad);
        match files.iter().position(|&f| f == source) {
            Some(layer) => self.pick(plugin.id, pad, layer),
            None => false,
        }
    }

    /// The newest voice of `plugin` as its window shows it on the wave of the file `shown`
    /// (a slot of its samples) and on the envelope of the pad `pick` (a Drum Kit's), at
    /// `now`.
    pub(crate) fn live_of(
        &self,
        plugin: &Plugin,
        def: &BuiltinDef,
        pick: usize,
        shown: Option<usize>,
        now: std::time::Instant,
    ) -> Option<graph::Live> {
        let s = self.voices.get(&plugin.id)?;
        let file = usize::from(s.voice.source);
        let mine = def.uid != "drum-kit" || sampler::pad_files(def, plugin, pick).contains(&file);
        let env = mine.then(|| graph::Env {
            stage: s.voice.stage,
            level: s.voice.env,
            secs: now.saturating_duration_since(s.since).as_secs_f32(),
        });
        Some(graph::Live {
            read: (shown == Some(file)).then_some(s.voice.position),
            env,
        })
    }

    /// The tag's «name ●» (see [`super::presets`]).
    pub(crate) fn tag_of(&self, plugin: &Plugin) -> (String, bool) {
        self.presets.tag_of(plugin)
    }
}

/// The shared title bar over a window's frame (UI-322): the same part on
/// every built-in device's window, its seats following the device.
fn bar(r: Rect, p: &Project, track: &Track, plugin: &Plugin, def: &BuiltinDef) -> title_bar::Bar {
    let source = source_of(p, plugin);
    let head = Rect::new(r.x, r.y, r.w, title_bar::BAR_H);
    title_bar::layout(
        head,
        track.shown_name(),
        &plugin.name,
        seats(def, plugin.takes_notes(), &source),
    )
}

/// The bar's seats for a built-in device whose sources are named `source`.
fn seats<'a>(def: &BuiltinDef, notes: bool, source: &'a str) -> title_bar::Seats<'a> {
    title_bar::Seats {
        power: true,
        sidechain: title_bar::takes_sidechain(def) || notes,
        channel: true,
        source,
    }
}

/// The side-chain seat's name for `plugin`'s sources: the first source's
/// channel, «+n» for the rest (UI-336).
pub(crate) fn source_of(p: &Project, plugin: &Plugin) -> String {
    if plugin.takes_notes() {
        return plugin
            .note_source
            .as_ref()
            .and_then(|s| p.tracks.get(&s.track))
            .map_or_else(String::new, |t| t.shown_name().to_string());
    }
    let sources = plugin
        .sidechain
        .as_ref()
        .map_or(&[][..], |sc| &sc.sources[..]);
    let first = sources
        .first()
        .and_then(|k| p.tracks.get(&k.track))
        .map(|t| t.shown_name());
    title_bar::source_name(first, sources.len())
}

/// Where the key or pad playing `pitch` is.
fn key_rect(keys: &[play::Key], pitch: u8) -> Rect {
    keys.iter()
        .find(|k| k.pitch == pitch)
        .map(|k| k.r)
        .unwrap_or_default()
}

/// The body of the window whose frame is `r`, on the screen, for the values
/// (0..1) it shows and the band chosen (an EQ's). A frame too low for the body
/// at its width has it narrower, as wide as fits, in its middle.
pub(crate) fn body_of(
    r: Rect,
    def: &BuiltinDef,
    now: &[f64],
    band: usize,
    plugin: Option<&Plugin>,
    (pick, layer, bank): (usize, usize, Option<usize>),
    output_name: Option<&str>,
) -> Body {
    let room = r.h - title_bar::BAR_H;
    let lay = |w: f32| {
        layout::body(
            def,
            &layout::Shape {
                w,
                band,
                values: now,
                plugin,
                pick,
                layer,
                bank,
                output_name,
            },
        )
    };
    let least = layout::min_w(def).min(r.w);
    let w = fit_w(r.w, least, room, |w| lay(w).h);
    let b = lay(w);
    let dx = ((r.w - b.w) / 2.0).max(0.0).floor();
    b.grown(room).at(r.x + dx, r.y + title_bar::BAR_H)
}

/// The width a body of height `h(w)` is laid at in a frame `w` wide and `room` high: its
/// width when it fits, else as wide as fits from `least` up. Narrower only when that fits (a
/// Drum Kit's grows taller as it narrows); when even `least` does not, the lower of the two,
/// to spill the least (low 13 of the fourth review). Half a pixel over still fits, for each
/// width alike (the fifth review's low 12).
pub(crate) fn fit_w(w: f32, least: f32, room: f32, h: impl Fn(f32) -> f32) -> f32 {
    let fits = |h: f32| h <= room + 0.5;
    let full = h(w);
    if fits(full) {
        return w;
    }
    let narrow = h(least);
    if !fits(narrow) {
        return if narrow < full { least } else { w };
    }
    let (mut lo, mut hi) = (least, w);
    for _ in 0..12 {
        let mid = (lo + hi) / 2.0;
        if fits(h(mid)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo.floor()
}

/// The track, the plugin and its parameters of a window, while it is still
/// there.
pub(crate) fn live<'a>(
    p: &'a Project,
    w: &Win,
) -> Option<(&'a Track, &'a Plugin, &'static BuiltinDef)> {
    let track = p.tracks.get(&w.track)?;
    let plugin = track.inserts.iter().find(|x| x.id == w.plugin)?;
    let def = sampler::scoped(plugin, w.pick)?;
    Some((track, plugin, def))
}

impl Studio {
    /// The keys button of an instrument track, or its instrument's row:
    /// the window here for a built-in instrument (on top if it is open),
    /// the plug-in's own for the others, the instrument list when there is
    /// none yet.
    pub fn open_instrument(&mut self, t: TrackId, anchor: Rect) -> bool {
        let p = self.project();
        let Some(track) = p.tracks.get(&t) else {
            return false;
        };
        let Some(plugin) = super::current(track) else {
            self.open_popup(PopupKind::Instrument(t), anchor);
            return true;
        };
        self.open_plugin(t, plugin.id)
    }

    pub(crate) fn show_instrument(&mut self, t: TrackId, id: PluginId) {
        self.show_instrument_from(t, id, Self::editor_foreground());
    }

    /// Opens or raises a built-in editor. In the UI the old view stays until the new
    /// native window has been created successfully.
    pub(crate) fn show_instrument_from(&mut self, t: TrackId, id: PluginId, source: u64) {
        let p = self.project();
        self.instruments.prune(&p);
        if let Some(kind) = self.device_kind(id) {
            self.supersede_pending_views(id, kind);
        }
        if let Some(i) = self.instruments.open.iter().position(|w| w.plugin == id) {
            self.instruments.raise(i);
        } else {
            let plugin = p
                .tracks
                .get(&t)
                .and_then(|x| x.inserts.iter().find(|x| x.id == id));
            let Some((plugin, def)) = plugin.and_then(|x| Some((x, x.builtin()?))) else {
                return;
            };
            let previous = self.normal_view_before(id);
            let ins = &mut self.instruments;
            let size = ins.sizes.get(def.uid).copied();
            let body = match size {
                Some(want) => fit_of(def, want, Some(plugin)),
                None => layout::size_of(def, layout::natural_w(def), Some(plugin)),
            };
            let seat = previous
                .and_then(|old| ins.open.iter().find(|w| w.plugin == old))
                .map(|w| w.seat)
                .unwrap_or_else(|| {
                    (0..)
                        .find(|n| !ins.open.iter().any(|w| w.seat == *n))
                        .unwrap_or(0)
                });
            ins.open.push(Win {
                track: t,
                plugin: id,
                knobs: def.params.len(),
                body,
                pinned: false,
                seat,
                pick: 0,
                layer: 0,
                bank: None,
                filled: !plugin.samples.is_empty(),
            });
            if self.transport.is_windowed() {
                self.instruments.pending.insert(id);
            } else {
                self.finish_device_open(id);
            }
        }
        self.instruments.detached.insert(id);
        self.instruments.activate_device = Some((id, source));
        self.instruments.flash = Some((id, std::time::Instant::now()));
    }

    /// Is the track an instrument track?
    pub(crate) fn is_instrument(&self, t: TrackId) -> bool {
        self.project()
            .tracks
            .get(&t)
            .is_some_and(|x| x.kind == TrackKind::Instrument)
    }

    /// Is a window under the point?
    pub(crate) fn over_instrument(&self, g: &Geometry, x: f32, y: f32) -> bool {
        self.instruments.at(&self.auto_shown(), g, x, y).is_some()
    }

    /// A press: true when it was on a window (nothing under it gets it).
    pub fn instrument_down(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        self.instrument_press(g, x, y, 1, crate::tools::Mods::NONE)
    }

    /// A press with its count of clicks and its keys held (UI-324): a
    /// double click types a knob's value, Alt puts it back to its default.
    pub fn instrument_press(
        &mut self,
        g: &Geometry,
        x: f32,
        y: f32,
        clicks: u32,
        mods: crate::tools::Mods,
    ) -> bool {
        self.instruments.prune(&self.project());
        let p = self.auto_shown();
        for (i, w) in self.instruments.open.iter().enumerate() {
            if self.instruments.detached_target != Some(w.plugin) {
                continue;
            }
            let Some((_, plugin, def)) = live(&p, w) else {
                continue;
            };
            let body = self
                .instruments
                .body(self.instruments.frame(i, g), plugin, def);
            if let Some(drag) = body.keyboard.and_then(|k| k.scroll_press(x, y)) {
                let id = w.plugin;
                self.window_note_off();
                self.instruments
                    .keyboard_scroll
                    .insert(id, drag.position(x));
                self.instruments.keyboard_drag = Some((id, drag));
                return true;
            }
        }
        let Some((i, part)) = self.instruments.at(&p, g, x, y) else {
            self.device_blur();
            return false;
        };
        // A press on anything but a graph's point takes the keys from the point (UI-326).
        if !matches!(part, Part::Point(..)) {
            self.instruments.on_point = None;
        }
        if !matches!(part, Part::Knob(_) | Part::Point(..)) {
            self.device_blur();
        }
        self.instruments.edge = None;
        self.clear_error();
        let i = self.instruments.raise(i);
        let w = self.instruments.open[i];
        let r = self.instruments.frame(i, g);
        match part {
            Part::Close => {
                self.close_device_view(w.plugin);
            }
            Part::Key(pitch) => {
                if let Some((_, x, def)) = live(&p, &w)
                    && def.uid == "pitch-correction"
                {
                    let key = def.params[0].to_plain(*x.params.get("key").unwrap_or(&0.0)) as u8;
                    // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred to the song owner.
                    self.run_command(
                        "plugin.pitch_key.toggle",
                        serde_json::json!({
                            "id": w.plugin.to_string(),
                            "relative": (pitch + 12 - key) % 12,
                        }),
                    );
                    return true;
                }
                // A Sampler's key chooses the zone that plays it (UI-333).
                if let Some((_, x, def)) = live(&p, &w)
                    && def.uid == "sampler"
                    && let Some(z) = sampler::zones(&x.samples)
                        .into_iter()
                        .find(|z| (z.lo..=z.hi).contains(&pitch))
                    && z.file != w.pick
                {
                    self.instruments.pick(w.plugin, z.file, 0);
                }
                let w = self.instruments.open[i];
                self.window_note_on(w, pitch, super::keys::VELOCITY);
            }
            Part::Pad(pitch) => {
                // A press on a pad chooses it too, in a kit with no samples as well (UI-334).
                // With Ctrl or Shift it only chooses: the pads chosen together (UI-357).
                if self
                    .instruments
                    .choose_pad(w.plugin, play::pad_of(pitch), mods)
                {
                    return true;
                }
                // Higher up the pad is harder; it lights a moment however short the press.
                let pad = live(&p, &w).and_then(|(track, plugin, def)| {
                    let at =
                        self.instruments
                            .part_rect(r, &p, track, plugin, def, Part::Pad(pitch));
                    (at.h > 0.0).then_some(at)
                });
                let velocity = pad.map_or(super::keys::VELOCITY, |at| {
                    f32::from(pad_velocity(y - at.y, at.h)) / 127.0
                });
                let now = std::time::Instant::now();
                self.instruments.hit = Some((w.plugin, pitch, now));
                self.instruments.followed = Some((w.plugin, pitch, now));
                let w = self.instruments.open[i];
                self.window_note_on(w, pitch, velocity);
            }
            Part::Spot(n) => {
                self.window_spot(i, r, n, x);
            }
            // The bar moves its window: the OS does it (`start_window_move`).
            Part::Head => {}
            Part::Resize => {
                self.instruments.grab = Some(Grab::Size {
                    plugin: w.plugin,
                    from: w.body,
                    pointer: (x, y),
                });
            }
            Part::Power => {
                // The power of a switched-off plug-in turns it on again
                // (ENG-008), as the mixer's mark does.
                let off = live(&p, &w).is_some_and(|(_, x, _)| x.deactivated);
                let command = if off {
                    "plugin.activate"
                } else {
                    "plugin.bypass"
                };
                // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
                self.run_command(command, json!({ "ids": [w.plugin.to_string()] }));
            }
            Part::Preset => {
                let Some((track, plugin, def)) = live(&p, &w) else {
                    return true;
                };
                let anchor = self
                    .instruments
                    .part_rect(r, &p, track, plugin, def, Part::Preset);
                self.open_inst_menu(Menu::Preset(w.track, w.plugin), anchor);
            }
            // The press raised this window to the top, so the shared step
            // lands on it.
            Part::PrevPreset => {
                self.step_preset(false);
            }
            Part::NextPreset => {
                self.step_preset(true);
            }
            Part::Pin => {
                self.instruments.open[i].pinned = !w.pinned;
                if w.pinned {
                    self.unpinned_device_view(w.plugin);
                }
            }
            Part::Knob(k) => {
                let slot = live(&p, &w).and_then(|(_, x0, d)| {
                    self.instruments
                        .slots(r, x0, d)
                        .into_iter()
                        .find(|s| s.k == k)
                        .map(|s| (s, d))
                });
                if let Some((slot, def)) = slot {
                    // A press in a band's column chooses the band (UI-326).
                    if def.uid == "eq"
                        && let Some(band) = eq::band_of(def, k)
                    {
                        self.instruments.chosen.insert(w.plugin, (0, band));
                    }
                    self.device_press(w, def, slot, x, y, clicks, mods);
                }
            }
            Part::Point(n, at) => {
                let Some((_, x0, def)) = live(&p, &w) else {
                    return true;
                };
                let point = self.instruments.points_of(r, x0, def, n).get(at).cloned();
                if let Some(point) = point {
                    self.device_point_press(w, def, (n, at), &point, (x, y), clicks, mods);
                }
            }
            Part::Tab(band) => {
                self.instruments.chosen.insert(w.plugin, (0, band));
            }
            Part::Spectrum => {
                let Some((track, plugin, def)) = live(&p, &w) else {
                    return true;
                };
                let at = self
                    .instruments
                    .part_rect(r, &p, track, plugin, def, Part::Spectrum);
                self.spectrum_menu(w.plugin, at);
            }
            Part::Readout(at) => {
                let kind = live(&p, &w).and_then(|(_, x0, d)| {
                    self.instruments
                        .body(r, x0, d)
                        .levels
                        .get(at)
                        .map(|l| l.kind)
                });
                if let (Some(kind), Some(d)) = (kind, self.instruments.dynamics.get_mut(&w.plugin))
                {
                    d.clear(dynamics::most_of(kind));
                }
            }
            // The on button turns the key on or off; with nothing keying the
            // device yet it opens the source list, where a key is given.
            Part::Sidechain | Part::Sources => {
                let Some((track, plugin, def)) = live(&p, &w) else {
                    return true;
                };
                if plugin.takes_notes() {
                    if part == Part::Sidechain
                        && let Some(source) = plugin.note_source
                    {
                        let state = if source.on { "off" } else { "on" };
                        // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
                        self.run_command(
                            "plugin.note_source.enable",
                            json!({ "id": w.plugin.to_string(), "state": state }),
                        );
                    } else {
                        let anchor =
                            self.instruments
                                .part_rect(r, &p, track, plugin, def, Part::Sources);
                        self.open_popup(PopupKind::KeySources(w.plugin), anchor);
                    }
                    return true;
                }
                let keyed = plugin
                    .sidechain
                    .as_ref()
                    .filter(|sc| !sc.sources.is_empty());
                match keyed {
                    Some(sc) if part == Part::Sidechain => {
                        let state = if sc.on { "off" } else { "on" };
                        // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
                        self.run_command(
                            "plugin.sidechain.enable",
                            json!({ "id": w.plugin.to_string(), "state": state }),
                        );
                    }
                    _ => {
                        let anchor =
                            self.instruments
                                .part_rect(r, &p, track, plugin, def, Part::Sources);
                        self.open_popup(PopupKind::KeySources(w.plugin), anchor);
                    }
                }
            }
            Part::Channel => self.open_channel_beside(w.track, w.plugin, Self::editor_foreground()),
            Part::Graph(_) | Part::Body => {}
        }
        true
    }

    /// The knob under a point: its track, plug-in, parameter and rect.
    pub fn knob_under(
        &self,
        g: &Geometry,
        x: f32,
        y: f32,
    ) -> Option<(TrackId, PluginId, &'static str, Rect)> {
        let p = self.auto_shown();
        let (i, Part::Knob(k)) = self.instruments.at(&p, g, x, y)? else {
            return None;
        };
        let w = self.instruments.open[i];
        let (track, plugin, def) = live(&p, &w)?;
        let spec = def.params.get(k)?;
        let r = self.instruments.part_rect(
            self.instruments.frame(i, g),
            &p,
            track,
            plugin,
            def,
            Part::Knob(k),
        );
        Some((w.track, w.plugin, spec.id, r))
    }

    /// The pointer moves while a window or a knob is held. `fine` turns slower.
    pub fn instrument_moved(&mut self, g: &Geometry, x: f32, y: f32, fine: bool) -> bool {
        if self.instruments.detached_target.is_some_and(|target| {
            self.instruments
                .grab
                .as_ref()
                .is_some_and(|grab| grab.plugin() != target)
                || self
                    .instruments
                    .keyboard_drag
                    .is_some_and(|(id, _)| id != target)
        }) {
            return false;
        }
        if let Some((id, drag)) = self.instruments.keyboard_drag {
            self.instruments
                .keyboard_scroll
                .insert(id, drag.position(x));
            return true;
        }
        match self.instruments.grab {
            Some(Grab::Size {
                plugin,
                from,
                pointer,
            }) => {
                let p = self.project();
                let Some(i) = self
                    .instruments
                    .open
                    .iter()
                    .position(|w| w.plugin == plugin)
                else {
                    return false;
                };
                let w = self.instruments.open[i];
                let Some((_, plugin, def)) = live(&p, &w) else {
                    return false;
                };
                // The frame stays where it is: its corner keeps on the screen.
                let r = self.instruments.frame(i, g);
                let want = (from.0 + x - pointer.0, from.1 + y - pointer.1);
                let want = if self.instruments.detached_target == Some(w.plugin) {
                    want
                } else {
                    (
                        want.0.min(g.size.0 - r.x),
                        want.1.min(g.size.1 - r.y - title_bar::BAR_H),
                    )
                };
                let body = fit_of(def, want, Some(plugin));
                if body == w.body {
                    return true;
                }
                // Its corner stays: it sits by the width it was placed by.
                self.instruments.open[i].body = body;
                true
            }
            Some(Grab::Knob {
                plugin,
                k,
                start,
                y: y0,
                ..
            }) => {
                let p = self.project();
                let Some(w) = self
                    .instruments
                    .open
                    .iter()
                    .find(|w| w.plugin == plugin)
                    .copied()
                else {
                    return false;
                };
                let Some(spec) = live(&p, &w).and_then(|(_, _, d)| d.params.get(k)) else {
                    return false;
                };
                let next = control::dragged(spec, start, y - y0, fine);
                if let Some(Grab::Knob { value, .. }) = &mut self.instruments.grab {
                    if *value == next {
                        return true;
                    }
                    *value = next;
                }
                // Only the sound and the screen follow the drag; the song takes
                // the value once it is let go.
                self.device_hear();
                true
            }
            Some(Grab::Point { .. }) => self.device_point_moved(g, x, y, fine),
            Some(Grab::Edge {
                from,
                range,
                x: x0,
                w,
                ..
            }) => {
                // All 128 velocities across the strip; a quarter as fast with Shift.
                let by = (x - x0) / w.max(1.0) * 128.0 * if fine { 0.25 } else { 1.0 };
                let to = (f32::from(from) + by)
                    .round()
                    .clamp(f32::from(range.0), f32::from(range.1)) as u8;
                if let Some(Grab::Edge { now, .. }) = &mut self.instruments.grab {
                    *now = to;
                }
                true
            }
            Some(Grab::Note { plugin, pitch }) => {
                let p = self.auto_shown();
                let next = self.instruments.at(&p, g, x, y).and_then(|(i, part)| {
                    (self.instruments.open[i].plugin == plugin).then_some(part)
                });
                if let Some(Part::Key(next)) = next {
                    // Back on a key after leaving the keyboard (its note ended there), the key
                    // under the pointer sounds again.
                    if (next != pitch || self.instruments.note.is_none())
                        && let Some(w) = self
                            .instruments
                            .open
                            .iter()
                            .find(|w| w.plugin == plugin)
                            .copied()
                    {
                        self.window_note_on(w, next, super::keys::VELOCITY);
                    }
                } else if matches!(next, Some(Part::Pad(k)) if k == pitch) {
                    // A held pad remains on until its pointer leaves it.
                } else if self
                    .instruments
                    .open
                    .iter()
                    .find(|w| w.plugin == plugin)
                    .is_some_and(|w| {
                        let Some((_, x0, def)) = live(&p, w) else {
                            return false;
                        };
                        if def.uid != "sampler" {
                            return false;
                        }
                        let i = self
                            .instruments
                            .open
                            .iter()
                            .position(|v| v.plugin == plugin)
                            .unwrap();
                        let body = self.instruments.body(self.instruments.frame(i, g), x0, def);
                        body.keyboard.is_some_and(|k| k.in_keys(x, y))
                    })
                {
                    // A one-pixel key seam is still inside the keyboard.
                } else {
                    self.window_note_off();
                }
                true
            }
            None => false,
        }
    }

    /// Lets go: a turned knob goes into the song as one step.
    /// Esc while a press holds something (L-par-3): it lets go and nothing goes into the
    /// song. A knob or a point sounds its value again, a window goes back to its place and
    /// size, a note stops.
    pub(crate) fn instrument_cancel(&mut self) -> bool {
        if self.instruments.detached_target.is_some_and(|target| {
            self.instruments
                .grab
                .as_ref()
                .is_some_and(|grab| grab.plugin() != target)
                || self
                    .instruments
                    .keyboard_drag
                    .is_some_and(|(id, _)| id != target)
        }) {
            return false;
        }
        if self.instruments.keyboard_drag.take().is_some() {
            return true;
        }
        let Some(grab) = self.instruments.grab.take() else {
            return false;
        };
        let open = &mut self.instruments.open;
        match grab {
            Grab::Note { .. } => {
                self.window_note_off();
            }
            Grab::Size { plugin, from, .. } => {
                if let Some(w) = open.iter_mut().find(|w| w.plugin == plugin) {
                    w.body = from;
                }
            }
            Grab::Knob { .. } | Grab::Point { .. } => self.device_hear(),
            Grab::Edge { .. } => {}
        }
        true
    }

    pub fn instrument_up(&mut self) -> bool {
        if self.instruments.detached_target.is_some_and(|target| {
            self.instruments
                .grab
                .as_ref()
                .is_some_and(|grab| grab.plugin() != target)
                || self
                    .instruments
                    .keyboard_drag
                    .is_some_and(|(id, _)| id != target)
        }) {
            return false;
        }
        if self.instruments.keyboard_drag.take().is_some() {
            return true;
        }
        let Some(grab) = self.instruments.grab.take() else {
            return false;
        };
        if let Grab::Note { .. } = grab {
            self.window_note_off();
        }
        if let Grab::Knob {
            plugin, k, value, ..
        } = grab
        {
            let p = self.project();
            let w = self.instruments.open.iter().find(|w| w.plugin == plugin);
            let Some((_, x, def)) = w.and_then(|w| live(&p, w)) else {
                // Its window went while it turned: the sound goes back to the song's.
                self.device_hear();
                return true;
            };
            let before = values_of(x, def)[k];
            if (before - value).abs() > 1e-9 {
                self.device_set_by(plugin, k, value);
            }
        }
        if let Grab::Edge {
            plugin,
            pad,
            j,
            from,
            now,
            ..
        } = grab
            && now != from
        {
            self.layer_edge_set(plugin, pad, j, now);
        }
        if let Grab::Size { plugin, .. } = grab {
            // The next window of its kind opens at this size.
            let p = self.project();
            if let Some(w) = self.instruments.open.iter().find(|w| w.plugin == plugin)
                && let Some((_, _, def)) = live(&p, w)
            {
                self.instruments.sizes.insert(def.uid, w.body);
            }
        }
        if let Grab::Point {
            plugin, x, y, tap, ..
        } = grab
        {
            if !self.instruments.open.iter().any(|w| w.plugin == plugin) {
                // Its window went while it moved: the sound goes back to the song's (L2-ui-4).
                self.device_hear();
                return true;
            }
            // Let go where it was pressed: the chosen point's band switches (UI-326).
            if let Some(k) = tap {
                self.device_point_tap(plugin, k);
                return true;
            }
            // Both of a point's values go in as one step.
            let moved: Vec<(usize, f64)> = [x, y]
                .into_iter()
                .flatten()
                .map(|(k, _, now)| (k, now))
                .collect();
            self.device_set_all(plugin, &moved);
        }
        true
    }

    /// One frame of the open windows' probes (ENG-072, ENG-073, UI-327):
    /// their output meters move, an EQ's analyser takes what it heard and a
    /// dynamics device its levels. A device whose window closed stops
    /// writing. True while a meter still
    /// moves or an analyser hears something.
    pub(crate) fn poll_probes(&mut self) -> bool {
        // A window that went another way (its device removed) ends the note it played.
        if self
            .instruments
            .note
            .is_some_and(|n| !self.instruments.is_open(n.plugin))
        {
            self.window_note_off();
        }
        let rate = f64::from(self.project().settings.sample_rate);
        let now = std::time::Instant::now();
        let lit = self.motion.enabled.get()
            && self
                .instruments
                .flash
                .is_some_and(|(id, _)| self.instruments.lit(id, now) > 0.0);
        // A pressed pad's light goes out by itself.
        let lit = lit
            || self
                .instruments
                .hit
                .is_some_and(|(_, _, since)| now.saturating_duration_since(since) < HIT);
        if !self.transport.has_player() {
            return lit;
        }
        let transport = &self.transport;
        let p = self.project();
        let pressed: HashMap<_, _> = self
            .instruments
            .open
            .iter()
            .map(|w| (w.plugin, transport.pressed_keys(w.plugin)))
            .collect();
        let multi_pressed: HashMap<_, _> = self
            .channel
            .as_ref()
            .map(|w| (w.track, transport.multi_pressed_keys(w.track)))
            .into_iter()
            .collect();
        let keys_changed = self.instruments.midi_pressed != pressed
            || self.instruments.multi_pressed != multi_pressed;
        self.instruments.midi_pressed = pressed;
        self.instruments.multi_pressed = multi_pressed;
        let shown = self
            .instruments
            .poll_with(&p, rate, now, transport.playing, |id| {
                transport.stock_probe(id)
            });
        // after the windows, so a probe a window let go is watched again for the mixer
        let probes: Vec<_> = self
            .gr_ids(&p)
            .into_iter()
            .filter_map(|id| self.transport.stock_probe(id).map(|probe| (id, probe)))
            .collect();
        shown | self.poll_gr(&p, &probes) | lit | keys_changed
    }

    /// A key or a pad of the window `w` was pressed: its note plays on the window's track as
    /// the track's input would (its transpose and velocity), not recorded (PLG-066).
    fn window_note_on(&mut self, w: Win, pitch: u8, velocity: f32) {
        self.window_note_off();
        let p = self.project();
        let kind = NoteKind::On { pitch, velocity };
        let heard = crate::midi_live::heard(&p, w.track, kind);
        let device = live(&p, &w);
        let direct = device.is_some_and(|(_, _, def)| def.uid == "sampler");
        if let Some((_, plugin, def)) = device {
            let pad = (!def.per_pad.is_empty()).then(|| play::pad_of(pitch));
            if matches!(
                self.sample_status(plugin, pad),
                Some(xirius_session::host::SampleStatus::Loading)
            ) {
                return;
            }
        }
        if let Some(kind) = heard {
            if direct {
                self.owned_note(
                    &p,
                    w.track,
                    xirius_engine::performance::Input {
                        source: xirius_engine::performance::MOUSE | w.plugin.0,
                        plugin: Some(w.plugin.0),
                        kind,
                    },
                );
            } else {
                self.live_note(&p, w.track, kind);
            }
        }
        self.instruments.note = Some(Held {
            plugin: w.plugin,
            track: w.track,
            direct,
            pitch,
            heard: match heard {
                Some(NoteKind::On { pitch, .. }) => Some(pitch),
                _ => None,
            },
        });
        self.instruments.grab = Some(Grab::Note {
            plugin: w.plugin,
            pitch,
        });
    }

    /// Ends the note a window's key or pad sounds; false when none does.
    pub(crate) fn window_note_off(&mut self) -> bool {
        let Some(held) = self.instruments.note.take() else {
            return false;
        };
        if let Some(pitch) = held.heard {
            let p = self.project();
            if held.direct {
                self.owned_note(
                    &p,
                    held.track,
                    xirius_engine::performance::Input {
                        source: xirius_engine::performance::MOUSE | held.plugin.0,
                        plugin: Some(held.plugin.0),
                        kind: NoteKind::Off { pitch },
                    },
                );
            } else {
                self.live_note(&p, held.track, NoteKind::Off { pitch });
            }
        }
        true
    }

    /// Opens the menu of what an EQ's analyser shows under its button `at`.
    pub(crate) fn spectrum_menu(&mut self, id: PluginId, at: Rect) {
        let now = self.instruments.tap(id);
        let items = xirius_engine::stock::Tap::ALL
            .into_iter()
            .map(|tap| {
                Item::act(eq::SPECTRUM[tap as usize], "", Act::Analyser(id, tap)).on(tap == now)
            })
            .collect();
        self.open_context(items, at.x, at.bottom() + 4.0);
    }

    pub fn instrument_hover(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        if self.instruments.grab.is_some() {
            return false;
        }
        let p = self.auto_shown();
        let hot = self
            .instruments
            .at(&p, g, x, y)
            .map(|(i, part)| (self.instruments.open[i].plugin, part));
        let changed = hot != self.instruments.hot;
        self.instruments.hot = hot;
        changed
    }

    /// Loads the preset `preset` into the built-in plugin `id` (one step): its knobs and,
    /// for a Sampler or a Drum Kit, its samples. The device keeps the preset's name for its
    /// tag.
    pub fn load_preset(&mut self, id: PluginId, preset: &str) -> bool {
        if let Some(track) = self
            .project()
            .tracks
            .values()
            .find(|t| {
                t.inserts
                    .iter()
                    .any(|p| p.id == id && p.builtin().is_none())
            })
            .map(|t| t.id)
        {
            // design-lint: allow(ui-blocking-io) UI-337: preset loading is queued to the song owner, never awaited by the editor GUI.
            return self.run_command(
                "preset.load",
                json!({"track":track,"of":id,"preset":preset}),
            );
        }
        let p = self.project();
        let Some((t, def)) = p.tracks.values().find_map(|t| {
            t.inserts
                .iter()
                .find(|x| x.id == id)
                .and_then(Plugin::builtin)
                .map(|d| (t.id, d))
        }) else {
            return false;
        };
        // The session's load sets what the file holds, the samples too (H-pre-1); Default is
        // the device as it comes, with no sample.
        if self.instruments.presets.saved.as_ref().is_some_and(|es| {
            es.iter()
                .any(|e| e.device == def.uid && e.name == preset && e.chain)
        }) {
            if let Some(entry) = self
                .browser
                .track_library
                .as_ref()
                .and_then(|es| {
                    es.iter()
                        .find(|e| e.device == def.uid && e.name == preset && e.file.is_some())
                })
                .map(|e| e.id.clone())
            {
                // design-lint: allow(ui-blocking-io) BRW-017: the owner loads the same subtree as a browser drop.
                return self.run_command(
                    "browser.preset.apply",
                    json!({"entry":entry,"track":t.to_string(),"target":"instrument"}),
                );
            }
            // design-lint: allow(ui-blocking-io) BRW-017: legacy chain loading goes through the owner, without the device-only --of option.
            return self.run_command(
                "preset.load",
                json!({"track":t.to_string(),"preset":preset,"device":def.uid}),
            );
        }
        if self.instruments.presets.saved.is_some() || preset == DEFAULT {
            // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
            return self.run_command(
                "preset.load",
                json!({ "track": t.to_string(), "preset": preset, "of": id.to_string() }),
            );
        }
        // Before the files were read once, the factory set's knobs (it holds no sample).
        let Some(v) = self.instruments.presets.values_of(def, preset) else {
            return false;
        };
        let values: Vec<_> = def
            .params
            .iter()
            .zip(v)
            .filter(|(p, _)| p.preset)
            .map(|(p, v)| json!({ "param": p.id, "value": v }))
            .collect();
        // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
        self.run_command(
            "plugin.preset.load",
            json!({ "id": id.to_string(), "preset": preset, "values": values }),
        )
    }

    /// The centre of a part of the window of `id`, for the tests.
    pub fn instrument_center(&self, g: &Geometry, id: PluginId, part: Part) -> Option<(f32, f32)> {
        let i = self.instruments.open.iter().position(|w| w.plugin == id)?;
        let p = self.auto_shown();
        let (track, plugin, def) = live(&p, &self.instruments.open[i])?;
        let r =
            self.instruments
                .part_rect(self.instruments.frame(i, g), &p, track, plugin, def, part);
        let at = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        // Only if nothing covers it.
        (self.instruments.at(&p, g, at.0, at.1) == Some((i, part))).then_some(at)
    }
}

/// How far a Sampler's or a Drum Kit's cut is turned over at `now` (0 forward, 1 reversed):
/// Reverse turns it over in a moment, not at once (low 1); at once under reduced motion.
pub(crate) fn turn_of(
    studio: &Studio,
    def: &BuiltinDef,
    w: &Win,
    shown: &[f64],
    now: std::time::Instant,
) -> Option<f32> {
    matches!(def.uid, "sampler" | "drum-kit").then(|| {
        studio.motion.value(
            &turn_key(w),
            if sampler::reversed(def, shown) {
                1.0
            } else {
                0.0
            },
            xirius_design::Duration::Base,
            studio.ai.motion,
            now,
        )
    })
}

/// Forgets how far the cuts of windows no longer open were turned over (the sixth review's
/// low 2): one opened again, or a device of another song with the same id, starts where its
/// values are, not turning over what changed while it was shut.
pub(crate) fn forget_turns(studio: &Studio) {
    let open = &studio.instruments.open;
    let keys: Vec<String> = open.iter().map(turn_key).collect();
    studio
        .motion
        .forget(|k| k.starts_with("turn-") && !keys.iter().any(|o| o == k));
    let mut turns = studio.instruments.turns.borrow_mut();
    turns.retain(|id, _| open.iter().any(|w| w.plugin == *id));
}

fn turn_key(w: &Win) -> String {
    format!("turn-{}-{}-{}", w.plugin, w.pick, w.layer)
}

/// The open windows, the last on top.
pub fn paint(pen: &mut Pen, studio: &Studio, g: &Geometry) {
    forget_turns(studio);
    let p = studio.auto_shown();
    for (i, w) in studio.instruments.open.iter().enumerate() {
        let Some((track, plugin, def)) = live(&p, w) else {
            continue;
        };
        let r = studio.instruments.frame(i, g);
        if r.w <= 0.0 {
            continue;
        }
        paint_window(pen, studio, r, *w, track, plugin, def);
        // The window a device just opened in: a ring of the focus colour
        // round it that fades out (UI-323), none under reduced motion.
        let lit = studio.instruments.lit(w.plugin, std::time::Instant::now());
        if lit > 0.0 && studio.motion.enabled.get() {
            pen.ring_outside(r, pen.c.ring.opacity(lit), Radius::M, FLASH_W);
        }
    }
    // The drop's plan is painted on the surface its pointer is in: the chip at the
    // pointer's own coordinates (UI-353 — on the main window those are not this
    // surface's).
    if let Some(preview) = studio
        .instruments
        .preview
        .as_ref()
        .filter(|v| Some(v.plugin) == studio.instruments.detached_target)
    {
        super::kit_drag::paint_chip(pen, preview);
    }
    // What a drop on this window said: under it, not at the main window's foot (UI-353).
    if studio.instruments.detached_target.is_some() {
        crate::notice::paint(pen, studio, g);
        if let Some(error) = studio.error_shown() {
            let r = studio.error_rect(g);
            pen.round(r, pen.c.surface_3, Radius::S);
            let error = error.to_string();
            pen.mask(r, |pen| {
                pen.text(
                    &error,
                    FontSize::Small,
                    Weight::Medium,
                    pen.c.ink,
                    r,
                    Align::Center,
                );
            });
        }
    }
}

fn paint_window(
    pen: &mut Pen,
    studio: &Studio,
    r: Rect,
    w: Win,
    track: &Track,
    plugin: &Plugin,
    def: &BuiltinDef,
) {
    let c = pen.c;
    // A floating panel: the soft shadow all round it (UI-007), then its face.
    let at = Bounds::new(
        point(px(pen.origin.0 + r.x), px(pen.origin.1 + r.y)),
        size(px(r.w), px(r.h)),
    );
    pen.window
        .paint_drop_shadows(at, Corners::all(px(Radius::M.px())), &c.float);
    pen.round(r, c.paper, Radius::M);
    pen.mask(r, |pen| {
        // The shared title bar (UI-322): the same part on every window.
        let (preset, modified) = studio.instruments.tag_of(plugin);
        title_bar::paint(
            pen,
            Rect::new(r.x, r.y, r.w, title_bar::BAR_H),
            &title_bar::View {
                track: track.shown_name(),
                device: &plugin.name,
                icon: match plugin.kind {
                    PluginKind::Instrument => "piano",
                    _ => "ins",
                },
                powered: plugin.runs(),
                preset: &preset,
                modified,
                steps: studio.instruments.presets.steps(plugin, def),
                pinned: w.pinned,
                keyed: if plugin.takes_notes() {
                    plugin.note_source.as_ref().is_some_and(|s| s.on)
                } else {
                    plugin.sidechain.as_ref().is_some_and(|sc| sc.on)
                },
                seats: seats(
                    def,
                    plugin.takes_notes(),
                    &source_of(&studio.project(), plugin),
                ),
            },
        );

        // The body: the chosen band's face, the graphs (UI-325) and what
        // lies on them, the names and tabs, the meters, then the controls,
        // where the device's layout puts them.
        let now = values_of(plugin, def);
        let ins = &studio.instruments;
        let shown = ins.shown(plugin);
        // The peaks of the sample a Sampler's or a Drum Kit's wave shows (UI-333, UI-334),
        // and where its newest voice is on it and on the envelope.
        let sounding = ins.live_of(
            plugin,
            def,
            w.pick,
            sampler::wave_slot(plugin, w.pick, w.layer),
            std::time::Instant::now(),
        );
        let peaks = sampler::wave_file(plugin, w.pick, w.layer).and_then(|file| {
            let dir = studio.song().dir();
            let path = crate::wave::source(dir.as_deref(), file)?;
            let store = studio.song().peak_store();
            match crate::wave::look(&path, &store) {
                crate::wave::Look::Ready(p) => Some(p),
                _ => None,
            }
        });
        let output_name = plugin
            .pad_outputs
            .get(&w.pick)
            .and_then(|to| studio.project().tracks.get(to).map(|bus| bus.name.clone()));
        let mut body = ins.body_named(r, plugin, def, output_name.as_deref());
        let pad = (def.uid == "drum-kit").then(|| w.pick.min(xirius_params::PADS - 1));
        if let Some(xirius_session::host::SampleStatus::Failed { previous_name }) =
            studio.sample_status(plugin, pad)
        {
            let wave = sampler::wave_slot(plugin, w.pick, w.layer);
            for spot in &mut body.spots {
                if spot.mark == Mark::Title && spot.note.is_some() {
                    spot.sub = sampler::stem(previous_name.unwrap_or_default());
                }
                let index = match spot.mark {
                    Mark::Name => wave,
                    Mark::Zone(index) => Some(index),
                    _ => None,
                };
                if let Some(index) = index
                    && let Some(previous) = studio.transport.failed_sample_name(
                        plugin.id,
                        pad,
                        index,
                        &plugin.samples[index],
                    )
                {
                    spot.text = sampler::stem(previous.unwrap_or_default());
                }
            }
        }
        if let Some(preview) = ins.preview.as_ref().filter(|v| v.plugin == plugin.id) {
            super::kit_drag::ghost(&mut body, preview);
        }
        let drop_on = ins.drop_on.filter(|d| d.0 == plugin.id);
        if let Some((_, sampler::DropOn::Plane, _)) = drop_on {
            for s in body.spots.iter_mut().filter(|s| s.mark == Mark::Drop) {
                s.ghost = true;
            }
        }
        let hot = ins.hot.filter(|h| h.0 == plugin.id).map(|h| h.1);
        for &face in &body.faces {
            pen.round(face, c.surface_1, Radius::S);
        }
        let analyser = ins.analysers.get(&plugin.id);
        let rate = f64::from(studio.project().settings.sample_rate);
        let turn = turn_of(studio, def, &w, &shown, std::time::Instant::now());
        if let Some(t) = turn {
            ins.turns.borrow_mut().insert(plugin.id, f64::from(t));
        }
        for (n, &plane) in body.graphs.iter().enumerate() {
            let chosen = ins.chosen.get(&plugin.id).filter(|c| c.0 == n).map(|c| c.1);
            let focused = ins.point_ringed(plugin.id, def, n, plane, &shown);
            let view = graph::View {
                plugin: Some(plugin.id),
                chosen,
                hot: ins.hot_point(plugin.id, n),
                held: ins
                    .grab
                    .and_then(|g| g.point())
                    .is_some_and(|(id, graph, _)| (id, graph) == (plugin.id, n)),
                focused,
                bypassed: !plugin.runs(),
                idle: false,
                spectrum: analyser.map_or([&[][..], &[][..]], |a| {
                    [a.levels[0].as_slice(), a.levels[1].as_slice()]
                }),
                rate,
                dynamics: ins.dynamics.get(&plugin.id),
                tempo: studio.tempo_target().1,
                echo: ins
                    .echoes
                    .get(&plugin.id)
                    .and_then(|e| e.since(std::time::Instant::now())),
                wave: peaks.as_deref(),
                live: sounding,
                turn,
            };
            if def.uid == "pitch-correction" {
                crate::device::pitch::paint_graph(
                    pen,
                    plane,
                    ins.pitch.get(&plugin.id),
                    std::time::Instant::now(),
                    plugin.note_source.as_ref().is_some_and(|s| s.on),
                );
            } else {
                graph::paint(pen, def, n, plane, &shown, &view);
            }
        }
        // An empty Drum Kit pad's voice: its planes at the defaults, dim like a bypassed
        // device's, with no point to take.
        if !body.idle_graphs.is_empty() {
            let defaults: Vec<f64> = def.params.iter().map(|p| p.default_norm()).collect();
            let view = graph::View {
                bypassed: true,
                idle: true,
                ..graph::View::default()
            };
            for &(n, plane) in &body.idle_graphs {
                graph::paint(pen, def, n, plane, &defaults, &view);
            }
        }
        if let Some(button) = ins.spectrum_of(&body, plugin.id) {
            eq::paint_spectrum(pen, button, ins.tap(plugin.id), hot == Some(Part::Spectrum));
        }
        if let Some(at) = body.tempo {
            pen.text(
                &format!("{:.0} BPM", studio.tempo_target().1),
                FontSize::Caption,
                Weight::Regular,
                c.ink,
                at,
                Align::Center,
            );
        }
        for name in &body.names {
            let ink = if name.dim {
                c.scroll_thumb[0]
            } else if name.strong {
                c.ink_strong
            } else {
                c.ink
            };
            let w = name.r.w + 4.0;
            pen.text(
                name.text,
                name.size,
                Weight::Semibold,
                ink,
                Rect::new(name.r.x, name.r.y, w, name.r.h),
                Align::Left,
            );
        }
        for (i, tab) in body.tabs.iter().enumerate() {
            if tab.chosen {
                pen.round(tab.r, c.surface_1, Radius::S);
            } else if hot == Some(Part::Tab(i)) {
                pen.round(tab.r, c.surface_3, Radius::S);
            }
            let ink = if !tab.on {
                c.scroll_thumb[0]
            } else if tab.chosen {
                c.ink_strong
            } else {
                c.ink
            };
            pen.text(
                tab.text,
                FontSize::Small,
                Weight::Semibold,
                ink,
                tab.r,
                Align::Center,
            );
        }
        if !body.levels.is_empty() {
            let readout = match hot {
                Some(Part::Readout(i)) => Some(i),
                _ => None,
            };
            let none = Dynamics::default();
            let d = ins.dynamics.get(&plugin.id).unwrap_or(&none);
            dynamics::paint_levels(pen, &body.levels, d, readout);
        }
        let down = ins.note.filter(|n| n.plugin == plugin.id).map(|n| n.pitch);
        let pad = match hot {
            Some(Part::Pad(k)) => Some(k),
            _ => None,
        };
        if let Some(keyboard) = &body.keyboard {
            let mut pressed = ins
                .midi_pressed
                .get(&plugin.id)
                .cloned()
                .unwrap_or_default();
            pressed.extend(down);
            keyboard.paint(pen, &pressed);
        }
        if def.uid == "pitch-correction" {
            let key = def.params[0].to_plain(shown[0]) as u8;
            let target = ins.pitch.get(&plugin.id).and_then(|h| {
                h.audible(std::time::Instant::now())
                    .max_by_key(|p| p.at)
                    .and_then(|p| u8::try_from(p.target).ok())
            });
            crate::device::pitch::paint_keys(pen, &body.keys, shown[1], key, target);
        }
        let lit = ins.lit_pads(plugin.id, std::time::Instant::now());
        play::paint_pads(
            pen,
            &body.pads,
            &body.spots,
            &lit,
            pad,
            studio.ai.motion.reduced,
            |pad| studio.sample_status(plugin, Some(pad)),
        );

        let spot = match hot {
            Some(Part::Spot(n)) => Some(n),
            _ => None,
        };
        sampler::paint_spots(pen, &body, spot);
        if let Some((_, on, at)) = drop_on.filter(|d| d.1 != sampler::DropOn::Plane) {
            let radius = if on == sampler::DropOn::Samples {
                Radius::S
            } else {
                Radius::Clip
            };
            pen.outline(at, c.ring, radius, 2.0);
        }
        let meter = ins.meters.get(&plugin.id).copied().unwrap_or_default();
        for (ch, &m) in body.meters.iter().enumerate() {
            crate::mixer::paint::meter(pen, m, &meter, ch.min(1));
        }
        let entry = ins.entry.as_ref().filter(|e| e.plugin == plugin.id);
        for slot in &body.slots {
            let k = slot.k;
            let spec = &def.params[k];
            let v = ins.turning(plugin.id, k).unwrap_or(now[k]);
            let focused = ins.focus == Some((plugin.id, k));
            let name = slot.label.unwrap_or_else(|| control::name(def, spec));
            let hit = slot.hit(def);
            let over = hot == Some(Part::Knob(k));
            match slot.look {
                Look::Knob => control::paint_knob(
                    pen,
                    slot.cell,
                    &KnobView {
                        spec,
                        name,
                        value: v,
                        dial: slot.dial,
                        entry: entry.filter(|e| e.k == k).map(|e| &e.field),
                        focused,
                        dim: slot.dim,
                    },
                ),
                Look::Segments => {
                    control::paint_segments(pen, hit, spec, v, focused);
                    if !(def.uid == "pitch-correction" && k == 6) {
                        control::paint_name(pen, slot.cell, slot.dial, name);
                    }
                }
                Look::Toggle => control::paint_toggle(pen, hit, name, v >= 0.5, focused),
                Look::Dot => control::paint_dot(pen, hit, spec.to_plain(v) >= 0.5, over, focused),
                Look::Menu => {
                    let mut values = shown.clone();
                    if let Some(x) = values.get_mut(k) {
                        *x = v;
                    }
                    let label = control::menu_text(def, k, &values);
                    if matches!(def.uid, "delay" | "drum-kit" | "pitch-correction") {
                        control::paint_box(pen, hit, &label, over, focused);
                    } else {
                        control::paint_choice(pen, hit, &label, over, focused);
                    }
                }
                Look::Field => control::paint_field(
                    pen,
                    hit,
                    &control::text(spec, v),
                    entry.filter(|e| e.k == k).map(|e| &e.field),
                    over,
                    focused,
                ),
            }
            let mark = match slot.look {
                Look::Knob => control::dial_rect(slot.cell, slot.dial),
                _ => hit,
            };
            crate::auto_mark::paint(
                pen,
                track,
                xirius_core::auto::AutoTarget::Param(plugin.id, spec.id.to_string()),
                mark,
            );
        }
        for slot in &body.idle_slots {
            let spec = &def.params[slot.k];
            let name = slot.label.unwrap_or_else(|| control::name(def, spec));
            match slot.look {
                Look::Knob => control::paint_knob_idle(pen, slot.cell, name, slot.dial),
                Look::Segments => control::paint_segments_idle(pen, slot.hit(def), spec),
                _ => {}
            }
        }
        // The corner's grip while the pointer is on it or holds it: three
        // dots in its corner (UI-331).
        let held = matches!(ins.grab, Some(Grab::Size { plugin: id, .. }) if id == plugin.id);
        if held || hot == Some(Part::Resize) {
            let (x, y) = (r.right() - 6.0, r.bottom() - 6.0);
            for (dx, dy) in [(0.0, 0.0), (-4.0, 0.0), (0.0, -4.0)] {
                let dot = Rect::new(x + dx - 1.0, y + dy - 1.0, 2.0, 2.0);
                pen.round(dot, c.scroll_thumb[0], Radius::Xs);
            }
        }
        if let Some(pitch) = pad
            && let Some(status) = studio.sample_status(plugin, Some(play::pad_of(pitch)))
        {
            crate::settings::parts::paint_tip(
                pen,
                key_rect(&body.pads, pitch),
                super::sample_status::label(status),
                (r.right(), r.bottom()),
            );
        }
    });
}
