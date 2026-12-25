//! The host side: the heard audio, at 48 kHz, as one packet per 20 ms (ENG-082).

use std::collections::VecDeque;

use opus_pure::{Application, OpusEncoder};
use rubato::{FftFixedIn, Resampler};
use xirius_engine::tap::{HeardSegment, HeardTap};

use super::packet::{FRAME, MAX_MARKS, MAX_PACKET, Mark, Packet, RATE, Stamp, header_len};

/// The bit rates to pick from, by the path the packets take; see [`Sender::set_bitrate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Bitrate {
    /// 160 kbps: enough to judge a mix, at most about 800 bytes a slot. For a direct path.
    #[default]
    Kbps160,
    /// 96 kbps, about 14 KB/s with the headers. For a relay, which slows down rather than
    /// drops once it carries more than about 30 KB/s, the session's other traffic included.
    Kbps96,
}

impl Bitrate {
    pub const fn bps(self) -> i32 {
        match self {
            Bitrate::Kbps160 => 160_000,
            Bitrate::Kbps96 => 96_000,
        }
    }
}

/// Frames of 48 kHz audio the decoder's output lags the encoder's input by (measured; tested).
pub const CODEC_DELAY: u64 = 312;
/// Silence for this many slots (1 s) stops the audio; only the position is sent after.
const QUIET_AFTER: usize = 50;
/// Below one step of 16-bit audio.
const SILENT: f32 = 1.0 / 65_536.0;
/// Host frames the resampler takes at once when the host does not run at 48 kHz.
const CHUNK_IN: usize = 480;

/// Reads the heard audio off the audio thread and makes its packets. Holds no lock and
/// never waits; the caller sends what it is given, in order or not.
pub struct Sender {
    rate: u32,
    bitrate: Bitrate,
    encoder: OpusEncoder,
    convert: Option<Convert>,
    /// 48 kHz frames not yet in a slot, interleaved; under one slot between pushes.
    input: Vec<f32>,
    /// Host frames taken so far.
    taken: u64,
    seq: u64,
    /// Stamps not yet sent, at their decoded 48 kHz frame since the start.
    marks: VecDeque<(u64, Stamp)>,
    /// The last stamp sent, at its frame.
    current: Option<(u64, Stamp)>,
    last: Option<HeardSegment>,
    silent_slots: usize,
    quiet: bool,
    fresh: bool,
    scratch: Vec<f32>,
    opus: Vec<u8>,
    wire: Vec<u8>,
}

/// Host rate to 48 kHz. Its output lags by `delay` 48 kHz frames.
struct Convert {
    resampler: FftFixedIn<f32>,
    delay: u64,
    pending: [Vec<f32>; 2],
    out: [Vec<f32>; 2],
}

impl Sender {
    /// `host_rate` is the host engine's sample rate, which the stamps count in.
    pub fn new(host_rate: u32) -> Result<Sender, String> {
        let mut encoder = OpusEncoder::new(RATE as i32, 2, Application::Audio)
            .map_err(|e| format!("Opus encoder: {e}"))?;
        let bitrate = Bitrate::default();
        encoder.bitrate_bps = bitrate.bps();
        let convert = if host_rate == RATE {
            None
        } else {
            let resampler =
                FftFixedIn::<f32>::new(host_rate as usize, RATE as usize, CHUNK_IN, 1, 2)
                    .map_err(|e| format!("resampler: {e}"))?;
            let delay = resampler.output_delay() as u64;
            let out = resampler.output_frames_max();
            Some(Convert {
                resampler,
                delay,
                pending: [Vec::new(), Vec::new()],
                out: [vec![0.0; out], vec![0.0; out]],
            })
        };
        Ok(Sender {
            rate: host_rate,
            bitrate,
            encoder,
            convert,
            input: Vec::with_capacity(FRAME * 4),
            taken: 0,
            seq: 0,
            marks: VecDeque::new(),
            current: None,
            last: None,
            silent_slots: 0,
            quiet: false,
            fresh: true,
            scratch: Vec::new(),
            opus: vec![0; MAX_PACKET],
            wire: Vec::with_capacity(MAX_PACKET),
        })
    }

    /// Changes the bit rate from the next slot on, while playing. The encoder carries on
    /// rather than restarting, so the audio has no gap or click at the change.
    pub fn set_bitrate(&mut self, bitrate: Bitrate) {
        self.bitrate = bitrate;
        self.encoder.bitrate_bps = bitrate.bps();
    }

    pub fn bitrate(&self) -> Bitrate {
        self.bitrate
    }

    /// Reads everything the tap holds, handing each finished packet to `send`.
    pub fn pump(&mut self, tap: &mut HeardTap, send: &mut dyn FnMut(&[u8])) {
        let mut scratch = std::mem::take(&mut self.scratch);
        loop {
            match tap.read(&mut scratch) {
                Ok(Some(segment)) => self.push(&segment, &scratch[..segment.frames * 2], send),
                Ok(None) => break,
                Err(needed) => scratch.resize(needed, 0.0),
            }
        }
        self.scratch = scratch;
    }

    /// Takes one segment of interleaved stereo at the host rate.
    pub fn push(&mut self, segment: &HeardSegment, samples: &[f32], send: &mut dyn FnMut(&[u8])) {
        let frames = segment.frames.min(samples.len() / 2);
        if !self.continues(segment) {
            let at = self.to_stream(self.taken) + CODEC_DELAY;
            self.marks.push_back((at, stamp_of(segment)));
        }
        self.last = Some(*segment);
        let samples = &samples[..frames * 2];
        match &mut self.convert {
            None => self.input.extend_from_slice(samples),
            Some(c) => c.push(samples, &mut self.input),
        }
        self.taken += frames as u64;
        while self.input.len() >= FRAME * 2 {
            self.slot(send);
            self.input.drain(..FRAME * 2);
        }
    }

