//! Turns the song into what the engine plays: a [`MixSpec`] with a source and inserts on each
//! track, the routing, the strip values and the notes and audio on each track's timeline.
//!
//! External plugins are opened through [`crate::plugins`] in a plugin host process. The built-in instruments and effects are
//! the engine's ([`xirius_engine::stock`], PLG-016), as is the built-in Gain; anything else is
//! left out with a warning in [`Built::warnings`]. An instrument that cannot be opened, or a
//! track with none, is played by the built-in Sampler (the Drum Kit for a drum machine; the
//! placeholder of [`crate::synth`] for a built-in without a processor); such an effect is left
//! out.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use xirius_core::clipfx::{Fade, fade_exponent, pieces};
use xirius_core::id::PluginId;
use xirius_core::model::{
    Clip, ClipBody, CtrlKind, CtrlShape, KeyMode, KeySource, Plugin, PluginKind, Project, Track,
    TrackKind,
};
use xirius_engine::{
    BusSpec, CTRL_AFTERTOUCH, CTRL_PITCH_BEND, EnvPoint, KeyFrom, KeySourceSpec, KeySpec,
    MidiTarget, MixSpec, NoteKind, Output as EOut, ProcessSetup, Processor, Region, RenderMode,
    SendSpec, Shape, TimedNote, Timeline, TrackSlot, TrackSpec,
    builtin::Gain,
    timing::{Timed, Timings},
};

use xirius_core::rack::{Layer, Rack, Source, SplitMode};
use xirius_engine::disk_stream::DiskAudio;
use xirius_engine::multi::{LayerSpec, MAX_LAYERS, MultiProc};
use xirius_engine::split::{BranchSpec, SplitProc};
use xirius_engine::timeline::StreamRegion;
use xirius_params::Kind;
use xirius_plugins::Catalog;

use crate::clap_plugins::is_hosted;
use crate::file_ops::TrackFiles;
use crate::graph::{DISCARD, Graph, Mix, Scope, Select, Structure, db_to_gain, song_end_tick};
use crate::plugins::{Isolation, OpenTime, PluginLoader};
use crate::rack_row::{BranchMix, Slot};
use crate::synth::{Flavor, PlaceholderSynth, Silence};
use crate::tempo::TempoMap;
use crate::wav::WavCache;

pub(crate) fn song_clock(
    p: &Project,
    tempo: TempoMap,
    rate: u32,
) -> xirius_engine::mixer::SongClock {
    let meters = p.time_map();
    Arc::new(move |frame, playing| {
        let tick = tempo.tick_at_f(frame as f64 / f64::from(rate));
        let whole = tick.floor() as i64;
        let meter = meters.meter_at(meters.to_bbt(whole).0);
        xirius_engine::sandbox::BlockTime {
            frame,
            playing: playing.into(),
            quarters: tick / f64::from(tempo.ppq()),
            bpm: tempo.bpm_at(whole),
            numerator: meter.num as i32,
            denominator: meter.den as i32,
            frames: 0,
        }
    })
}

#[test]
fn vst_song_clock_follows_seeks_and_tempo_changes() {
    let mut p = Project::new("clock");
    p.tempo[0].bpm = 90.;
    let mut next = p.tempo[0].clone();
    next.tick = 3 * i64::from(p.ppq);
    next.bpm = 150.;
    p.tempo.push(next);
    p.timesig[0].num = 3;
    let clock = song_clock(&p, TempoMap::from_project(&p), 48000);
    let t = clock(120000, true);
    assert_eq!(
        (t.frame, t.playing, t.bpm, t.numerator),
        (120000, 1, 150., 3)
    );
    assert!((t.quarters - 4.25).abs() < 1e-8);
    let t = clock(24000, false);
    assert_eq!((t.frame, t.playing, t.bpm), (24000, 0, 90.));
    assert!((t.quarters - 0.75).abs() < 1e-8);
}

/// The controller number the engine and VST3 use for a lane.
fn control_number(kind: CtrlKind) -> u8 {
    match kind {
        CtrlKind::Cc(n) => n,
        CtrlKind::Aftertouch => CTRL_AFTERTOUCH,
        CtrlKind::PitchBend => CTRL_PITCH_BEND,
    }
}

/// How often a straight stretch between two points sends a value (ticks).
const LINE_STEP: i64 = 30;

/// The key a MIDI clip's note sounds at with the clip's transpose (UI-311); none when the note
/// would leave the keyboard (0..=127), which is then not played.
pub fn playable(transpose: i8, pitch: u8) -> Option<u8> {
    u8::try_from(i32::from(pitch) + i32::from(transpose))
        .ok()
        .filter(|p| *p <= 127)
}

/// The controller changes of a MIDI clip's lanes on the frame timeline (EDT-004). A value holds
/// from its point until the next, as the lane draws it, so each point is one event; a point at or
/// after the clip's end is not played. A point made a straight line (CTX-034) also sends the
/// values between it and the next point, one every `LINE_STEP` ticks where the value has moved.
/// Where the clip ends, a lane that is not at rest goes back to it, so a bend or a held pedal
/// does not outlast its clip.
fn control_events(
    clip: &Clip,
    tmap: &TempoMap,
    rate: f64,
    points: &mut Vec<TimedNote>,
    resets: &mut Vec<TimedNote>,
) {
    for lane in &clip.controllers {
        let number = control_number(lane.kind);
        let (lo, hi) = lane.kind.range();
        let mut last = None;
        let mut push = |tick: i64, value: i32, last: &mut Option<i32>| {
            points.push(TimedNote {
                frame: tmap.frame_at(clip.start + tick, rate),
                kind: NoteKind::Control { number, value },
            });
            *last = Some(value);
        };
        for (i, p) in lane
            .points
            .iter()
            .enumerate()
            .filter(|(_, p)| p.tick < clip.length)
        {
            let value = p.value.clamp(lo, hi);
            push(p.tick, value, &mut last);
            let Some(next) = lane.points.get(i + 1) else {
                continue;
            };
            if p.shape != CtrlShape::Linear || next.tick <= p.tick {
                continue;
            }
            let (from, to) = (f64::from(value), f64::from(next.value.clamp(lo, hi)));
            let span = (next.tick - p.tick) as f64;
            let mut tick = p.tick + LINE_STEP;
            while tick < next.tick.min(clip.length) {
                let at = from + (to - from) * (tick - p.tick) as f64 / span;
                let between = at.round() as i32;
                if Some(between) != last {
                    push(tick, between, &mut last);
                }
                tick += LINE_STEP;
            }
        }
        if last.is_some_and(|v| v != lane.kind.rest()) {
            resets.push(TimedNote {
                frame: tmap.frame_at(clip.end(), rate),
                kind: NoteKind::Control {
                    number,
                    value: lane.kind.rest(),
                },
            });
        }
    }
}

