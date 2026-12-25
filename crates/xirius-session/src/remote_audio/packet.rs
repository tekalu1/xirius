//! The wire form of one 20 ms slot of the remote host's heard audio (ENG-082).
//!
//! Little-endian. A header of 19 bytes, then 1 to [`MAX_MARKS`] marks of 27 bytes,
//! then the Opus packet, if any. The peer is external input: [`Packet::parse`]
//! rejects anything that is not exactly this shape.

use std::fmt;

/// The Opus stream's rate; one slot is [`FRAME`] of its frames.
pub const RATE: u32 = 48_000;
/// Frames in one slot: 20 ms at [`RATE`].
pub const FRAME: usize = 960;
/// A packet's size limit, header included.
pub const MAX_PACKET: usize = 1100;
/// Marks one packet may carry; a slot with more changes keeps the first and last ones.
pub const MAX_MARKS: usize = 8;

const MAGIC: [u8; 2] = *b"XR";
const VERSION: u8 = 1;
const HEAD: usize = 19;
const MARK: usize = 27;
const FRESH: u8 = 1;
const AUDIO: u8 = 2;
const PLAYING: u8 = 1;
const ADVANCING: u8 = 2;
/// Host engine rates accepted from the peer.
const RATES: std::ops::RangeInclusive<u32> = 8_000..=384_000;

/// The host's transport at one frame, in the host engine's frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    /// Frames since the host engine started, silence and dropped frames included.
    pub position: u64,
    pub song_position: u64,
    pub playing: bool,
    /// False when stopped or counting in: the song position holds.
    pub advancing: bool,
    /// The host's last seek serial.
    pub serial: u64,
}

impl Stamp {
    /// This stamp `frames` host frames later (or earlier when negative), assuming nothing changed.
    pub fn moved(&self, frames: i64) -> Stamp {
        let step = |v: u64| v.saturating_add_signed(frames);
        Stamp {
            position: step(self.position),
            song_position: if self.advancing {
                step(self.song_position)
            } else {
                self.song_position
            },
            ..*self
        }
    }
}

/// Where a stamp starts: `offset` frames at [`RATE`] into the slot's decoded audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub offset: u16,
    pub stamp: Stamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    /// The slot: 20 ms of the stream since the sender started, counted through silence too.
    pub seq: u64,
    /// The host engine's rate, which the stamps count in.
    pub rate: u32,
    /// The encoder was reset before this slot: the receiver resets its decoder too.
    pub fresh: bool,
    /// The first is at offset 0; offsets increase.
    pub marks: Vec<Mark>,
    /// The Opus packet; empty while the host is silent, when only the position is sent.
    pub audio: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    Short,
    Long,
    Magic,
    Version,
    Rate,
    Marks,
    Length,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            ParseError::Short => "too short",
            ParseError::Long => "over the size limit",
            ParseError::Magic => "not a remote audio packet",
            ParseError::Version => "unknown version",
            ParseError::Rate => "rate out of range",
            ParseError::Marks => "marks malformed",
            ParseError::Length => "audio length mismatch",
        };
        f.write_str(what)
    }
}

impl std::error::Error for ParseError {}

/// Header and marks for `marks` marks: what is left of [`MAX_PACKET`] is the Opus budget.
pub fn header_len(marks: usize) -> usize {
    HEAD + MARK * marks
}

