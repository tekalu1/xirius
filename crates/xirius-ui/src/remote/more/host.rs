//! The host's side of [`super`]: peaks made and sent as they are ready, the lists only it can
//! answer (with its paths taken out), its plugins (names and ids only), and its meters.
//!
//! Nothing asked is trusted: a clip id that is not a clip of the song, a list that is not one
//! of [`QUERIES`], arguments too large, are answered with a refusal; a plugin named by an edit
//! is added only when it is one of this PC's.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use xirius_core::CmdError;
use xirius_core::id::ClipId;
use xirius_core::model::{ClipBody, PluginKind};
use xirius_engine::mixer::MeterReading;
use xirius_remote::more::{Ask, Meters, PEAKS_AT_ONCE, Plugin, QUERIES, Told};
use xirius_remote::proto::{self, Bulk, ToNear};
use xirius_session::host::Strip;
use xirius_session::peaks;

use super::{reading_bytes, strip_id};
use crate::remote::host::{Operated, Outgoing, scrub, scrub_paths};
use crate::studio::Studio;

/// How often the meters go while the song plays: 25 times a second.
pub(crate) const METERS_EVERY: Duration = Duration::from_millis(40);
/// The largest arguments of a list asked for, as JSON.
const ARGS_MAX: usize = 4 * 1024;
/// Clips whose peaks are being made at once; more are answered without peaks.
const PEAKS_WAITING: usize = 256;
/// The longest clip id taken.
const CLIP_ID_MAX: usize = 32;
/// The largest peaks sent, as kept: hours of sound.
const PEAKS_MAX: usize = 16 * 1024 * 1024;

/// The commands that add a plugin by its id: one not on this PC's list is refused.
const ADDS_PLUGIN: &[&str] = &[
    "plugin.add",
    "plugin.replace",
    "track.add.with-instrument",
    "track.add.with-effect",
];

/// What the host keeps for [`super`] while it is operated.
#[derive(Default)]
pub(crate) struct Served {
    /// Peaks being made, by clip id.
    peaks: Vec<(String, peaks::Request)>,
    /// The plugins were asked for while the list was still being read.
    plugins_wanted: bool,
    /// The loudest levels since the last meters went.
    levels: BTreeMap<Strip, MeterReading>,
    meters_at: Option<Instant>,
    /// The list of a plugin's knobs the other PC shows (PLG-080).
    pub(crate) knobs: crate::remote::knobs::host::Serving,
}

impl Served {
    /// The levels the engine measured since the last frame: the loudest are kept till the
    /// next meters go.
    pub(crate) fn tap(&mut self, levels: &BTreeMap<Strip, MeterReading>) {
        for (strip, r) in levels {
            let kept = self.levels.entry(*strip).or_default();
            for ch in 0..2 {
                kept.peak[ch] = kept.peak[ch].max(r.peak[ch]);
                kept.rms[ch] = kept.rms[ch].max(r.rms[ch]);
            }
        }
    }

    /// Clips whose peaks are being made.
    #[cfg(test)]
    pub(crate) fn making(&self) -> usize {
        self.peaks.len()
    }
}

fn no_peaks(op: &mut Operated, clip: String) {
    op.tell(Outgoing::Op(ToNear::More(Told::NoPeaks { clip })));
}

impl Studio {
    /// Takes what the near side asked of [`super`].
    pub(crate) fn served_ask(&mut self, op: &mut Operated, ask: Ask) {
        match ask {
            Ask::Peaks { clips } => {
                // More than one ask takes is not answered: the near side never sends more.
                for clip in clips.into_iter().take(PEAKS_AT_ONCE) {
                    self.served_peaks(op, clip);
                }
            }
            Ask::Query { id, name, args } => {
                let result = self
                    .served_query(&name, args)
                    .map(scrub_value)
                    .map_err(scrub);
                op.tell(Outgoing::Op(ToNear::More(Told::Answer { id, result })));
            }
            Ask::Plugins => {
                self.remote.served.plugins_wanted = true;
                // The list is read now if it was not.
                let _ = self.plugin_catalog();
            }
            Ask::Knobs(ask) => self.served_knobs_ask(op, ask),
        }
    }

