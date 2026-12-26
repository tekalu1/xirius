//! The local side: packets in any order, audio out at the device rate (ENG-082).
//!
//! The receiver keeps its own read head over the slots, so it needs no wall clock: the
//! device pulls a chunk at a time, and the arrivals between pulls are all it sees.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};

use opus_pure::OpusDecoder;
use rubato::{
    Resampler, SincFixedOut, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

use super::packet::{FRAME, Packet, RATE, Stamp};

const SLOT: i64 = FRAME as i64;
/// Frames of 48 kHz per millisecond.
const MS: i64 = (RATE / 1000) as i64;
/// What is buffered at the start, and where the target starts.
pub const START_MS: i64 = 60;
/// The target's range: from MIN_MS up to a limit the caller sets by the path (see
/// [`Receiver::set_max_ms`]), MAX_MS on a direct one.
pub const MIN_MS: i64 = 40;
pub const MAX_MS: i64 = 300;
/// The limit through a relay, whose delays come as stalls of up to about 400 ms.
pub const RELAY_MAX_MS: i64 = 600;
/// The largest limit taken.
const MOST_MS: i64 = 1_000;
/// Slots ahead of the read head a packet may be kept for; one further away moves the head.
const WINDOW: u64 = (MOST_MS * MS / SLOT) as u64 + 16;
/// Slots beyond this (89,000 years) are refused, which keeps every frame count far inside i64.
const MAX_SEQ: u64 = 1 << 47;
/// Arrivals in a row that are all behind the read head: the sender started over.
const LATE_RESET: u32 = 50;
/// Slots concealed in a row, with nothing after them, before the buffer counts as dry.
const STARVING: u32 = 3;
/// The playback speed's range: ±0.1 %.
const MAX_SPEED: f64 = 0.001;
/// A level 5 ms off the target asks for the whole range: 400 ppm of drift leaves 2 ms.
const GAIN: f64 = MAX_SPEED / (5 * MS) as f64;
/// The level's long average follows over about 1 s.
const AVERAGE_S: f64 = 1.0;
/// What a packet's delay is measured against: the average's recent high, falling at most
/// 20 ms a second, so that a stall, which drains the average as it goes, does not hide
/// how much it used.
const REFERENCE_FALL: f64 = (20 * MS) as f64;
/// Each packet tells how much of the buffer its delay used: the reference level then, less
/// how early it came (a late one, more than the level). Every 0.5 s the target follows the
/// most any used: over the last 2 s, if that came within LOW of the target, it rises to
/// leave SAFE; over the last 3 minutes, if all left more than HIGH, it falls, by 0.5 ms a
/// second, slower than the speed can drain the buffer. A relay stalls every few minutes:
/// a stall the buffer has grown to cover is still covered when the next one comes.
const UPDATE_SLOTS: u32 = 25;
const BUCKETS: usize = 4;
/// The 3 minutes, as 6 buckets of 30 s.
const PEAKS: usize = 6;
const PEAK_UPDATES: u32 = 60;
const LOW: i64 = 5 * MS;
const SAFE: i64 = 10 * MS;
const HIGH: i64 = 25 * MS;
const FALL: i64 = MS / 4;
/// A seek's old audio fades out over 2 ms rather than clicking.
const FADE: f32 = 1.0 / 96.0;
/// History kept for [`Receiver::heard_at`]: well past the device's queue.
const KEPT_MARKS: usize = 1024;
const KEPT_SPANS: usize = 1024;

/// The host's transport at the audio being output, in the host's frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    pub position: u64,
    pub song_position: u64,
    pub playing: bool,
    pub advancing: bool,
    /// The host's seek serial of this audio: positions under an older one than expected are stale.
    pub serial: u64,
    /// The host engine's rate.
    pub rate: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub received: u64,
    /// Not a packet of ours, or not exactly the right shape.
    pub malformed: u64,
    /// Arrived after its slot was played.
    pub late: u64,
    pub duplicate: u64,
    /// Slots played without their packet, filled by the decoder's concealment.
    pub concealed: u64,
    /// The buffer ran dry while audio was playing: one per gap, however long.
    pub dropouts: u64,
    /// Slots dropped to keep the buffer under its limit.
    pub skipped: u64,
    /// The sender's numbering started over.
    pub restarts: u64,
}

/// One chunk of output at the device rate. `start` counts output frames since creation.
pub struct Chunk<'a> {
    pub start: u64,
    pub left: &'a [f32],
    pub right: &'a [f32],
}

