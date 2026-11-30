//! File edits on running stock devices keep the graph and timeline workers independent.
use super::*;
use crate::background::Job;
use crate::sample_load::{self, File, Generation, Loaded};

pub use crate::sample_load::Generation as SampleLoad;

#[derive(Clone, Copy)]
pub enum SampleStatus<'a> {
    Loading,
    Failed { previous_name: Option<&'a str> },
}

pub(super) struct Update {
    files: Vec<File>,
    pads: Vec<Option<usize>>,
    generation: Generation,
    values: Plugin,
    job: Job<Loaded>,
}

fn changed_pads(old: &[File], new: &[File]) -> Vec<Option<usize>> {
    let mut pads: Vec<_> = new
        .iter()
        .map(|f| f.pad)
        .chain(old.iter().map(|f| f.pad))
        .collect();
    pads.sort_unstable();
    pads.dedup();
    pads.retain(|pad| {
        !old.iter()
            .filter(|f| f.pad == *pad)
            .eq(new.iter().filter(|f| f.pad == *pad))
    });
    pads
}

impl SessionHost {
    /// Request file stamp validation even when the edit leaves the project path unchanged.
    pub fn finish_sample_intake(
        &mut self,
        id: PluginId,
        pads: Vec<Option<usize>>,
        load: SampleLoad,
    ) {
        self.sample_retries.insert(id, (pads, load));
    }

    pub(super) fn queue_sample_retries(&mut self, p: &Project, report: &mut SyncReport) {
        let ids: Vec<_> = self.sample_retries.keys().copied().collect();
        for id in ids {
            if let Some(x) = p
                .tracks
                .values()
                .flat_map(|t| &t.inserts)
                .find(|x| x.id == id && x.runs())
            {
                self.queue_samples(x, x, report);
            }
            self.sample_retries.remove(&id);
        }
    }

    pub(super) fn queue_samples(
        &mut self,
        target: &Plugin,
        values: &Plugin,
        report: &mut SyncReport,
    ) -> bool {
        let id = target.id;
        let Some((_, previous)) = self.builder.plugins().sample_device(id) else {
            return false;
        };
        let files = sample_load::files(target);
        let intake = self.sample_retries.remove(&id);
        let retry = intake.as_ref().map_or(&[][..], |(pads, _)| pads.as_slice());
        if let Some(update) = self.sample_work.get_mut(&id)
            && update.files == files
            && retry.is_empty()
        {
            update.values = values.clone();
            return true;
        }
        if files == previous.files && retry.is_empty() {
            self.sample_work.remove(&id);
            return self.builder.plugins_mut().apply(values);
        }
        let mut pads = changed_pads(&previous.files, &files);
        pads.extend(retry.iter().copied());
        let previous = previous.clone();
        let dir = self.builder.dir().map(|dir| dir.to_owned());
        let rate = self.rate();
        let cache = self.builder.plugins().sample_cache();
        let generation = intake
            .as_ref()
            .map_or_else(|| Generation::new(id), |(_, load)| *load);
        let retry = intake.map_or_else(Vec::new, |(pads, _)| pads);
        let wanted = files.clone();
        let job = Job::spawn("live-samples", move || {
            generation.mark("worker_start");
            let loaded = sample_load::read(
                wanted,
                &previous,
                &retry,
                dir.as_deref(),
                rate,
                &mut cache.lock().unwrap_or_else(|e| e.into_inner()),
                Some(generation),
            );
            generation.mark("worker_end");
            Ok(loaded)
        });
        self.sample_work.remove(&id);
        match job {
            Ok(job) => {
                self.sample_work.insert(
                    id,
                    Update {
                        files,
                        pads,
                        generation,
                        values: values.clone(),
                        job,
                    },
                );
            }
            Err(error) => report.warnings.push(error),
        }
        true
    }

