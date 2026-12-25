//! The list here: opened in place of a plugin's window, filled with what the host tells, and
//! changed as any other edit. A drag is heard on the host while it goes on (the song as it
//! sounds, as a fader's drag is) and goes into the song once, when it is let go: one step of
//! undo. Nothing that arrives broken, too large or about another plugin is kept.

use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::id::{PluginId, TrackId};
use xirius_remote::knobs::{
    Ask, CHOICES_MAX, KNOBS_MAX, Knob, LIST_PART, TEXT_MAX, Told, Value, WATCH_MAX,
};
use xirius_remote::more;

use super::{Drag, Focus, Panel, Phase, Row, snap, typed};
use crate::studio::Studio;
use crate::tools::Mods;

/// An ask for the list without an answer this long is made again (the link was made again).
const RETRY: Duration = Duration::from_secs(10);
/// The knobs watched are named again this often, should the host have forgotten them.
const WATCH_AGAIN: Duration = Duration::from_secs(5);
/// A value set here waits this long at most for the host to show it back.
const HELD: Duration = Duration::from_secs(2);
/// Rows watched past the ones that show, above and below.
const WATCH_MARGIN: usize = 4;
/// Choices asked for at most in one step.
const CHOICES_PER_STEP: usize = 8;
/// The longest name, unit and text kept.
const NAME_MAX: usize = 128;
const UNIT_MAX: usize = 32;
const VALUE_MAX: usize = 64;
/// How far a drag of this many pixels turns a knob end to end; Shift turns it finer.
const DRAG_PX: f32 = 200.0;
const FINE: f32 = 5.0;

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn finite_01(v: f64) -> Option<f64> {
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

/// A knob as the host told it, made safe to keep.
fn kept(k: Knob) -> Option<Knob> {
    Some(Knob {
        id: k.id,
        name: cut(&k.name, NAME_MAX),
        unit: cut(&k.unit, UNIT_MAX),
        steps: k.steps,
        list: k.list,
        default: finite_01(k.default)?,
        read_only: k.read_only,
    })
}

impl Studio {
    /// A press would open the window of `id`, a plugin of the host's song: its list of knobs
    /// opens instead. False when the song is this PC's, or the plugin is a built-in one (its
    /// own window shows here).
    pub(crate) fn far_knobs_open(&mut self, t: TrackId, id: PluginId) -> bool {
        if self.song.shadow().is_none() {
            return false;
        }
        let p = self.project();
        let Some(plugin) = p
            .tracks
            .get(&t)
            .and_then(|tr| tr.inserts.iter().find(|x| x.id == id))
        else {
            return false;
        };
        if crate::instrument::window::is_built_in(plugin) {
            return false;
        }
        if self
            .remote
            .far
            .knobs
            .as_ref()
            .is_some_and(|k| k.plugin == id)
        {
            return true;
        }
        // The list is asked for with what goes to the host next.
        self.remote.far.knobs = Some(Panel::new(id, t));
        true
    }

    /// Shuts the list: the host stops reading the plugin for it. A drag not let go of never
    /// went into the song: the host plays the song as it is again.
    pub(crate) fn far_knobs_close(&mut self) {
        let Some(k) = self.remote.far.knobs.take() else {
            return;
        };
        self.remote.far.knobs_asks.push(Ask::Close);
        if k.drag.is_some_and(|d| d.moved) {
            let song = self.auto_heard(&self.project());
            if let Some(far) = self.transport.far.as_mut() {
                far.hear_song(&song);
            }
        }
    }

    /// What the host told of the list. Only what is about the plugin it shows is taken.
    pub(crate) fn far_knobs_told(&mut self, told: Told) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        if told.plugin() != k.plugin.to_string() {
            return;
        }
        match told {
            Told::Loading { .. } => {
                if !matches!(k.phase, Phase::Ready) {
                    k.phase = Phase::Loading;
                }
            }
            Told::Cannot { why, .. } => {
                k.phase = Phase::Cannot(cut(&why, 200));
                k.rows.clear();
                k.rows_changed();
            }
            Told::List {
                part, parts, knobs, ..
            } => {
                let most = KNOBS_MAX.div_ceil(LIST_PART) as u32;
                if parts == 0 || part >= parts || parts > most || knobs.len() > LIST_PART {
                    return;
                }
                if part == 0 {
                    k.rows.clear();
                    k.phase = Phase::Parts {
                        got: vec![false; parts as usize],
                    };
                }
                let Phase::Parts { got } = &mut k.phase else {
                    return;
                };
                if got.len() != parts as usize || got[part as usize] {
                    return;
                }
                got[part as usize] = true;
                let done = got.iter().all(|g| *g);
                for knob in knobs.into_iter().filter_map(kept) {
                    if k.rows.len() < KNOBS_MAX && !k.rows.iter().any(|r| r.knob.id == knob.id) {
                        k.rows.push(Row::new(knob));
                    }
                }
                if done {
                    k.phase = Phase::Ready;
                }
                k.rows_changed();
                // The values are asked for again for the rows as they are now.
                k.watched.clear();
            }
            Told::Values { values, .. } => {
                let now = Instant::now();
                for Value { id, value, text } in values.into_iter().take(KNOBS_MAX) {
                    let (Some(v), Some(&i)) = (finite_01(value), k.at.get(&id)) else {
                        continue;
                    };
                    let row = &mut k.rows[i];
                    row.value = Some(v);
                    row.text = text.map(|t| cut(&t, VALUE_MAX));
                    if k.held.get(&id).is_some_and(|(held, at)| {
                        (held - v).abs() < 1e-3 || now.saturating_duration_since(*at) >= HELD
                    }) {
                        k.held.remove(&id);
                    }
                }
            }
            Told::Choices { id, names, .. } => {
                let Some(row) = k.row(id) else {
                    return;
                };
                let n = row.knob.steps as usize + 1;
                if names.len() != n || n > CHOICES_MAX as usize {
                    return;
                }
                let names = names.iter().map(|s| cut(s, VALUE_MAX)).collect();
                k.choices.insert(id, names);
                if k.menu_wanted == Some(id) {
                    k.menu_wanted = None;
                    self.knobs_menu(id);
                }
            }
            Told::Parsed {
                id, text, value, ..
            } => {
                let Some(row) = k.row(id) else {
                    return;
                };
                let knob = row.knob.clone();
                let value = value.and_then(finite_01).or_else(|| typed(&knob, &text));
                match value {
                    Some(v) => self.knobs_set(id, snap(v, knob.steps)),
                    None => {
                        self.error = Some(format!("「{}」を値として読めません", cut(&text, 32)))
                    }
                }
            }
        }
    }

    /// What goes to the host this step: the list until it came, the knobs that show, and the
    /// choices of the menus that show.
    pub(crate) fn far_knobs_send(&mut self, out: &mut Vec<more::Ask>, now: Instant) {
        // The plugin taken out (on the host, or by an undo here): its drag ends with it.
        let gone = self.remote.far.knobs.as_ref().is_some_and(|k| {
            k.drag.is_some()
                && !self
                    .project()
                    .tracks
                    .get(&k.track)
                    .is_some_and(|t| t.inserts.iter().any(|x| x.id == k.plugin))
        });
        let far = &mut self.remote.far;
        if gone && let Some(k) = far.knobs.as_mut() {
            k.drag = None;
        }
        if let Some(k) = far.knobs.as_mut() {
            let plugin = k.plugin.to_string();
            // Held by the clock they were set by.
            let wall = Instant::now();
            k.held
                .retain(|_, (_, at)| wall.saturating_duration_since(*at) < HELD * 2);
            if k.loading()
                && k.asked
                    .is_none_or(|t| now.saturating_duration_since(t) >= RETRY)
            {
                k.asked = Some(now);
                far.knobs_asks.push(Ask::List {
                    plugin: plugin.clone(),
                });
            }
            if !k.rows.is_empty() {
                k.refind();
                let (first, count) = k.shown.get();
                let from = first.saturating_sub(WATCH_MARGIN);
                let to = (first + count + WATCH_MARGIN).min(k.hits.len());
                let ids: Vec<u32> = k.hits[from.min(to)..to]
                    .iter()
                    .map(|i| k.rows[*i].knob.id)
                    .take(WATCH_MAX)
                    .collect();
                let again = k
                    .watched_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= WATCH_AGAIN);
                if ids != k.watched || again {
                    k.watched_at = Some(now);
                    k.watched = ids.clone();
                    far.knobs_asks.push(Ask::Watch {
                        plugin: plugin.clone(),
                        ids: ids.clone(),
                    });
                }
                let wanted: Vec<u32> = ids
                    .iter()
                    .copied()
                    .chain(k.menu_wanted)
                    .filter(|id| {
                        k.row(*id).is_some_and(|r| r.kind() == super::Kind::Choice)
                            && !k.choices.contains_key(id)
                            && !k.choices_asked.contains(id)
                    })
                    .take(CHOICES_PER_STEP)
                    .collect();
                for id in wanted {
                    k.choices_asked.push(id);
                    far.knobs_asks.push(Ask::Choices {
                        plugin: plugin.clone(),
                        id,
                    });
                }
            }
        }
        out.extend(far.knobs_asks.drain(..).map(more::Ask::Knobs));
    }

    /// Sets a knob for good: in the song (one step of undo), and on the host with it.
    pub(crate) fn knobs_set(&mut self, id: u32, value: f64) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let Some(row) = k.row(id) else {
            return;
        };
        if row.knob.read_only {
            return;
        }
        let value = snap(value, row.knob.steps);
        k.held.insert(id, (value, Instant::now()));
        let plugin = k.plugin;
        let key = self.knob_key(plugin, id);
        // design-lint: allow(ui-blocking-io) PLG-080: guarded UI dispatcher; the host's song takes the edit through the link, as every other edit of its song.
        self.run_command(
            "plugin.param.set",
            json!({ "id": plugin.to_string(), "param": key, "value": value }),
        );
    }

    /// The song's name for a knob of the plugin: the key it already keeps the knob by (its
    /// number or its name), else the number.
    fn knob_key(&self, plugin: PluginId, id: u32) -> String {
        let p = self.project();
        let number = id.to_string();
        let name = self
            .remote
            .far
            .knobs
            .as_ref()
            .and_then(|k| k.row(id))
            .map(|r| r.knob.name.clone());
        p.tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == plugin)
            .and_then(|x| {
                x.params.keys().find(|key| {
                    **key == number || name.as_ref().is_some_and(|n| key.eq_ignore_ascii_case(n))
                })
            })
            .cloned()
            .unwrap_or(number)
    }

    /// The host hears a knob as it is dragged, the song as it sounds; the song keeps the old
    /// value until the drag is let go.
    fn knobs_hear(&mut self, id: u32, value: f64) {
        let Some((plugin, track)) = self.remote.far.knobs.as_ref().map(|k| (k.plugin, k.track))
        else {
            return;
        };
        let key = self.knob_key(plugin, id);
        let mut heard = self.auto_heard(&self.project());
        let Some(x) = heard
            .track_mut(track)
            .ok()
            .and_then(|t| t.inserts.iter_mut().find(|x| x.id == plugin))
        else {
            return;
        };
        x.params.insert(key, value);
        self.transport.sync(&heard, self.song.dir());
    }

    /// A knob is taken: a drag starts (its value as it shows), or a double press puts its
    /// default back.
    pub(crate) fn knobs_grab(&mut self, id: u32, y: f32, clicks: u32) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let Some(row) = k.row(id) else {
            return;
        };
        if row.knob.read_only {
            return;
        }
        let default = row.knob.default;
        k.focus = Focus::Knob(id);
        if clicks >= 2 {
            k.drag = None;
            self.knobs_set(id, default);
            return;
        }
        let from = k.value(id).unwrap_or(default);
        k.drag = Some(Drag {
            id,
            y,
            from,
            value: from,
            moved: false,
        });
    }

    /// The pointer moved with a knob held. True while one is.
    pub(crate) fn knobs_moved(
        &mut self,
        g: &crate::studio::Geometry,
        x: f32,
        y: f32,
        mods: Mods,
    ) -> bool {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return false;
        };
        if k.thumb.is_some() {
            return self.knobs_thumb(g, y);
        }
        if let Some(((px, py), (ox, oy))) = k.moving {
            k.offset = (ox + x - px, oy + y - py);
            return true;
        }
        let Some(mut d) = k.drag else {
            return false;
        };
        let Some(steps) = k.row(d.id).map(|r| r.knob.steps) else {
            return false;
        };
        let px = if mods.shift { DRAG_PX * FINE } else { DRAG_PX };
        let raw = d.from + f64::from((d.y - y) / px);
        let value = snap(raw, steps);
        if (value - d.value).abs() < 1e-9 {
            return true;
        }
        d.value = value;
        d.moved = true;
        k.drag = Some(d);
        self.knobs_hear(d.id, value);
        true
    }

    /// The button let go: a knob dragged goes into the song. True when the list had the press.
    pub(crate) fn knobs_up(&mut self) -> bool {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return false;
        };
        let held = k.moving.take().is_some() | k.thumb.take().is_some();
        if held {
            return true;
        }
        let Some(d) = k.drag.take() else {
            return false;
        };
        if d.moved && (d.value - d.from).abs() > 1e-9 {
            self.knobs_set(d.id, d.value);
        }
        true
    }

    /// A knob steps by one (a step of a knob in steps, a hundredth of one that glides).
    pub(crate) fn knobs_step(&mut self, id: u32, by: i32) {
        let Some(k) = self.remote.far.knobs.as_ref() else {
            return;
        };
        let Some(row) = k.row(id) else {
            return;
        };
        let step = if row.knob.steps > 0 {
            1.0 / f64::from(row.knob.steps)
        } else {
            0.01
        };
        let now = k.value(id).unwrap_or(row.knob.default);
        self.knobs_set(id, now + step * f64::from(by));
    }

    /// The menu of a knob's choices, under its value; asked for first when they have not come.
    pub(crate) fn knobs_menu(&mut self, id: u32) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let Some(names) = k.choices.get(&id).cloned() else {
            k.menu_wanted = Some(id);
            return;
        };
        let Some(row) = k.row(id) else {
            return;
        };
        let steps = row.knob.steps;
        let at = k.value(id).map(|v| (v * f64::from(steps)).round() as usize);
        let plugin = k.plugin;
        let key = self.knob_key(plugin, id);
        let items = names
            .iter()
            .enumerate()
            .map(|(n, name)| {
                let value = n as f64 / f64::from(steps.max(1));
                let args = json!({ "id": plugin.to_string(), "param": key, "value": value });
                self.ctx_as(name, "plugin.param.set", args)
                    .on(at == Some(n))
            })
            .collect();
        let anchor = self.knobs_anchor(id);
        self.open_context(items, anchor.0, anchor.1);
    }

    /// A value typed: the host's plugin reads it (`-6 dB`, `Low Pass`); a number is taken as
    /// the list writes it when the plugin cannot.
    pub(crate) fn knobs_type_done(&mut self) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let Focus::Value(id) = k.focus else {
            return;
        };
        k.focus = Focus::Knob(id);
        let mut text: String = k.field.text().trim().chars().take(TEXT_MAX).collect();
        if text.is_empty() {
            return;
        }
        // The unit the list writes after a plugin's text that has none is not the plugin's.
        if let Some(row) = k.row(id) {
            let unit = row.knob.unit.trim();
            let own = row.text.as_deref().is_some_and(|t| t.ends_with(unit));
            if !unit.is_empty() && !own && text.ends_with(unit) {
                text = text[..text.len() - unit.len()].trim().to_string();
            }
        }
        let plugin = k.plugin.to_string();
        self.remote
            .far
            .knobs_asks
            .push(Ask::Parse { plugin, id, text });
    }

    /// The value of a knob takes the keys, its text chosen whole.
    pub(crate) fn knobs_type(&mut self, id: u32) {
        let Some(k) = self.remote.far.knobs.as_mut() else {
            return;
        };
        let Some(row) = k.row(id) else {
            return;
        };
        if row.knob.read_only {
            return;
        }
        let text = match (k.value(id), &row.text) {
            (Some(v), t) => super::shown(&row.knob, v, t.as_deref()),
            (None, _) => String::new(),
        };
        k.field = crate::settings::field::Field::selected(crate::settings::FieldId::Value, text);
        k.focus = Focus::Value(id);
    }
}
