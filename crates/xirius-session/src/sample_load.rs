//! Sample file identity, fallback and diagnostics shared by live edits and plan builds.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use xirius_core::id::PluginId;
use xirius_core::model::Plugin;
use xirius_engine::stock::files::FileSlot;

use crate::wav::WavCache;

#[derive(Clone, Copy, Debug)]
pub struct Generation {
    pub(crate) id: u64,
    pub(crate) received: Instant,
}

impl Generation {
    pub fn new(plugin: PluginId) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let this = Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            received: Instant::now(),
        };
        this.log("received", 0);
        xirius_engine::crash::note(&format!(
            "sample_load generation={} plugin={plugin}",
            this.id
        ));
        this
    }

    pub(crate) fn log(self, phase: &str, elapsed_ns: u128) {
        xirius_engine::crash::note(&format!(
            "sample_load generation={} phase={phase} ms={:.3}",
            self.id,
            elapsed_ns as f64 / 1_000_000.0,
        ));
    }

    pub(crate) fn mark(self, phase: &str) {
        self.log(phase, self.received.elapsed().as_nanos());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct File {
    pub name: String,
    pub pad: Option<usize>,
    pub layer: usize,
}

pub(crate) fn files(plugin: &Plugin) -> Vec<File> {
    let Some(def) = plugin.builtin() else {
        return Vec::new();
    };
    let mut layers = [0; xirius_params::PADS];
    plugin
        .samples
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let pad = (!def.per_pad.is_empty()).then(|| def.file_pad(&plugin.params, index));
            let layer = pad.map_or(index, |pad| {
                let next = layers[pad];
                layers[pad] += 1;
                next
            });
            File {
                name: name.clone(),
                pad,
                layer,
            }
        })
        .collect()
}

#[derive(Clone, Default)]
pub(crate) struct Loaded {
    pub files: Vec<File>,
    pub slots: Vec<Option<FileSlot>>,
    pub pending_pads: Vec<Option<usize>>,
    pub failures: BTreeMap<usize, String>,
    pub generation: Option<Generation>,
    home: Option<std::path::PathBuf>,
    rate: u32,
}

pub(crate) fn read(
    files: Vec<File>,
    previous: &Loaded,
    retry: &[Option<usize>],
    dir: Option<&Path>,
    rate: u32,
    cache: &mut WavCache,
    generation: Option<Generation>,
) -> Loaded {
    let empty = Loaded::default();
    let previous = if previous.rate == rate && previous.home.as_deref() == dir {
        previous
    } else {
        &empty
    };
    let mut loaded = Loaded {
        slots: Vec::with_capacity(files.len()),
        files,
        generation,
        home: dir.map(Path::to_owned),
        rate,
        ..Default::default()
    };
    // Claim unchanged files first. Layer indexes can shift when a file is removed.
    let mut used = vec![false; previous.files.len()];
    let unchanged: Vec<_> = loaded
        .files
        .iter()
        .map(|file| {
            let old = previous.files.iter().enumerate().position(|(i, prior)| {
                !used[i] && prior.pad == file.pad && prior.name == file.name
            });
            if let Some(i) = old {
                used[i] = true;
            }
            old
        })
        .collect();
    for (index, (file, old)) in loaded.files.iter().zip(unchanged).enumerate() {
        if let Some(old) = old
            && !retry.contains(&file.pad)
        {
            loaded.slots.push(previous.slots[old].clone());
            if let Some(error) = previous.failures.get(&old) {
                loaded.failures.insert(index, error.clone());
            }
            continue;
        }
        let name = Path::new(&file.name);
        let path = dir
            .filter(|_| !name.is_absolute())
            .map_or_else(|| name.to_owned(), |dir| dir.join(name));
        let leaf = name
            .file_name()
            .unwrap_or(name.as_os_str())
            .to_string_lossy();
        match cache.load_slot(&path, rate, leaf.to_string()) {
            Ok(slot) => loaded.slots.push(Some(slot)),
            Err(error) => {
                let error = error
                    .strip_prefix(path.to_string_lossy().as_ref())
                    .map(|reason| format!("{leaf}{reason}"))
                    .unwrap_or(error);
                loaded.failures.insert(index, error);
                let prior = old.or_else(|| {
                    previous.files.iter().enumerate().position(|(i, prior)| {
                        !used[i] && prior.pad == file.pad && prior.layer == file.layer
                    })
                });
                if let Some(i) = prior {
                    used[i] = true;
                }
                loaded
                    .slots
                    .push(prior.and_then(|i| previous.slots[i].clone()));
            }
        }
    }
    loaded
}
