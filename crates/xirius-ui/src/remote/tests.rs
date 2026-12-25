//! A host and the device operating it in one test, linked in memory (nothing goes over a
//! network), each frame taking half the round trip on a clock the test moves.

use std::time::{Duration, Instant};

use serde_json::json;
use xirius_remote::proto::{self, ToHost};

use super::link::{HostLink, NearLink};
use super::wire::{self, Frame, Wire};
use crate::studio::Studio;

/// The round trip the edits are made over.
const ROUND_TRIP: Duration = Duration::from_millis(200);

struct Pair {
    host: Studio,
    near: Studio,
    now: Instant,
}

impl Pair {
    fn new() -> Pair {
        Pair::linked(ROUND_TRIP / 2)
    }

    fn linked(one_way: Duration) -> Pair {
        Pair::start(wire::pair(one_way), |_| {})
    }

    /// Links over `wires`, `first` done on the host as the session opens.
    fn start((h, n): (wire::TestWire, wire::TestWire), first: impl FnOnce(&mut Studio)) -> Pair {
        let now = Instant::now();
        let mut host = Studio::sample();
        let mut near = Studio::sample();
        let op = host.begin_operated(now);
        host.remote.host = Some(HostLink::new(Box::new(h), op, now));
        first(&mut host);
        near.begin_operating(now);
        near.remote.near = Some(NearLink::new(Box::new(n)));
        let mut pair = Pair { host, near, now };
        pair.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
        pair
    }

    /// One step of both, the clock moved by one timer's step.
    fn step(&mut self) {
        self.now += super::STEP;
        self.host.remote_step(self.now, false);
        self.near.remote_step(self.now, false);
    }

    /// Steps until `done`, for at most a minute on the test's clock.
    fn until(&mut self, mut done: impl FnMut(&mut Pair) -> bool) {
        for _ in 0..6_000 {
            if done(self) {
                return;
            }
            self.step();
        }
        panic!("not done in a minute of steps");
    }

    /// Steps until `done` where the sound decides (the player runs in real time): each step
    /// waits a millisecond, for at most a minute.
    fn until_heard(&mut self, mut done: impl FnMut(&mut Pair) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if done(self) {
                return;
            }
            self.step();
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("not done in a minute");
    }

    /// Steps until nothing waits for an answer and both songs are the same.
    fn settle(&mut self) {
        self.until(|p| {
            p.near.song.shadow().is_some_and(|s| s.waiting() == 0)
                && p.host.remote.host.as_ref().is_some_and(|l| l.op.idle())
                && p.host.project().content_hash() == p.near.project().content_hash()
        });
    }

    fn near_wire(&mut self) -> &mut dyn Wire {
        &mut *self.near.remote.near.as_mut().unwrap().wire
    }
}

fn track_named(s: &Studio, name: &str) -> Option<String> {
    s.project()
        .tracks
        .values()
        .find(|t| t.name == name)
        .map(|t| t.id.to_string())
}

