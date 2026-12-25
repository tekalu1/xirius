//! The near side's player (ARC-064): the transport buttons go to the host, what the host
//! tells fills the readings, and the host's sound plays on this device. Where the playhead
//! stands is where the sound now leaving this device's output was in the host's song.

use std::sync::Arc;

use xirius_core::model::Project;
use xirius_core::tempo::TempoMap;
use xirius_core::time::Tick;
use xirius_remote::proto::{Play, Playing};
use xirius_session::output::{Output, OutputMode};
use xirius_session::remote_audio;

/// The host's transport and sound, on this device.
#[derive(Default)]
pub(crate) struct FarPlayer {
    /// The buttons pressed and not sent yet.
    outbox: Vec<Play>,
    /// What the host told last.
    told: Playing,
    /// The song as a drag sounds it, not sent yet.
    heard: Option<Arc<Project>>,
    /// The song's own sound is to be sent even though it is the song's (a drag ended without
    /// an edit).
    again: bool,
    /// The host's sound, on this device's output.
    sound: Option<Sound>,
    /// The host's sound is lost to this device (no output could be opened): why.
    pub(crate) silent: Option<String>,
}

struct Sound {
    player: remote_audio::Player,
    // Kept for as long as the player feeds it.
    _output: Output,
}

impl FarPlayer {
    pub(crate) fn press(&mut self, play: Play) {
        self.outbox.push(play);
    }

    pub(crate) fn take_outbox(&mut self) -> Vec<Play> {
        std::mem::take(&mut self.outbox)
    }

    pub(crate) fn hear(&mut self, song: &Project) {
        self.heard = Some(Arc::new(song.clone()));
    }

    /// A drag ended without going into the song (a list shut mid-drag): the host plays `song`
    /// as it is again.
    pub(crate) fn hear_song(&mut self, song: &Project) {
        self.heard = Some(Arc::new(song.clone()));
        self.again = true;
    }

    /// The sound to send the host, against `song`: one the song does not have, or the song's
    /// own when a drag ended without an edit.
    pub(crate) fn take_heard(&mut self, song: &Project) -> Option<Arc<Project>> {
        let heard = self.heard.take()?;
        let again = std::mem::take(&mut self.again);
        (again || *heard != *song).then_some(heard)
    }

    pub(crate) fn told(&self) -> &Playing {
        &self.told
    }

    pub(crate) fn tell(&mut self, playing: Playing) {
        self.told = playing;
    }

    /// Opens this device's output for the host's sound, the first time it comes.
    fn open(&mut self, mode: OutputMode) -> Option<&mut Sound> {
        if self.sound.is_none() && self.silent.is_none() {
            let opened = remote_audio::play::engine().and_then(|(audio, control)| {
                let player = remote_audio::Player::new(control.audition())?;
                let output = Output::start(mode, audio)?.ok_or("オーディオ出力がありません")?;
                Ok(Sound {
                    player,
                    _output: output,
                })
            });
            match opened {
                Ok(sound) => self.sound = Some(sound),
                Err(e) => self.silent = Some(e),
            }
        }
        self.sound.as_mut()
    }

    /// A packet of the host's sound arrived.
    pub(crate) fn sound(&mut self, packet: &[u8], mode: OutputMode, max_ms: i64) {
        if mode == OutputMode::None {
            return;
        }
        if let Some(sound) = self.open(mode) {
            sound.player.set_max_ms(max_ms);
            sound.player.push(packet);
        }
    }

    /// Tops the output up; where the sound leaving it is in the host's song, as a tick.
    pub(crate) fn pump(&mut self, song: &Project) -> Option<Tick> {
        let sound = self.sound.as_mut()?;
        sound.player.pump();
        let heard = sound.player.heard()?;
        if !heard.playing {
            return None;
        }
        let map = TempoMap::from_project(song);
        Some(map.tick_of_frame(heard.song_position, f64::from(heard.rate)))
    }

    /// The statistics of the sound received, for the tests and the screen.
    pub(crate) fn stats(&self) -> Option<remote_audio::Stats> {
        self.sound.as_ref().map(|s| s.player.stats())
    }
}
