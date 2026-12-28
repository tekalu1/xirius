//! PRJ-036: a song several PCs open. A take or a bounce made in a PC's own place is named after
//! that PC, as the others' may not have come yet; the recordings the others name are not cleaned
//! up; and a PC's folder is the song's data. One folder stands for the two a service keeps the
//! same. The recycle bin is a folder of the test, and nothing opens a device.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xirius_core::command::Author;
use xirius_core::model::Project;
use xirius_core::session::holder::{Pc, PcId};
use xirius_core::session::{RunOptions, RunResult, Session, keep_received};
use xirius_core::store::{Store, VersionKind};
use xirius_session::cleanup::{self, Closed, Trash};
use xirius_session::commands::{self, shared_registry};
use xirius_session::ext::{ExtConfig, ExtExtras};
use xirius_session::output::OutputMode;

fn pc(n: u32) -> Arc<Pc> {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).unwrap();
    Arc::new(Pc::new(id, format!("PC-{n}")))
}

fn run(s: &mut Session, name: &str, args: Value) -> RunResult {
    commands::run(
        s,
        None,
        name,
        args.as_object().unwrap(),
        &RunOptions::human(),
    )
    .unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

fn bin(root: &Path) -> Trash {
    let bin = root.join("bin");
    Arc::new(move |p: &Path| {
        std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
        std::fs::rename(p, bin.join(p.file_name().unwrap())).map_err(|e| e.to_string())
    })
}

fn attach(s: &mut Session, root: &Path) {
    commands::attach_with(
        s,
        ExtConfig {
            output: OutputMode::Silent { paced: true },
            ..ExtConfig::default()
        },
        ExtExtras {
            trash: Some(bin(root)),
            ..ExtExtras::default()
        },
    );
}

/// A song this PC made, with an armed track `Vox`, saved and closed.
fn made_here(root: &Path) -> PathBuf {
    let dir = root.join("song");
    let mut s = Session::with_registry(Project::new("song"), shared_registry()).on_pc(pc(1));
    attach(&mut s, root);
    s.save_as(&dir).unwrap();
    let t = run(&mut s, "track.add.audio", json!({ "name": "Vox" }));
    run(
        &mut s,
        "track.arm",
        json!({ "ids": [t.data["id"]], "on": true }),
    );
    s.save().unwrap();
    dir
}

fn open(dir: &Path, root: &Path, n: u32) -> Session {
    let mut s = Session::open_as(dir, shared_registry(), pc(n), None).unwrap();
    attach(&mut s, root);
    s
}

fn vox(s: &Session) -> String {
    let t = s.project().tracks.values().find(|t| t.name == "Vox");
    t.unwrap().id.to_string()
}

/// Records a moment on `Vox`: the file, relative to the song's folder.
fn record(s: &mut Session) -> String {
    let id = vox(s);
    run(s, "track.arm", json!({ "ids": [id], "on": true }));
    run(s, "record.start", json!({ "at": "1.1.0" }));
    let begun = Instant::now();
    while run(s, "transport.status", json!({})).data["frame"]
        .as_u64()
        .unwrap_or(0)
        < 7_200
    {
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "it does not play"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let r = run(s, "record.stop", json!({}));
    r.data["takes"][0]["file"]
        .as_str()
        .unwrap_or_else(|| panic!("no take in {:?}", r.data))
        .to_string()
}

fn cleaned(s: &mut Session, dry: bool) -> Vec<String> {
    let mut opts = RunOptions::human();
    opts.dry_run = dry;
    let r = commands::run(s, None, "project.cleanup", &Default::default(), &opts).unwrap();
    r.data[if dry { "files" } else { "moved" }]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn audio_made_in_a_place_of_its_own_is_named_after_the_pc_and_the_first_pc_s_as_ever() {
    let root = tempfile::tempdir().unwrap();
    let dir = made_here(root.path());
    let mut s = open(&dir, root.path(), 1);
    assert_eq!(record(&mut s), "Media/Recordings/Vox-1.wav");
    s.save().unwrap();
    drop(s);

    // The first PC's take may not have come yet: the second one's has a name of its own.
    let mut s = open(&dir, root.path(), 2);
    assert_eq!(record(&mut s), "Media/Recordings/Vox-000002-1.wav");
    let id = vox(&s);
    let r = run(&mut s, "track.bounce", json!({ "ids": [id] }));
    let made: Vec<String> = std::fs::read_dir(dir.join("Media/Bounces"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(made.len(), 1, "{:?}", r.data);
    assert!(made[0].ends_with("-000002-1.wav"), "{made:?}");
}

#[test]
fn a_song_another_pc_opened_is_not_cleaned_up_by_itself_once_it_is_closed() {
    let root = tempfile::tempdir().unwrap();
    let dir = made_here(root.path());
    let stray = dir.join("Media/Recordings/stray.wav");
    std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
    std::fs::write(&stray, b"RIFF").unwrap();
    let s = open(&dir, root.path(), 2);
    let project = Arc::new(s.project().clone());
    drop(s);

    let closed = Closed::new(project.clone(), dir.clone(), bin(root.path()));
    let out = closed.run(&AtomicBool::new(false)).unwrap();
    assert_eq!(out.data["moved"], json!([]), "{}", out.message);
    assert!(stray.exists());
    // Asked for, it goes.
    let mut s = open(&dir, root.path(), 2);
    assert_eq!(cleaned(&mut s, false), ["Media/Recordings/stray.wav"]);
    assert!(!stray.exists());
}

/// The history of the first PC, a draft of it, and a song handed over that nobody has opened.
#[test]
fn a_recording_only_another_pc_s_files_name_stays_when_the_cleanup_is_asked_for() {
    let root = tempfile::tempdir().unwrap();
    let dir = made_here(root.path());
    let mut s = open(&dir, root.path(), 1);
    let in_history = record(&mut s);
    s.save().unwrap();
    let with_take = s.project().clone();
    let clip = with_take
        .tracks
        .values()
        .flat_map(|t| &t.clips)
        .next()
        .unwrap()
        .id
        .to_string();
    run(&mut s, "clip.delete", json!({ "ids": [clip] }));
    s.save().unwrap();
    drop(s);

    let named = |file: &str| {
        let text = serde_json::to_string(&with_take).unwrap();
        let p: Project = serde_json::from_str(&text.replace(&in_history, file)).unwrap();
        std::fs::copy(dir.join(&in_history), dir.join(file)).unwrap();
        p
    };
    let in_draft = "Media/Recordings/Draft-1.wav";
    let p = named(in_draft);
    Store::new(&dir)
        .add_version(90, "draft", VersionKind::Auto, &p)
        .unwrap();
    let handed = "Media/Recordings/Handed-1.wav";
    let p = named(handed);
    keep_received(&dir, pc(3).id, "0123", 1, &p).unwrap();
    std::fs::write(dir.join("Media/Recordings/stray.wav"), b"RIFF").unwrap();

    let mut s = open(&dir, root.path(), 2);
    assert!(
        !serde_json::to_string(s.project())
            .unwrap()
            .contains("Recordings/"),
        "nothing here names them"
    );
    assert_eq!(cleaned(&mut s, true), ["Media/Recordings/stray.wav"]);
    assert_eq!(cleaned(&mut s, false), ["Media/Recordings/stray.wav"]);
    for f in [in_history.as_str(), in_draft, handed] {
        assert!(dir.join(f).exists(), "{f}");
    }

    // A list of another PC that cannot be read stops it: what it names is not known.
    std::fs::write(dir.join("Media/Recordings/stray.wav"), b"RIFF").unwrap();
    std::fs::write(dir.join("versions/index.json"), b"{").unwrap();
    let e = cleanup::unused(s.project(), &dir, cleanup::Own::default()).unwrap_err();
    assert!(e.message.contains("何も移動しません"), "{}", e.message);
}

#[test]
fn a_pc_s_folder_is_the_song_s_data() {
    let root = tempfile::tempdir().unwrap();
    let dir = made_here(root.path());
    let mut s = open(&dir, root.path(), 2);
    let e = commands::run(
        &mut s,
        None,
        "file.trash",
        json!({ "path": pc(1).id.folder() }).as_object().unwrap(),
        &RunOptions {
            author: Author::Human,
            ..RunOptions::human()
        },
    )
    .unwrap_err();
    assert!(e.message.contains("曲のデータ"), "{}", e.message);
    assert!(dir.join(pc(1).id.folder()).is_dir());
}
