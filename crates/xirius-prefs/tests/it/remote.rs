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

/// Operating Xirius from another device needs nothing in the settings file (UI-391). A file from
/// while it was tried out, with `remote.preview` on or off, reads without a word, and the next
/// save leaves it out; the relay beside it stays. The settings screen, which shows every
/// preference of `PREFS`, does not show the relay.
#[test]
fn the_preview_switch_of_an_older_file_is_dropped_without_a_word() {
    use xirius_prefs::prefs::{HIDDEN, PREFS, Prefs};
    const RELAY: &str = "https://relay.example.invalid";
    let read = |text: &str| {
        let mut problems = Vec::new();
        let prefs = Prefs::from_toml(&text.parse().unwrap(), &mut problems);
        assert_eq!(problems, Vec::<String>::new(), "{text}");
        prefs
    };
    let without = read(&format!(
        "[remote]
relay = \"{RELAY}\"
"
    ));
    assert_eq!(without.text("remote.relay"), RELAY);
    for preview in [true, false] {
        let old = read(&format!(
            "[remote]
preview = {preview}
relay = \"{RELAY}\"
"
        ));
        assert_eq!(old.text("remote.relay"), RELAY);
        assert_eq!(old.to_toml(), without.to_toml(), "preview = {preview}");
        assert!(!old.to_toml().contains("preview"));
    }
    for hidden in HIDDEN {
        assert!(
            PREFS.iter().all(|p| p.key != hidden.key),
            "{} is shown",
            hidden.key
        );
    }
}
