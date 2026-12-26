//! The near side's player (ARC-064): the transport buttons go to the host, what the host
//! tells fills the readings, and the host's sound plays on this device. Where the playhead
//! stands is where the sound now leaving this device's output was in the host's song.

use std::sync::Arc;

use xirius_core::model::Project;
use xirius_core::tempo::TempoMap;
use xirius_core::time::Tick;
use xirius_remote::proto::{Play, Playing};
use xirius_session::output::OutputMode;
use xirius_session::remote_audio;

use super::sound::NearSound;
use super::wire::SoundIn;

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
    /// The host's sound, on this device's output: its thread.
    sound: Option<NearSound>,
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

    /// Starts playing the host's sound as it arrives on `input`, on a thread of its own.
    pub(crate) fn listen(&mut self, input: Box<dyn SoundIn>, mode: OutputMode, max_ms: i64) {
        self.sound = Some(NearSound::start(input, mode, max_ms));
    }

    pub(crate) fn listening(&self) -> bool {
        self.sound.is_some()
    }

    /// The link the sound came by is gone: its thread ends, and the output with it. The sound
    /// of the next link is listened to on a thread of its own.
    pub(crate) fn hang_up(&mut self) {
        self.sound = None;
    }

    /// The output and the buffer's limit by the path, for the sound thread.
    pub(crate) fn set(&self, mode: OutputMode, max_ms: i64) {
        if let Some(sound) = &self.sound {
            sound.set(mode, max_ms);
        }
    }

    /// Where the sound now leaving the output is in the host's song, as a tick.
    pub(crate) fn pump(&mut self, song: &Project) -> Option<Tick> {
        let heard = self.sound.as_ref()?.heard()?;
        if !heard.playing {
            return None;
        }
        let map = TempoMap::from_project(song);
        Some(map.tick_of_frame(heard.song_position, f64::from(heard.rate)))
    }

    /// The statistics of the sound received, for the tests and the screen.
    pub(crate) fn stats(&self) -> Option<remote_audio::Stats> {
        self.sound.as_ref().and_then(NearSound::stats)
    }

    /// The sound thread, for the tests.
    #[cfg(test)]
    pub(crate) fn sound(&self) -> Option<&NearSound> {
        self.sound.as_ref()
    }
}