struct Waiting {
    audio: Vec<u8>,
    fresh: bool,
}

/// A stamp from the peer at its decoded 48 kHz frame since the sender started.
#[derive(Clone, Copy)]
struct Placed {
    at: u64,
    stamp: Stamp,
    rate: u32,
}

/// Frames from `stream` on came from the slots at `at` on, or, when not `real`, were
/// inserted while waiting and show the transport held at `at`.
#[derive(Clone, Copy)]
struct Run {
    stream: u64,
    at: u64,
    real: bool,
}

/// Output frames from `out` on read the 48 kHz stream at `t`, advancing `step` per frame.
#[derive(Clone, Copy)]
struct Span {
    out: u64,
    t: f64,
    step: f64,
}

pub struct Receiver {
    decoder: OpusDecoder,
    waiting: BTreeMap<u64, Waiting>,
    marks: VecDeque<Placed>,
    newest_serial: u64,
    /// Audio under an older serial than this is cut: the newest serial the host played on
    /// from. A stop seeks back, but what still rings (a reverb's tail) is not cut, as the
    /// host does not cut it either; only playing on from elsewhere cuts what came before.
    cut_below: u64,
    epoch: u64,
    /// The next slot to decode; None until the first packet.
    next: Option<u64>,
    /// One past the newest slot received.
    newest: u64,
    /// The 48 kHz frame the resampler takes next.
    read: u64,
    /// The last slot played was position only: the host is silent.
    quiet: bool,
    /// The buffer ran dry: silence until it holds the target again.
    holding: bool,
    late_streak: u32,
    /// Slots in a row concealed with nothing after them yet.
    starving: u32,
    target: i64,
    /// The caller's limit for the target.
    limit: i64,
    /// Above which slots are dropped: the limit, or, after the limit was lowered, 1,000 ms,
    /// falling to the new limit slower than the speed drains the buffer.
    ceiling: i64,
    /// After a dropout, until a packet comes again: frames since the audio ran out.
    dry: Option<i64>,
    level: f64,
    reference: f64,
    speed: f64,
    /// The most of the buffer a packet used, by bucket: the last 2 s, the last 3 minutes.
    needs: [i64; BUCKETS],
    bucket: usize,
    peaks: [i64; PEAKS],
    peak: usize,
    updates: u32,
    slots_since_update: u32,
    gain: f32,
    // 48 kHz frames decoded and not yet resampled.
    fifo: [VecDeque<f32>; 2],
    /// Frames ever pushed to the fifo.
    stream_end: u64,
    runs: VecDeque<Run>,
    resampler: SincFixedOut<f32>,
    /// Output frames per 48 kHz frame at speed 1.
    ratio: f64,
    /// 48 kHz frames per output frame now.
    step: f64,
    /// The stream position of the next output frame.
    t: f64,
    rendered: u64,
    spans: VecDeque<Span>,
    input: [Vec<f32>; 2],
    output: [Vec<f32>; 2],
    pcm: Vec<f32>,
    stats: Stats,
}

