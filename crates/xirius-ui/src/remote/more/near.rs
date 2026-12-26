//! The near side of [`super`]: what it asked for and what arrived. The screen reads it without
//! waiting: a clip's peaks not here yet are drawn as peaks being made, a list not here yet as
//! the list loading (the thin line), a meter as the host measured it once that moment is
//! heard. Nothing that arrives broken or unasked for is kept.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use xirius_core::id::ClipId;
use xirius_core::model::PluginKind;
use xirius_core::time::Tick;
use xirius_engine::mixer::MeterReading;
use xirius_plugins::{Catalog, Entry};
use xirius_remote::more::{Ask, Meters, PEAKS_AT_ONCE, Plugin, Told};
use xirius_remote::proto::{self, ToHost};
use xirius_session::host::Strip;
use xirius_session::peaks::Peaks;

use super::{bytes_reading, id_strip};
use crate::remote::wire::Frame;
use crate::song::{HistoryItem, VersionItem};
use crate::studio::Studio;
use crate::wave::Look;

/// An ask without an answer this long is asked again (the link was made again meanwhile).
const RETRY: Duration = Duration::from_secs(10);
/// A list read this long ago is asked for again when the screen reads it.
const REFRESH: Duration = Duration::from_secs(2);
/// Lists kept at once; the one read longest ago goes.
const LISTS: usize = 32;
/// Clips whose peaks are kept.
const PEAK_CLIPS: usize = 1_024;
/// Plugins kept of the host's list, and the longest text of one.
const PLUGINS: usize = 20_000;
const TEXT: usize = 256;
/// Meters waiting to be heard.
const METERS_WAITING: usize = 64;
/// A meter is shown this long after it came at the latest, heard or not.
const METERS_LATE: Duration = Duration::from_secs(1);

/// What the screen says while a list of the host loads.
pub(crate) const ASKING: &str = "ホストに問い合わせています";
/// The browser's files while a song of the host is open.
pub(crate) const NO_FILES: &str = "ほかの PC の曲には、この PC のファイルを使えません";

enum Got {
    /// Asked for then; the waiting job the screen shows.
    Asked(Instant, crate::wait::Id),
    Ready(Arc<Peaks>),
    Missing,
}

struct List {
    key: String,
    name: String,
    args: Map<String, Value>,
    /// The ask on the way: its id, when, and the waiting job the screen shows (none while
    /// an earlier answer shows).
    flight: Option<(u64, Instant, Option<crate::wait::Id>)>,
    answer: Option<Result<Value, String>>,
    /// When the answer came, and the host's history position it was asked at.
    at: Option<Instant>,
    cursor: u64,
    read_at: Instant,
}

/// A list of the host as the screen reads it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Answer {
    /// Asked for; nothing has come yet.
    Waiting,
    Ready(Value),
    /// The host could not answer: why.
    Failed(String),
}

