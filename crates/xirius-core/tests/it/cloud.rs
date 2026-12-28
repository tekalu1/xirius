//! A service that keeps a song's folder the same on two PCs, for the tests of PRJ-035: a folder
//! for each, and what the service last brought to both. It copies what changed on one side to
//! the other, whole or a few files at a time in any order, and keeps the other side's as
//! `name (1)` where both changed one file, as the real ones do.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use xirius_core::session::holder::{Pc, PcId};

pub type Files = BTreeMap<PathBuf, Vec<u8>>;

/// Every file below `dir`, with what is in it. The lock files and the ones half written are
/// left out: they are nobody's work, and a held one cannot be read.
pub fn files(dir: &Path) -> Files {
    let mut out = BTreeMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        let Ok(entries) = std::fs::read_dir(at) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                left.push(path);
            } else if !name.ends_with(".lock")
                && !name.contains(".tmp")
                && let Ok(bytes) = std::fs::read(&path)
            {
                out.insert(path.strip_prefix(dir).unwrap().to_path_buf(), bytes);
            }
        }
    }
    out
}

pub fn pc(n: u32) -> std::sync::Arc<Pc> {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).unwrap();
    std::sync::Arc::new(Pc::new(id, format!("PC-{n}")))
}

pub struct Cloud {
    pub sides: Vec<PathBuf>,
    /// What each side had of each file when the service last looked at it there.
    seen: Vec<Files>,
    /// The files two sides changed at once.
    pub conflicts: Vec<PathBuf>,
}

impl Cloud {
    /// The folders `sides`; one folder alone is two PCs on a shared drive.
    pub fn new(sides: Vec<PathBuf>) -> Cloud {
        Cloud {
            seen: vec![Files::new(); sides.len()],
            sides,
            conflicts: Vec::new(),
        }
    }

    /// What has changed on `side` since the service looked: the file, and its new bytes (none
    /// when it is gone).
    pub fn changes(&self, side: usize) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let now = files(&self.sides[side]);
        let gone = self.seen[side]
            .keys()
            .filter(|p| !now.contains_key(*p))
            .map(|p| (p.clone(), None));
        now.iter()
            .filter(|(p, bytes)| self.seen[side].get(*p) != Some(*bytes))
            .map(|(p, bytes)| (p.clone(), Some(bytes.clone())))
            .chain(gone)
            .collect()
    }

    /// Takes one file up from `side` as it is now.
    pub fn take_up(&mut self, side: usize, file: &Path, bytes: Option<&Vec<u8>>) {
        match bytes {
            Some(b) => self.seen[side].insert(file.to_path_buf(), b.clone()),
            None => self.seen[side].remove(file),
        };
    }

    /// Brings `bytes` of `file` down to `side`. A file changed there since the service looked is
    /// kept next to it.
    pub fn bring(&mut self, side: usize, file: &Path, bytes: Option<&Vec<u8>>) {
        let path = self.sides[side].join(file);
        let here = std::fs::read(&path).ok();
        if here.as_ref() == bytes {
            self.take_up(side, file, bytes);
            return;
        }
        if here.as_ref() != self.seen[side].get(file) && here.is_some() {
            self.conflicts.push(file.to_path_buf());
            let name = format!(
                "{} (1).{}",
                file.file_stem().unwrap().to_string_lossy(),
                file.extension().unwrap_or_default().to_string_lossy()
            );
            let _ = std::fs::rename(&path, path.with_file_name(name));
        }
        match bytes {
            Some(b) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                // As a service does: whole, under its name at once.
                let tmp = path.with_extension("tmpcloud");
                std::fs::write(&tmp, b).unwrap();
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return;
                }
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        self.take_up(side, file, bytes);
    }

    /// Brings all that changed to every side.
    pub fn sync(&mut self) {
        for from in 0..self.sides.len() {
            for (file, bytes) in self.changes(from) {
                self.take_up(from, &file, bytes.as_ref());
                for to in 0..self.sides.len() {
                    if to != from {
                        self.bring(to, &file, bytes.as_ref());
                    }
                }
            }
        }
    }
}
