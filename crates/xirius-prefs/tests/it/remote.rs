//! A song's copy on another PC (ARC-060) whose preferences and selection are not the song
//! PC's: the edit is filled where it is asked, and both sides make the same song.

use serde_json::{Map, Value, json};
use xirius_core::session::{RunOptions, Session};
use xirius_prefs::{Settings, Shared};

fn session_with(p: xirius_core::Project, shared: &Shared) -> Session {
    let mut s = Session::from_project(p);
    xirius_prefs::attach(&mut s, shared.clone());
    s
}

fn run(s: &mut Session, name: &str, args: Value) -> Value {
    s.run_value(name, args.clone(), &RunOptions::human())
        .unwrap_or_else(|e| panic!("{name} {args}: {e:?}"))
        .data
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

#[test]
fn filled_arguments_make_the_same_edit_whatever_the_settings_and_selection() {
    let mut song = Session::new("remote");
    let t = run(&mut song, "track.add.instrument", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut clips = Vec::new();
    for at in [0, 960, 1920] {
        let c = run(
            &mut song,
            "clip.add.midi",
            json!({"track": t, "at": at, "length": 480}),
        );
        clips.push(c["id"].as_str().unwrap().to_string());
    }
    let start = song.project().clone();

    // The copy closes up after a delete and trims overlapping notes; the song's PC does not.
    let here = Settings::memory().shared();
    let there = Settings::memory().shared();
    let mut copy = session_with(start.clone(), &here);
    let mut host = session_with(start, &there);
    run(&mut copy, "edit.ripple", json!({"on": true}));
    run(
        &mut copy,
        "prefs.set",
        json!({"key": "edit.note.overlap", "value": "trim"}),
    );
    run(&mut host, "edit.ripple", json!({"off": true}));
    // And each has its own selection.
    run(&mut copy, "select.set", json!({"ids": [clips[0]]}));
    run(&mut host, "select.set", json!({"ids": [clips[2]]}));

    let opts = RunOptions::human().filled();
    let edit = |copy: &mut Session, host: &mut Session, name: &str, args: Value| {
        let raw = map(args);
        let filled = copy.filled_args(name, &raw).unwrap();
        // Unfilled, the song's PC would make another song.
        let mut alone = host.save_preview();
        alone.run(name, &raw, &RunOptions::human()).unwrap();
        copy.run(name, &filled, &opts).unwrap();
        assert!(
            alone.project() != copy.project(),
            "{name}: the test shows nothing"
        );
        host.run(name, &filled, &opts).unwrap();
        assert!(host.project() == copy.project(), "{name} {filled:?}");
        filled
    };
    let filled = edit(&mut copy, &mut host, "clip.delete", json!({}));
    assert_eq!(filled["ids"], json!([clips[0]]));
    assert_eq!(filled["ripple"], json!(true));

    let filled = edit(
        &mut copy,
        &mut host,
        "note.put",
        json!({"clip": clips[1], "notes": [
            {"at": 0, "pitch": 60, "length": 480},
            {"at": 240, "pitch": 60, "length": 480},
        ]}),
    );
    assert_eq!(filled["overlap"], json!("trim"));
}

/// Operating Xirius from another device is turned on only by writing it into the settings file
/// (ARC-063): the file's value is read and written back, and the settings screen, which shows
/// every preference of `PREFS`, does not show it.
#[test]
fn remote_control_is_turned_on_only_in_the_settings_file() {
    use xirius_prefs::prefs::{HIDDEN, PREFS, Prefs};
    let off = Prefs::default();
    assert!(!off.bool("remote.preview"), "off unless written");
    let mut problems = Vec::new();
    let file = "[remote]\npreview = true\n".parse().unwrap();
    let on = Prefs::from_toml(&file, &mut problems);
    assert!(problems.is_empty(), "{problems:?}");
    assert!(on.bool("remote.preview"));
    let again = Prefs::from_toml(&on.to_toml().parse().unwrap(), &mut problems);
    assert!(
        again.bool("remote.preview"),
        "kept when the settings are saved"
    );
    for hidden in HIDDEN {
        assert!(
            PREFS.iter().all(|p| p.key != hidden.key),
            "{} is shown",
            hidden.key
        );
    }
}