/// The largest block the engine runs at once.
pub const MAX_BLOCK: usize = 512;

pub fn setup(rate: u32, mode: RenderMode) -> ProcessSetup {
    ProcessSetup {
        sample_rate: f64::from(rate),
        max_block: MAX_BLOCK,
        mode,
    }
}

/// Everything one build produced. `structure` and `mix` are what the spec was made from; the
/// host compares later builds against them to tell a new plan from a few commands.
pub struct Built {
    pub spec: MixSpec,
    pub graph: Graph,
    pub structure: Structure,
    pub mix: Mix,
    pub warnings: Vec<String>,
    /// Failures attributed to identities, never to possibly duplicate names.
    pub failures: Vec<PreparationFailure>,
    /// Frame where the last clip ends.
    pub end_frame: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparationFailure {
    /// `None` means the master or another shared preparation unit.
    pub track: Option<xirius_core::id::TrackId>,
    pub name: String,
    pub reason: String,
    /// What the track was built from.
    pub files: TrackFiles,
}

fn preparation_reason(name: &str, warnings: &[String]) -> String {
    warnings
        .iter()
        .map(|warning| {
            warning
                .strip_prefix(name)
                .unwrap_or(warning)
                .trim_start_matches([' ', ':', '/'])
                .replace("。代わりのインストゥルメントで再生します", "")
                .replace("。スキップします", "")
                .replace("（バイパスして再生します）", "")
        })
        .collect::<Vec<_>>()
        .join("。\n")
}

pub struct Builder {
    strict_preparation: bool,
    unavailable: BTreeMap<xirius_core::id::TrackId, String>,
    /// The tracks something was wrong with when they were last built, and what from.
    tried: BTreeMap<xirius_core::id::TrackId, TrackFiles>,
    retry_keep: BTreeMap<xirius_core::id::TrackId, usize>,
    live_inserts: BTreeMap<xirius_core::id::TrackId, (usize, Vec<PluginId>)>,
    rate: u32,
    dir: Option<PathBuf>,
    cache: WavCache,
    plugins: PluginLoader,
    /// How long each plugin takes to process a block (ENG-008), by plugin id.
    timings: Arc<Timings>,
    /// The plugins the build in progress has put a meter on.
    timed: Vec<u64>,
    /// Clips with a tempo, speed or pitch of their own are rendered in the background and
    /// left silent until ready (the live mix), instead of being rendered on the spot.
    background: bool,
    owner: u64,
    /// The ARA plugins' documents the song's clips play through ([`crate::ara`]).
    ara: crate::ara::Held,
}

/// Inserts in order, each beside the plug-in id its automation is under (ENG-075).
type Placed = Vec<(u64, Box<dyn Processor>)>;

impl Builder {
    /// `dir` is the song folder, which relative audio paths are taken from.
    pub fn new(rate: u32, dir: Option<PathBuf>) -> Builder {
        let mut plugins = PluginLoader::default();
        plugins.set_sample_home(dir.clone(), rate);
        Builder {
            strict_preparation: false,
            unavailable: BTreeMap::new(),
            tried: BTreeMap::new(),
            retry_keep: BTreeMap::new(),
            live_inserts: BTreeMap::new(),
            rate,
            dir,
            cache: WavCache::default(),
            plugins,
            timings: Arc::new(Timings::new()),
            timed: Vec::new(),
            background: false,
            owner: crate::processed::owner(),
            ara: crate::ara::Held::default(),
        }
    }

    pub(crate) fn prepare_strictly(&mut self) {
        self.strict_preparation = true;
    }

    pub fn unavailable(&self) -> &BTreeMap<xirius_core::id::TrackId, String> {
        &self.unavailable
    }

    /// Builds `tracks`, which were left out, again: one that fails is left out as before, and
    /// says so in [`Built::failures`].
    pub(crate) fn try_again(&mut self, tracks: &BTreeSet<xirius_core::id::TrackId>) {
        self.strict_preparation = !tracks.is_empty();
        self.unavailable.retain(|id, _| !tracks.contains(id));
    }

    pub(crate) fn tried(&self) -> &BTreeMap<xirius_core::id::TrackId, TrackFiles> {
        &self.tried
    }

    pub(crate) fn set_tried(&mut self, tried: BTreeMap<xirius_core::id::TrackId, TrackFiles>) {
        self.tried = tried;
    }

    fn note_tried(&mut self, id: xirius_core::id::TrackId, files: &TrackFiles, wrong: bool) {
        if wrong {
            self.tried.insert(id, files.clone());
        } else {
            self.tried.remove(&id);
        }
    }

    /// [`Builder::timeline`] for a track that plays, keeping what it was built from when
    /// something is wrong with it.
    pub(crate) fn live_timeline(
        &mut self,
        p: &Project,
        t: &Track,
        tmap: &TempoMap,
        warnings: &mut Vec<String>,
    ) -> Timeline {
        if self.unavailable.contains_key(&t.id) {
            return Timeline::default();
        }
        let files = TrackFiles::of(t, self.dir.as_deref());
        let before = warnings.len();
        let timeline = self.timeline(p, t, tmap, warnings);
        self.note_tried(t.id, &files, warnings.len() > before);
        timeline
    }

