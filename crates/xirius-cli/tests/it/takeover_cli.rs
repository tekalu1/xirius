//! PRJ-036 through the `xirius` program: a song another PC has open is not opened, and one another
//! PC takes while `xirius batch` runs is let go between two lines. This process is the other PC;
//! the program is this one. Nothing here opens a device or makes a sound.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde_json::json;
use xirius_core::session::holder::{Marks, Pc, PcId};
use xirius_core::session::{RunOptions, Session};
use xirius_core::store::{Store, VersionKind};
use xirius_core::{Project, Registry};

struct Song {
    tmp: tempfile::TempDir,
}

impl Song {
    fn new() -> Song {
        let song = Song {
            tmp: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(song.tmp.path().join("config")).unwrap();
        let mut s = Session::from_project(Project::new("Night Walk")).on_pc(other());
        s.save_as(song.dir()).unwrap();
        s.run_value(
            "track.add.audio",
            json!({ "name": "saved" }),
            &RunOptions::human(),
        )
        .unwrap();
        s.save().unwrap();
        song
    }

    fn dir(&self) -> PathBuf {
        self.tmp.path().join("song")
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_xirius"));
        c.env_remove("XIRIUS_SONG")
            .env("XIRIUS_CONFIG_DIR", self.tmp.path().join("config"))
            .env("XIRIUS_TRASH_DIR", self.tmp.path().join("bin"))
            .current_dir(self.tmp.path())
            .arg("--song")
            .arg(self.dir())
            .args(args);
        c
    }

    fn take(&self, agreed: Option<&str>) -> Session {
        Session::open_as(self.dir(), Arc::new(Registry::standard()), other(), agreed).unwrap()
    }
}

fn other() -> Arc<Pc> {
    Arc::new(Pc::new(PcId::parse("4f1c09b27ae3").unwrap(), "Studio PC"))
}

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        for path in std::fs::read_dir(at).unwrap().map(|e| e.unwrap().path()) {
            if path.is_dir() {
                left.push(path);
            } else if path.extension().is_none_or(|e| e != "lock") {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

#[test]
fn a_song_open_on_another_pc_is_refused_with_its_name_and_nothing_is_written() {
    let song = Song::new();
    let _open = song.take(None);
    let before = files(&song.dir());
    for args in [
        &["track.list"][..],
        &["track.add.audio", "--name", "x"][..],
        &["project.save"][..],
    ] {
        let out = song.cmd(args).output().unwrap();
        let told = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{args:?}");
        assert!(told.contains("Studio PC で開いたままです"), "{told}");
        assert!(told.contains("画面で開くと引き継げます"), "{told}");
    }
    assert_eq!(files(&song.dir()), before);
}

#[test]
fn a_song_taken_while_a_batch_runs_is_let_go_between_two_lines_with_a_draft() {
    let song = Song::new();
    let mut child = song
        .cmd(&["--json", "batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = child.stdin.take().unwrap();
    let mut from = BufReader::new(child.stdout.take().unwrap());
    writeln!(to, "track.add.audio --name from-the-batch").unwrap();
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    assert!(!line.is_empty(), "the first line was not answered");

    // The other PC takes the song, as after a person agreed to it there.
    let marks = Marks::read(&song.dir()).unwrap();
    let theirs = marks
        .elsewhere(other().id)
        .expect("the program has it")
        .clone();
    let mut mine = song.take(Some(&theirs.opening));
    mine.save().unwrap();
    let shared = ["project.json", "manifest.toml", "cli-selection.json"]
        .map(|f| std::fs::read(song.dir().join(f)).ok());

    // The program may have ended before the pipe is written: that is what is looked for.
    let _ = writeln!(to, "track.add.audio --name too-late");
    let _ = writeln!(to, "project.save");
    drop(to);
    let mut told = String::new();
    from.read_to_string(&mut told).unwrap();
    let out = child.wait_with_output().unwrap();
    told.push_str(&String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success());
    assert!(told.contains("Studio PC で開いたままです"), "{told}");
    assert_eq!(
        ["project.json", "manifest.toml", "cli-selection.json"]
            .map(|f| std::fs::read(song.dir().join(f)).ok()),
        shared
    );
    let store = Store::new(song.dir());
    let kept = store.list_versions().unwrap().into_iter().any(|v| {
        v.kind == VersionKind::Auto
            && store
                .read_version(&v.id)
                .unwrap()
                .tracks
                .values()
                .any(|t| t.name == "from-the-batch")
    });
    assert!(kept, "what the batch did is a draft");
}

/// The transport and the recorder are not the song's own commands: they are refused all the same
/// once the song is let go, or what is recorded would have no song to go to.
#[test]
fn nothing_is_played_or_recorded_once_the_song_is_let_go() {
    let song = Song::new();
    let mut child = song
        .cmd(&["--json", "play", "--no-device", "--unpaced"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = child.stdin.take().unwrap();
    let mut from = BufReader::new(child.stdout.take().unwrap());
    writeln!(to, "track.add.audio --name first").unwrap();
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    assert!(!line.is_empty(), "the first line was not answered");
    let marks = Marks::read(&song.dir()).unwrap();
    let theirs = marks
        .elsewhere(other().id)
        .expect("the program has it")
        .clone();
    let _mine = song.take(Some(&theirs.opening));

    let lines = ["transport.play", "record.start", "record.stop", "play"];
    for line in lines {
        writeln!(to, "{line}").unwrap();
    }
    drop(to);
    let mut told = String::new();
    from.read_to_string(&mut told).unwrap();
    let out = child.wait_with_output().unwrap();
    told.push_str(&String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success());
    let refused = told.matches("行目で停止しました").count();
    assert_eq!(refused, lines.len(), "{told}");
}