impl<'a> Packet<'a> {
    /// Appends the packet to `out`. The caller keeps to the limits: 1 to [`MAX_MARKS`]
    /// marks, increasing from 0 and under [`FRAME`], and the size under [`MAX_PACKET`].
    pub fn write(&self, out: &mut Vec<u8>) {
        debug_assert!((1..=MAX_MARKS).contains(&self.marks.len()));
        debug_assert!(header_len(self.marks.len()) + self.audio.len() <= MAX_PACKET);
        let mut flags = 0;
        if self.fresh {
            flags |= FRESH;
        }
        if !self.audio.is_empty() {
            flags |= AUDIO;
        }
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(flags);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.rate.to_le_bytes());
        out.push(self.marks.len() as u8);
        out.extend_from_slice(&(self.audio.len() as u16).to_le_bytes());
        for m in &self.marks {
            let s = &m.stamp;
            out.extend_from_slice(&m.offset.to_le_bytes());
            out.extend_from_slice(&s.position.to_le_bytes());
            out.extend_from_slice(&s.song_position.to_le_bytes());
            out.extend_from_slice(&s.serial.to_le_bytes());
            out.push((u8::from(s.playing) * PLAYING) | (u8::from(s.advancing) * ADVANCING));
        }
        out.extend_from_slice(self.audio);
    }

    pub fn parse(bytes: &'a [u8]) -> Result<Packet<'a>, ParseError> {
        if bytes.len() > MAX_PACKET {
            return Err(ParseError::Long);
        }
        if bytes.len() < header_len(1) {
            return Err(ParseError::Short);
        }
        if bytes[..2] != MAGIC {
            return Err(ParseError::Magic);
        }
        if bytes[2] != VERSION {
            return Err(ParseError::Version);
        }
        let flags = bytes[3];
        if flags & !(FRESH | AUDIO) != 0 {
            return Err(ParseError::Magic);
        }
        let seq = u64_at(bytes, 4);
        let rate = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if !RATES.contains(&rate) {
            return Err(ParseError::Rate);
        }
        let count = usize::from(bytes[16]);
        if !(1..=MAX_MARKS).contains(&count) {
            return Err(ParseError::Marks);
        }
        let audio_len = usize::from(u16::from_le_bytes([bytes[17], bytes[18]]));
        let head = header_len(count);
        if bytes.len() < head || bytes.len() - head != audio_len {
            return Err(ParseError::Length);
        }
        if (flags & AUDIO != 0) != (audio_len > 0) {
            return Err(ParseError::Length);
        }
        let mut marks = Vec::with_capacity(count);
        for i in 0..count {
            let at = HEAD + MARK * i;
            let offset = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            let bits = bytes[at + 26];
            let ordered = match marks.last() {
                None => offset == 0,
                Some(Mark { offset: before, .. }) => offset > *before,
            };
            if !ordered || usize::from(offset) >= FRAME || bits & !(PLAYING | ADVANCING) != 0 {
                return Err(ParseError::Marks);
            }
            marks.push(Mark {
                offset,
                stamp: Stamp {
                    position: u64_at(bytes, at + 2),
                    song_position: u64_at(bytes, at + 10),
                    serial: u64_at(bytes, at + 18),
                    playing: bits & PLAYING != 0,
                    advancing: bits & ADVANCING != 0,
                },
            });
        }
        Ok(Packet {
            seq,
            rate,
            fresh: flags & FRESH != 0,
            marks,
            audio: &bytes[head..],
        })
    }
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(n: u64) -> Stamp {
        Stamp {
            position: n,
            song_position: n * 2,
            playing: true,
            advancing: n.is_multiple_of(2),
            serial: n + 7,
        }
    }

    fn sample(audio: &[u8]) -> Vec<u8> {
        let packet = Packet {
            seq: u64::MAX - 3,
            rate: 44_100,
            fresh: true,
            marks: vec![
                Mark {
                    offset: 0,
                    stamp: stamp(1),
                },
                Mark {
                    offset: 959,
                    stamp: stamp(u64::MAX / 2),
                },
            ],
            audio,
        };
        let mut out = Vec::new();
        packet.write(&mut out);
        assert_eq!(Packet::parse(&out).unwrap(), packet);
        out
    }

    #[test]
    fn a_packet_reads_back_as_written() {
        let out = sample(&[9; 40]);
        assert_eq!(out.len(), header_len(2) + 40);
        let quiet = sample(&[]);
        assert_eq!(quiet.len(), header_len(2));
    }

    #[test]
    fn every_truncation_and_every_single_byte_change_is_parsed_or_refused_without_panic() {
        let out = sample(&[3; 20]);
        for n in 0..out.len() {
            assert!(Packet::parse(&out[..n]).is_err(), "truncated to {n}");
        }
        for i in 0..out.len() {
            for v in [0u8, 1, 2, 0x7f, 0xff] {
                let mut b = out.clone();
                b[i] = v;
                let _ = Packet::parse(&b);
            }
        }
        let mut long = out.clone();
        long.resize(MAX_PACKET + 1, 0);
        assert_eq!(Packet::parse(&long), Err(ParseError::Long));
    }

    #[test]
    fn marks_out_of_order_or_past_the_slot_are_refused() {
        let mut out = sample(&[]);
        // The second mark's offset sits right after the first mark.
        let second = HEAD + MARK;
        out[second..second + 2].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(Packet::parse(&out), Err(ParseError::Marks));
        out[second..second + 2].copy_from_slice(&960u16.to_le_bytes());
        assert_eq!(Packet::parse(&out), Err(ParseError::Marks));
        out[HEAD..HEAD + 2].copy_from_slice(&5u16.to_le_bytes());
        assert_eq!(Packet::parse(&out), Err(ParseError::Marks));
    }
}