impl Answer {
    pub(crate) fn ready(self) -> Option<Value> {
        match self {
            Answer::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// The near side's state of [`super`] while it operates a host.
#[derive(Default)]
pub(crate) struct Far {
    /// The peaks of each clip, with the file the clip named when they were asked for.
    peaks: HashMap<ClipId, (String, Got)>,
    /// Clips drawn without their peaks since the last step (the screen draws with `&self`).
    wanted: RefCell<BTreeMap<ClipId, String>>,
    lists: Vec<List>,
    next_id: u64,
    /// The host's plugins, once they came; an empty list until then.
    plugins: Option<Arc<Catalog>>,
    empty: Option<Arc<Catalog>>,
    plugins_asked: Option<Instant>,
    /// Meters waiting for their moment to be heard: where, when they came, the levels.
    meters: VecDeque<(Tick, Instant, BTreeMap<Strip, MeterReading>)>,
    out: Vec<Ask>,
    /// The screen shows the host's plugins and none of this PC's files.
    applied: bool,
    /// Clips whose peaks were asked for, counted each time.
    peaks_asked: usize,
    /// The list of a plugin's knobs, while it shows (PLG-080), and what it asks next.
    pub(crate) knobs: Option<crate::remote::knobs::Panel>,
    pub(crate) knobs_asks: Vec<xirius_remote::knobs::Ask>,
}

impl Far {
    /// The peaks of a clip as the screen draws them; asked for when they are not here.
    pub(crate) fn look(&self, clip: ClipId, file: &str) -> Look {
        match self.peaks.get(&clip) {
            Some((f, Got::Ready(p))) if f == file => Look::Ready(p.clone()),
            Some((f, Got::Missing)) if f == file => Look::Missing,
            Some((f, Got::Asked(..))) if f == file => Look::Making,
            _ => {
                self.wanted.borrow_mut().insert(clip, file.to_string());
                Look::Making
            }
        }
    }

    /// Ends what the screen waits for and forgets everything: the host's song is gone.
    fn end(&mut self) {
        self.end_waits();
        *self = Far::default();
    }

    fn end_waits(&mut self) {
        for (_, (_, got)) in self.peaks.drain() {
            if let Got::Asked(_, id) = got {
                crate::wait::end(id);
            }
        }
        for list in self.lists.drain(..) {
            if let Some((_, _, Some(id))) = list.flight {
                crate::wait::end(id);
            }
        }
    }

    /// The levels whose moment is heard now (`at` where the sound is): the loudest of each
    /// strip. None while the song is still.
    fn due(&mut self, at: Tick, playing: bool, now: Instant) -> BTreeMap<Strip, MeterReading> {
        let mut out = BTreeMap::new();
        if !playing {
            self.meters.clear();
            return out;
        }
        while let Some((when, came, _)) = self.meters.front() {
            if *when > at && now.saturating_duration_since(*came) < METERS_LATE {
                break;
            }
            let Some((_, _, levels)) = self.meters.pop_front() else {
                break;
            };
            for (strip, r) in levels {
                let kept: &mut MeterReading = out.entry(strip).or_default();
                for ch in 0..2 {
                    kept.peak[ch] = kept.peak[ch].max(r.peak[ch]);
                    kept.rms[ch] = kept.rms[ch].max(r.rms[ch]);
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn plugins(&self) -> Option<&Arc<Catalog>> {
        self.plugins.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn meters_waiting(&self) -> usize {
        self.meters.len()
    }

    #[cfg(test)]
    pub(crate) fn peaks_asked(&self) -> usize {
        self.peaks_asked
    }

    /// Lists asked for and not answered yet.
    #[cfg(test)]
    pub(crate) fn lists_asked(&self) -> usize {
        self.lists.iter().filter(|l| l.flight.is_some()).count()
    }
}

/// Nothing waits on a near side that is gone.
impl Drop for Far {
    fn drop(&mut self) {
        self.end_waits();
    }
}

/// The host's plugins as a list of this PC's kind: no path, no version.
fn catalog_of(plugins: Vec<Plugin>) -> Catalog {
    let cut = |s: &str| s.chars().take(TEXT).collect::<String>();
    let entries = plugins
        .into_iter()
        .take(PLUGINS)
        .filter_map(|p| {
            let (format, uid) = p.format_uid()?;
            let kind = match p.kind.as_str() {
                "instrument" => PluginKind::Instrument,
                "effect" => PluginKind::Effect,
                _ => return None,
            };
            Some(Entry {
                uid: cut(uid),
                name: cut(&p.name),
                vendor: cut(&p.vendor),
                kind,
                format: cut(format),
                category: String::new(),
                version: String::new(),
                path: PathBuf::new(),
                ara: false,
                requires_process_main: false,
            })
        })
        .collect();
    Catalog {
        entries,
        failures: Vec::new(),
    }
}

/// A history row as the host sent it.
fn history_item(v: &Value) -> Option<HistoryItem> {
    Some(HistoryItem {
        n: v["n"].as_u64()?,
        label: v["label"].as_str()?.to_string(),
        command: v["command"].as_str().unwrap_or_default().to_string(),
        ai: v["ai"] == true,
        current: v["current"] == true,
        undone: v["undone"] == true,
        args: v["args"].clone(),
        summary: v["summary"].as_str().unwrap_or_default().to_string(),
        at_ms: v["at_ms"].as_u64().unwrap_or(0),
        note: v["note"] == true,
    })
}

fn version_item(v: &Value) -> Option<VersionItem> {
    Some(VersionItem {
        id: v["id"].as_str()?.to_string(),
        name: v["name"].as_str().unwrap_or_default().to_string(),
        named: v["named"] == true,
        at_ms: v["at_ms"].as_u64().unwrap_or(0),
    })
}

/// The history popover's and the version list's rows, from the host.
#[derive(Default)]
pub(crate) struct PopupLists {
    history: Option<(Vec<HistoryItem>, Vec<HistoryItem>)>,
    versions: Option<Vec<VersionItem>>,
}

impl PopupLists {
    /// Puts them in the popover: empty while they load.
    pub(crate) fn fill(self, p: &mut crate::popup::Popup) {
        if let Some((history, notes)) = self.history {
            p.history = history;
            p.notes = notes;
        }
        if let Some(versions) = self.versions {
            p.versions = versions;
        }
    }
}

impl Studio {
    /// The peaks of an audio clip of the host's song as the screen draws them; `None` when
    /// the song is this PC's.
    pub(crate) fn far_peaks(&self, clip: ClipId, file: &str) -> Option<Look> {
        self.song.shadow()?;
        Some(self.remote.far.look(clip, file))
    }

    /// A list only the host can answer (`preset.list`, `version.list`, `history.list`), as
    /// last answered, asking for it again when it is old or the host's history moved since.
    /// `None` when the song is this PC's: the caller reads its own.
    pub(crate) fn far_query(&mut self, name: &str, args: &Value) -> Option<Answer> {
        let cursor = self.song.shadow()?.head().cursor;
        let args = match args {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        let key = format!("{name} {}", Value::Object(args.clone()));
        let now = crate::wait::now();
        let far = &mut self.remote.far;
        let at = match far.lists.iter().position(|l| l.key == key) {
            Some(at) => at,
            None => {
                if far.lists.len() >= LISTS
                    && let Some(old) = (0..far.lists.len()).min_by_key(|i| far.lists[*i].read_at)
                    && let Some((_, _, Some(id))) = far.lists.remove(old).flight
                {
                    crate::wait::end(id);
                }
                far.lists.push(List {
                    key,
                    name: name.to_string(),
                    args,
                    flight: None,
                    answer: None,
                    at: None,
                    cursor,
                    read_at: now,
                });
                far.lists.len() - 1
            }
        };
        let list = &mut far.lists[at];
        list.read_at = now;
        let old = list.answer.is_none()
            || list.cursor != cursor
            || list
                .at
                .is_none_or(|t| now.saturating_duration_since(t) >= REFRESH);
        let lost = list
            .flight
            .is_some_and(|(_, t, _)| now.saturating_duration_since(t) >= RETRY);
        if (old && list.flight.is_none()) || lost {
            if let Some((_, _, Some(id))) = list.flight.take() {
                crate::wait::end(id);
            }
            far.next_id += 1;
            let id = far.next_id;
            // Asked again with an answer showing: it is read again behind it, with no line.
            let wait = list
                .answer
                .is_none()
                .then(|| crate::wait::begin(crate::wait::Kind::Line, ASKING));
            list.flight = Some((id, now, wait));
            list.cursor = cursor;
            far.out.push(Ask::Query {
                id,
                name: list.name.clone(),
                args: list.args.clone(),
            });
        }
        Some(match &list.answer {
            None => Answer::Waiting,
            Some(Ok(v)) => Answer::Ready(v.clone()),
            Some(Err(e)) => Answer::Failed(e.clone()),
        })
    }

    /// The history popover's or the version list's rows from the host, while its song is
    /// open and one of them shows.
    pub(crate) fn far_popup_lists(&mut self) -> Option<PopupLists> {
        use crate::popup::PopupKind;
        let kind = self.popup.as_ref()?.kind;
        let mut lists = PopupLists::default();
        match kind {
            PopupKind::History => {
                let answer = self.far_query("history.list", &Value::Null)?;
                let rows = |v: &Value, key: &str| -> Vec<HistoryItem> {
                    v[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(history_item)
                        .collect()
                };
                lists.history = Some(match answer {
                    Answer::Ready(v) => (rows(&v, "rows"), rows(&v, "notes")),
                    _ => (Vec::new(), Vec::new()),
                });
            }
            PopupKind::Versions => {
                let answer = self.far_query("version.list", &Value::Null)?;
                lists.versions = Some(match answer {
                    Answer::Ready(v) => v["versions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(version_item)
                        .collect(),
                    _ => Vec::new(),
                });
            }
            _ => return None,
        }
        Some(lists)
    }

    /// The levels the meters show this frame: on the host, also kept for the near side; on
    /// the near side, the host's whose moment is heard now. Unchanged otherwise.
    pub(crate) fn remote_levels(
        &mut self,
        levels: BTreeMap<Strip, MeterReading>,
    ) -> BTreeMap<Strip, MeterReading> {
        if self.remote.host.is_some() {
            self.remote.served.tap(&levels);
            return levels;
        }
        if self.song.shadow().is_none() {
            return levels;
        }
        self.remote
            .far
            .due(self.playhead, self.transport.playing, Instant::now())
    }

    /// Meters that came: kept till their moment is heard. A broken one is dropped (a
    /// datagram may be lost or cut; the next one carries on).
    pub(crate) fn far_meters(&mut self, body: &[u8], now: Instant) {
        let Some(m) = Meters::decode(body) else {
            return;
        };
        if !m.playing || self.song.shadow().is_none() {
            return;
        }
        let levels = m
            .strips
            .into_iter()
            .map(|(id, b)| (id_strip(id), bytes_reading(b)))
            .collect();
        let far = &mut self.remote.far;
        if far.meters.len() >= METERS_WAITING {
            far.meters.pop_front();
        }
        far.meters.push_back((m.at, now, levels));
    }

    /// A clip's peaks came: kept when they were asked for and read whole.
    pub(crate) fn far_peaks_came(&mut self, clip: &str, bytes: &[u8]) {
        let Ok(id) = clip.parse::<ClipId>() else {
            return;
        };
        let Some((_, got)) = self.remote.far.peaks.get_mut(&id) else {
            return;
        };
        if let Got::Asked(_, wait) = got {
            crate::wait::end(*wait);
        }
        *got = match Peaks::from_bytes(bytes).filter(|p| p.rate > 0) {
            Some(p) => Got::Ready(Arc::new(p)),
            None => Got::Missing,
        };
    }

    /// What the host told of [`super`].
    pub(crate) fn far_told(&mut self, told: Told, now: Instant) {
        match told {
            Told::NoPeaks { clip } => {
                if let Ok(id) = clip.parse::<ClipId>()
                    && let Some((_, got)) = self.remote.far.peaks.get_mut(&id)
                {
                    if let Got::Asked(_, wait) = got {
                        crate::wait::end(*wait);
                    }
                    *got = Got::Missing;
                }
            }
            Told::Answer { id, result } => {
                let Some(list) = self
                    .remote
                    .far
                    .lists
                    .iter_mut()
                    .find(|l| l.flight.is_some_and(|(f, _, _)| f == id))
                else {
                    return;
                };
                if let Some((_, _, Some(wait))) = list.flight.take() {
                    crate::wait::end(wait);
                }
                let result = result.map_err(|e| e.message);
                if let Err(e) = &result
                    && list.answer.as_ref().and_then(|a| a.as_ref().err()) != Some(e)
                {
                    self.error = Some(e.clone());
                }
                list.answer = Some(result);
                list.at = Some(now);
                if self.popup.is_some() {
                    self.refresh_popup();
                }
            }
            Told::Plugins { plugins } => {
                self.remote.far.plugins = Some(Arc::new(catalog_of(plugins)));
                self.far_settle();
            }
            Told::Knobs(told) => self.far_knobs_told(told),
        }
    }

    /// What goes to the host this step: the peaks of the clips drawn without them, the lists
    /// asked for, and the plugins until they came.
    pub(crate) fn far_send(&mut self, out: &mut Vec<Frame>, now: Instant) {
        self.far_settle();
        let far = &mut self.remote.far;
        let wanted = std::mem::take(&mut *far.wanted.borrow_mut());
        let mut clips = Vec::new();
        for (clip, file) in wanted {
            let asked = match far.peaks.get(&clip) {
                Some((f, Got::Asked(at, _))) if *f == file => {
                    now.saturating_duration_since(*at) < RETRY
                }
                Some((f, _)) => *f == file,
                None => false,
            };
            if asked {
                continue;
            }
            if far.peaks.len() >= PEAK_CLIPS
                && !far.peaks.contains_key(&clip)
                && let Some(old) = far
                    .peaks
                    .iter()
                    .find(|(_, (_, g))| !matches!(g, Got::Asked(..)))
                    .map(|(k, _)| *k)
            {
                far.peaks.remove(&old);
            }
            let wait = crate::wait::begin(crate::wait::Kind::Reflect, "波形");
            if let Some((_, Got::Asked(_, before))) =
                far.peaks.insert(clip, (file, Got::Asked(now, wait)))
            {
                crate::wait::end(before);
            }
            clips.push(clip.to_string());
        }
        far.peaks_asked += clips.len();
        for chunk in clips.chunks(PEAKS_AT_ONCE) {
            far.out.push(Ask::Peaks {
                clips: chunk.to_vec(),
            });
        }
        if far.plugins.is_none()
            && far
                .plugins_asked
                .is_none_or(|t| now.saturating_duration_since(t) >= RETRY)
        {
            far.plugins_asked = Some(now);
            far.out.push(Ask::Plugins);
        }
        let mut knobs = Vec::new();
        self.far_knobs_send(&mut knobs, now);
        let far = &mut self.remote.far;
        far.out.extend(knobs);
        for ask in far.out.drain(..) {
            out.push(Frame::Op(proto::encode(&ToHost::More(ask))));
        }
    }

    /// While a song of the host is open, the browser and the insert lists show the host's
    /// plugins (none until they came) and no file of this PC; after, this PC's again.
    pub(crate) fn far_settle(&mut self) {
        if self.song.shadow().is_some() {
            let far = &mut self.remote.far;
            let shown = match &far.plugins {
                Some(c) => c.clone(),
                None => far
                    .empty
                    .get_or_insert_with(|| Arc::new(Catalog::default()))
                    .clone(),
            };
            far.applied = true;
            self.browser.far = true;
            // This PC's preset files are not the host's: the browser lists the plugins.
            self.browser.track_library = None;
            if !self
                .mixer
                .catalog
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &shown))
            {
                self.browser.set_plugins(&shown);
                self.mixer.catalog = Some(shown);
            }
        } else if self.remote.far.applied {
            self.remote.far.end();
            self.browser.far = false;
            self.mixer.catalog = None;
            self.use_installed_plugins();
        }
    }
}
