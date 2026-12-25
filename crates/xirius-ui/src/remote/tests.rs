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
    fn start(wires: (wire::TestWire, wire::TestWire), first: impl FnOnce(&mut Studio)) -> Pair {
        Pair::start_heard(wires, first).0
    }

    /// As [`Pair::start`], with what the near side's end receives of the sound.
    fn start_heard(
        (h, n): (wire::TestWire, wire::TestWire),
        first: impl FnOnce(&mut Studio),
    ) -> (Pair, std::rc::Rc<std::cell::RefCell<Vec<Vec<u8>>>>) {
        let heard = n.heard();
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
        (pair, heard)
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

    /// Steps until `done` where the host's player decides (it starts, plays and stops in real
    /// time, and the host takes no edit while it starts): each step waits a millisecond, for
    /// at most a minute.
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
    // Only the timer's steps: no frame is drawn on either side. The host's player starts and
    // stops in its own time.
    p.until_heard(|p| p.host.transport.playing);
    p.until_heard(|p| p.host.playhead > start + 960);
    p.near
        .song
        .run("track.add.audio", json!({"name": "Late"}))
        .unwrap();
    p.until_heard(|p| track_named(&p.host, "Late").is_some());
    p.near.toggle_play();
    p.until_heard(|p| !p.host.transport.playing);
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

#[test]
fn the_host_s_sound_reaches_the_near_side_where_the_host_plays_and_is_not_silent() {
    use xirius_session::output::OutputMode;
    use xirius_session::remote_audio::Packet;
    let (mut p, heard) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    // Silent outputs on both sides: no speaker in a test. The host opens no device of its own.
    p.near.transport.mode = OutputMode::Silent { paced: true };
    assert_eq!(p.host.transport.mode, OutputMode::Silent { paced: true });
    p.near.toggle_play();
    p.until_heard(|p| {
        p.near
            .transport
            .far
            .as_ref()
            .and_then(|f| f.stats())
            .is_some_and(|s| s.received > 100)
    });
    let packets = heard.borrow().clone();
    let mut audible = 0;
    let mut positions = Vec::new();
    for d in &packets {
        // The meters go beside the sound while it plays; each is whole.
        if d[0] == proto::Datagram::Meters as u8 {
            assert!(xirius_remote::more::Meters::decode(&d[1..]).is_some());
            continue;
        }
        assert_eq!(d[0], proto::Datagram::Sound as u8);
        let packet = Packet::parse(&d[1..]).expect("a packet of the sound");
        if !packet.audio.is_empty() {
            audible += 1;
        }
        if let Some(mark) = packet.marks.first()
            && mark.stamp.playing
        {
            positions.push(mark.stamp.song_position);
        }
    }
    assert!(
        audible > 25,
        "the song sounds: {audible} of {} packets",
        packets.len()
    );
    assert!(
        positions.windows(2).all(|w| w[0] <= w[1]),
        "in the song's order"
    );
    // The near side's playhead is where the sound leaving its output was on the host: behind
    // the host by the way and the buffer, under a second.
    p.until_heard(|p| p.near.playhead > 0 && p.near.transport.playing);
    let rate = f64::from(p.host.transport.readings().rate.unwrap());
    let map = xirius_core::tempo::TempoMap::from_project(&p.host.project());
    let behind = map.seconds_at(p.host.playhead) - map.seconds_at(p.near.playhead);
    assert!(
        (-0.05..1.0).contains(&behind),
        "the near side plays {behind:.3} s behind the host ({rate} Hz)"
    );
    // The host's player stops in its own time.
    p.near.toggle_play();
    p.until_heard(|p| !p.host.transport.playing);
}

/// Steps both sides in real time until `done`, for at most a minute: the link's own threads
/// move on their own clock.
fn until_net(
    host: &mut Studio,
    near: &mut Studio,
    mut done: impl FnMut(&mut Studio, &mut Studio) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        if done(host, near) {
            return;
        }
        host.remote_step(Instant::now(), false);
        near.remote_step(Instant::now(), false);
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("not done in a minute");
}

#[test]
fn two_devices_pair_link_and_edit_over_the_loopback() {
    use xirius_remote::{Settings, Store};
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::sample();
    let mut near = Studio::sample();
    let start = |name: &str| {
        let store = Store::new(folder.path().join(name));
        Box::new(super::net::Net::start(Settings::loopback(), store, name.into()).unwrap())
    };
    host.remote.net = Some(start("host"));
    near.remote.net = Some(start("near"));
    until_net(&mut host, &mut near, |h, n| {
        h.remote.available() && n.remote.available()
    });
    host.remote.set_accepting(true).unwrap();
    host.remote.open_code().unwrap();
    let code = host.remote.code().unwrap().text().to_string();
    assert!(!format!("{:?}", host.remote.code().unwrap()).contains(&code));
    // Same machine: the near side is told where the host listens.
    {
        let h = host.remote.device().unwrap();
        let n = near.remote.device().unwrap();
        for addr in h.local_addrs() {
            n.guest().add_direct_address(h.id(), addr);
        }
    }
    near.remote.pair(&code).unwrap();
    let mut paired = None;
    until_net(&mut host, &mut near, |_, n| {
        paired = n.remote.take_paired();
        paired.is_some()
    });
    let hosted = paired.unwrap().unwrap();
    assert_eq!(near.remote.hosts().len(), 1);
    until_net(&mut host, &mut near, |h, _| {
        !h.remote.take_new_devices().is_empty()
    });
    assert_eq!(host.remote.devices().len(), 1);
    near.remote.connect(hosted.id).unwrap();
    until_net(&mut host, &mut near, |h, n| {
        h.remote.operated()
            && n.remote
                .link()
                .is_some_and(|l| l.state == super::LinkState::Ready)
            && n.project().content_hash() == h.project().content_hash()
    });
    assert_eq!(
        near.remote.link().unwrap().route,
        Some(super::Route::Direct)
    );
    assert!(host.remote.operator().is_some());
    near.song
        .run("track.add.audio", json!({"name": "Over the wire"}))
        .unwrap();
    until_net(&mut host, &mut near, |h, n| {
        track_named(h, "Over the wire").is_some()
            && n.song.shadow().is_some_and(|s| s.waiting() == 0)
            && n.project().content_hash() == h.project().content_hash()
    });
    near.remote.disconnect();
    until_net(&mut host, &mut near, |h, _| !h.remote.operated());
    assert_eq!(
        host.transport.mode,
        xirius_session::output::OutputMode::None
    );
    assert!(host.remote.awake.is_none(), "the computer may sleep again");
}

#[test]
fn with_remote_control_off_nothing_is_made() {
    let mut s = Studio::sample();
    // Off unless the settings file says so: no key, no socket, no timer, nothing sent.
    assert!(!s.start_remote());
    assert!(s.remote.net.is_none());
    assert!(!s.remote.available());
    assert!(!s.remote_step(Instant::now(), false));
    assert!(!s.remote.active());
    assert!(s.remote.devices().is_empty());
    assert!(s.remote.hosts().is_empty());
    assert!(matches!(s.remote.open_code(), Err(super::RemoteError::Off)));
    assert!(s.remote.link().is_none());
    assert!(s.song.shadow().is_none(), "the song is this device's own");
}