    /// Reuse complete independent tracks in the unpublished candidate. Keyed
    /// chains and buses/master depend on the graph being rebuilt and are retried.
    pub(crate) fn retry_materials(&mut self, p: &Project) -> BTreeSet<xirius_core::id::PluginId> {
        let graph = Graph::of(p);
        let mut plugins = BTreeSet::new();
        self.retry_keep = graph
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let t = &p.tracks[id];
                if self.unavailable.contains_key(id)
                    || t.inserts.iter().any(|x| x.sidechain.is_some())
                {
                    return None;
                }
                plugins.extend(t.inserts.iter().map(|x| x.id));
                Some((*id, index))
            })
            .collect();
        self.unavailable.clear();
        plugins
    }

    /// The meters of the plugins the last build made: read by anyone, written by the audio thread.
    pub fn timings(&self) -> Arc<Timings> {
        self.timings.clone()
    }

    /// Keeps how long each plugin of the last build took to open in [`Builder::timings`] and
    /// writes it to the log (ENG-064). Called once the mix is prepared, when the plugins in
    /// host processes have answered.
    pub fn note_open_times(&self) -> Vec<OpenTime> {
        let times = self.plugins.open_times();
        for t in &times {
            self.timings.set_opened(t.plugin.0, t.took);
            xirius_engine::crash::note(&format!(
                "plugin_opened owner={} name={} ms={:.1} process={}",
                t.owner,
                t.name,
                t.took.as_secs_f64() * 1000.0,
                if t.apart { "host" } else { "here" }
            ));
        }
        times
    }

    /// `p`, timed under the plugin's id.
    fn timed(&mut self, id: u64, p: Box<dyn Processor>) -> Box<dyn Processor> {
        self.timed.push(id);
        Box::new(Timed::new(p, self.timings.meter(id)))
    }

    /// Renders clips' tempo, speed and pitch on a worker; they play silent until ready
    /// ([`crate::processed`]). Off by default, as an export waits for them.
    pub fn set_background(&mut self, on: bool) {
        self.background = on;
        self.plugins.set_setup(setup(
            self.rate,
            if on {
                RenderMode::Realtime
            } else {
                RenderMode::Offline
            },
        ));
    }

    /// Who this builder's renders belong to ([`crate::processed::sweep`]).
    pub fn owner(&self) -> u64 {
        self.owner
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn set_dir(&mut self, dir: Option<PathBuf>) {
        self.ara.relocate(self.dir.as_deref(), dir.as_deref());
        self.plugins.set_sample_home(dir.clone(), self.rate);
        self.dir = dir;
    }

    /// The catalogue VST3 plugins are looked up in (the standard cache when `None`).
    pub fn set_catalog(&mut self, catalog: Option<Arc<Catalog>>) {
        self.plugins.set_catalog(catalog);
    }

    /// Where VST3 plugins run from the next build on.
    pub fn set_isolation(&mut self, isolation: Isolation) {
        self.plugins.set_isolation(isolation);
    }

    pub fn plugins(&self) -> &PluginLoader {
        &self.plugins
    }

    /// The player's: the ARA documents follow the song, and nothing waits for their analysis
    /// (PLG-047). Otherwise the build waits for it (ENG-025).
    pub fn set_ara_live(&mut self, live: bool) {
        self.ara.set_live(live);
    }

    pub fn ara(&self) -> &crate::ara::Held {
        &self.ara
    }

    pub fn ara_mut(&mut self) -> &mut crate::ara::Held {
        &mut self.ara
    }

    /// Hands the ARA plugins the song's clips of them ([`crate::ara::Held::sync`]).
    pub fn sync_ara(&mut self, p: &Project, tmap: &TempoMap, warnings: &mut Vec<String>) {
        if p.ara.clips.is_empty() && self.ara.is_empty() {
            return;
        }
        let Builder {
            ara,
            plugins,
            dir,
            rate,
            ..
        } = self;
        ara.sync(
            p,
            tmap,
            *rate,
            dir.as_deref(),
            &mut || plugins.shared_catalog(),
            warnings,
        );
    }

    pub fn plugins_mut(&mut self) -> &mut PluginLoader {
        &mut self.plugins
    }

    pub fn build(&mut self, p: &Project, select: Select) -> Built {
        self.build_observed(p, select, |_, _| {})
    }

    /// Preparation workers report before and after each complete material unit.
    pub fn build_observed(
        &mut self,
        p: &Project,
        select: Select,
        mut track: impl FnMut(xirius_core::id::TrackId, bool),
    ) -> Built {
        let graph = Graph::of(p);
        let scope = Scope::new(p, select);
        let structure = Structure::of(p, &graph, &scope);
        let mix = Mix::of(p, &graph, &scope);
        let tmap = TempoMap::from_project(p);
        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        self.plugins.begin_build();
        self.timed.clear();
        self.plugins.set_tempo(tmap.bpm_at(0));
        let kept = std::mem::take(&mut self.retry_keep);
        let mut live_inserts = std::mem::take(&mut self.live_inserts);
        // A kept processor remembers its source's old graph index. Rebuild the small set of
        // tracks in a note-routed song so a reorder cannot leave that index pointing elsewhere.
        let kept = if p
            .tracks
            .values()
            .any(|t| t.inserts.iter().any(|x| x.note_source.is_some()))
        {
            BTreeMap::new()
        } else {
            kept
        };

        let mut tracks = Vec::with_capacity(graph.tracks.len());
        for (i, id) in graph.tracks.iter().enumerate() {
            let t = &p.tracks[id];
            if let Some(index) = kept.get(id) {
                self.plugins.keep_built(t.inserts.iter().map(|x| x.id));
                self.plugins.keep_pressed_track(t.id);
                self.timed.extend(t.inserts.iter().map(|x| x.id.0));
                tracks.push(TrackSlot::Keep(*index));
                track(t.id, true);
                continue;
            }
            let warning_start = warnings.len();
            let unavailable = self.unavailable.contains_key(id);
            // As they are before any of them is read: one that comes meanwhile is a change.
            let files = TrackFiles::of(t, self.dir.as_deref());
            track(t.id, false);
            let (shape, strip) = (&structure.tracks[i], &mix.tracks[i]);
            let included = scope.includes(*id);
            // A track that plays to a MIDI port makes no sound of its own.
            let source: Box<dyn Processor> = if !unavailable && included && shape.midi.is_none() {
                self.source_for(
                    t,
                    shape.rack.as_ref(),
                    &graph,
                    &scope,
                    &mix.branches,
                    &mut warnings,
                )
            } else {
                Box::new(Silence)
            };
            let mut spec = TrackSpec::new(t.name.clone(), source);
            if included && !unavailable && t.frozen.is_none() {
                spec.pad_outputs = shape
                    .inserts
                    .iter()
                    .filter(|plugin| {
                        plugin.runs() && plugin.builtin().is_some_and(|def| def.uid == "drum-kit")
                    })
                    .flat_map(|plugin| {
                        plugin.pad_outputs.iter().filter_map(|(&pad, &bus)| {
                            let destination = if scope.includes(bus) {
                                graph.bus_index(bus)
                            } else if scope.is_stem() {
                                Some(graph.buses.len())
                            } else {
                                None
                            }?;
                            Some((plugin.id.0, pad, destination))
                        })
                    })
                    .collect();
            }
            spec.live = crate::automation::realtime(t);
            if let Some((from, ids)) = live_inserts.remove(id) {
                self.plugins.keep_built(ids);
                spec.keep_inserts_from = Some(from);
            } else if !unavailable {
                // A layer's plug-ins play inside the multi-instrument (ENG-075).
                let layered = shape
                    .rack
                    .as_ref()
                    .map(crate::rack_row::layered)
                    .unwrap_or_default();
                let row: Vec<Plugin> = shape
                    .inserts
                    .iter()
                    .filter(|x| !layered.contains(&x.id.0))
                    .cloned()
                    .collect();
                let (inserts, keys) =
                    self.inserts_for(&t.name, &row, &graph, &scope, &mut warnings);
                (spec.inserts, spec.keys) = self.arrange(
                    &t.name,
                    shape.rack.as_ref(),
                    inserts,
                    keys,
                    &mix.branches,
                    &mut warnings,
                );
            }
            spec.gain = strip.gain;
            spec.pan = strip.pan;
            spec.mute = strip.mute;
            spec.pad_mute = Some(strip.pad_mute);
            spec.sends = sends_for(&shape.sends, &strip.sends);
            spec.output = shape.output;
            spec.midi = shape.midi.as_ref().map(|m| {
                Box::new(MidiTarget {
                    port: m.port.clone(),
                    channel: m.channel.clamp(1, 16) - 1,
                })
            });
            if scope.includes_notes(*id) && !unavailable {
                spec.timeline = self.timeline(p, t, &tmap, &mut warnings);
                if t.kind == TrackKind::Instrument && t.frozen.is_some() {
                    // Freeze replaces the sound with a WAV, but a receiving effect still
                    // follows the original MIDI clips. Keep these notes away from the
                    // frozen track's source processor.
                    let mut original = t.as_ref().clone();
                    original.frozen = None;
                    spec.note_timeline = Some(self.timeline(p, &original, &tmap, &mut warnings));
                }
            }
            if self.strict_preparation && !unavailable {
                warnings
                    .extend(self.plugins.opening_warnings_for(
                        t.inserts.iter().chain(&shape.inserts).map(|x| x.id),
                    ));
                if warnings.len() > warning_start {
                    let reason = preparation_reason(&t.name, &warnings[warning_start..]);
                    self.unavailable.insert(*id, reason.clone());
                    failures.push(PreparationFailure {
                        track: Some(*id),
                        name: t.name.clone(),
                        reason,
                        files: files.clone(),
                    });
                }
            }
            if !unavailable {
                self.note_tried(*id, &files, warnings.len() > warning_start);
            }
            if self.unavailable.contains_key(id) {
                spec.unavailable = true;
                spec.source = Box::new(Silence);
                spec.inserts.clear();
                spec.keep_inserts_from = None;
                spec.keys.clear();
                spec.timeline = Timeline::default();
                spec.midi = None;
                spec.prefetch = false;
            }
            tracks.push(TrackSlot::New(spec));
            track(t.id, true);
        }

        let mut buses = Vec::with_capacity(structure.buses.len());
        for (shape, strip) in structure.buses.iter().zip(&mix.buses) {
            let warning_start = warnings.len();
            let unavailable = self.unavailable.contains_key(&shape.id);
            track(shape.id, false);
            let name = if shape.id == DISCARD {
                "discard".to_string()
            } else {
                p.tracks[&shape.id].name.clone()
            };
            let mut spec = BusSpec::new(name.clone());
            if !unavailable {
                let (inserts, keys) =
                    self.inserts_for(&name, &shape.inserts, &graph, &scope, &mut warnings);
                (spec.inserts, spec.keys) = self.arrange(
                    &name,
                    shape.rack.as_ref(),
                    inserts,
                    keys,
                    &mix.branches,
                    &mut warnings,
                );
            }
            spec.gain = strip.gain;
            spec.pan = strip.pan;
            spec.mute = strip.mute;
            spec.output = shape.output;
            spec.sends = sends_for(&shape.sends, &strip.sends);
            if self.strict_preparation && !unavailable {
                warnings.extend(
                    self.plugins
                        .opening_warnings_for(shape.inserts.iter().map(|x| x.id)),
                );
                if warnings.len() > warning_start {
                    let reason = preparation_reason(&name, &warnings[warning_start..]);
                    self.unavailable.insert(shape.id, reason.clone());
                    failures.push(PreparationFailure {
                        track: Some(shape.id),
                        name: name.clone(),
                        reason,
                        files: TrackFiles::default(),
                    });
                }
            }
            if self.unavailable.contains_key(&shape.id) {
                spec.unavailable = true;
                spec.inserts.clear();
                spec.keys.clear();
            }
            buses.push(spec);
            track(shape.id, true);
        }

        let warning_start = warnings.len();
        let (master_inserts, master_keys) = self.inserts_for(
            "master",
            &structure.master_inserts,
            &graph,
            &scope,
            &mut warnings,
        );
        let (master_inserts, master_keys) = self.arrange(
            "master",
            structure.master_rack.as_ref(),
            master_inserts,
            master_keys,
            &mix.branches,
            &mut warnings,
        );
        if self.strict_preparation {
            warnings.extend(
                self.plugins
                    .opening_warnings_for(structure.master_inserts.iter().map(|x| x.id)),
            );
            if warnings.len() > warning_start {
                failures.push(PreparationFailure {
                    track: None,
                    name: "マスター".into(),
                    reason: preparation_reason("master", &warnings[warning_start..]),
                    files: TrackFiles::default(),
                });
            }
        }
        self.plugins.end_build();
        // A whole-song build keeps the meters of the plugins it used; a partial one (a track
        // rendered alone) leaves the song's meters as they are.
        if matches!(select, Select::All) {
            let used = std::mem::take(&mut self.timed);
            self.timings.retain(|id| used.contains(&id));
        }
        Built {
            spec: MixSpec {
                clock: Some(song_clock(p, tmap.clone(), self.rate)),
                tracks,
                buses,
                master_inserts,
                master_gain: mix.master_gain,
                master_keys,
            },
            end_frame: tmap.frame_at(song_end_tick(p), f64::from(self.rate)),
            graph,
            structure,
            mix,
            warnings,
            failures,
        }
    }

    pub(crate) fn live_copy(&self) -> Result<impl FnOnce() -> Builder + Send + 'static, String> {
        let material = self.material_copy();
        let plugins = self.plugins.live_copy()?;
        let timings = self.timings.clone();
        Ok(move || {
            let mut builder = material();
            builder.plugins = plugins();
            builder.timings = timings;
            builder
        })
    }

    pub(crate) fn keep_live_tracks(
        &mut self,
        tracks: BTreeMap<xirius_core::id::TrackId, usize>,
        inserts: BTreeMap<xirius_core::id::TrackId, (usize, Vec<PluginId>)>,
    ) {
        self.retry_keep = tracks;
        self.live_inserts = inserts;
    }

    /// Copy material cache handles, never SDK instances or controller ownership.
    pub(crate) fn material_copy(&self) -> impl FnOnce() -> Builder + Send + 'static {
        let (rate, dir, cache, unavailable, tried, owner, ara) = (
            self.rate,
            self.dir.clone(),
            self.cache.clone(),
            self.unavailable.clone(),
            self.tried.clone(),
            self.owner,
            self.ara.clone(),
        );
        move || {
            let mut builder = Builder::new(rate, dir);
            builder.cache = cache;
            builder.unavailable = unavailable;
            builder.tried = tried;
            builder.owner = owner;
            builder.ara = ara;
            builder
        }
    }

    /// The notes and audio of a track on the frame timeline (ENG-030).
    ///
    /// A note is a pair of events at the frames its start and end fall on in the tempo map, so a
    /// tempo change inside a note changes its length in frames. A note stops where its clip does.
    /// A note that starts at or after the clip's end is not played, and a note is at least one
    /// frame long.
    pub fn timeline(
        &mut self,
        p: &Project,
        t: &Track,
        tmap: &TempoMap,
        warnings: &mut Vec<String>,
    ) -> Timeline {
        if self.unavailable.contains_key(&t.id) {
            return Timeline::default();
        }
        let rate = f64::from(self.rate);
        if let Some(f) = &t.frozen {
            return self.frozen(t, f, tmap, warnings);
        }
        if t.kind == TrackKind::Audio && t.clips.iter().any(|c| p.ara.clips.contains_key(&c.id)) {
            self.sync_ara(p, tmap, warnings);
        }
        let mut notes = Vec::new();
        // Controllers go back to rest where their clip ends. They are added before the points so
        // that, at the frame where one clip ends and the next starts, the next clip's points win.
        let mut resets = Vec::new();
        let mut regions = Vec::new();
        let mut streams = Vec::new();
        for clip in t.clips.iter().filter(|c| !c.muted) {
            // The content's stretches: all of it, or up to a loop's end and then the loop again
            // until the clip ends (EDT-041).
            let looped = p.clip_loop(clip.id);
            let parts = pieces(looped, clip.length);
            match &clip.body {
                ClipBody::Midi {
                    notes: src,
                    transpose,
                } if t.kind == TrackKind::Instrument => {
                    for (n, at, from, len) in parts.iter().flat_map(|&(at, from, len)| {
                        src.iter()
                            .filter(move |n| {
                                !n.muted && n.start < from + len && (at == 0 || n.start >= from)
                            })
                            .map(move |n| (n, at, from, len))
                    }) {
                        // The clip's transpose and the track's are added when the notes play; a
                        // note that would leave the keyboard is not played (as Studio Pro's
                        // event and track transpose, UI-311/UI-312). The track's velocity is
                        // applied to the note's (UI-312).
                        let Some(pitch) = playable(transpose.saturating_add(t.transpose), n.pitch)
                        else {
                            continue;
                        };
                        let on_tick = clip.start + at + n.start - from;
                        let off_tick = (on_tick + n.length).min(clip.start + at + len);
                        let on = tmap.frame_at(on_tick, rate);
                        let off = tmap.frame_at(off_tick, rate).max(on + 1);
                        notes.push(TimedNote {
                            frame: on,
                            kind: NoteKind::On {
                                pitch,
                                velocity: f32::from(xirius_core::model::track_velocity(
                                    n.velocity, t.velocity,
                                )) / 127.0,
                            },
                        });
                        notes.push(TimedNote {
                            frame: off,
                            kind: NoteKind::Off { pitch },
                        });
                    }
                    control_events(clip, tmap, rate, &mut notes, &mut resets);
                }
                ClipBody::Audio {
                    file,
                    offset,
                    gain_db,
                    process,
                } if t.kind == TrackKind::Audio => {
                    let path = self.resolve(file);
                    let regions_of = |data: Arc<_>| {
                        let whole = shape_of(p, t, clip, tmap, rate);
                        let first = tmap.frame_at(clip.start, rate);
                        let last = parts.len() - 1;
                        parts
                            .iter()
                            .enumerate()
                            .map(|(i, &(at, from, len))| {
                                let start = tmap.frame_at(clip.start + at, rate);
                                let end = tmap.frame_at(clip.start + at + len, rate);
                                let skip = tmap.seconds_at(clip.start + offset + from)
                                    - tmap.seconds_at(clip.start);
                                let len = end.saturating_sub(start);
                                Region {
                                    start,
                                    len,
                                    offset: (skip * rate).round().max(0.0) as u64,
                                    gain: db_to_gain(*gain_db),
                                    data: Arc::clone(&data),
                                    shape: if last == 0 {
                                        whole.clone()
                                    } else {
                                        piece_shape(&whole, start - first, len, i == 0, i == last)
                                    },
                                }
                            })
                            .collect::<Vec<_>>()
                    };
                    // Through its ARA plugin once rendered for the clip as it is; until then, and
                    // when the plugin is missing or crashed, the file (PLG-036, PLG-058).
                    if process.is_plain()
                        && let Some(data) = self.ara.sound(p, clip, *offset, tmap, self.rate)
                    {
                        let start = tmap.frame_at(clip.start, rate);
                        let end = tmap.frame_at(clip.end(), rate);
                        regions.push(Region {
                            start,
                            len: end.saturating_sub(start),
                            offset: 0,
                            gain: db_to_gain(*gain_db),
                            data,
                            shape: shape_of(p, t, clip, tmap, rate),
                        });
                        continue;
                    }
                    let bpm = tmap.bpm_at(clip.start);
                    if let Some(key) = crate::processed::Key::of(&path, self.rate, process, bpm) {
                        let (cache, at) = (&mut self.cache, self.rate);
                        match crate::processed::get(&key, self.owner, !self.background, || {
                            cache.load(&path, at)
                        }) {
                            crate::processed::State::Ready(data) => {
                                regions.extend(regions_of(data))
                            }
                            // Silent until it is ready.
                            crate::processed::State::Working(_) => {}
                            crate::processed::State::Failed(e) => {
                                warnings.push(format!("{} / {}: {e}", t.name, clip.name));
                            }
                        }
                        continue;
                    }
                    // Native-rate, large WAVs stay on disk. Other formats and rate conversion
                    // still use the decoder, so streaming never changes conversion quality.
                    // A looped clip reads its file in several places, so it is loaded whole.
                    if looped.is_none()
                        && std::fs::metadata(&path).is_ok_and(|m| m.len() >= 16 * 1024 * 1024)
                    {
                        match DiskAudio::open(&path, self.rate) {
                            Ok(Some(data)) => {
                                let start = tmap.frame_at(clip.start, rate);
                                let end = tmap.frame_at(clip.end(), rate);
                                let offset = ((tmap.seconds_at(clip.start + offset)
                                    - tmap.seconds_at(clip.start))
                                    * rate)
                                    .round()
                                    .max(0.0) as u64;
                                #[cfg(feature = "test-io")]
                                if let Err(error) =
                                    xirius_core::io_test::before("prepare_prime", &path)
                                {
                                    warnings.push(format!("{}: {error}", t.name));
                                    continue;
                                }
                                data.prime(offset);
                                if data.failed() || data.missed_frames() > 0 {
                                    warnings.push(format!(
                                        "{} / {}: 音声ファイルを読み込めません",
                                        t.name, clip.name
                                    ));
                                    continue;
                                }
                                streams.push((
                                    regions.len(),
                                    StreamRegion {
                                        start,
                                        len: end.saturating_sub(start),
                                        offset,
                                        gain: db_to_gain(*gain_db),
                                        data,
                                        shape: shape_of(p, t, clip, tmap, rate),
                                    },
                                ));
                                continue;
                            }
                            Err(e) => {
                                warnings.push(format!("{} / {}: {e}", t.name, clip.name));
                                continue;
                            }
                            Ok(None) => {}
                        }
                    }
                    match self.cache.load(&path, self.rate) {
                        Ok(data) => regions.extend(regions_of(data)),
                        Err(e) => warnings.push(format!("{} / {}: {e}", t.name, clip.name)),
                    }
                }
                _ => {}
            }
        }
        resets.append(&mut notes);
        let mut timeline = Timeline::new(resets, regions);
        for (before, region) in streams {
            timeline.push_stream_at(before, region);
        }
        timeline
    }

    /// What a frozen track plays: its file from `f.start`, whole.
    fn frozen(
        &mut self,
        t: &Track,
        f: &xirius_core::model::Frozen,
        tmap: &TempoMap,
        warnings: &mut Vec<String>,
    ) -> Timeline {
        let path = self.resolve(&f.file);
        let mut regions = Vec::new();
        match self.cache.load(&path, self.rate) {
            Ok(data) => regions.push(Region {
                start: tmap.frame_at(f.start, f64::from(self.rate)),
                len: data.frames() as u64,
                offset: 0,
                gain: 1.0,
                data,
                shape: Shape::default(),
            }),
            Err(e) => warnings.push(format!("{}: {e}", t.name)),
        }
        Timeline::new(Vec::new(), regions)
    }

    /// A track's sound source: its instrument, or the multi-instrument its rack holds.
    fn source_for(
        &mut self,
        t: &Track,
        rack: Option<&Rack>,
        g: &Graph,
        scope: &Scope,
        values: &[BranchMix],
        warnings: &mut Vec<String>,
    ) -> Box<dyn Processor> {
        if t.kind != TrackKind::Instrument || t.frozen.is_some() {
            return Box::new(Silence);
        }
        if let Some(Source::Multi { id, layers }) = rack.and_then(|r| r.source.as_ref()) {
            return self.multi_for(t, id.0, layers, g, scope, values, warnings);
        }
        let inst = t.inserts.iter().find(|x| x.kind == PluginKind::Instrument);
        self.played(t, inst, warnings)
    }

    /// An instrument as it plays: timed under its plug-in's id when it runs.
    fn played(
        &mut self,
        t: &Track,
        inst: Option<&Plugin>,
        warnings: &mut Vec<String>,
    ) -> Box<dyn Processor> {
        let source = self.instrument_for(t, inst, warnings);
        match inst {
            Some(x) if x.runs() || (is_hosted(x) && !x.deactivated) => {
                let instrument =
                    xirius_engine::performance::Instrument::new(x.id.0, self.timed(x.id.0, source));
                let instrument = if x.builtin().is_none() {
                    instrument.with_native_pedal()
                } else {
                    instrument
                };
                self.plugins.register_pressed(x.id, &instrument.pressed);
                Box::new(instrument)
            }
            None => Box::new(xirius_engine::performance::Instrument::new(0, source)),
            _ => source,
        }
    }

    /// A multi-instrument (ENG-075): each layer's instrument and its own chain arranged by the
    /// layer's fx tree, with the layer's ranges and transpose, and its gain, pan and mute from
    /// `values`. A plug-in in a layer hears no sidechain key yet: its key is left out with a
    /// warning.
    #[allow(clippy::too_many_arguments)]
    fn multi_for(
        &mut self,
        t: &Track,
        node: u64,
        layers: &[Layer],
        g: &Graph,
        scope: &Scope,
        values: &[BranchMix],
        warnings: &mut Vec<String>,
    ) -> Box<dyn Processor> {
        let mut specs = Vec::with_capacity(layers.len().min(MAX_LAYERS));
        for l in layers.iter().take(MAX_LAYERS) {
            let inst = t.inserts.iter().find(|x| x.id == l.instrument);
            let instrument = self.played(t, inst, warnings);
            let mut ids = HashSet::new();
            crate::rack_row::fx_ids(&l.fx, &mut ids);
            let plugins: Vec<Plugin> = t
                .inserts
                .iter()
                .filter(|x| ids.contains(&x.id.0))
                .cloned()
                .collect();
            let (row, keys) = self.inserts_for(&t.name, &plugins, g, scope, warnings);
            let chain = Rack {
                source: None,
                fx: l.fx.clone(),
            };
            let (inserts, keys) =
                self.arrange_ids(&t.name, Some(&chain), row, keys, values, warnings);
            if !keys.is_empty() {
                warnings.push(format!(
                    "{}: レイヤー「{}」の中のサイドチェーンのキーはまだ届きません",
                    t.name, l.name
                ));
            }
            let mut spec = LayerSpec::new(l.id.0, instrument, inserts);
            spec.keys = l.keys;
            spec.velocity = l.velocity;
            spec.transpose = l.transpose;
            if let Some(v) = values.iter().find(|v| v.node == l.id.0) {
                spec.gain = v.gain;
                spec.pan = v.pan;
                spec.mute = v.mute;
            }
            specs.push(spec);
        }
        let multi = MultiProc::new(node, specs);
        self.plugins.register_multi_pressed(t.id, &multi.pressed);
        Box::new(multi)
    }

    fn instrument_for(
        &mut self,
        t: &Track,
        inst: Option<&Plugin>,
        warnings: &mut Vec<String>,
    ) -> Box<dyn Processor> {
        match inst {
            Some(x) if !x.runs() && (!is_hosted(x) || x.deactivated) => Box::new(Silence),
            Some(x) if is_hosted(x) => match self.plugins.instantiate(&t.name, x) {
                Ok((p, w)) => {
                    warnings.extend(w.into_iter().map(|w| format!("{}: {w}", t.name)));
                    p
                }
                Err(e) => {
                    warnings.push(format!(
                        "{}: {e}。代わりのインストゥルメントで再生します",
                        t.name
                    ));
                    stand_in(flavor_of(x))
                }
            },
            Some(x) if x.builtin().is_some_and(|d| d.kind == Kind::Instrument) => {
                match self.plugins.stock(x) {
                    Some((p, w)) => {
                        warnings.extend(w.into_iter().map(|w| format!("{}: {w}", t.name)));
                        p
                    }
                    None => Box::new(PlaceholderSynth::new(flavor_of(x))),
                }
            }
            Some(x) => {
                warnings.push(format!(
                    "{}: {}（{} {}）はまだ読み込めないため、代わりのインストゥルメントで再生します",
                    t.name, x.name, x.format, x.uid
                ));
                stand_in(flavor_of(x))
            }
            None => Box::new(Silence),
        }
    }

    /// The effects of an insert row: the built-in Gain and VST3 plugins; and
    /// the sidechain keys they take, against the built insert order — plugins
    /// that cannot be built are skipped, so a key's `insert` is not the
    /// position in the project's row (ENG-078).
    fn inserts_for(
        &mut self,
        owner: &str,
        plugins: &[Plugin],
        g: &Graph,
        scope: &Scope,
        warnings: &mut Vec<String>,
    ) -> (Vec<Box<dyn Processor>>, Vec<KeySpec>) {
        let mut out: Vec<Box<dyn Processor>> = Vec::new();
        let mut keys = Vec::new();
        let mut keyed = |x: &Plugin, p: Box<dyn Processor>| {
            if let Some(k) = key_spec(g, scope, x, out.len()) {
                keys.push(k);
            }
            let p = if let Some(from) = x
                .note_source
                .filter(|s| s.on && x.takes_notes())
                .and_then(|s| g.track_index(s.track))
            {
                Box::new(xirius_engine::note_input::NoteInput::new(p, from)) as Box<dyn Processor>
            } else {
                p
            };
            out.push(p);
        };
        for x in plugins.iter().filter(|x| {
            x.kind == PluginKind::Effect && (x.runs() || (is_hosted(x) && !x.deactivated))
        }) {
            if x.format == "builtin" && x.uid.eq_ignore_ascii_case("gain") {
                let db = x.params.get("gain_db").copied().unwrap_or(0.0);
                keyed(x, self.timed(x.id.0, Box::new(Gain::new(db_to_gain(db)))));
            } else if let Some(def) = x.builtin() {
                if def.kind == Kind::Instrument {
                    warnings.push(format!(
                        "{owner}: {} はインストゥルメントのため、エフェクトの列ではスキップします",
                        x.name
                    ));
                    continue;
                }
                match self.plugins.stock(x) {
                    Some((p, w)) => {
                        warnings.extend(w.into_iter().map(|w| format!("{owner}: {w}")));
                        keyed(x, self.timed(x.id.0, p));
                    }
                    None => warnings.push(format!(
                        "{owner}: {} はまだ用意していないため、スキップします",
                        x.name
                    )),
                }
            } else if is_hosted(x) {
                match self.plugins.instantiate(owner, x) {
                    Ok((p, w)) => {
                        warnings.extend(w.into_iter().map(|w| format!("{owner}: {w}")));
                        keyed(x, self.timed(x.id.0, p));
                    }
                    Err(e) => warnings.push(format!("{owner}: {e}。スキップします")),
                }
            } else {
                warnings.push(format!(
                    "{owner}: {}（{} {}）はまだ読み込めないため、スキップします",
                    x.name, x.format, x.uid
                ));
            }
        }
        (out, keys)
    }

    /// An insert row arranged by its channel's rack (ENG-074): the splitters become
    /// [`SplitProc`]s holding their branches' plug-ins, with the branches' values from `values`.
    /// Without a rack the row and its keys are returned as they are, so a song with no splitter
    /// plays exactly as before. The channel and frequency modes split nothing yet (ENG-076):
    /// every branch gets the whole signal.
    ///
    /// A key (ENG-078) follows its plug-in to the plug-in's place in the arranged row; a
    /// plug-in inside a branch hears it through the splitter's place (ENG-079).
    #[allow(clippy::too_many_arguments)]
    fn arrange(
        &self,
        owner: &str,
        rack: Option<&Rack>,
        row: Vec<Box<dyn Processor>>,
        keys: Vec<KeySpec>,
        values: &[BranchMix],
        warnings: &mut Vec<String>,
    ) -> (Vec<Box<dyn Processor>>, Vec<KeySpec>) {
        let Some(rack) = rack else {
            return (row, keys);
        };
        let (out, keys) = self.arrange_ids(owner, Some(rack), row, keys, values, warnings);
        (out.into_iter().map(|(_, p)| p).collect(), keys)
    }

    /// [`Builder::arrange`] with each insert's automation id beside it.
    #[allow(clippy::too_many_arguments)]
    fn arrange_ids(
        &self,
        owner: &str,
        rack: Option<&Rack>,
        row: Vec<Box<dyn Processor>>,
        keys: Vec<KeySpec>,
        values: &[BranchMix],
        warnings: &mut Vec<String>,
    ) -> (Placed, Vec<KeySpec>) {
        // Each insert `inserts_for` built went through `timed`, which noted its plug-in's id, so
        // the row's ids are the last ones noted.
        let ids = self.timed[self.timed.len() - row.len()..].to_vec();
        let Some(rack) = rack else {
            return (ids.into_iter().zip(row).collect(), keys);
        };
        let slots = crate::rack_row::layout(rack, &ids);
        let mut built: HashMap<u64, Box<dyn Processor>> = ids.into_iter().zip(row).collect();
        let values: HashMap<u64, &BranchMix> = values.iter().map(|b| (b.node, b)).collect();
        let mut whole = false;
        let out: Placed = slots
            .into_iter()
            .filter_map(|s| fill(s, &mut built, &values, &mut whole))
            .collect();
        if whole {
            warnings.push(format!(
                "{owner}: チャンネル・周波数のスプリッターはまだ音を分けないため、どの分岐にも同じ音を送ります"
            ));
        }
        // A plug-in in a branch hears its key through the splitter that holds it (ENG-079).
        let mut keys: Vec<KeySpec> = keys
            .into_iter()
            .filter_map(|mut k| {
                k.insert = out.iter().position(|(id, p)| {
                    *id == k.plugin || p.split().is_some_and(|s| s.offset_of(k.plugin).is_some())
                })?;
                Some(k)
            })
            .collect();
        keys.sort_by_key(|k| k.insert);
        (out, keys)
    }

    fn resolve(&self, file: &str) -> PathBuf {
        let path = Path::new(file);
        match (&self.dir, path.is_absolute()) {
            (Some(dir), false) => dir.join(path),
            _ => path.to_path_buf(),
        }
    }
}