impl Receiver {
    /// `out_rate` is the local device's rate.
    pub fn new(out_rate: u32) -> Result<Receiver, String> {
        let decoder = new_decoder()?;
        let ratio = f64::from(out_rate) / f64::from(RATE);
        let chunk = (out_rate as usize / 200).max(32);
        let params = SincInterpolationParameters {
            sinc_len: 128,
            f_cutoff: 0.95,
            oversampling_factor: 256,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let resampler = SincFixedOut::<f32>::new(ratio, 1.0 + 4.0 * MAX_SPEED, params, chunk, 2)
            .map_err(|e| format!("resampler: {e}"))?;
        let max_in = resampler.input_frames_max();
        Ok(Receiver {
            decoder,
            waiting: BTreeMap::new(),
            marks: VecDeque::new(),
            newest_serial: 0,
            cut_below: 0,
            epoch: 0,
            next: None,
            newest: 0,
            read: 0,
            quiet: true,
            holding: false,
            late_streak: 0,
            starving: 0,
            target: START_MS * MS,
            limit: MAX_MS * MS,
            ceiling: MAX_MS * MS,
            dry: None,
            level: (START_MS * MS) as f64,
            reference: (START_MS * MS) as f64,
            speed: 1.0,
            needs: [i64::MIN; BUCKETS],
            bucket: 0,
            peaks: [i64::MIN; PEAKS],
            peak: 0,
            updates: 0,
            slots_since_update: 0,
            gain: 1.0,
            fifo: [VecDeque::new(), VecDeque::new()],
            stream_end: 0,
            runs: VecDeque::new(),
            resampler,
            ratio,
            step: 1.0 / ratio,
            t: 0.0,
            rendered: 0,
            spans: VecDeque::new(),
            input: [vec![0.0; max_in], vec![0.0; max_in]],
            output: [vec![0.0; chunk], vec![0.0; chunk]],
            pcm: vec![0.0; FRAME * 2],
            stats: Stats::default(),
        })
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Output frames per [`Receiver::render`].
    pub fn chunk(&self) -> usize {
        self.output[0].len()
    }

    /// The long average of what is buffered, in milliseconds.
    pub fn buffered_ms(&self) -> f64 {
        self.level / MS as f64
    }

    pub fn target_ms(&self) -> f64 {
        self.target as f64 / MS as f64
    }

    /// Packets, stamps, history and frames held: bounded whatever the peer sends.
    pub fn held(&self) -> usize {
        self.waiting.len()
            + self.marks.len()
            + self.runs.len()
            + self.spans.len()
            + self.fifo[0].len()
    }

    /// The playback speed now: 1 ± 0.001.
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// The most the buffer may hold, by the path: [`MAX_MS`] on a direct one (the default),
    /// [`RELAY_MAX_MS`] through a relay; taken within [`MIN_MS`] to 1,000 ms. May change
    /// while playing, and nothing is cut when it does: a lower limit lowers the target at
    /// once and the speed drains what is over it, at most 1 ms a second; a higher one
    /// lets the target rise as the path needs.
    pub fn set_max_ms(&mut self, ms: i64) {
        let limit = ms.clamp(MIN_MS, MOST_MS) * MS;
        // Lower: what is buffered may be over it, and more may come at once (a direct path
        // is quicker than the relay was), so nothing is dropped below the most taken.
        self.ceiling = if limit < self.limit {
            MOST_MS * MS
        } else {
            self.ceiling.max(limit)
        };
        self.limit = limit;
        self.target = self.target.min(limit);
    }

    pub fn max_ms(&self) -> i64 {
        self.limit / MS
    }

    /// Counts up whenever a newer seek serial arrives; its older audio is muted from then.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Takes one packet as it arrived. Anything at all may come: it is checked here.
    pub fn push(&mut self, bytes: &[u8]) {
        self.stats.received += 1;
        let Ok(packet) = Packet::parse(bytes) else {
            self.stats.malformed += 1;
            return;
        };
        let seq = packet.seq;
        if seq >= MAX_SEQ {
            self.stats.malformed += 1;
            return;
        }
        match self.next {
            None => self.begin(seq),
            Some(next) if seq < next => {
                self.stats.late += 1;
                self.late_streak += 1;
                // How much more buffer it needed; one later than any limit could cover is
                // a stray, not the path's delay.
                let margin = (seq * FRAME as u64) as i64 - self.read as i64;
                if margin >= -self.limit {
                    self.used(margin);
                }
                if self.late_streak >= LATE_RESET {
                    self.stats.restarts += 1;
                    self.restart(seq);
                } else {
                    return;
                }
            }
            Some(next) if seq >= next + WINDOW => {
                // Far ahead: skip to it rather than fall that far behind.
                let to = seq.saturating_sub(self.target as u64 / FRAME as u64);
                self.stats.skipped = self.stats.skipped.saturating_add(to - next);
                self.waiting = self.waiting.split_off(&to);
                self.next = Some(to);
                self.read = to * FRAME as u64;
                self.holding = false;
                self.dry = None;
            }
            Some(_) => {}
        }
        self.late_streak = 0;
        if self.waiting.contains_key(&seq) {
            self.stats.duplicate += 1;
            return;
        }
        let margin = (seq * FRAME as u64) as i64 - self.read as i64;
        self.used(margin);
        self.newest = self.newest.max(seq + 1);
        for m in &packet.marks {
            self.place(Placed {
                at: seq * FRAME as u64 + u64::from(m.offset),
                stamp: m.stamp,
                rate: packet.rate,
            });
        }
        self.waiting.insert(
            seq,
            Waiting {
                audio: packet.audio.to_vec(),
                fresh: packet.fresh,
            },
        );
    }

    /// Starts the read head so that the first packet's slot ends [`START_MS`] ahead of it,
    /// or, so near the stream's start, waits for that much to arrive.
    fn begin(&mut self, seq: u64) {
        let lead = (START_MS * MS / SLOT) as u64 - 1;
        let next = seq.saturating_sub(lead);
        self.next = Some(next);
        self.read = next * FRAME as u64;
        self.newest = seq;
        self.holding = true;
    }

    /// The sender's numbering started over: forget everything but the output's history.
    fn restart(&mut self, seq: u64) {
        self.waiting.clear();
        self.marks.clear();
        self.newest_serial = 0;
        self.cut_below = 0;
        self.epoch += 1;
        self.quiet = true;
        self.holding = false;
        self.dry = None;
        self.late_streak = 0;
        self.needs = [i64::MIN; BUCKETS];
        self.peaks = [i64::MIN; PEAKS];
        let _ = self.decoder.reset_state();
        // Frames already decoded belong to the old numbering; they play muted once the new
        // numbering plays.
        self.begin(seq);
    }

    fn place(&mut self, placed: Placed) {
        let i = self.marks.partition_point(|m| m.at <= placed.at);
        if i > 0 && self.marks[i - 1].at == placed.at {
            self.marks[i - 1] = placed;
        } else {
            self.marks.insert(i, placed);
        }
        if placed.stamp.serial > self.newest_serial {
            self.newest_serial = placed.stamp.serial;
            self.epoch += 1;
        }
        if placed.stamp.playing {
            self.cut_below = self.cut_below.max(placed.stamp.serial);
        }
        while self.marks.len() > KEPT_MARKS {
            self.marks.pop_front();
        }
    }

    /// What is buffered ahead of the read head, in 48 kHz frames.
    fn level_now(&self) -> i64 {
        (self.newest * FRAME as u64) as i64 - self.read as i64
    }

    /// Makes the next chunk at the device rate.
    pub fn render(&mut self) -> Chunk<'_> {
        let need = self.resampler.input_frames_next();
        while self.fifo[0].len() < need {
            self.fill(need - self.fifo[0].len());
        }
        self.feed(need);
        let wave = [&self.input[0][..need], &self.input[1][..need]];
        let made = match self
            .resampler
            .process_into_buffer(&wave, &mut self.output, None)
        {
            Ok((_, made)) => made,
            Err(_) => 0,
        };
        let chunk = self.chunk();
        if made < chunk {
            for o in &mut self.output {
                o[made..].fill(0.0);
            }
        }
        let start = self.rendered;
        self.spans.push_back(Span {
            out: start,
            t: self.t + self.step,
            step: self.step,
        });
        if self.spans.len() > KEPT_SPANS {
            self.spans.pop_front();
        }
        self.t += self.step * chunk as f64;
        self.rendered += chunk as u64;
        self.control(chunk);
        Chunk {
            start,
            left: &self.output[0],
            right: &self.output[1],
        }
    }

    /// Follows the level's long average toward the target with the speed, within ±0.1 %.
    fn control(&mut self, chunk: usize) {
        let seconds = chunk as f64 / (self.ratio * f64::from(RATE));
        let a = (seconds / AVERAGE_S).min(1.0);
        self.level += (self.level_now() as f64 - self.level) * a;
        self.reference = self.level.max(self.reference - REFERENCE_FALL * seconds);
        self.speed = if self.holding {
            1.0
        } else {
            1.0 + ((self.level - self.target as f64) * GAIN).clamp(-MAX_SPEED, MAX_SPEED)
        };
        if self
            .resampler
            .set_resample_ratio_relative(1.0 / self.speed, false)
            .is_ok()
        {
            self.step = self.speed / self.ratio;
        }
    }

    /// Adds up to one slot to the fifo: decoded, concealed, or silence while waiting.
    fn fill(&mut self, short: usize) {
        let Some(k) = self.next else {
            self.insert(short);
            return;
        };
        if self.holding {
            let arrived = self.waiting.range(k..).next().is_some();
            if arrived && let Some(lacked) = self.dry.take() {
                // As much more as was missing, and a margin: the next stall as long as
                // this one finds it there. The wait goes on until it is.
                let need = self.target + lacked;
                self.note(need);
                self.raise(need + 2 * SAFE);
            }
            if !(arrived && self.level_now() >= self.target) {
                self.insert(short);
                return;
            }
            self.holding = false;
        }
        if self.level_now() > self.ceiling + 2 * SLOT {
            self.skip(k);
            return;
        }
        let pcm = std::mem::take(&mut self.pcm);
        let mut pcm = pcm;
        let got = self.waiting.remove(&k);
        if got.is_some() {
            self.starving = 0;
        }
        match got {
            Some(w) if w.audio.is_empty() => {
                pcm.fill(0.0);
                self.quiet = true;
            }
            Some(w) => {
                if w.fresh || self.quiet {
                    let _ = self.decoder.reset_state();
                }
                if !self.decode(&w.audio, &mut pcm) {
                    self.conceal(&mut pcm);
                }
                self.quiet = false;
            }
            None if self.waiting.range(k..).next().is_some() || self.starving < STARVING => {
                // Lost, or late: the slot after may still come in time.
                if self.waiting.range(k..).next().is_none() {
                    self.starving += 1;
                }
                if self.quiet {
                    pcm.fill(0.0);
                } else {
                    self.stats.concealed += 1;
                    self.conceal(&mut pcm);
                }
            }
            None => {
                // Nothing came for a while: wait for the buffer to fill again.
                self.holding = true;
                // The audio ran out at the first of the slots concealed, and this one is next.
                self.dry = Some(i64::from(self.starving + 1) * SLOT);
                self.starving = 0;
                if !self.quiet {
                    self.stats.dropouts += 1;
                    // Fade the concealment out, so the gap does not click.
                    self.conceal(&mut pcm);
                    for (i, pair) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        let g = 1.0 - i as f32 / FRAME as f32;
                        pair[0] *= g;
                        pair[1] *= g;
                    }
                    self.push_frames(&pcm, k * FRAME as u64, false);
                }
                self.pcm = pcm;
                return;
            }
        }
        self.push_frames(&pcm, k * FRAME as u64, true);
        self.pcm = pcm;
        self.next = Some(k + 1);
        self.tick();
    }

