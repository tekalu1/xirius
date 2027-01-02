//! REC-027: a MIDI take with a target goes into the clip it overlaps, in the same one
//! `record.take.add` step (so one undo puts the notes and the clip's length back).

use serde_json::{Value, json};
use xirius_core::id::{ClipId, TrackId};
use xirius_core::model::{Clip, CtrlKind};
use xirius_core::session::{RunOptions, Session};

fn run(s: &mut Session, name: &str, args: Value) -> Value {
    s.run_value(name, args.clone(), &RunOptions::human())
        .unwrap_or_else(|e| panic!("{name} {args}: {e:?}"))
        .data
}

fn id_of(v: &Value) -> String {
    v["id"]
        .as_str()
        .or_else(|| v["ids"][0].as_str())
        .unwrap_or_else(|| panic!("no id in {v:?}"))
        .to_string()
}

fn clip_of(s: &Session, id: &str) -> Clip {
    s.project()
        .clip(id.parse::<ClipId>().unwrap())
        .unwrap()
        .1
        .clone()
}

/// An instrument track with a MIDI clip at 1920..5760, with one note at its middle.
fn song() -> (Session, String, String) {
    let mut s = Session::new("record-into");
    let track = id_of(&run(&mut s, "track.add.instrument", json!({})));
    let clip = id_of(&run(
        &mut s,
        "clip.add.midi",
        json!({"track": track, "at": 1920, "length": 3840}),
    ));
    run(
        &mut s,
        "note.put",
        json!({"clip": clip, "notes": [{"at": 960, "length": 240, "pitch": 64, "velocity": 90}]}),
    );
    (s, track, clip)
}

fn take(track: &str, target: &str, start: i64, length: i64, notes: Value) -> Value {
    json!({"takes": [{
        "track": track,
        "start": start,
        "length": length,
        "notes": notes,
        "target": target,
        "track_name": "Keys",
    }]})
}

fn notes(s: &Session, clip: &str) -> Vec<(i64, i64, u8, u8)> {
    let mut out: Vec<_> = clip_of(s, clip)
        .notes()
        .iter()
        .map(|n| (n.start, n.length, n.pitch, n.velocity))
        .collect();
    out.sort_unstable();
    out
}

fn record(s: &mut Session, args: Value) -> Vec<String> {
    run(s, "record.take.add", args)["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn an_overlapping_take_goes_into_the_target_clip() {
    let (mut s, track, clip) = song();
    let before = notes(&s, &clip);
    let steps = s.steps().len();
    let ids = record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60, "velocity": 80}]),
        ),
    );
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], clip);
    let c = clip_of(&s, &clip);
    assert_eq!((c.start, c.length), (1920, 3840));
    assert_eq!(notes(&s, &clip), [(480, 240, 60, 80), (960, 240, 64, 90)]);
    assert_eq!(s.steps().len(), steps + 1, "one history step");
    s.undo(1).unwrap();
    let c = clip_of(&s, &clip);
    assert_eq!((c.start, c.length), (1920, 3840));
    assert_eq!(notes(&s, &clip), before);
}

#[test]
fn a_take_outside_the_target_stays_a_clip_of_its_own() {
    for (start, length) in [(0, 1920), (5760, 960)] {
        let (mut s, track, clip) = song();
        let old = clip_of(&s, &clip);
        let ids = record(
            &mut s,
            take(
                &track,
                &clip,
                start,
                length,
                json!([{"start": 0, "length": 240, "pitch": 60}]),
            ),
        );
        assert_eq!(ids.len(), 1);
        assert_ne!(ids[0], clip, "touching only at an edge is no overlap");
        assert_eq!(clip_of(&s, &clip), old);
        let made = clip_of(&s, &ids[0]);
        assert_eq!((made.start, made.length), (start, length));
    }
}

#[test]
fn recording_past_the_end_extends_the_clip_once_and_undoes_once() {
    let (mut s, track, clip) = song();
    let steps = s.steps().len();
    record(
        &mut s,
        take(
            &track,
            &clip,
            4800,
            2400,
            json!([{"start": 480, "length": 240, "pitch": 62}]),
        ),
    );
    let c = clip_of(&s, &clip);
    assert_eq!((c.start, c.length), (1920, 5280), "end 7200 - start 1920");
    assert!(notes(&s, &clip).contains(&(3360, 240, 62, 100)));
    assert_eq!(s.steps().len(), steps + 1);
    s.undo(1).unwrap();
    assert_eq!(clip_of(&s, &clip).length, 3840);
    assert!(!notes(&s, &clip).iter().any(|n| n.2 == 62));
}