/// A plug-in's key as the engine takes it (MIX-047's `KeySource`s resolved to
/// node indices). `insert` is the index in the built insert row. `None` when
/// no source survives scope and indexing.
fn key_spec(g: &Graph, scope: &Scope, x: &Plugin, insert: usize) -> Option<KeySpec> {
    let sc = x.sidechain.as_ref()?;
    let sources: Vec<KeySourceSpec> = sc
        .sources
        .iter()
        .filter_map(|s| key_source(g, scope, s))
        .collect();
    if sources.is_empty() {
        return None;
    }
    Some(KeySpec {
        insert,
        plugin: x.id.0,
        on: sc.on,
        sources,
    })
}

fn key_source(g: &Graph, scope: &Scope, s: &KeySource) -> Option<KeySourceSpec> {
    if !scope.includes(s.track) {
        return None;
    }
    let from = g
        .track_index(s.track)
        .map(KeyFrom::Track)
        .or_else(|| g.bus_index(s.track).map(KeyFrom::Bus))?;
    let (pre, level) = match s.mode {
        KeyMode::Send { pre, level_db, .. } => (pre, db_to_gain(level_db)),
        KeyMode::Output => (false, 1.0),
    };
    Some(KeySourceSpec {
        id: s.id.0,
        from,
        pre,
        level,
    })
}