    /// Drops slots until the buffer is back at the target.
    fn skip(&mut self, mut k: u64) {
        while self.level_now() > self.target {
            self.waiting.remove(&k);
            self.stats.skipped += 1;
            k += 1;
            self.read = k * FRAME as u64;
        }
        self.next = Some(k);
    }

    /// Every 0.5 s of slots, moves the target from how early packets arrived.
    fn tick(&mut self) {
        self.slots_since_update += 1;
        if self.slots_since_update < UPDATE_SLOTS {
            return;
        }
        self.slots_since_update = 0;
        let recent = self.needs.iter().copied().max().unwrap_or(i64::MIN);
        let long = self.peaks.iter().copied().max().unwrap_or(i64::MIN);
        if recent != i64::MIN {
            if recent > self.target - LOW {
                self.raise(recent + SAFE);
            } else if long < self.target - HIGH {
                self.target = (self.target - FALL).max(MIN_MS * MS);
            }
        }
        if self.ceiling > self.limit {
            self.ceiling = (self.ceiling - FALL).max(self.limit);
        }
        self.bucket = (self.bucket + 1) % BUCKETS;
        self.needs[self.bucket] = i64::MIN;
        self.updates += 1;
        if self.updates.is_multiple_of(PEAK_UPDATES) {
            self.peak = (self.peak + 1) % PEAKS;
            self.peaks[self.peak] = i64::MIN;
        }
    }