    pub(super) fn step_samples(&mut self) -> SyncReport {
        let mut report = SyncReport::default();
        let ready: Vec<_> = self
            .sample_work
            .iter()
            .filter_map(|(id, update)| update.job.ready().then_some(*id))
            .collect();
        for id in ready {
            let update = &self.sample_work[&id];
            let current = self
                .structure
                .tracks
                .iter()
                .flat_map(|node| &node.inserts)
                .find(|x| x.id == id && x.runs());
            if !current.is_some_and(|x| sample_load::files(x) == update.files)
                || self.builder.plugins().sample_device(id).is_none()
            {
                self.sample_work.remove(&id);
                continue;
            }
            // Wait for the last published set so its acknowledgement and its errors remain
            // attributable to that set even when there are several rapid edits.
            if self.device_awaiting_samples(id) {
                continue;
            }
            #[cfg(test)]
            if self.sample_test_hold {
                continue;
            }
            let Some(result) = update.job.poll() else {
                continue;
            };
            let update = self.sample_work.remove(&id).expect("ready update");
            match result {
                Ok(mut loaded) => {
                    loaded.pending_pads = update.pads;
                    if self
                        .builder
                        .plugins_mut()
                        .publish_samples(&update.values, loaded)
                    {
                        update.generation.mark("sent");
                    }
                    report.commands += 1;
                }
                Err(error) => self.sample_notices.push((id, error)),
            }
        }
        report
    }

    fn device_awaiting_samples(&self, id: PluginId) -> bool {
        self.builder
            .plugins()
            .sample_device(id)
            .is_some_and(|(handle, loaded)| {
                loaded
                    .generation
                    .is_some_and(|g| handle.files_applied().0 != g.id)
            })
    }

    pub(super) fn samples_waiting_to_send(&self) -> bool {
        let plugins = self.builder.plugins();
        plugins.sample_devices().any(|id| {
            plugins
                .sample_device(id)
                .is_some_and(|(handle, _)| handle.files_pending())
        })
    }

    pub(super) fn samples_busy(&self) -> bool {
        !self.sample_work.is_empty()
            || self
                .builder
                .plugins()
                .sample_devices()
                .any(|id| self.device_awaiting_samples(id))
    }