    /// Whether `segment` carries on from the last one without a change worth a mark.
    fn continues(&self, segment: &HeardSegment) -> bool {
        let Some(last) = &self.last else {
            return false;
        };
        let song = if last.advancing {
            last.song_position + last.frames as u64
        } else {
            last.song_position
        };
        segment.position == last.position + last.frames as u64
            && segment.song_position == song
            && segment.playing == last.playing
            && segment.advancing == last.advancing
            && segment.serial == last.serial
    }

    /// The 48 kHz stream frame the host frame `host` becomes.
    fn to_stream(&self, host: u64) -> u64 {
        match &self.convert {
            None => host,
            Some(c) => {
                (u128::from(host) * u128::from(RATE) / u128::from(self.rate)) as u64 + c.delay
            }
        }
    }

    /// Host frames between two 48 kHz frames.
    fn host_frames(&self, from: u64, to: u64) -> i64 {
        let d = i128::from(to) - i128::from(from);
        (d * i128::from(self.rate) / i128::from(RATE)) as i64
    }

    /// Encodes and sends the slot at the front of `input`.
    fn slot(&mut self, send: &mut dyn FnMut(&[u8])) {
        let silent = self.input[..FRAME * 2].iter().all(|x| x.abs() <= SILENT);
        self.silent_slots = if silent { self.silent_slots + 1 } else { 0 };
        if !silent && self.quiet {
            // The decoder restarts too. What it lags by was silence, so stamps still line up.
            self.quiet = false;
            let _ = self.encoder.reset_state();
            self.fresh = true;
        }
        if self.silent_slots >= QUIET_AFTER {
            self.quiet = true;
        }
        let marks = self.slot_marks();
        let budget = MAX_PACKET - header_len(marks.len());
        let mut size = 0;
        if !self.quiet {
            let pcm = &self.input[..FRAME * 2];
            match self.encoder.encode(pcm, FRAME, &mut self.opus[..budget]) {
                Ok(n) => size = n.min(budget),
                // Not seen in practice; the receiver conceals the slot and the next restarts.
                Err(_) => {
                    let _ = self.encoder.reset_state();
                }
            }
        }
        let fresh = self.fresh && size > 0;
        if size > 0 {
            self.fresh = false;
        } else if !self.quiet {
            self.fresh = true;
        }
        self.wire.clear();
        Packet {
            seq: self.seq,
            rate: self.rate,
            fresh,
            marks,
            audio: &self.opus[..size],
        }
        .write(&mut self.wire);
        send(&self.wire);
        self.seq += 1;
    }

    /// The stamp at the slot's start, then each change within it.
    fn slot_marks(&mut self) -> Vec<Mark> {
        let start = self.seq * FRAME as u64;
        let end = start + FRAME as u64;
        let mut inside: Vec<(u64, Stamp)> = Vec::new();
        while let Some(&(at, stamp)) = self.marks.front()
            && at < end
        {
            self.marks.pop_front();
            inside.push((at.max(start), stamp));
        }
        let base = match (self.current, inside.first(), self.marks.front()) {
            (Some((at, s)), _, _) => s.moved(self.host_frames(at, start)),
            (None, Some(&(at, s)), _) | (None, None, Some(&(at, s))) => {
                s.moved(self.host_frames(at, start))
            }
            // Nothing heard yet; a slot can only follow a push, which marks.
            (None, None, None) => Stamp {
                position: 0,
                song_position: 0,
                playing: false,
                advancing: false,
                serial: 0,
            },
        };
        let mut marks = vec![Mark {
            offset: 0,
            stamp: base,
        }];
        for &(at, stamp) in &inside {
            let offset = (at - start) as u16;
            match marks.last_mut() {
                Some(m) if m.offset == offset => m.stamp = stamp,
                _ => marks.push(Mark { offset, stamp }),
            }
        }
        if marks.len() > MAX_MARKS {
            let last = *marks.last().unwrap();
            marks.truncate(MAX_MARKS - 1);
            marks.push(last);
        }
        let last = marks.last().unwrap();
        self.current = Some((start + u64::from(last.offset), last.stamp));
        marks
    }
}

impl Convert {
    fn push(&mut self, samples: &[f32], input: &mut Vec<f32>) {
        for pair in samples.as_chunks::<2>().0 {
            self.pending[0].push(pair[0]);
            self.pending[1].push(pair[1]);
        }
        let mut used = 0;
        while self.pending[0].len() - used >= self.resampler.input_frames_next() {
            let n = self.resampler.input_frames_next();
            let wave = [
                &self.pending[0][used..used + n],
                &self.pending[1][used..used + n],
            ];
            let Ok((took, made)) = self
                .resampler
                .process_into_buffer(&wave, &mut self.out, None)
            else {
                break;
            };
            used += took;
            for i in 0..made {
                input.push(self.out[0][i]);
                input.push(self.out[1][i]);
            }
        }
        for p in &mut self.pending {
            p.drain(..used);
        }
    }
}

fn stamp_of(segment: &HeardSegment) -> Stamp {
    Stamp {
        position: segment.position,
        song_position: segment.song_position,
        playing: segment.playing,
        advancing: segment.advancing,
        serial: segment.serial,
    }
}