#[test]
fn notes_before_the_start_extend_the_start_and_keep_their_positions() {
    let (mut s, track, clip) = song();
    run(
        &mut s,
        "cc.replace",
        json!({"clip": clip, "lane": "cc1", "from": 0, "to": 1000,
               "points": [{"tick": 480, "value": 70}]}),
    );
    record(
        &mut s,
        take(
            &track,
            &clip,
            960,
            1920,
            json!([
                {"start": 480, "length": 240, "pitch": 60},
                {"start": 1440, "length": 240, "pitch": 62}
            ]),
        ),
    );
    let c = clip_of(&s, &clip);
    assert_eq!((c.start, c.length), (960, 4800), "the end stays 5760");
    // The song positions do not move: the existing 64 at absolute 2880 is now 1920 into the
    // clip, the controller at 2400 is 1440, and the played notes are at 1440 and 2400.
    assert_eq!(
        notes(&s, &clip),
        [
            (480, 240, 60, 100),
            (1440, 240, 62, 100),
            (1920, 240, 64, 90)
        ]
    );
    let c = clip_of(&s, &clip);
    assert_eq!(c.controllers.len(), 1);
    assert_eq!(c.controllers[0].kind, CtrlKind::Cc(1));
    assert_eq!(c.controllers[0].points[0].tick, 1440);
    s.undo(1).unwrap();
    let c = clip_of(&s, &clip);
    assert_eq!((c.start, c.length), (1920, 3840));
    assert_eq!(c.controllers[0].points[0].tick, 480);
}

#[test]
fn clip_transpose_is_taken_out_of_added_notes() {
    let (mut s, track, clip) = song();
    run(&mut s, "clip.transpose", json!({"ids": [clip], "semis": 2}));
    record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    assert!(notes(&s, &clip).contains(&(480, 240, 58, 100)));
    s.undo(1).unwrap();
    assert!(!notes(&s, &clip).iter().any(|n| n.2 == 58));
}

#[test]
fn a_missing_target_or_track_leaves_the_take_as_a_new_clip() {
    // A deleted target clip: the take still becomes a clip on the track.
    let (mut s, track, clip) = song();
    run(&mut s, "clip.delete", json!({"ids": [clip]}));
    let ids = record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    assert_eq!(ids.len(), 1);
    assert_ne!(ids[0], clip);
    assert_eq!(clip_of(&s, &ids[0]).start, 2400);

    // The whole track gone: it is made again with the name the recording kept, so the take is
    // not thrown away. Undoing the recording takes the track with it again.
    let (mut s, track, clip) = song();
    let track_id: TrackId = track.parse().unwrap();
    run(&mut s, "track.delete", json!({"ids": [track]}));
    let ids = record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    assert_eq!(ids.len(), 1);
    let t = s.project().tracks.get(&track_id).expect("track made again");
    assert_eq!(t.name, "Keys");
    assert!(t.clips.iter().any(|c| c.id.to_string() == ids[0]));
    s.undo(1).unwrap();
    assert!(!s.project().tracks.contains_key(&track_id));
}

#[test]
fn a_silent_take_over_the_target_changes_nothing_and_a_muted_target_is_not_used() {
    let (mut s, track, clip) = song();
    let before = clip_of(&s, &clip);
    let ids = record(&mut s, take(&track, &clip, 2400, 960, json!([])));
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], clip);
    assert_eq!(clip_of(&s, &clip), before);

    run(&mut s, "clip.mute", json!({"ids": [clip], "on": true}));
    let ids = record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    assert_ne!(ids[0], clip);
}

#[test]
fn a_looped_target_is_not_used_and_track_name_alone_does_not_remake_a_track() {
    let (mut s, track, clip) = song();
    run(
        &mut s,
        "clip.loop.set",
        json!({"ids": [clip], "start": 0, "length": 1920}),
    );
    let ids = record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            960,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    assert_ne!(ids[0], clip, "a looped clip repeats its contents");

    // Without REC-027's target, track_name is only descriptive input and the command keeps its
    // old missing-track error.
    let (mut s, track, clip) = song();
    run(&mut s, "track.delete", json!({"ids": [track]}));
    let mut untargeted = take(
        &track,
        &clip,
        2400,
        960,
        json!([{"start": 0, "length": 240, "pitch": 60}]),
    );
    untargeted["takes"][0]
        .as_object_mut()
        .unwrap()
        .remove("target");
    let err = s
        .run_value("record.take.add", untargeted, &RunOptions::human())
        .unwrap_err();
    assert!(err.message.contains("トラック"), "{err:?}");
}

#[test]
fn notes_hidden_by_a_trimmed_end_stay_exactly_as_manual_resizing_keeps_them() {
    let (mut s, track, clip) = song();
    run(
        &mut s,
        "note.put",
        json!({"clip": clip, "notes": [{"at": 3600, "length": 240, "pitch": 67}]}),
    );
    run(
        &mut s,
        "clip.resize",
        json!({"ids": [clip], "length": 2400}),
    );
    assert!(
        notes(&s, &clip).iter().any(|n| n.2 == 67),
        "manual resizing hides, not deletes"
    );
    record(
        &mut s,
        take(
            &track,
            &clip,
            2400,
            2400,
            json!([{"start": 0, "length": 240, "pitch": 60}]),
        ),
    );
    let c = clip_of(&s, &clip);
    assert_eq!(c.length, 2880, "recording to 4800 from 1920");
    assert!(
        notes(&s, &clip).iter().any(|n| n.2 == 67),
        "the note is still there, as after a manual resize"
    );
}