    /// The peaks of one clip: asked for here as the screen asks for them, and sent once
    /// they are made.
    fn served_peaks(&mut self, op: &mut Operated, clip: String) {
        if self.remote.served.peaks.iter().any(|(c, _)| *c == clip) {
            return;
        }
        if clip.len() > CLIP_ID_MAX || self.remote.served.peaks.len() >= PEAKS_WAITING {
            return no_peaks(op, clip);
        }
        let Ok(id) = clip.parse::<ClipId>() else {
            return no_peaks(op, clip);
        };
        let project = self.project();
        let file = match project.clip(id) {
            Ok((_, c)) => match &c.body {
                ClipBody::Audio { file, .. } => file.clone(),
                _ => return no_peaks(op, clip),
            },
            Err(_) => return no_peaks(op, clip),
        };
        let dir = self.song.dir();
        let Some(path) = crate::wave::source(dir.as_deref(), &file) else {
            return no_peaks(op, clip);
        };
        let store = self.song.peak_store();
        let request = peaks::request_fresh(&path, &store);
        self.remote.served.peaks.push((clip, request));
    }

    /// A list only this PC can answer, as the screen here reads it.
    fn served_query(&mut self, name: &str, args: Map<String, Value>) -> Result<Value, CmdError> {
        if !QUERIES.contains(&name) {
            return Err(CmdError::invalid("ホストに聞けない問い合わせです"));
        }
        if !serde_json::to_vec(&args).is_ok_and(|b| b.len() <= ARGS_MAX) {
            return Err(CmdError::invalid("問い合わせが大きすぎます"));
        }
        match name {
            "preset.list" => {
                const TAKEN: &[&str] = &["kind", "values", "query", "device"];
                if args.keys().any(|k| !TAKEN.contains(&k.as_str())) {
                    return Err(CmdError::invalid("問い合わせの引数が正しくありません"));
                }
                let args = Value::Object(args);
                // design-lint: allow(ui-blocking-io) UI-391: on the window thread the session answers the list from its cache, as for this PC's own screen.
                let data = self.song.run("preset.list", args);
                Ok(preset_rows(data.map_err(CmdError::conflict)?))
            }
            "history.list" => {
                let row = |h: crate::song::HistoryItem| {
                    json!({
                        "n": h.n, "label": h.label, "command": h.command, "ai": h.ai,
                        "current": h.current, "undone": h.undone, "args": h.args,
                        "summary": h.summary, "at_ms": h.at_ms, "note": h.note,
                    })
                };
                let rows: Vec<Value> = self.song.history().into_iter().map(row).collect();
                let notes: Vec<Value> = self.song.history_notes().into_iter().map(row).collect();
                Ok(json!({ "rows": rows, "notes": notes }))
            }
            _ => {
                let versions: Vec<Value> = self
                    .song
                    .versions()
                    .into_iter()
                    .map(|v| json!({ "id": v.id, "name": v.name, "named": v.named, "at_ms": v.at_ms }))
                    .collect();
                Ok(json!({ "versions": versions }))
            }
        }
    }