    /// A packet came `margin` frames before its slot was needed (late: negative).
    fn used(&mut self, margin: i64) {
        self.note(self.reference as i64 - margin);
    }

    fn note(&mut self, need: i64) {
        self.needs[self.bucket] = self.needs[self.bucket].max(need);
        self.peaks[self.peak] = self.peaks[self.peak].max(need);
    }

    /// The target is needed at least this high: it rises to it, within the limit.
    fn raise(&mut self, wanted: i64) {
        self.target = self.target.max(wanted.min(self.limit));
    }

    /// Decodes one slot; false if the packet did not decode to exactly one slot.
    fn decode(&mut self, audio: &[u8], pcm: &mut [f32]) -> bool {
        let decoder = &mut self.decoder;
        match catch_unwind(AssertUnwindSafe(|| decoder.decode(audio, FRAME, pcm))) {
            Ok(Ok(n)) if n == FRAME => {
                for x in pcm.iter_mut() {
                    *x = if x.is_finite() {
                        x.clamp(-4.0, 4.0)
                    } else {
                        0.0
                    };
                }
                true
            }
            Ok(_) => false,
            Err(_) => {
                // The peer's bytes broke the decoder: start a new one.
                if let Ok(d) = new_decoder() {
                    self.decoder = d;
                }
                false
            }
        }
    }

    /// The decoder's guess at a missing slot.
    fn conceal(&mut self, pcm: &mut [f32]) {
        if !self.decode(&[], pcm) {
            pcm.fill(0.0);
        }
    }

