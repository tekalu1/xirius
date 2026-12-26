//! Plays the received audio through a song-less engine's audition port.

use xirius_engine::audition::bus::Port;
use xirius_engine::audition::{self as cue, RATE};
use xirius_engine::engine::{self, EngineConfig};
use xirius_engine::{AudioEngine, Controller, ProcessSetup, RenderMode};

use super::receive::{Heard, Receiver, Stats};

/// An engine with no song, for the remote audio. Open it on the local device as the
/// audition player does; its [`Controller::audition`] port is what [`Player`] feeds.
pub fn engine() -> Result<(AudioEngine, Controller), String> {
    let setup = ProcessSetup {
        sample_rate: f64::from(RATE),
        max_block: cue::MAX_BLOCK,
        mode: RenderMode::Realtime,
    };
    let plan = cue::plan(setup).map_err(|e| format!("remote audio engine: {e}"))?;
    Ok(engine::create(plan, EngineConfig::default()))
}

/// Keeps the port about [`LEAD_MS`] ahead of the device. Call [`Player::pump`] every few
/// milliseconds, and [`Player::push`] with each packet as it arrives; neither waits.
pub struct Player {
    receiver: Receiver,
    port: Port,
    serial: u64,
    epoch: u64,
    /// The receiver's output frame fed first under `serial`, once one is.
    base: Option<u64>,
    fed: u64,
    /// Rendered and not yet taken by the port: the receiver's frames from `pending_at`.
    left: Vec<f32>,
    right: Vec<f32>,
    pending_at: u64,
    lead: u64,
}

/// Audio queued in the port beyond what the device has taken.
pub const LEAD_MS: u64 = 20;

impl Player {
    pub fn new(port: Port) -> Result<Player, String> {
        let receiver = Receiver::new(port.rate)?;
        let serial = 1;
        port.start(serial);
        Ok(Player {
            lead: u64::from(port.rate) * LEAD_MS / 1000,
            receiver,
            port,
            serial,
            epoch: 0,
            base: None,
            fed: 0,
            left: Vec::new(),
            right: Vec::new(),
            pending_at: 0,
        })
    }

    pub fn push(&mut self, packet: &[u8]) {
        self.receiver.push(packet);
    }

    pub fn receiver(&self) -> &Receiver {
        &self.receiver
    }

    /// See [`Receiver::set_max_ms`].
    pub fn set_max_ms(&mut self, ms: i64) {
        self.receiver.set_max_ms(ms);
    }

    pub fn stats(&self) -> Stats {
        self.receiver.stats()
    }

    /// Frames the device found the port empty for while playing: each is a gap, the port not
    /// topped up in time.
    pub fn starved(&self) -> u64 {
        self.port.starved()
    }

    /// Tops the port up. After a newer seek serial arrived, first drops what it queued.
    pub fn pump(&mut self) {
        if !self.port.alive() {
            return;
        }
        if self.receiver.epoch() != self.epoch {
            self.epoch = self.receiver.epoch();
            self.serial += 1;
            self.port.start(self.serial);
            self.base = None;
            self.fed = 0;
            self.pending_at += self.left.len() as u64;
            self.left.clear();
            self.right.clear();
        }
        let played = self.port.played(self.serial).unwrap_or(0);
        while self.fed.saturating_sub(played) < self.lead {
            if self.left.is_empty() {
                let chunk = self.receiver.render();
                self.pending_at = chunk.start;
                self.left.extend_from_slice(chunk.left);
                self.right.extend_from_slice(chunk.right);
            }
            let n = self.port.feed(self.serial, &self.left, &self.right);
            if n == 0 {
                break;
            }
            if self.base.is_none() {
                self.base = Some(self.pending_at);
            }
            self.left.drain(..n);
            self.right.drain(..n);
            self.pending_at += n as u64;
            self.fed += n as u64;
        }
    }

    /// The host's transport at the audio the device took last; None before any.
    pub fn heard(&self) -> Option<Heard> {
        let played = self.port.played(self.serial)?;
        let out = self.base? + played.checked_sub(1)?;
        self.receiver.heard_at(out)
    }
}