#[test]
fn an_edit_and_a_fader_show_at_once_over_a_200_ms_round_trip_and_the_songs_end_the_same() {
    let mut p = Pair::new();
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
    p.near
        .song
        .run("track.add.audio", json!({"name": "Vox"}))
        .unwrap();
    // On the screen at once, before anything went anywhere.
    let vox = track_named(&p.near, "Vox").expect("shown at once");
    assert!(track_named(&p.host, "Vox").is_none());
    p.near
        .song
        .run("track.volume.set", json!({"ids": [vox], "db": -6.0}))
        .unwrap();
    let shown = p.near.project();
    let t = shown.tracks.values().find(|t| t.name == "Vox").unwrap();
    assert_eq!(t.volume_db, -6.0, "the fader shows at once");
    p.settle();
    let host_vox = track_named(&p.host, "Vox").expect("the host made it");
    assert_eq!(host_vox, vox, "the same id on both sides");
    // The history is the host's: an undo goes there and comes back.
    assert!(p.near.song.can_undo());
    assert!(p.near.song.undo());
    p.settle();
    let t = p.host.project();
    assert_eq!(t.tracks[&vox.parse().unwrap()].volume_db, 0.0);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

#[test]
fn an_edit_made_while_the_host_changed_its_song_ends_the_same_on_both() {
    let mut p = Pair::new();
    p.near
        .song
        .run("track.add.audio", json!({"name": "A"}))
        .unwrap();
    // The host's song changes by itself while the edit is on its way.
    p.host.song.run("marker.add", json!({"at": 960})).unwrap();
    p.near
        .song
        .run("track.add.audio", json!({"name": "B"}))
        .unwrap();
    p.settle();
    for name in ["A", "B"] {
        assert!(track_named(&p.host, name).is_some(), "{name} on the host");
    }
    assert_eq!(
        p.host.project().markers.len(),
        p.near.project().markers.len()
    );
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

#[test]
fn a_refused_command_and_a_path_the_song_does_not_name_change_nothing() {
    let mut p = Pair::new();
    let folder = tempfile::tempdir().unwrap();
    let wav = folder.path().join("outside.wav");
    std::fs::write(&wav, b"RIFF").unwrap();
    let before = p.host.project().content_hash();
    let listed = || {
        let mut l: Vec<_> = std::fs::read_dir(folder.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        l.sort();
        l
    };
    let files = listed();
    // The near side refuses these itself; a device that sends them anyway is refused too.
    let track = p.host.project().tracks.keys().next().unwrap().to_string();
    let asks = [
        ("project.save-as", json!({"path": folder.path().join("x")})),
        ("project.open", json!({"path": folder.path()})),
        (
            "clip.add.audio",
            json!({"track": track, "file": wav, "at": 0}),
        ),
        ("app.quit", json!({})),
    ];
    for (seq, (name, args)) in asks.into_iter().enumerate() {
        let ask = ToHost::Run {
            seq: 1_000 + seq as u64,
            seen: 0,
            name: name.into(),
            args: args.as_object().unwrap().clone(),
        };
        let now = p.now;
        p.near_wire().send(Frame::Op(proto::encode(&ask)), now);
    }
    for _ in 0..100 {
        p.step();
    }
    assert_eq!(p.host.project().content_hash(), before);
    assert_eq!(listed(), files, "nothing written");
    assert!(p.near.song.run("project.open", json!({})).is_err());
    assert!(p.host.remote.host.is_some(), "still linked");
}

#[test]
fn what_is_not_the_protocol_closes_the_session_and_gives_the_host_back() {
    let mut p = Pair::new();
    let now = p.now;
    p.near_wire()
        .send(Frame::Op(b"{\"t\":\"format\"}".to_vec()), now);
    p.until(|p| p.host.remote.host.is_none());
    assert_eq!(
        p.host.transport.mode,
        xirius_session::output::OutputMode::None,
        "the output it had"
    );
}

#[test]
fn the_host_moves_on_with_nothing_drawn() {
    let mut p = Pair::new();
    let start = p.host.playhead;
    p.near.toggle_play();
    // Only the timer's steps: no frame is drawn on either side.
    p.until(|p| p.host.transport.playing);
    p.until_heard(|p| p.host.playhead > start + 960);
    p.near
        .song
        .run("track.add.audio", json!({"name": "Late"}))
        .unwrap();
    p.until(|p| track_named(&p.host, "Late").is_some());
    p.near.toggle_play();
    p.until(|p| !p.host.transport.playing);
}

#[test]
fn taking_the_song_back_answers_what_waits_then_ends_the_session() {
    let mut p = Pair::new();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Kept"}))
        .unwrap();
    // The edit reaches the host and runs before the session ends.
    p.until(|p| track_named(&p.host, "Kept").is_some());
    p.host.remote.take_back();
    p.until(|p| p.host.remote.host.is_none());
    assert_eq!(
        p.host.transport.mode,
        xirius_session::output::OutputMode::None
    );
    assert!(!p.host.remote.operated(), "this screen takes edits again");
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed));
    assert!(
        p.near
            .song
            .run("track.add.audio", json!({"name": "After"}))
            .is_err(),
        "the near side refuses edits once the host is gone"
    );
}

#[test]
fn a_whole_song_that_arrives_after_what_followed_it_is_taken_first() {
    // The host's song changes as the session opens; the whole song comes last.
    let wires = wire::pair_with(ROUND_TRIP / 2, Duration::from_millis(400));
    let mut p = Pair::start(wires, |host| {
        host.song.run("marker.add", json!({"at": 1920})).unwrap();
    });
    p.settle();
    assert_eq!(
        p.near.project().markers.len(),
        p.host.project().markers.len()
    );
}
