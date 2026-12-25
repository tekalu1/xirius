//! Master WAV recording (ENG-017, ENG-020) and the stereo device mix (ENG-081).
//!
//! The audio thread never waits. WAV drops are counted in [`crate::stats::Stats`],
//! device mix drops in [`HeardTap::dropped_frames`].

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use rtrb::{Consumer, RingBuffer};

use crate::engine::TapProducer;

pub struct WavTap {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<u64, hound::Error>>>,
}

impl WavTap {
    /// Starts the writer. Give the returned producer to [`crate::AudioEngine::set_tap`].
    /// `seconds` sizes the ring: how long the writer may stall before samples are dropped.
    pub fn start(
        path: impl Into<PathBuf>,
        sample_rate: u32,
        seconds: f64,
    ) -> Result<(WavTap, TapProducer), hound::Error> {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let writer = hound::WavWriter::create(path.into(), spec)?;
        let capacity = ((sample_rate as f64 * seconds) as usize * 2).max(4096);
        let (tx, rx) = RingBuffer::new(capacity);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("xirius-wav-tap".into())
            .spawn(move || write_loop(writer, rx, &stop2))
            .map_err(hound::Error::IoError)?;
        Ok((
            WavTap {
                stop,
                thread: Some(thread),
            },
            tx,
        ))
    }

    /// Writes what is left in the ring and closes the file. Returns the samples written.
    pub fn finish(mut self) -> Result<u64, hound::Error> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(hound::Error::IoError(std::io::Error::other(
                "the WAV writer thread panicked",
            ))),
            None => Ok(0),
        }
    }
}

impl Drop for WavTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn write_loop(
    mut writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    mut rx: Consumer<f32>,
    stop: &AtomicBool,
) -> Result<u64, hound::Error> {
    let mut written = 0u64;
    loop {
        // Read the flag before draining so samples pushed before `finish` are not lost.
        let stopping = stop.load(Ordering::Acquire);
        let n = rx.slots();
        if n > 0 {
            let chunk = rx.read_chunk(n).expect("slots() were available");
            let (a, b) = chunk.as_slices();
            for &s in a.iter().chain(b) {
                writer.write_sample(s)?;
            }
            chunk.commit_all();
            written += n as u64;
        } else if stopping {
            break;
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    writer.finalize()?;
    Ok(written)
}

/// One uninterrupted span of the stereo mix, before channel routing and silencing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeardSegment {
    /// First frame since engine start, including silence and dropped frames.
    pub position: u64,
    /// First frame in the song.
    pub song_position: u64,
    pub frames: usize,
    pub playing: bool,
    /// False when stopped or counting in (playing with the song clock held).
    pub advancing: bool,
    /// Last SeekTracked serial, just as in EngineEvent::Transport.
    pub serial: u64,
}

/// Reader returned by [`crate::AudioEngine::set_heard_tap`].
pub struct HeardTap {
    samples: Consumer<f32>,
    segments: Consumer<HeardSegment>,
    dropped: Arc<AtomicU64>,
}

impl HeardTap {
    /// Reads the next segment into the first `2 * frames` slots (interleaved L/R).
    /// Returns None if empty, or the required sample count without consuming on error.
    pub fn read(&mut self, out: &mut [f32]) -> Result<Option<HeardSegment>, usize> {
        let Ok(&segment) = self.segments.peek() else {
            return Ok(None);
        };
        let n = segment.frames * 2;
        if out.len() < n {
            return Err(n);
        }
        self.samples
            .pop_entire_slice(&mut out[..n])
            .expect("samples precede segment");
        self.segments.pop().expect("peeked segment");
        Ok(Some(segment))
    }

    /// Total stereo frames omitted since attachment because either ring was full.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

pub(crate) struct HeardProducer {
    samples: TapProducer,
    segments: rtrb::Producer<HeardSegment>,
    dropped: Arc<AtomicU64>,
    // Transport runs before the monitor and device mix. At worst a loop wraps every frame.
    pub(crate) pending: Vec<HeardSegment>,
}

impl HeardProducer {
    pub(crate) fn new(max_block: usize, frames: usize, segments: usize) -> (Self, HeardTap) {
        let (samples, rx) = RingBuffer::new(frames * 2);
        let (segments, positions) = RingBuffer::new(segments);
        let dropped = Arc::new(AtomicU64::new(0));
        (
            Self {
                samples,
                segments,
                dropped: dropped.clone(),
                pending: Vec::with_capacity(max_block),
            },
            HeardTap {
                samples: rx,
                segments: positions,
                dropped,
            },
        )
    }

    pub(crate) fn render(&mut self, mut device: impl Iterator<Item = [f32; 2]>) {
        for segment in self.pending.drain(..) {
            let pairs = device.by_ref().take(segment.frames);
            // This is the only producer. Once available the metadata slot stays ours.
            if !self.segments.is_full()
                && let Ok(chunk) = self.samples.write_chunk_uninit(segment.frames * 2)
            {
                chunk.fill_from_iter(pairs.flatten());
                self.segments.push(segment).expect("reserved segment");
            } else {
                // Still render every device frame even when the reader falls behind.
                pairs.for_each(drop);
                self.dropped
                    .fetch_add(segment.frames as u64, Ordering::Relaxed);
            }
        }
    }
}