/// One slot of a rack's row as a processor with the id its automation goes by: a built plug-in
/// (taken from `built`) or a splitter. `whole` is set by a splitter that does not split yet.
fn fill(
    slot: Slot,
    built: &mut HashMap<u64, Box<dyn Processor>>,
    values: &HashMap<u64, &BranchMix>,
    whole: &mut bool,
) -> Option<(u64, Box<dyn Processor>)> {
    match slot {
        Slot::Plugin(id) => built.remove(&id).map(|p| (id, p)),
        Slot::Split {
            node,
            mode,
            branches,
        } => {
            *whole |= mode != SplitMode::Normal;
            let specs = branches
                .into_iter()
                .map(|(b, chain)| {
                    let inserts = chain
                        .into_iter()
                        .filter_map(|s| fill(s, built, values, whole))
                        .collect();
                    let mut spec = BranchSpec::new(b, inserts);
                    if let Some(v) = values.get(&b) {
                        spec.gain = v.gain;
                        spec.pan = v.pan;
                        spec.mute = v.mute;
                    }
                    spec
                })
                .collect();
            Some((node, Box::new(SplitProc::new(node, specs))))
        }
    }
}

fn sends_for(shape: &[(usize, bool)], levels: &[f32]) -> Vec<SendSpec> {
    shape
        .iter()
        .zip(levels)
        .map(|(&(bus, pre), &level)| SendSpec {
            bus,
            level,
            pre_fader: pre,
        })
        .collect()
}