    /// One step: peaks made since, the plugins once their list is read, and the meters.
    pub(crate) fn served_step(&mut self, op: &mut Operated, now: Instant) {
        let mut i = 0;
        while i < self.remote.served.peaks.len() {
            let Some(built) = peaks::take_request(&self.remote.served.peaks[i].1) else {
                i += 1;
                continue;
            };
            let (clip, _) = self.remote.served.peaks.swap_remove(i);
            let bytes = built.ok().map(|p| p.to_bytes());
            match bytes {
                Some(peaks) if peaks.len() <= PEAKS_MAX => {
                    op.tell(Outgoing::Bulk(Bulk::Peaks { clip, peaks }));
                }
                _ => no_peaks(op, clip),
            }
        }
        if self.remote.served.plugins_wanted
            && (self.mixer.catalog.is_some() || !self.transport.is_windowed())
        {
            self.remote.served.plugins_wanted = false;
            let catalog = self.plugin_catalog();
            let plugins = catalog
                .entries
                .iter()
                .map(|e| Plugin {
                    name: e.name.clone(),
                    vendor: e.vendor.clone(),
                    kind: match e.kind {
                        PluginKind::Instrument => "instrument".into(),
                        PluginKind::Effect => "effect".into(),
                    },
                    id: format!("{}:{}", e.format, e.uid),
                })
                .collect();
            op.tell(Outgoing::Op(ToNear::More(Told::Plugins { plugins })));
        }
        self.served_meters(op, now);
        self.served_knobs_step(op, now);
    }

    /// While the song plays, the loudest levels since the last ones, stamped with where the
    /// song is; nothing while it is still, and the near side's meters fall.
    fn served_meters(&mut self, op: &mut Operated, now: Instant) {
        let served = &mut self.remote.served;
        if !self.transport.playing {
            served.levels.clear();
            served.meters_at = None;
            return;
        }
        if served
            .meters_at
            .is_some_and(|at| now.saturating_duration_since(at) < METERS_EVERY)
        {
            return;
        }
        served.meters_at = Some(now);
        let strips = std::mem::take(&mut served.levels)
            .into_iter()
            .filter_map(|(strip, r)| Some((strip_id(strip)?, reading_bytes(&r))))
            .collect();
        let meters = Meters {
            at: self.playhead,
            playing: true,
            strips,
        };
        for d in meters.encode(proto::Datagram::Meters as u8) {
            op.tell(Outgoing::Datagram(d));
        }
    }

    /// The other device stopped operating this one: peaks still being made are not wanted.
    pub(crate) fn served_end(&mut self) {
        self.served_knobs_forget();
        for (_, request) in std::mem::take(&mut self.remote.served).peaks {
            peaks::discard(&request);
        }
    }

    /// An edit that adds a plugin by its id: only one of this PC's.
    pub(crate) fn served_plugin_check(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
    ) -> Result<(), CmdError> {
        // A value of an external plugin's knob (PLG-080).
        self.served_knobs_check(name, args)?;
        let name = self.song.registry().canonical(name).to_string();
        if !ADDS_PLUGIN.contains(&name.as_str()) {
            return Ok(());
        }
        let Some(uid) = args.get("uid").and_then(Value::as_str) else {
            return Ok(());
        };
        let format = args.get("format").and_then(Value::as_str).unwrap_or("");
        if format == "builtin" {
            return Ok(());
        }
        let catalog = self.plugin_catalog();
        let here = catalog
            .entries
            .iter()
            .any(|e| e.uid.eq_ignore_ascii_case(uid) && (format.is_empty() || e.format == format));
        if here {
            Ok(())
        } else {
            Err(CmdError::not_found(
                "このプラグインはホストの PC に入っていません",
            ))
        }
    }
}

/// The preset list without this PC's paths: a preset is named by its name (the loading takes
/// it), a file that could not be read by its file's name.
fn preset_rows(mut data: Value) -> Value {
    if let Some(m) = data.as_object_mut() {
        m.remove("dir");
    }
    if let Some(rows) = data.get_mut("presets").and_then(Value::as_array_mut) {
        for row in rows {
            let name = row.get("name").cloned();
            if let (Some(m), Some(name)) = (row.as_object_mut(), name)
                && m.contains_key("file")
            {
                m.insert("file".into(), name);
            }
        }
    }
    data
}

/// Every text of `v` with this PC's paths cut to their last part.
pub(crate) fn scrub_value(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(scrub_paths(&s)),
        Value::Array(a) => Value::Array(a.into_iter().map(scrub_value).collect()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, v)| (k, scrub_value(v))).collect())
        }
        other => other,
    }
}
