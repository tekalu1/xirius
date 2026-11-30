//! Reading an audio file into the engine's format: stereo f32 at the engine's sample rate.
//!
//! [`crate::decode`] reads the file (WAV, AIFF, FLAC, MP3, Ogg Vorbis) and converts its rate
//! with rubato, the one conversion there is (ENG-022). The result is cached per path and rate,
//! and read again when the file changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use xirius_engine::AudioData;

/// Decodes `path` and converts it to `rate`. The error is a sentence for the user.
pub fn read_wav(path: &Path, rate: u32) -> Result<AudioData, String> {
    crate::decode::read(path, rate)
}

#[derive(Clone, Default)]
pub struct WavCache {
    map: HashMap<(PathBuf, u32), Entry>,
    #[cfg(test)]
    pub(crate) decodes: usize,
}

#[derive(Clone)]
struct Entry {
    stamp: Stamp,
    data: Arc<AudioData>,
    peak: Option<f32>,
    used: std::time::Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl WavCache {
    pub fn load(&mut self, path: &Path, rate: u32) -> Result<Arc<AudioData>, String> {
        self.map
            .retain(|_, entry| Arc::strong_count(&entry.data) > 1);
        self.load_entry(path, rate).map(|entry| entry.data.clone())
    }

    pub(crate) fn load_slot(
        &mut self,
        path: &Path,
        rate: u32,
        name: String,
    ) -> Result<xirius_engine::stock::files::FileSlot, String> {
        use xirius_engine::stock::files::FileSlot;
        self.trim_inactive_samples();
        let entry = self.load_entry(path, rate)?;
        if let Some(peak) = entry.peak {
            return Ok(FileSlot {
                name,
                data: entry.data.clone(),
                peak,
            });
        }
        let slot = FileSlot::new(name, entry.data.clone());
        entry.peak = Some(slot.peak);
        Ok(slot)
    }

    fn trim_inactive_samples(&mut self) {
        // Keep recently read stock samples while one edit supersedes another. Working
        // sets and processors hold their own Arcs, so only unused cache data is bounded.
        const INACTIVE_BYTES: usize = 128 * 1024 * 1024;
        let mut idle: Vec<_> = self
            .map
            .iter()
            .filter(|(_, entry)| Arc::strong_count(&entry.data) == 1)
            .map(|(key, entry)| {
                (
                    entry.used,
                    key.clone(),
                    (entry.data.left.len() + entry.data.right.len()) * size_of::<f32>(),
                )
            })
            .collect();
        idle.sort_unstable_by_key(|(used, _, _)| std::cmp::Reverse(*used));
        let mut kept = 0;
        for (_, key, bytes) in idle {
            if kept + bytes <= INACTIVE_BYTES {
                kept += bytes;
            } else {
                self.map.remove(&key);
            }
        }
    }

    fn load_entry(&mut self, path: &Path, rate: u32) -> Result<&mut Entry, String> {
        let stamp = std::fs::metadata(path)
            .map(|m| Stamp {
                len: m.len(),
                modified: m.modified().ok(),
            })
            .map_err(|e| format!("{} を開けません: {e}", path.display()))?;
        let key = (path.to_path_buf(), rate);
        if self.map.get(&key).is_none_or(|entry| entry.stamp != stamp) {
            #[cfg(test)]
            {
                self.decodes += 1;
            }
            let data = Arc::new(read_wav(path, rate)?);
            self.map.insert(
                key.clone(),
                Entry {
                    stamp,
                    data,
                    peak: None,
                    used: std::time::Instant::now(),
                },
            );
        }
        let entry = self.map.get_mut(&key).expect("cache entry inserted");
        entry.used = std::time::Instant::now();
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn something_that_is_not_audio_is_refused_with_the_formats_named() {
        let e = read_wav(Path::new("a.txt"), 48_000).unwrap_err();
        assert!(e.contains("WAV・AIFF・FLAC"), "{e}");
    }
}