/// A word that marks a plugin as a drum machine.
fn is_drums(x: &Plugin) -> bool {
    let hit = |s: &str| s.to_ascii_lowercase().contains("drum");
    hit(&x.name) || hit(&x.uid)
}

/// The substitute for an instrument that cannot be loaded. Empty tracks and file-based
/// instruments never use it (PLG-067, PLG-068).
fn stand_in(flavor: Flavor) -> Box<dyn Processor> {
    Box::new(PlaceholderSynth::new(flavor))
}

fn flavor_of(x: &Plugin) -> Flavor {
    if is_drums(x) {
        Flavor::Drums
    } else {
        Flavor::Tone
    }
}

/// What the engine calls an output, for messages.
pub fn describe_output(o: EOut) -> String {
    match o {
        EOut::Master => "master".into(),
        EOut::Bus(i) => format!("bus {i}"),
        EOut::Keys => "keys".into(),
    }
}

/// The fades and the gain line of a clip on the frame timeline (EDT-039, EDT-040, EDT-017). The
/// lengths in ticks become lengths in frames where the clip sits in the tempo map, so a tempo
/// change inside a fade changes its length in frames; the two fades of a crossfade cover the same
/// frames because they cover the same ticks.
/// The part of a clip's fades and gain line that falls on one pass of its loop,
/// `from` frames into the clip and `len` long: the fade-in on the first pass,
/// the fade-out on the last, and the gain line from where the pass starts.
fn piece_shape(whole: &Shape, from: u64, len: u64, first: bool, last: bool) -> Shape {
    let env = &whole.envelope;
    let mut envelope = Vec::new();
    if let Some(i) = env.iter().position(|e| e.frame > from) {
        if i > 0 {
            let (a, b) = (&env[i - 1], &env[i]);
            let x = (from - a.frame) as f32 / (b.frame - a.frame).max(1) as f32;
            envelope.push(EnvPoint {
                frame: 0,
                gain: a.gain + (b.gain - a.gain) * x,
            });
        }
        envelope.extend(env[i..].iter().map(|e| EnvPoint {
            frame: e.frame - from,
            gain: e.gain,
        }));
    } else if let Some(e) = env.last() {
        envelope.push(EnvPoint {
            frame: 0,
            gain: e.gain,
        });
    }
    Shape {
        fade_in: if first { whole.fade_in.min(len) } else { 0 },
        fade_out: if last { whole.fade_out.min(len) } else { 0 },
        envelope,
        ..*whole
    }
}