    pub fn sample_status(&self, id: PluginId, pad: Option<usize>) -> Option<SampleStatus<'_>> {
        if self
            .sample_work
            .get(&id)
            .is_some_and(|update| update.pads.contains(&pad))
        {
            return Some(SampleStatus::Loading);
        }
        let (handle, loaded) = self.builder.plugins().sample_device(id)?;
        if loaded
            .generation
            .is_some_and(|g| handle.files_applied().0 != g.id)
            && loaded.pending_pads.contains(&pad)
        {
            return Some(SampleStatus::Loading);
        }
        loaded
            .failures
            .keys()
            .any(|&index| loaded.files[index].pad == pad)
            .then(|| {
                let previous_name =
                    loaded
                        .files
                        .iter()
                        .zip(&loaded.slots)
                        .find_map(|(file, slot)| {
                            (file.pad == pad)
                                .then_some(slot.as_ref())
                                .flatten()
                                .map(|slot| slot.name.as_str())
                        });
                SampleStatus::Failed { previous_name }
            })
    }

    /// For a failed layer or zone, the name of the retained sample, if any.
    pub fn failed_sample_name(
        &self,
        id: PluginId,
        pad: Option<usize>,
        index: usize,
        requested: &str,
    ) -> Option<Option<&str>> {
        if !matches!(
            self.sample_status(id, pad),
            Some(SampleStatus::Failed { .. })
        ) {
            return None;
        }
        let (_, loaded) = self.builder.plugins().sample_device(id)?;
        let file = loaded.files.get(index)?;
        (file.pad == pad && file.name == requested && loaded.failures.contains_key(&index))
            .then(|| loaded.slots[index].as_ref().map(|slot| slot.name.as_str()))
    }

    pub fn take_sample_notices(&mut self) -> Vec<(PluginId, String)> {
        std::mem::take(&mut self.sample_notices)
    }

    pub(super) fn poll_sample_acks(&mut self) {
        let loader = self.builder.plugins();
        self.sample_acks
            .retain(|id, _| loader.sample_device(*id).is_some());
        for id in loader.sample_devices() {
            let Some((handle, loaded)) = loader.sample_device(id) else {
                continue;
            };
            let Some(generation) = loaded.generation else {
                continue;
            };
            let (applied, elapsed_ns) = handle.files_applied();
            if applied != generation.id || self.sample_acks.get(&id) == Some(&applied) {
                continue;
            }
            self.sample_acks.insert(id, applied);
            generation.log("applied", elapsed_ns.into());
            for (&index, error) in &loaded.failures {
                let file = &loaded.files[index];
                if self
                    .sample_work
                    .get(&id)
                    .is_some_and(|update| update.pads.contains(&file.pad))
                    || !loaded.pending_pads.contains(&file.pad)
                {
                    continue;
                }
                let target = match file.pad {
                    Some(pad) => format!(
                        "{} / レイヤー {}",
                        xirius_params::PAD_NAMES[pad],
                        file.layer + 1
                    ),
                    None => format!("ファイル {}", index + 1),
                };
                self.sample_notices.push((id, format!("{target}: {error}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;
    use xirius_core::session::{RunOptions, Session};
    use xirius_engine::{AudioEngine, NoteKind};

    fn run(song: &mut Session, name: &str, args: Value) -> Value {
        song.run_value(name, args, &RunOptions::human())
            .unwrap()
            .data
    }

    fn kit() -> (Session, TrackId, PluginId) {
        let mut song =
            Session::with_registry(Project::new("kit"), crate::commands::shared_registry());
        crate::commands::attach(&mut song, crate::ext::ExtConfig::default());
        let added = run(
            &mut song,
            "track.add.with-instrument",
            json!({"instrument": "Drum Kit"}),
        );
        (
            song,
            added["id"].as_str().unwrap().parse().unwrap(),
            added["plugin"].as_str().unwrap().parse().unwrap(),
        )
    }

    fn wav(dir: &Path, file: &str, level: f32) -> std::path::PathBuf {
        let path = dir.join(file);
        crate::export::write_wav(&path, &[level; 192], &[level; 192], 48_000, 24).unwrap();
        path
    }

    fn blocks(host: &mut SessionHost, audio: &mut AudioEngine) -> f32 {
        let mut out = [0.0_f32; 1024];
        audio.render(&mut out, 2);
        host.poll();
        out.into_iter().map(f32::abs).fold(0.0, f32::max)
    }

    fn wait_for(mut reached: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !reached() {
            assert!(Instant::now() < until, "audio preparation did not finish");
            std::thread::yield_now();
        }
    }

    fn decodes(host: &SessionHost) -> usize {
        host.builder
            .plugins()
            .sample_cache()
            .lock()
            .unwrap()
            .decodes
    }

    #[test]
    fn first_block_uses_the_latest_notes_without_decoding_the_pad_again() {
        let tmp = tempfile::tempdir().unwrap();
        let a1 = wav(tmp.path(), "a1.wav", 0.5);
        let (mut song, track, kit) = kit();
        let clip = run(
            &mut song,
            "clip.add.midi",
            json!({"track": track, "at": 0, "bars": 1}),
        )["id"]
            .clone();
        let (mut host, mut audio, warnings) =
            SessionHost::start(song.project(), HostConfig::default()).unwrap();
        assert!(warnings.is_empty());
        host.set_windowed();
        host.sample_test_hold = true;
        run(
            &mut song,
            "plugin.samples.load",
            json!({"id": kit, "path": a1, "pad": "A1"}),
        );
        host.sync_later(song.project());
        wait_for(|| host.sample_work[&kit].job.ready());
        assert_eq!(decodes(&host), 1);
        let generation = host.sample_work[&kit].generation.id;

        // Send a press before the audio block can see any result.
        assert!(host.note(
            track,
            NoteKind::On {
                pitch: 36,
                velocity: 1.0
            }
        ));
        assert_eq!(blocks(&mut host, &mut audio), 0.0);

        let first = run(
            &mut song,
            "note.add",
            json!({"clip": clip, "at": 0, "pitch": 36, "length": 960, "velocity": 127}),
        );
        host.sync_later(song.project());
        assert_eq!(host.sample_work[&kit].generation.id, generation);
        assert!(host.play());
        assert!(host.play_pending());
        host.step_swap();
        assert_eq!(blocks(&mut host, &mut audio), 0.0);
        host.sample_test_hold = false;
        wait_for(|| {
            host.step_swap();
            !host.play_pending()
        });
        assert!(matches!(
            host.sample_status(kit, Some(0)),
            Some(SampleStatus::Loading)
        ));
        let first_peak = blocks(&mut host, &mut audio);
        assert!(
            first_peak > 0.1,
            "the first render block must contain the hit"
        );
        assert!(host.sample_status(kit, Some(0)).is_none());
        assert_eq!(decodes(&host), 1);

        // With A1 already available, a different note edited at the start is also heard
        // in the first block, with no sample worker at all.
        assert!(host.stop());
        assert!(host.status().playing, "the audio block has not stopped yet");
        assert!(host.seek_frame(0));
        run(&mut song, "note.delete", json!({"ids": [first["id"]]}));
        run(
            &mut song,
            "note.add",
            json!({"clip": clip, "at": 0, "pitch": 36, "length": 960, "velocity": 64}),
        );
        host.sync_later(song.project());
        assert!(host.sample_work.is_empty());
        assert!(host.play());
        assert!(host.play_pending());
        wait_for(|| {
            host.step_swap();
            !host.play_pending()
        });
        assert!(
            blocks(&mut host, &mut audio) > 0.05,
            "ready A1 also waits for the newest note"
        );
        assert_eq!(decodes(&host), 1);
    }

    #[test]
    fn unreadable_layer_keeps_its_previous_sound_and_other_pads_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let old = wav(tmp.path(), "previous.wav", 0.25);
        let a1 = wav(tmp.path(), "a1.wav", 0.5);
        let broken = tmp.path().join("unreadable.wav");
        std::fs::write(&broken, b"not a WAV").unwrap();
        let (mut song, track, kit) = kit();
        run(
            &mut song,
            "plugin.samples.load",
            json!({"id": kit, "path": old, "pad": "A2"}),
        );
        let (mut host, mut audio, warnings) =
            SessionHost::start(song.project(), HostConfig::default()).unwrap();
        assert!(warnings.is_empty());
        host.set_windowed();
        assert!(host.note(
            track,
            NoteKind::On {
                pitch: 37,
                velocity: 1.0
            }
        ));
        let previous_peak = blocks(&mut host, &mut audio);
        assert!(previous_peak > 0.1);
        assert!(host.note(track, NoteKind::Off { pitch: 37 }));
        blocks(&mut host, &mut audio);

        run(
            &mut song,
            "plugin.samples.load",
            json!({"id": kit, "paths": [{"path": a1}, {"path": broken}], "pad": "A1", "replace": true}),
        );
        let clip = run(
            &mut song,
            "clip.add.midi",
            json!({"track": track, "at": 0, "bars": 1}),
        )["id"]
            .clone();
        run(
            &mut song,
            "note.add",
            json!({"clip": clip, "at": 0, "pitch": 36, "length": 960, "velocity": 127}),
        );
        host.sync_later(song.project());
        wait_for(|| {
            host.step_swap();
            blocks(&mut host, &mut audio);
            !host.swap_pending()
        });
        assert!(host.sample_status(kit, Some(0)).is_none());
        assert!(matches!(
            host.sample_status(kit, Some(1)),
            Some(SampleStatus::Failed {
                previous_name: Some("previous.wav")
            })
        ));
        let samples = &song.project().tracks[&track]
            .inserts
            .iter()
            .find(|plugin| plugin.id == kit)
            .unwrap()
            .samples;
        let index = |name: &str| {
            samples
                .iter()
                .position(|path| path.ends_with(name))
                .unwrap()
        };
        let a1 = index("a1.wav");
        let a2 = index("unreadable.wav");
        assert_eq!(
            host.failed_sample_name(kit, Some(0), a1, &samples[a1]),
            None
        );
        assert_eq!(
            host.failed_sample_name(kit, Some(1), a2, &samples[a2]),
            Some(Some("previous.wav"))
        );
        let notices = host.take_sample_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, kit);
        assert!(
            notices[0].1.starts_with("A2 / レイヤー 1: unreadable.wav "),
            "{notices:?}"
        );
        assert!(host.note(
            track,
            NoteKind::On {
                pitch: 37,
                velocity: 1.0
            }
        ));
        assert_eq!(blocks(&mut host, &mut audio), previous_peak);
        assert!(host.play());
        assert!(blocks(&mut host, &mut audio) > previous_peak);
        assert_eq!(decodes(&host), 3);
    }
}
