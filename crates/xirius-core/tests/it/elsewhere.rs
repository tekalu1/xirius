//! A song another PC has open, in a folder a service keeps the same on both (Issue #275). The
//! other PC's files are here as the service brings them: its `session.lock`, which says a
//! number only, and its mark in a folder of its own, which says whose it is. No lock of the OS
//! is held here, as none reaches another PC.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
use xirius_core::Project;
use xirius_core::session::holder::{Pc, PcId};
use xirius_core::session::{RunOptions, Session};
use xirius_core::store::{Store, VersionKind};

const OTHER_PC: &str = "Studio PC";

fn add(s: &mut Session, name: &str) {
    s.run_value(
        "track.add.audio",
        json!({ "name": name }),
        &RunOptions::human(),
    )
    .unwrap();
}

/// Leaves in `dir` a song another PC has open: saved with one track, one more added since.
fn open_on_another_pc(dir: &Path) {
    let id = PcId::parse("4f1c09b27ae3").unwrap();
    let mut s = Session::from_project(Project::new("Night Walk"))
        .on_pc(std::sync::Arc::new(Pc::new(id, OTHER_PC)));
    s.save_as(dir).unwrap();
    add(&mut s, "saved");
    s.save().unwrap();
    add(&mut s, "not saved");
    // Its files stay as they are while it has the song open, and no lock of it is seen here.
    s.simulate_crash();
    std::fs::write(dir.join("session.lock"), "4242").unwrap();
    // Written out here, so that a change of the format on the disk is seen.
    let mark = dir.join("pc-4f1c09b27ae3").join("open.json");
    let text = json!({
        "format": 1,
        "pc": "4f1c09b27ae3",
        "name": OTHER_PC,
        "files": "song",
        "turn": 1,
        "opening": "9d0c5f0e6a7b4c1f8e2d3a4b5c6d7e8f",
        "state": "open",
        "at_ms": 1_798_430_000_000_u64,
    });
    std::fs::write(mark, text.to_string()).unwrap();
}

/// Every file below `dir`, with what is in it.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                left.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

#[test]
fn a_song_open_on_another_pc_is_not_taken_for_one_that_went_down() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    open_on_another_pc(&dir);

    if let Ok(s) = Session::open(&dir) {
        assert!(
            s.recovery().is_none(),
            "taken for a song that went down here: {:?}",
            s.notices
        );
    }
    let versions = Store::new(&dir).list_versions().unwrap();
    assert!(
        versions.iter().all(|v| v.kind != VersionKind::BeforeCrash),
        "{versions:?}"
    );
}

#[test]
fn opening_a_song_another_pc_has_open_names_that_pc_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    open_on_another_pc(&dir);
    let before = files(&dir);

    let refused = Session::open(&dir).err().map(|e| e.message);

    let after = files(&dir);
    let changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|p| before.get(*p) != after.get(*p))
        .map(|p| p.strip_prefix(&dir).unwrap())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(
        changed.is_empty(),
        "written over the other PC's: {changed:?}"
    );
    let refused = refused.expect("the song was opened though another PC has it open");
    assert!(refused.contains(OTHER_PC), "{refused}");
}