fn shape_of(
    p: &Project,
    t: &Track,
    clip: &xirius_core::model::Clip,
    tmap: &TempoMap,
    rate: f64,
) -> Shape {
    let fx = p.resolve_fx(t, clip);
    if fx.is_plain() {
        return Shape::default();
    }
    let frame = |tick| tmap.frame_at(tick, rate);
    let start = frame(clip.start);
    let end = frame(clip.end());
    let fade_in = |f: &Fade| frame(clip.start + f.length).saturating_sub(start);
    let fade_out = |f: &Fade| end.saturating_sub(frame(clip.end() - f.length));
    Shape {
        fade_in: fade_in(&fx.fade_in),
        fade_in_exp: fade_exponent(fx.fade_in.curve) as f32,
        fade_out: fade_out(&fx.fade_out),
        fade_out_exp: fade_exponent(fx.fade_out.curve) as f32,
        envelope: fx
            .points
            .iter()
            .map(|g| EnvPoint {
                frame: frame(clip.start + g.tick).saturating_sub(start),
                gain: db_to_gain(g.db),
            })
            .collect(),
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use xirius_core::id::{PluginId, SendId, TrackId};
    use xirius_core::model::Sidechain;

    #[test]
    fn retry_rebuilds_a_currently_disabled_key_so_it_can_be_enabled_after_opening() {
        let mut p = Project::new("keys");
        for id in 1..=3 {
            p.tracks.insert(
                TrackId(id),
                Arc::new(Track::new(TrackId(id), TrackKind::Audio, "track")),
            );
        }
        Arc::make_mut(p.tracks.get_mut(&TrackId(1)).unwrap())
            .inserts
            .push(Plugin {
                pad_outputs: Default::default(),
                id: PluginId(10),
                name: "Compressor".into(),
                kind: PluginKind::Effect,
                format: "builtin".into(),
                uid: "compressor".into(),
                bypass: false,
                deactivated: false,
                params: Default::default(),
                state: None,
                samples: vec![],
                isolation: Default::default(),
                preset: None,
                sidechain: Some(Sidechain {
                    on: false,
                    sources: vec![KeySource {
                        id: SendId(11),
                        track: TrackId(2),
                        mode: KeyMode::Output,
                    }],
                }),
                note_source: None,
            });
        let mut builder = Builder::new(48_000, None);
        let _original = builder.build(&p, Select::All);
        builder
            .unavailable
            .insert(TrackId(3), "retry this track".into());
        builder.retry_materials(&p);
        let retried = builder.build(&p, Select::All);
        let TrackSlot::New(keyed) = &retried.spec.tracks[0] else {
            panic!("kept nodes cannot carry their old key accumulator into the new graph");
        };
        assert_eq!(keyed.keys.len(), 1);
        assert!(!keyed.keys[0].on);
        assert!(matches!(retried.spec.tracks[1], TrackSlot::Keep(1)));
        assert!(matches!(retried.spec.tracks[2], TrackSlot::New(_)));
    }
}
