//! The song's copy on another PC (ARC-060): the marks of the commands, the arguments filled
//! where a command is asked, the song's delta, and what the song's PC refuses. The run of
//! every history command on a copy and on the song's PC is `core::every_history_command_*`.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use xirius_core::Registry;
use xirius_core::command::{Handler, Remote};
use xirius_core::commands::remote::{MARKS, check_incoming};
use xirius_core::delta::{Patch, SongDelta};
use xirius_core::error::ErrorCode;
use xirius_core::model::Project;
use xirius_core::session::{RunOptions, RunResult, Session};

fn run(s: &mut Session, name: &str, args: Value) -> RunResult {
    s.run_value(name, args.clone(), &RunOptions::human())
        .unwrap_or_else(|e| panic!("{name} {args}: {e:?}"))
}

fn id_of(r: &RunResult) -> String {
    r.data["id"]
        .as_str()
        .or_else(|| r.data["ids"][0].as_str())
        .unwrap_or_else(|| panic!("no id in {:?}", r.data))
        .to_string()
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

/// A long plug-in state, past the 4 KiB the song file cuts out.
fn long_state(seed: u8) -> String {
    let b64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    (0..6000)
        .map(|i| b64[(i * 7 + seed as usize) % 64] as char)
        .collect()
}

/// A song with tracks, clips, notes and a plug-in whose state is long.
fn song() -> (Session, String, String, String) {
    let mut s = Session::new("remote");
    let a = id_of(&run(&mut s, "track.add.instrument", json!({"name": "A"})));
    let b = id_of(&run(&mut s, "track.add.audio", json!({"name": "B"})));
    let clip = id_of(&run(&mut s, "clip.add.midi", json!({"track": a, "at": 0})));
    for i in 0..4 {
        run(
            &mut s,
            "note.add",
            json!({"clip": clip, "at": i * 240, "pitch": 60 + i}),
        );
    }
    let eq = id_of(&run(
        &mut s,
        "plugin.add",
        json!({"track": b, "name": "EQ"}),
    ));
    run(
        &mut s,
        "plugin.state.set",
        json!({"id": eq, "state": long_state(0)}),
    );
    (s, a, clip, eq)
}

#[test]
fn every_command_of_core_has_a_remote_mark() {
    let r = Registry::standard();
    let unmarked: Vec<&str> = r
        .all()
        .iter()
        .filter(|d| d.remote().is_none())
        .map(|d| d.name)
        .collect();
    assert!(
        unmarked.is_empty(),
        "遠隔での扱いの印がありません: {unmarked:?}"
    );
    // The defaults the handler implies.
    for d in r.all() {
        if xirius_core::commands::remote::mark(d.name).is_none() {
            let want = match d.handler {
                Handler::Edit(_) => Remote::Both,
                _ => Remote::Near,
            };
            assert_eq!(d.remote(), Some(want), "{}", d.name);
        }
    }
    let mut names: Vec<&str> = MARKS.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    let before = names.len();
    names.dedup();
    assert_eq!(names.len(), before, "a command is marked twice");
}

#[test]
fn a_session_command_without_a_mark_has_none() {
    let mut defs = Registry::standard().all().to_vec();
    let mut probe = defs
        .iter()
        .find(|d| d.name == "project.save")
        .unwrap()
        .clone();
    probe.name = "probe.unmarked";
    defs.push(probe);
    let r = Registry::from_defs(defs);
    assert_eq!(r.get("probe.unmarked").unwrap().remote(), None);
    let song = Project::new("x");
    let e = check_incoming(&r, "probe.unmarked", &Map::new(), &song).unwrap_err();
    assert_eq!(e.code, ErrorCode::Denied);
}

#[test]
fn the_song_pc_takes_only_what_may_come_from_another() {
    let (s, a, clip, eq) = song();
    let r = s.registry().clone();
    let song = s.project();
    let ok = |name: &str, args: Value| check_incoming(&r, name, &map(args), song);
    let refused = |name: &str, args: Value| {
        let e = ok(name, args.clone()).expect_err(&format!("{name} {args}"));
        assert_eq!(e.code, ErrorCode::Denied, "{name}: {e:?}");
    };
    // An edit, a run on the song's PC.
    ok("note.transpose", json!({"ids": [clip], "by": 1})).unwrap();
    ok("history.undo", json!({})).unwrap();
    ok("edit.copy", json!({"ids": [clip]})).unwrap();
    // What runs on each PC, and what never comes from another.
    refused("prefs.set", json!({"key": "edit.ripple", "value": "true"}));
    refused("select.all", json!({}));
    for name in [
        "project.open",
        "project.save-as",
        "file.trash",
        "clip.import",
        "view.export-run",
        "record.start",
        "ai.batch",
        "app.quit",
        "macro.run",
        "clip.relink",
        "bounce.apply",
    ] {
        refused(name, json!({}));
    }
    assert_eq!(
        ok("nope.nothing", json!({})).unwrap_err().code,
        ErrorCode::UnknownCommand
    );

    // A path: only one the song already names.
    let b = song
        .tracks
        .values()
        .find(|t| t.name == "B")
        .map(|t| t.id.to_string())
        .unwrap();
    refused(
        "clip.add.audio",
        json!({"track": b, "at": 0, "file": "C:/Windows/win.ini"}),
    );
    refused(
        "plugin.samples.add",
        json!({"id": eq, "files": [{"file": "../../secret.wav"}]}),
    );
    refused("project.settings", json!({"media_folder": "/etc"}));
    // A preset is also a file: a remote load takes only what the song names (by name too,
    // until the presets folder's names are checked).
    refused(
        "preset.load",
        json!({"track": b, "preset": "C:/elsewhere/any.xpreset"}),
    );
    // The media folder the song has, and no path at all, pass.
    ok(
        "project.settings",
        json!({"media_folder": song.media.folder}),
    )
    .unwrap();
    ok("project.settings", json!({"sample_rate": 48000})).unwrap();
    let _ = a;
}

#[test]
fn a_path_the_song_names_passes() {
    let (mut s, _, _, eq) = song();
    let b = s
        .project()
        .tracks
        .values()
        .find(|t| t.name == "B")
        .map(|t| t.id.to_string())
        .unwrap();
    run(
        &mut s,
        "clip.add.audio",
        json!({"track": b, "at": 0, "length": 960, "file": "Media/Audio/take.wav"}),
    );
    let r = s.registry().clone();
    let file = json!({"track": b, "at": 1920, "length": 960, "file": "Media/Audio/take.wav"});
    check_incoming(&r, "clip.add.audio", &map(file), s.project()).unwrap();
    // A sample named by a clip may go to a device too, by its alias spelling as well.
    let sample = json!({"id": eq, "files": [{"file": "Media/Audio/take.wav"}]});
    check_incoming(&r, "plugin.samples.add", &map(sample), s.project()).unwrap();
}

#[test]
fn a_preset_by_its_name_may_load_from_afar_and_a_file_of_it_may_not() {
    let (s, a, _, eq) = song();
    let r = s.registry().clone();
    let load = |preset: &str| {
        let args = json!({"track": a, "of": eq, "preset": preset});
        check_incoming(&r, "preset.load", &map(args), s.project())
    };
    // A name: one of the song PC's own presets, found in its own folder.
    for name in ["Bright", "ボーカルを明るく", "v1.2"] {
        load(name).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    }
    // A file, or what climbs or names a drive, is a path the song does not name.
    for file in [
        "C:/presets/Bright.xpreset",
        "../Bright",
        "presets\\Bright",
        "Bright.XPRESET",
        "C:Bright",
        "..",
    ] {
        let e = load(file).expect_err(file);
        assert_eq!(e.code, ErrorCode::Denied, "{file}: {e:?}");
    }
}

#[test]
fn filled_arguments_make_the_same_edit_whatever_is_selected() {
    let (host, a, clip, _) = song();
    let mut host = host;
    let mut copy = Session::from_project(host.project().clone());
    let notes: Vec<String> = copy
        .project()
        .tracks
        .values()
        .flat_map(|t| &t.clips)
        .flat_map(|c| c.notes())
        .map(|n| n.id.to_string())
        .collect();
    // Each side has its own selection.
    run(
        &mut copy,
        "select.set",
        json!({"ids": [notes[0], notes[1]]}),
    );
    run(&mut host, "select.set", json!({"ids": [notes[3]]}));

    let raw = map(json!({"by": 12}));
    let filled = copy.filled_args("note.transpose", &raw).unwrap();
    assert_eq!(filled["ids"], json!([notes[0], notes[1]]));
    let opts = RunOptions::human().filled();
    copy.run("note.transpose", &filled, &opts).unwrap();
    // Without the filled arguments the song's PC would transpose its own selection.
    let mut unfilled = host.save_preview();
    unfilled
        .run("note.transpose", &raw, &RunOptions::human())
        .unwrap();
    assert!(unfilled.project() != copy.project());
    host.run("note.transpose", &filled, &opts).unwrap();
    assert!(host.project() == copy.project());

    // The copy's copy takes its own selection too; pasting it pastes the same on both.
    let filled = copy.filled_args("edit.copy", &Map::new()).unwrap();
    copy.run("edit.copy", &filled, &opts).unwrap();
    host.run("edit.copy", &filled, &opts).unwrap();
    let paste = copy
        .filled_args("edit.paste", &map(json!({"clip": clip, "at": 1920})))
        .unwrap();
    copy.run("edit.paste", &paste, &opts).unwrap();
    host.run("edit.paste", &paste, &opts).unwrap();
    assert!(host.project() == copy.project());
    let _ = a;
}

#[test]
fn the_delta_makes_the_song_it_was_taken_from() {
    let empty = Session::new("remote").project().clone();
    let (mut s, a, clip, eq) = song();
    let full = s.project().clone();

    // From nothing: every track, and the plug-in's state cut out by its hash.
    let d = SongDelta::between(&empty, &full).unwrap();
    assert_eq!(d.blobs.len(), 1, "the long state is cut out");
    let text = serde_json::to_string(&d).unwrap();
    assert_eq!(
        text.matches(&long_state(0)).count(),
        1,
        "the state travels once"
    );
    let back: SongDelta = serde_json::from_str(&text).unwrap();
    assert!(back.apply(&empty).unwrap() == full);

    // One note moves: only its track, and only what changed in it.
    run(&mut s, "note.transpose", json!({"ids": [clip], "by": 1}));
    let moved = s.project().clone();
    let d = SongDelta::between(&full, &moved).unwrap();
    assert_eq!(d.tracks.len(), 1);
    assert!(matches!(d.tracks.values().next(), Some(Patch::Fields(_))));
    assert!(d.blobs.is_empty());
    assert!(d.fields.keys().all(|f| f == "next_id"), "{:?}", d.fields);
    let applied = d.apply(&full).unwrap();
    assert!(applied == moved);
    // The tracks it does not name are the very ones it was applied to.
    for (id, t) in &applied.tracks {
        if id.to_string() != a {
            assert!(Arc::ptr_eq(t, &full.tracks[id]), "{id} was not passed over");
        }
    }
    assert!(SongDelta::between(&moved, &moved).unwrap().is_empty());

    // A new state of the plug-in: the side that has the text need not be sent it.
    run(
        &mut s,
        "plugin.state.set",
        json!({"id": eq, "state": long_state(1)}),
    );
    let after = s.project().clone();
    let mut d = SongDelta::between(&moved, &after).unwrap();
    let (hash, sent) = d
        .blobs
        .iter()
        .next()
        .map(|(h, t)| (h.clone(), t.clone()))
        .unwrap();
    d.forget_blobs(|h| h == hash);
    assert!(d.blobs.is_empty());
    assert_eq!(d.apply(&moved).unwrap_err().code, ErrorCode::Corrupt);
    let known = |h: &str| (h == hash).then(|| sent.clone());
    assert!(d.apply_with(&moved, known).unwrap() == after);
    // A text that is not the one its hash names is refused.
    let wrong = |h: &str| (h == hash).then(|| long_state(2));
    assert_eq!(
        d.apply_with(&moved, wrong).unwrap_err().code,
        ErrorCode::Corrupt
    );

    // Taken back: the old state, a track deleted.
    run(&mut s, "track.delete", json!({"ids": [a]}));
    let gone = s.project().clone();
    let d = SongDelta::between(&after, &gone).unwrap();
    assert!(d.tracks.values().any(|p| *p == Patch::Remove));
    assert!(d.apply(&after).unwrap() == gone);
    let d = SongDelta::between(&gone, &full).unwrap();
    assert!(d.apply(&gone).unwrap() == full);
}

#[test]
fn the_copy_follows_an_undo_and_hands_out_the_same_ids() {
    let (mut host, a, clip, _) = song();
    let mut copy = Session::from_project(host.project().clone());
    let opts = RunOptions::human().filled();
    let edit = |copy: &mut Session, host: &mut Session, name: &str, args: Value| {
        let filled = copy.filled_args(name, &map(args)).unwrap();
        let r = copy.run(name, &filled, &opts).unwrap();
        host.run(name, &filled, &opts).unwrap();
        assert!(host.project() == copy.project(), "{name}");
        r
    };
    edit(
        &mut copy,
        &mut host,
        "track.add.audio",
        json!({"name": "C"}),
    );
    // An undo runs where the song is; the copy takes its delta. The ids handed out next
    // stay past the undone track's on both.
    let before = host.project().clone();
    host.undo(1).unwrap();
    copy.follow(&SongDelta::between(&before, host.project()).unwrap())
        .unwrap();
    assert!(host.project() == copy.project());
    edit(
        &mut copy,
        &mut host,
        "track.add.audio",
        json!({"name": "D"}),
    );
    edit(
        &mut copy,
        &mut host,
        "note.add",
        json!({"clip": clip, "at": 1200, "pitch": 70}),
    );
    let _ = a;
}

#[test]
fn a_song_shows_before_its_long_texts_and_is_whole_once_they_arrive() {
    let (s, ..) = song();
    let p = s.project_arc();
    let mut whole = SongDelta::between(&Project::new(""), &p).unwrap();
    let texts = std::mem::take(&mut whole.blobs);
    assert_eq!(texts.len(), 1, "the plug-in's state is the long text");
    // Without its texts the song cannot be made whole, but it can be shown.
    assert!(whole.apply(&Project::new("")).is_err());
    let shown = whole.apply_waiting(&Project::new(""), |_| None).unwrap();
    let waits = xirius_core::delta::waiting_in(&shown).unwrap();
    assert_eq!(waits, texts.keys().cloned().collect());
    assert_eq!(shown.tracks.len(), p.tracks.len());
    // A text that is not the one named is not taken.
    let wrong = xirius_core::delta::fill_waiting(&shown, |_| Some("x".into())).unwrap();
    assert_eq!(xirius_core::delta::waiting_in(&wrong).unwrap(), waits);
    let filled = xirius_core::delta::fill_waiting(&shown, |h| texts.get(h).cloned()).unwrap();
    assert!(xirius_core::delta::waiting_in(&filled).unwrap().is_empty());
    assert_eq!(filled.content_hash(), p.content_hash());
}

/// The song a drag on another PC sounds: `song` with what `edit` makes of a copy.
fn dragged(song: &Session, edit: impl FnOnce(&mut Session)) -> Project {
    let mut copy = Session::from_project(song.project().clone());
    edit(&mut copy);
    copy.project().clone()
}

#[test]
fn a_drag_within_the_song_sounds() {
    use xirius_core::commands::remote::within_song;
    let (s, a, _, eq) = song();
    let heard = dragged(&s, |c| {
        run(c, "track.volume.set", json!({"ids": [a], "db": -6.0}));
        run(c, "plugin.bypass", json!({"ids": [eq]}));
    });
    assert!(within_song(s.project(), &heard));
}

#[test]
fn a_drag_naming_a_file_the_song_does_not_is_not_sounded() {
    use xirius_core::commands::remote::within_song;
    let (s, _, _, _) = song();
    let b = s
        .project()
        .tracks
        .values()
        .find(|t| t.name == "B")
        .unwrap()
        .id
        .to_string();
    let heard = dragged(&s, |c| {
        run(
            c,
            "clip.add.audio",
            json!({"track": b, "at": 0, "length": 960, "file": "Media/Audio/elsewhere.wav"}),
        );
    });
    assert!(!within_song(s.project(), &heard));
    let mut moved = s.project().clone();
    moved.media.folder = "../Other".into();
    assert!(!within_song(s.project(), &moved), "another media folder");
}

/// The track `B` of `song`, to change.
fn on_b(song: &mut Project) -> &mut xirius_core::model::Track {
    let id = song.tracks.values().find(|t| t.name == "B").unwrap().id;
    Arc::make_mut(song.tracks.get_mut(&id).unwrap())
}

#[test]
fn a_drag_naming_a_plug_in_the_song_does_not_is_not_sounded() {
    use xirius_core::commands::remote::within_song;
    let (s, _, _, _) = song();
    let base = s.project().clone();
    let eq = base
        .tracks
        .values()
        .flat_map(|t| &t.inserts)
        .next()
        .unwrap()
        .clone();
    for change in [
        |x: &mut xirius_core::model::Plugin| x.format = "vst3".into(),
        |x: &mut xirius_core::model::Plugin| x.uid = "another".into(),
        |x: &mut xirius_core::model::Plugin| x.name = "Another".into(),
        |x: &mut xirius_core::model::Plugin| x.state = Some("not this song's".into()),
    ] {
        let mut heard = base.clone();
        let mut x = eq.clone();
        change(&mut x);
        on_b(&mut heard).inserts[0] = x.clone();
        assert!(!within_song(s.project(), &heard), "{x:?}");
    }
    // A second of the same plug-in, with the state the song has, is the song's own.
    let mut twice = base.clone();
    let mut copy = eq.clone();
    copy.id = xirius_core::id::PluginId(999_999);
    on_b(&mut twice).inserts.push(copy);
    assert!(within_song(s.project(), &twice));
}

#[test]
fn a_drag_naming_a_network_path_is_not_sounded() {
    use xirius_core::commands::remote::within_song;
    let (s, _, _, _) = song();
    let b = s
        .project()
        .tracks
        .values()
        .find(|t| t.name == "B")
        .unwrap()
        .id
        .to_string();
    let heard = dragged(&s, |c| {
        run(
            c,
            "clip.add.audio",
            json!({"track": b, "at": 0, "length": 960, "file": r"\server\share\take.wav"}),
        );
    });
    assert!(!within_song(s.project(), &heard));
    let mut moved = s.project().clone();
    moved.media.folder = r"\server\share\Media".into();
    assert!(!within_song(s.project(), &moved));
}
