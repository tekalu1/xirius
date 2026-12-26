//! The host's side of the list: the plugin named is read (its knobs, the values of the ones
//! that show on the other PC, the text for a value) by the process it runs in, on the plugin's
//! own thread; the screen here never waits for it, and the audio thread is never asked.
//!
//! Nothing asked is trusted: a plugin that is not one of the song's external plugins, a knob
//! the plugin has not, too many knobs, too long a text, are not read; a value set by an edit
//! is a number, kept between 0 and 1.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use xirius_core::CmdError;
use xirius_core::id::PluginId;
use xirius_engine::wire::{ParamAnswer, ParamAsk};
use xirius_remote::knobs::{self, Ask, CHOICES_MAX, KNOBS_MAX, Knob, TEXT_MAX, Told, WATCH_MAX};
use xirius_remote::more;
use xirius_remote::proto::ToNear;

use crate::remote::host::{Operated, Outgoing};
use crate::studio::Studio;

/// How often the values of the knobs that show are read.
const POLL: Duration = Duration::from_millis(150);
/// A read without an answer this long is let go.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// A plugin still loading is asked again this often, this long at most.
const LOADING_AGAIN: Duration = Duration::from_millis(300);
const LOADING_MAX: Duration = Duration::from_secs(60);
/// Reads on their way at once; more asks wait for them.
const READS: usize = 8;
/// The longest plugin id and knob key taken.
const PLUGIN_ID_MAX: usize = 32;
const KEY_MAX: usize = 256;

/// The edit a value of the list goes in by.
pub const SET: &str = "plugin.param.set";

#[derive(Clone, Debug, PartialEq)]
enum Read {
    Shape,
    Poll,
    Choices(u32),
    Parse(u32, String),
}

/// What the host keeps of the list while the other PC shows it.
#[derive(Default)]
pub(crate) struct Serving {
    plugin: Option<PluginId>,
    /// When the list was asked for, and whether it was said to load.
    since: Option<Instant>,
    loading_told: bool,
    /// The knobs sent: their steps.
    knobs: Option<HashMap<u32, u32>>,
    watch: Vec<u32>,
    /// What was sent of each watched knob: its value's bits and its text.
    sent: HashMap<u32, (u64, Option<String>)>,
    reads: Vec<(u64, Read, Instant)>,
    polled_at: Option<Instant>,
    shape_at: Option<Instant>,
    /// The time of the last step: what is asked between steps is timed by the same clock.
    clock: Option<Instant>,
}

impl Serving {
    #[cfg(test)]
    pub(crate) fn watching(&self) -> &[u32] {
        &self.watch
    }

    #[cfg(test)]
    pub(crate) fn reading(&self) -> usize {
        self.reads.len()
    }

    #[cfg(test)]
    pub(crate) fn listed(&self) -> Option<PluginId> {
        self.plugin
    }
}

fn tell(op: &mut Operated, told: Told) {
    op.tell(Outgoing::Op(ToNear::More(more::Told::Knobs(told))));
}

/// Why the list of `name` cannot be shown, as a device's window says it.
fn cannot(name: &str, why: &str) -> String {
    format!("{name} {why}ため、つまみの一覧を出せません")
}

/// A knob of the plugin as the list shows it; a hidden one is not shown.
fn knob(s: &xirius_engine::wire::ParamShape) -> Option<Knob> {
    (!s.hidden).then(|| Knob {
        id: s.id,
        name: s.title.chars().take(128).collect(),
        unit: s.unit.chars().take(32).collect(),
        steps: s.steps,
        list: s.list,
        default: if s.default.is_finite() {
            s.default.clamp(0.0, 1.0)
        } else {
            0.0
        },
        read_only: s.read_only,
    })
}