    fn insert(&mut self, frames: usize) {
        if let Some(lacked) = &mut self.dry {
            *lacked += frames as i64;
        }
        let at = self.read.saturating_sub(1);
        let run = Run {
            stream: self.stream_end,
            at,
            real: false,
        };
        self.add_run(run);
        for f in &mut self.fifo {
            f.extend(std::iter::repeat_n(0.0, frames));
        }
        self.stream_end += frames as u64;
    }

    fn push_frames(&mut self, pcm: &[f32], at: u64, real: bool) {
        let at = if real {
            at
        } else {
            self.read.saturating_sub(1)
        };
        self.add_run(Run {
            stream: self.stream_end,
            at,
            real,
        });
        for pair in pcm.as_chunks::<2>().0 {
            self.fifo[0].push_back(pair[0]);
            self.fifo[1].push_back(pair[1]);
        }
        self.stream_end += (pcm.len() / 2) as u64;
    }

    fn add_run(&mut self, run: Run) {
        if let Some(last) = self.runs.back() {
            let same = if run.real {
                last.real && last.at + (run.stream - last.stream) == run.at
            } else {
                !last.real && last.at == run.at
            };
            if same {
                return;
            }
        }
        self.runs.push_back(run);
        while self.runs.len() > KEPT_SPANS {
            self.runs.pop_front();
        }
    }

    /// Moves `n` frames from the fifo to the resampler's input, muting the audio a
    /// seek while playing left behind.
    fn feed(&mut self, n: usize) {
        let first = self.stream_end - self.fifo[0].len() as u64;
        let mut run = self
            .runs
            .partition_point(|r| r.stream <= first)
            .saturating_sub(1);
        // The stamps' serial holds on [lo, hi).
        let (mut lo, mut hi, mut serial) = (u64::MAX, 0, 0);
        for i in 0..n {
            let f = first + i as u64;
            while run + 1 < self.runs.len() && self.runs[run + 1].stream <= f {
                run += 1;
            }
            let (at, real) = match self.runs.get(run) {
                Some(r) if r.real => (r.at + (f - r.stream), true),
                Some(r) => (r.at, false),
                None => (0, false),
            };
            if at < lo || at >= hi {
                let m = self.marks.partition_point(|m| m.at <= at);
                (lo, serial) = match m.checked_sub(1).map(|p| self.marks[p]) {
                    Some(p) => (p.at, p.stamp.serial),
                    None => (0, 0),
                };
                hi = self.marks.get(m).map_or(u64::MAX, |m| m.at);
            }
            let wanted = if serial < self.cut_below { 0.0 } else { 1.0 };
            if self.gain < wanted {
                self.gain = (self.gain + FADE).min(1.0);
            } else if self.gain > wanted {
                self.gain = (self.gain - FADE).max(0.0);
            }
            let l = self.fifo[0].pop_front().unwrap_or(0.0);
            let r = self.fifo[1].pop_front().unwrap_or(0.0);
            self.input[0][i] = l * self.gain;
            self.input[1][i] = r * self.gain;
            if real {
                self.read = at + 1;
            }
        }
    }

    /// The host's transport at output frame `out` (see [`Chunk::start`]); None before the
    /// first stamp, or once the frame is too old to be remembered.
    pub fn heard_at(&self, out: u64) -> Option<Heard> {
        let i = self
            .spans
            .partition_point(|s| s.out <= out)
            .checked_sub(1)?;
        let span = self.spans[i];
        let t = span.t + (out - span.out) as f64 * span.step;
        if t < 0.0 {
            return None;
        }
        let f = t.floor() as u64;
        let r = self
            .runs
            .partition_point(|r| r.stream <= f)
            .checked_sub(1)?;
        let run = self.runs[r];
        let at = if run.real {
            run.at + (f - run.stream)
        } else {
            run.at
        };
        let m = self.marks.partition_point(|m| m.at <= at).checked_sub(1)?;
        let placed = self.marks[m];
        let moved =
            (i128::from(at - placed.at) * i128::from(placed.rate) / i128::from(RATE)) as i64;
        let s = placed.stamp.moved(moved);
        Some(Heard {
            position: s.position,
            song_position: s.song_position,
            playing: s.playing,
            advancing: s.advancing,
            serial: s.serial,
            rate: placed.rate,
        })
    }
}

fn new_decoder() -> Result<OpusDecoder, String> {
    OpusDecoder::new(RATE as i32, 2).map_err(|e| format!("Opus decoder: {e}"))
}