impl Studio {
    /// The song's external plugin a plugin id names, with its name.
    fn knobs_plugin(&self, plugin: &str) -> Result<(PluginId, String), String> {
        let gone = || "このプラグインは曲にありません".to_string();
        if plugin.len() > PLUGIN_ID_MAX {
            return Err(gone());
        }
        let id: PluginId = plugin.parse().map_err(|_| gone())?;
        let p = self.project();
        let x = p
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == id)
            .ok_or_else(gone)?;
        if crate::instrument::window::is_built_in(x) {
            return Err("内蔵のプラグインは、つまみの一覧では開きません".into());
        }
        Ok((id, x.name.clone()))
    }

    /// Now, by the clock the steps go by.
    fn knobs_clock(&self) -> Instant {
        self.remote.served.knobs.clock.unwrap_or_else(Instant::now)
    }

    /// Asks the plugin's process; `None` when the plugin is not in one.
    fn knobs_read(&mut self, id: PluginId, asks: Vec<ParamAsk>, read: Read) -> Option<()> {
        let now = self.knobs_clock();
        let host = self.transport.host()?;
        let request = host.plugins().read_params(id, asks)?;
        self.remote.served.knobs.reads.push((request, read, now));
        Some(())
    }

    /// Why the plugin cannot be read now: `Ok(true)` while it is still loading.
    fn knobs_state(&mut self, id: PluginId, name: &str) -> Result<bool, String> {
        let p = self.project();
        let uid = p
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == id)
            .map(|x| x.uid.clone())
            .unwrap_or_default();
        if self.plugin_catalog().find(&uid).is_none() {
            return Err(cannot(name, "がこの PC に見つからない"));
        }
        if self.transport.host().is_none() {
            let dir = self.song.dir();
            let project = self.auto_heard(&p);
            match self.transport.start_host(&project, dir) {
                Ok(_) => {}
                Err(e) if e == crate::transport::PREPARING => return Ok(true),
                Err(e) => return Err(cannot(name, &format!("の音を出せない（{e}）"))),
            }
        }
        let Some(host) = self.transport.host() else {
            return Ok(true);
        };
        let status = host
            .plugin_statuses()
            .into_iter()
            .find(|(x, ..)| *x == id)
            .map(|(.., s)| s);
        match status {
            None => Ok(true),
            Some(s) if s.crashed => Err(cannot(name, "が止まっている")),
            Some(s) if s.error.is_some() => Err(cannot(name, "を読み込めなかった")),
            Some(_) => Ok(true),
        }
    }

    /// Takes what the other PC asked of the list.
    pub(crate) fn served_knobs_ask(&mut self, op: &mut Operated, ask: Ask) {
        let now = self.knobs_clock();
        if let Ask::List { plugin } = &ask {
            self.served_knobs_forget();
            match self.knobs_plugin(plugin) {
                Ok((id, _)) => {
                    let k = &mut self.remote.served.knobs;
                    k.plugin = Some(id);
                    k.since = Some(now);
                    self.served_knobs_list(op, now);
                }
                Err(why) => tell(
                    op,
                    Told::Cannot {
                        plugin: plugin.chars().take(PLUGIN_ID_MAX).collect(),
                        why,
                    },
                ),
            }
            return;
        }
        if ask == Ask::Close {
            self.served_knobs_forget();
            return;
        }
        // The rest is about the plugin listed, and its knobs only.
        let k = &self.remote.served.knobs;
        let (Some(id), Some(known)) = (k.plugin, k.knobs.as_ref()) else {
            return;
        };
        if ask.plugin() != Some(id.to_string().as_str()) {
            return;
        }
        let full = k.reads.len() >= READS;
        match ask {
            Ask::Watch { ids, .. } => {
                let mut seen = HashSet::new();
                let ids: Vec<u32> = ids
                    .into_iter()
                    .take(WATCH_MAX)
                    .filter(|i| known.contains_key(i) && seen.insert(*i))
                    .collect();
                let k = &mut self.remote.served.knobs;
                k.sent.retain(|i, _| ids.contains(i));
                k.watch = ids;
                k.polled_at = None;
            }
            Ask::Choices { id: knob, .. } => {
                let steps = known.get(&knob).copied().unwrap_or(0);
                if full || steps == 0 || steps >= CHOICES_MAX {
                    return;
                }
                let asks = (0..=steps)
                    .map(|n| ParamAsk::Text(knob, f64::from(n) / f64::from(steps)))
                    .collect();
                self.knobs_read(id, asks, Read::Choices(knob));
            }
            Ask::Parse { id: knob, text, .. } => {
                let fits = text.chars().count() <= TEXT_MAX;
                let read = Read::Parse(knob, text.clone());
                let refused = full || !fits || !known.contains_key(&knob) || {
                    // Not running: nothing reads the text.
                    self.knobs_read(id, vec![ParamAsk::Parse(knob, text.clone())], read)
                        .is_none()
                };
                if refused {
                    tell(
                        op,
                        Told::Parsed {
                            plugin: id.to_string(),
                            id: knob,
                            text: text.chars().take(TEXT_MAX).collect(),
                            value: None,
                        },
                    );
                }
            }
            Ask::List { .. } | Ask::Close => {}
        }
    }

    /// Asks for the plugin's knobs, or says why they cannot come yet.
    fn served_knobs_list(&mut self, op: &mut Operated, now: Instant) {
        let Some(id) = self.remote.served.knobs.plugin else {
            return;
        };
        let plugin = id.to_string();
        let name = match self.knobs_plugin(&plugin) {
            Ok((_, name)) => name,
            Err(why) => {
                self.served_knobs_forget();
                return tell(op, Told::Cannot { plugin, why });
            }
        };
        self.remote.served.knobs.shape_at = Some(now);
        match self.knobs_state(id, &name) {
            Err(why) => {
                self.served_knobs_forget();
                tell(op, Told::Cannot { plugin, why });
            }
            Ok(_) => {
                if self
                    .knobs_read(id, vec![ParamAsk::Shape], Read::Shape)
                    .is_none()
                {
                    self.served_knobs_loading(op, &name, now);
                }
            }
        }
    }

    /// The plugin is not open yet: the other PC is told once, and is told why when it never
    /// opens.
    fn served_knobs_loading(&mut self, op: &mut Operated, name: &str, now: Instant) {
        let Some(id) = self.remote.served.knobs.plugin else {
            return;
        };
        let k = &mut self.remote.served.knobs;
        if k.since
            .is_some_and(|t| now.saturating_duration_since(t) >= LOADING_MAX)
        {
            self.served_knobs_forget();
            return tell(
                op,
                Told::Cannot {
                    plugin: id.to_string(),
                    why: cannot(name, "を読み込めなかった"),
                },
            );
        }
        if !k.loading_told {
            k.loading_told = true;
            tell(
                op,
                Told::Loading {
                    plugin: id.to_string(),
                },
            );
        }
    }

    /// Lets go of the list and of its reads.
    pub(crate) fn served_knobs_forget(&mut self) {
        let k = std::mem::take(&mut self.remote.served.knobs);
        self.remote.served.knobs.clock = k.clock;
        if let (Some(id), Some(host)) = (k.plugin, self.transport.host()) {
            for (request, ..) in k.reads {
                host.plugins().forget_read(id, request);
            }
        }
    }

    /// One step: the answers that came, the list once the plugin is open, the values of the
    /// knobs that show.
    pub(crate) fn served_knobs_step(&mut self, op: &mut Operated, now: Instant) {
        self.remote.served.knobs.clock = Some(now);
        let Some(id) = self.remote.served.knobs.plugin else {
            return;
        };
        let plugin = id.to_string();
        let name = match self.knobs_plugin(&plugin) {
            Ok((_, name)) => name,
            Err(why) => {
                self.served_knobs_forget();
                return tell(op, Told::Cannot { plugin, why });
            }
        };
        let reads = std::mem::take(&mut self.remote.served.knobs.reads);
        let mut left = Vec::new();
        for (request, read, at) in reads {
            let answer = self
                .transport
                .host()
                .map_or(Some(Err("止まっています".to_string())), |h| {
                    h.plugins().take_read(id, request)
                });
            let answer = match answer {
                Some(a) => a,
                None if now.saturating_duration_since(at) < ANSWER_WAIT => {
                    left.push((request, read, at));
                    continue;
                }
                None => {
                    if let Some(h) = self.transport.host() {
                        h.plugins().forget_read(id, request);
                    }
                    Err("答えがありません".to_string())
                }
            };
            self.served_knobs_answer(op, id, &name, read, answer, now);
            if self.remote.served.knobs.plugin != Some(id) {
                return;
            }
        }
        let k = &mut self.remote.served.knobs;
        k.reads.extend(left);
        let shape_pending = k.reads.iter().any(|(_, r, _)| *r == Read::Shape);
        if k.knobs.is_none()
            && !shape_pending
            && k.shape_at
                .is_none_or(|t| now.saturating_duration_since(t) >= LOADING_AGAIN)
        {
            self.served_knobs_list(op, now);
            return;
        }
        let k = &mut self.remote.served.knobs;
        let polling = k.reads.iter().any(|(_, r, _)| *r == Read::Poll);
        if k.knobs.is_some()
            && !k.watch.is_empty()
            && !polling
            && k.reads.len() < READS
            && k.polled_at
                .is_none_or(|t| now.saturating_duration_since(t) >= POLL)
        {
            k.polled_at = Some(now);
            let asks = k.watch.iter().map(|i| ParamAsk::Now(*i)).collect();
            self.knobs_read(id, asks, Read::Poll);
        }
    }

    fn served_knobs_answer(
        &mut self,
        op: &mut Operated,
        id: PluginId,
        name: &str,
        read: Read,
        answer: Result<Vec<ParamAnswer>, String>,
        now: Instant,
    ) {
        let plugin = id.to_string();
        match (read, answer) {
            (Read::Shape, Ok(answers)) => {
                let list: Vec<Knob> = answers
                    .iter()
                    .find_map(|a| match a {
                        ParamAnswer::Shape(s) => Some(s),
                        _ => None,
                    })
                    .into_iter()
                    .flatten()
                    .filter_map(knob)
                    .take(KNOBS_MAX)
                    .collect();
                let k = &mut self.remote.served.knobs;
                k.knobs = Some(list.iter().map(|x| (x.id, x.steps)).collect());
                k.sent.clear();
                for part in knobs::parts(&plugin, &list) {
                    tell(op, part);
                }
            }
            (Read::Shape, Err(_)) => match self.knobs_state(id, name) {
                Err(why) => {
                    self.served_knobs_forget();
                    tell(op, Told::Cannot { plugin, why });
                }
                Ok(_) => self.served_knobs_loading(op, name, now),
            },
            (Read::Poll, Ok(answers)) => {
                let k = &mut self.remote.served.knobs;
                let mut values = Vec::new();
                for a in answers {
                    let ParamAnswer::Now {
                        id: knob,
                        value: Some(v),
                        text,
                    } = a
                    else {
                        continue;
                    };
                    if !k.watch.contains(&knob) || !v.is_finite() {
                        continue;
                    }
                    let v = v.clamp(0.0, 1.0);
                    let now = (v.to_bits(), text.clone());
                    if k.sent.get(&knob) != Some(&now) {
                        k.sent.insert(knob, now);
                        values.push(knobs::Value {
                            id: knob,
                            value: v,
                            text,
                        });
                    }
                }
                if !values.is_empty() {
                    tell(op, Told::Values { plugin, values });
                }
            }
            (Read::Poll, Err(_)) => {
                if let Err(why) = self.knobs_state(id, name) {
                    self.served_knobs_forget();
                    tell(op, Told::Cannot { plugin, why });
                }
            }
            (Read::Choices(knob), Ok(answers)) => {
                let names = answers
                    .into_iter()
                    .filter_map(|a| match a {
                        ParamAnswer::Text { value, text, .. } => Some(text.unwrap_or_else(|| {
                            let steps = self
                                .remote
                                .served
                                .knobs
                                .knobs
                                .as_ref()
                                .and_then(|k| k.get(&knob))
                                .copied()
                                .unwrap_or(1);
                            format!("{}", (value * f64::from(steps)).round() as i64)
                        })),
                        _ => None,
                    })
                    .collect();
                tell(
                    op,
                    Told::Choices {
                        plugin,
                        id: knob,
                        names,
                    },
                );
            }
            (Read::Choices(_), Err(_)) => {}
            (Read::Parse(knob, text), answer) => {
                let value = answer.ok().and_then(|a| {
                    a.into_iter().find_map(|a| match a {
                        ParamAnswer::Parse { value, .. } => value,
                        _ => None,
                    })
                });
                tell(
                    op,
                    Told::Parsed {
                        plugin,
                        id: knob,
                        text,
                        value: value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)),
                    },
                );
            }
        }
    }

    /// An edit of an external plugin's value from the other PC: a knob the plugin has (or the
    /// song already keeps), a value that is a number.
    pub(crate) fn served_knobs_check(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> Result<(), CmdError> {
        let Some((id, plugin)) = self.knobs_edited(name, args) else {
            return Ok(());
        };
        let bad = |m: &str| Err(CmdError::invalid(m.to_string()));
        if args.contains_key("also") || args.contains_key("plain") {
            return bad("他社のプラグインの値は、一つずつ 0〜1 の数でだけ受けます");
        }
        let Some(key) = args
            .get("param")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty() && k.len() <= KEY_MAX)
        else {
            return bad("パラメーターの指定が正しくありません");
        };
        if !args
            .get("value")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite)
        {
            return bad("値が数ではありません");
        }
        let kept = plugin.params.contains_key(key);
        let known = self.transport.host().is_some_and(|h| {
            h.plugins()
                .param_titles(id)
                .iter()
                .any(|(n, title)| key == n.to_string() || title.eq_ignore_ascii_case(key))
        });
        if kept || known {
            Ok(())
        } else {
            Err(CmdError::not_found(format!(
                "{} に {} というパラメーターはありません",
                plugin.name,
                key.chars().take(64).collect::<String>()
            )))
        }
    }

    /// The value of such an edit, kept between 0 and 1.
    pub(crate) fn served_knobs_clamp(&self, name: &str, args: &mut Map<String, Value>) {
        if self.knobs_edited(name, args).is_none() {
            return;
        }
        if let Some(v) = args.get("value").and_then(Value::as_f64)
            && v.is_finite()
        {
            args.insert("value".into(), Value::from(v.clamp(0.0, 1.0)));
        }
    }

    /// The external plugin an edit sets a value of, when it is one.
    fn knobs_edited(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> Option<(PluginId, xirius_core::model::Plugin)> {
        if self.song.registry().canonical(name) != SET {
            return None;
        }
        let id: PluginId = args.get("id")?.as_str()?.parse().ok()?;
        let p = self.project();
        let x = p
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .find(|x| x.id == id)?;
        (!crate::instrument::window::is_built_in(x)).then(|| (id, x.clone()))
    }
}
