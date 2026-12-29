//! A host and the device operating it in one test, linked in memory (nothing goes over a
//! network), each frame taking half the round trip on a clock the test moves.

use std::time::{Duration, Instant};

use serde_json::json;
use xirius_remote::CloseCode;
use xirius_remote::proto::{self, ToHost};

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

    /// As [`Pair::start`], with the near side's end: what it receives of the sound, and the
    /// way the sound comes to it.
    fn start_heard(
        (h, n): (wire::TestWire, wire::TestWire),
        first: impl FnOnce(&mut Studio),
    ) -> (Pair, wire::TestWire) {
        let heard = n.clone();
        let mut pair = Pair::link((h, n));
        first(&mut pair.host);
        // The song open on the host is used as it is.
        pair.near.remote.ask(ToHost::Resend).unwrap();
        pair.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
        (pair, heard)
    }

    /// Links only: the near side lists the host's songs, and neither side's song changes.
    fn link(wires: (wire::TestWire, wire::TestWire)) -> Pair {
        Pair::link_to(Studio::sample(), wires)
    }

    fn link_to(mut host: Studio, (h, n): (wire::TestWire, wire::TestWire)) -> Pair {
        let now = Instant::now();
        let mut near = Studio::sample();
        host.host_linked(vec![Box::new(h)], now);
        near.remote.view = Some(ready(host_id()));
        near.near_linked(Box::new(n), host_id());
        Pair { host, near, now }
    }

    /// One step of both, the clock moved by one timer's step.
    fn step(&mut self) {
        self.now += super::STEP;
        self.host.remote_step(self.now, false);
        self.near.remote_step(self.now, false);
    }

    /// Steps until `done`, for at most a minute on the test's clock: for what the steps alone
    /// bring about.
    #[track_caller]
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
    /// time, and the host takes no edit while it starts), or a worker of its window (a save, a
    /// command run there): each step waits a millisecond, for at most a minute.
    #[track_caller]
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

    /// Nothing waits for an answer and both songs are the same.
    fn settled(&mut self) -> bool {
        self.near.song.shadow().is_some_and(|s| s.waiting() == 0)
            && self.host.remote.host.as_ref().is_some_and(|l| l.op.idle())
            && self.host.project().content_hash() == self.near.project().content_hash()
    }

    /// Steps until [`Pair::settled`].
    #[track_caller]
    fn settle(&mut self) {
        self.until(Pair::settled);
    }

    /// [`Pair::settle`] where the host's player, a plug-in's process or a worker decides.
    #[track_caller]
    fn settle_heard(&mut self) {
        self.until_heard(Pair::settled);
    }

    fn near_wire(&mut self) -> &mut dyn Wire {
        &mut *self.near.remote.near.as_mut().unwrap().wire
    }
}

/// The host the near side operates in these tests.
fn host_id() -> super::DeviceId {
    super::view::stage::sample_id(0)
}

/// A link to `host` that is up, as the network side says it.
fn ready(host: super::DeviceId) -> super::LinkView {
    super::LinkView {
        host,
        state: super::LinkState::Ready,
        retry_at: None,
        route: None,
        dropped: 0,
        rtt: None,
        silent_since: None,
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
    let song_mark = p.host.remote.song_mark.0;
    for (seq, (name, args)) in asks.into_iter().enumerate() {
        let ask = ToHost::Run {
            copy: 1,
            song_mark,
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
    let (h, n) = wire::pair(ROUND_TRIP / 2);
    let watch = n.clone();
    let mut p = Pair::start((h, n), |_| {});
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
    // The close says why: the near side's network does not link again by itself.
    assert_eq!(watch.closed_by_them(), Some(CloseCode::TakenBack));
}

#[test]
fn only_linked_neither_song_nor_the_host_s_sound_changes_until_a_song_is_used() {
    use xirius_session::output::OutputMode;
    let mut p = Pair::link(wire::pair(ROUND_TRIP / 2));
    p.near.home = Some(crate::home::Home::default());
    let mode = p.host.transport.mode;
    let near_song = p.near.project().content_hash();
    for _ in 0..100 {
        p.step();
    }
    assert!(p.near.song.shadow().is_none(), "this device's own song");
    assert_eq!(p.near.project().content_hash(), near_song);
    assert!(p.near.transport.far.is_none(), "this device's own sound");
    assert!(p.near.home.is_some(), "the start screen stays");
    assert!(p.host.remote.host.is_some(), "linked");
    assert!(!p.host.remote.operated(), "the host's screen takes edits");
    assert!(p.host.remote.operator().is_none(), "no card on the host");
    assert_eq!(p.host.transport.mode, mode, "the host's own output");
    assert!(p.host.remote.awake.is_none());
    // An edit asked before a song is used is refused, and nothing changes on the host.
    let before = p.host.project().content_hash();
    let song_mark = p.host.remote.song_mark.0;
    let ask = ToHost::Run {
        copy: 1,
        song_mark,
        seq: 1,
        seen: 0,
        name: "track.add.audio".into(),
        args: json!({"name": "Early"}).as_object().unwrap().clone(),
    };
    let now = p.now;
    p.near_wire().send(Frame::Op(proto::encode(&ask)), now);
    for _ in 0..100 {
        p.step();
    }
    assert_eq!(p.host.project().content_hash(), before);
    // Used: the host's song shows, its sound comes here and its screen takes no edits.
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle();
    assert!(p.host.remote.operated());
    assert!(p.host.remote.operator().is_some());
    assert_eq!(p.host.transport.mode, OutputMode::Silent { paced: true });
    assert!(p.near.transport.far.is_some());
    p.step();
    assert!(p.host.remote.awake.is_some(), "the host stays awake");
}

/// A host whose recent list has one song, in a folder that holds no song Xirius can read.
fn host_with_a_broken_song(folder: &std::path::Path) -> Studio {
    let mut host = Studio::sample();
    host.keep = crate::keep::Keep::at(folder.join("keep"));
    let dir = folder.join("Broken");
    let mut other = Studio::new(crate::song::Song::empty());
    other.song.save_as(&dir).unwrap();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            std::fs::write(&path, b"not a song").unwrap();
        }
    }
    host.keep
        .remember(&dir, "Broken", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    host
}

#[test]
fn a_song_that_does_not_open_is_said_with_why_and_nothing_changes() {
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_broken_song(folder.path());
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.until(|p| !p.near.remote.songs().is_empty());
    let host_song = p.host.project().content_hash();
    let near_song = p.near.project().content_hash();
    p.near.remote.open_song(0).unwrap();
    p.until_heard(|p| p.near.remote.opening() == Some(super::Opening::Failed));
    let why = p.near.error.clone().expect("why it did not open");
    let place = folder.path().to_string_lossy().to_string();
    assert!(!why.contains(&place), "no path of the host: {why}");
    assert_eq!(p.host.project().content_hash(), host_song);
    assert!(
        !p.host.remote.operated(),
        "the host's song is its own again"
    );
    assert!(p.near.song.shadow().is_none());
    assert_eq!(p.near.project().content_hash(), near_song);
    // Another song asked for: what failed is not shown any more.
    p.near.remote.new_song().unwrap();
    assert_ne!(p.near.remote.opening(), Some(super::Opening::Failed));
}

#[test]
fn called_off_or_cut_while_a_song_opens_nothing_waits_for_it() {
    let folder = tempfile::tempdir().unwrap();
    let mut host = host_with_a_broken_song(folder.path());
    // The host's song has a change not saved: it asks first.
    host.song
        .run("track.add.audio", json!({"name": "Unsaved"}))
        .unwrap();
    assert!(host.save_ask().is_some());
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.until(|p| !p.near.remote.songs().is_empty());
    p.near.remote.new_song().unwrap();
    p.until(|p| p.near.remote.question().is_some());
    p.near.remote.answer(crate::unsaved::Choice::Cancel);
    p.until(|p| p.host.remote.host.as_ref().is_some_and(|l| l.op.idle()));
    for _ in 0..50 {
        p.step();
    }
    assert!(
        !matches!(
            p.near.remote.opening(),
            Some(super::Opening::Asked | super::Opening::Song { .. })
        ),
        "nothing waits: {:?}",
        p.near.remote.opening()
    );
    assert!(track_named(&p.host, "Unsaved").is_some(), "the song stays");
    assert!(!p.host.remote.operated());
    // Asked again, and the link is lost while the question waits: neither stays.
    p.near.remote.new_song().unwrap();
    p.until(|p| p.near.remote.question().is_some());
    assert!(p.near.remote.opening().is_some());
    p.host
        .remote
        .host
        .as_mut()
        .unwrap()
        .wire
        .close(CloseCode::Normal);
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed));
    assert_eq!(p.near.remote.opening(), None);
    assert_eq!(p.near.remote.question(), None);
}

#[test]
fn a_song_opening_shows_its_size_first_then_how_much_of_it_has_arrived() {
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::sample();
    host.keep = crate::keep::Keep::at(folder.path().join("keep"));
    // A song of many tracks: tens of kilobytes, most of a second on the link.
    let dir = folder.path().join("Large");
    let mut large = Studio::new(crate::song::Song::empty());
    for i in 0..300 {
        large
            .song
            .run("track.add.audio", json!({"name": format!("Track {i}")}))
            .unwrap();
    }
    large.song.save_as(&dir).unwrap();
    host.keep
        .remember(&dir, "Large", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    // About 1 Mbps each way.
    let mut p = Pair::link_to(host, wire::pair_limited(ROUND_TRIP / 2, 125_000));
    p.until(|p| !p.near.remote.songs().is_empty());
    let number = p.near.remote.songs()[0].number;
    p.near.remote.open_song(number).unwrap();
    let mut seen: Vec<(u64, u64)> = Vec::new();
    p.until_heard(|p| {
        if p.near.remote.question().is_some() {
            p.near.remote.answer(crate::unsaved::Choice::Discard);
        }
        if let Some(super::Opening::Song { received, total }) = p.near.remote.opening() {
            seen.push((received, total));
        }
        p.near.project().tracks.len() > 300
    });
    let (first, total) = *seen.first().expect("the size was said");
    assert!(
        first < total / 10,
        "the size comes before the song: {seen:?}"
    );
    assert!(total > 40_000, "{total}");
    assert!(seen.iter().all(|&(_, t)| t == total));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "{seen:?}");
    let parts = seen.iter().filter(|&&(r, _)| r > 0 && r < total).count();
    assert!(
        parts >= 5,
        "how much has arrived is shown as it does: {seen:?}"
    );
}

#[test]
fn the_save_mark_here_is_the_host_s() {
    use crate::keep::SaveMark;
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::new(crate::song::Song::empty());
    host.song
        .run("track.add.audio", json!({"name": "Saved"}))
        .unwrap();
    host.song.save_as(&folder.path().join("Saved")).unwrap();
    host.after_edit();
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle();
    // The mark here comes to be the host's, whatever this side's copy has done.
    let same = |p: &mut Pair| {
        p.until(|p| p.host.save_mark() == p.near.save_mark());
        p.near.save_mark()
    };
    let saved = [SaveMark::Saved, SaveMark::Saving];
    assert!(saved.contains(&same(&mut p)));
    // An edit from here: not saved, there and here.
    let track = track_named(&p.near, "Saved").unwrap();
    p.near
        .song
        .run("track.volume.set", json!({"ids": [track], "db": -3.0}))
        .unwrap();
    p.settle();
    assert_eq!(same(&mut p), SaveMark::Unsaved);
    // Saved from here: saved there, and said so here.
    assert!(p.near.far_command("project.save", serde_json::Map::new()));
    p.settle();
    p.until(|p| p.host.save_mark() != SaveMark::Unsaved);
    assert!(saved.contains(&same(&mut p)));
}

/// An edit and a save from here, answered at once: the mark goes one way only. Unsaved from
/// the edit until the save is asked, then saving and saved, never back to unsaved or saved
/// between; a copy (nothing changed) leaves it as it is.
#[test]
fn the_save_mark_here_does_not_flicker_as_edits_and_saves_are_answered() {
    use crate::keep::SaveMark;
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::new(crate::song::Song::empty());
    host.song
        .run("track.add.audio", json!({"name": "Saved"}))
        .unwrap();
    host.song.save_as(&folder.path().join("Saved")).unwrap();
    host.after_edit();
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle();
    let saved = [SaveMark::Saved, SaveMark::Saving];
    p.until(|p| p.host.save_mark() == SaveMark::Saved && p.near.save_mark() == SaveMark::Saved);
    let track = track_named(&p.near, "Saved").unwrap();
    // A copy: nothing to save.
    p.near
        .song
        .run("edit.copy", json!({"ids": [track]}))
        .unwrap();
    assert_eq!(p.near.song.shadow().map(|s| s.waiting()), Some(1));
    for _ in 0..20 {
        assert_eq!(
            p.near.save_mark(),
            SaveMark::Saved,
            "a copy changes nothing"
        );
        p.step();
    }
    p.settle();
    // An edit.
    p.near
        .song
        .run("track.volume.set", json!({"ids": [track], "db": -3.0}))
        .unwrap();
    for _ in 0..50 {
        assert_eq!(
            p.near.save_mark(),
            SaveMark::Unsaved,
            "the edit is not saved"
        );
        p.step();
    }
    p.settle();
    assert_eq!(p.near.save_mark(), SaveMark::Unsaved);
    // A save.
    assert!(p.near.start_save());
    let mut seen = vec![p.near.save_mark()];
    p.until(|p| {
        // The mark says saving a moment after a save, on the clock.
        std::thread::sleep(Duration::from_millis(1));
        let m = p.near.save_mark();
        if seen.last() != Some(&m) {
            seen.push(m);
        }
        p.near.song.shadow().is_some_and(|s| s.waiting() == 0)
            && p.host.save_mark() == SaveMark::Saved
            && m == SaveMark::Saved
    });
    assert_eq!(
        seen,
        [SaveMark::Saving, SaveMark::Saved],
        "saving, then saved: {seen:?}"
    );
    assert!(saved.contains(&p.host.save_mark()));
}

/// A save asked from the other PC keeps everything but the state a plug-in could not say
/// (PRJ-035), and the PC it was asked from says which.
#[test]
fn a_save_from_the_other_pc_names_there_the_plugin_saved_as_it_was() {
    use crate::save_states_tests::{Desk, Trouble};
    let mut d = Desk::new("xirius-ui-remote-left-");
    let before = d.file();
    let host = std::mem::replace(&mut d.s, Studio::new(crate::song::Song::empty()));
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until_heard(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle_heard();
    // The host's plug-ins are opened again as the other PC begins to use it.
    p.until_heard(|p| p.host.preparing.is_none() && p.host.transport.has_player());
    p.near
        .song
        .run("track.add.audio", json!({"name": "Kept"}))
        .unwrap();
    p.settle_heard();
    std::mem::swap(&mut d.s, &mut p.host);
    d.turned(Trouble::Fails);
    std::mem::swap(&mut d.s, &mut p.host);
    // The two PCs step without the desk's clock.
    crate::wait::script_time(None);
    p.settle_heard();
    assert!(p.near.start_save());
    p.until_heard(|p| p.near.toast.is_some());
    assert_eq!(
        p.near.toast.as_ref().map(|t| t.text.clone()),
        d.says(Trouble::Fails)
    );
    assert_eq!(p.near.error, None);
    assert!(!p.host.song.unsaved() && p.host.keep.failed.is_none());
    d.kept(&d.file(), &before, Trouble::Fails);
    p.host.transport.reset();
}

/// A host whose new song has a change not saved, and that saved a song in `folder/Songs`
/// before.
fn host_with_a_new_song(folder: &std::path::Path) -> Studio {
    let mut host = Studio::new(crate::song::Song::empty());
    host.keep = crate::keep::Keep::at(folder.join("keep"));
    let earlier = folder.join("Songs").join("Earlier");
    let mut other = Studio::new(crate::song::Song::empty());
    other.song.save_as(&earlier).unwrap();
    host.keep
        .remember(&earlier, "Earlier", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    host.keep.poll_recent();
    host.song
        .run("track.add.audio", json!({"name": "Unsaved"}))
        .unwrap();
    assert_eq!(host.save_ask(), Some(true), "a new song with a change");
    host
}

/// The folders in `dir`.
fn folders(dir: &std::path::Path) -> Vec<String> {
    let mut l: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    l.sort();
    l
}

#[test]
fn a_new_song_saved_from_the_other_pc_goes_beside_the_last_song_without_a_window() {
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_new_song(folder.path());
    let name = xirius_session::export::sanitize(&host.project().name);
    // A folder of that name is there already: it is left as it is.
    std::fs::create_dir_all(folder.path().join("Songs").join(&name)).unwrap();
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.until(|p| !p.near.remote.songs().is_empty());
    p.near.remote.new_song().unwrap();
    p.until(|p| p.near.remote.question().is_some());
    p.near.remote.answer(crate::unsaved::Choice::Save);
    p.until_heard(|p| {
        p.host.file_request.is_some()
            || (p.near.song.shadow().is_some_and(|s| !s.is_offline())
                && track_named(&p.host, "Unsaved").is_none())
    });
    assert_eq!(p.host.file_request, None, "no window on the host");
    let saved = folder.path().join("Songs").join(format!("{name}-2"));
    assert_eq!(
        folders(&folder.path().join("Songs")),
        vec!["Earlier".to_string(), name.clone(), format!("{name}-2")]
    );
    assert!(folders(&folder.path().join("Songs").join(&name)).is_empty());
    let mut back = Studio::new(crate::song::Song::empty());
    back.song.open(&saved).unwrap();
    assert!(
        track_named(&back, "Unsaved").is_some(),
        "the song saved there"
    );
}

#[test]
fn a_save_from_the_other_pc_of_a_song_never_saved_goes_beside_the_last_song() {
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_new_song(folder.path());
    let name = xirius_session::export::sanitize(&host.project().name);
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.near.song.run("project.save", json!({})).unwrap();
    p.until_heard(|p| {
        p.host.file_request.is_some() || p.host.song.dir().is_some() || p.near.error.is_some()
    });
    assert_eq!(p.host.file_request, None, "no window on the host");
    assert_eq!(p.near.error, None);
    assert_eq!(
        p.host.song.dir(),
        Some(folder.path().join("Songs").join(&name))
    );
}

/// The answer to a save the host made under a name of its own says the name, not where on
/// the host the song went.
#[test]
fn the_answer_to_a_save_of_a_song_never_saved_names_no_folder_of_the_host() {
    use xirius_remote::proto::ToNear;
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_new_song(folder.path());
    let name = xirius_session::export::sanitize(&host.project().name);
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle();
    p.near.song.run("project.save", json!({})).unwrap();
    p.now += super::STEP;
    p.near.remote_step(p.now, false);
    // The answer as it arrives, read here before the near side takes it.
    let end = Instant::now() + Duration::from_secs(60);
    let answer = 'answer: loop {
        assert!(Instant::now() < end, "no answer in a minute");
        p.now += super::STEP;
        p.host.remote_step(p.now, false);
        let now = p.now;
        while let Some(event) = p.near_wire().recv(now) {
            if let wire::Event::Frame(Frame::Op(body)) = event
                && let ToNear::Done { result, .. } = proto::decode::<ToNear>(&body).unwrap()
            {
                break 'answer result.expect("saved");
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(
        p.host.song.dir(),
        Some(folder.path().join("Songs").join(&name))
    );
    assert_eq!(answer["path"], json!(name), "{answer}");
    let place = folder.path().file_name().unwrap().to_string_lossy();
    assert!(!answer.to_string().contains(&*place), "{answer}");
}

#[test]
fn looks_and_settings_of_this_side_change_the_copy_as_its_own() {
    let mut p = Pair::new();
    // A look of this side, run as without a host, and an edit sent to the host.
    p.near.song.run("select.all", json!({})).unwrap();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Sent"}))
        .unwrap();
    p.settle();
    assert!(track_named(&p.host, "Sent").is_some());
}

/// The key, the palette and the history's menu: a step taken back on the host's song is taken
/// back there, whether the window runs its commands on a worker or not.
#[test]
fn an_undo_from_the_key_the_palette_or_the_menu_is_the_host_s() {
    use crate::popup::Action;
    use crate::studio::Hit;
    for windowed in [false, true] {
        let mut p = Pair::new();
        if windowed {
            p.near.bind_window_io();
        }
        let g = p.near.geometry(1440.0, 860.0);
        for way in ["key", "palette", "menu"] {
            p.near
                .song
                .run("track.add.audio", json!({"name": way}))
                .unwrap();
            p.settle();
            assert!(track_named(&p.host, way).is_some());
            match way {
                "key" => assert!(p.near.key(&g, "z", true, false)),
                "palette" => {
                    p.near.open_palette(&g);
                    let palette = p.near.palette.as_mut().unwrap();
                    palette.replace_text(None, "history.undo");
                    assert!(p.near.palette_key(&g, "enter", crate::tools::Mods::NONE));
                }
                _ => {
                    assert!(
                        p.near
                            .press(&g, Hit::Bar(crate::topbar::BarButton::History))
                    );
                    // The rows are the host's: the button is there once they came.
                    let undo = |s: &Studio| {
                        s.popup.as_ref().and_then(|x| {
                            x.layout(g.size)
                                .cells
                                .iter()
                                .position(|c| c.live() && c.action == Some(Action::Undo))
                        })
                    };
                    p.until(|p| {
                        p.near.refresh_popup();
                        undo(&p.near).is_some()
                    });
                    let i = undo(&p.near).unwrap();
                    assert!(p.near.press(&g, Hit::Item(i)));
                }
            }
            assert!(p.near.saving.is_none(), "{way}: no worker took the copy");
            p.settle();
            assert_eq!(p.near.error, None, "{way}");
            assert!(track_named(&p.host, way).is_none(), "{way}: undone there");
            assert!(track_named(&p.near, way).is_none(), "{way}: and shown here");
        }
    }
}

/// What the window runs on a worker of its own, by the way a screen runs a command: the
/// history and the versions go to the host, a preset is loaded there, and what reads this
/// PC's files is refused, saying why.
#[test]
fn the_history_the_versions_and_the_presets_a_window_runs_are_the_host_s() {
    for windowed in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut host = Studio::sample();
        host.song.save_as(&folder.path().join("Song")).unwrap();
        let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
        p.near.remote.ask(ToHost::Resend).unwrap();
        p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
        if windowed {
            p.near.bind_window_io();
        }
        p.near
            .song
            .run("track.add.audio", json!({"name": "Once"}))
            .unwrap();
        p.settle();
        let sent = |p: &Pair| p.near.song.shadow().unwrap().waiting() > 0;
        let versions = p.host.song.versions().len();
        for (name, args) in [
            ("history.undo", json!({})),
            ("history.redo", json!({})),
            ("history.jump", json!({"step": 0})),
            ("version.save", json!({"name": "First"})),
        ] {
            p.near.error = None;
            p.near.run_command(name, args);
            assert!(p.near.saving.is_none(), "{name}: no worker took the copy");
            assert!(sent(&p), "{name}: sent to the host");
            p.settle();
            assert_eq!(p.near.error, None, "{name}");
        }
        // A preset is loaded where its file is: the host says what it found.
        let track = track_named(&p.near, "Once")
            .or_else(|| p.near.project().tracks.keys().next().map(|t| t.to_string()));
        p.near.run_command(
            "preset.load",
            json!({"track": track, "preset": "None such"}),
        );
        assert!(
            p.near.saving.is_none(),
            "preset.load: no worker took the copy"
        );
        assert!(sent(&p), "preset.load: sent to the host");
        p.settle();
        assert!(
            p.near.error.take().is_some(),
            "the host found no such preset"
        );
        assert!(track_named(&p.host, "Once").is_none(), "jumped back there");
        assert_eq!(p.host.song.versions().len(), versions + 1, "saved there");
        let id = p.host.song.versions()[0].id.clone();
        p.near
            .song
            .run("track.add.audio", json!({"name": "After"}))
            .unwrap();
        p.settle();
        p.near.run_command("version.restore", json!({"id": id}));
        assert!(sent(&p), "version.restore: sent to the host");
        p.settle();
        assert_eq!(p.near.error, None);
        assert!(track_named(&p.host, "After").is_none(), "restored there");
        for name in ["browser.preset.list", "version.open"] {
            p.near.error = None;
            p.near.toast = None;
            p.near.run_command(name, json!({}));
            assert!(p.near.saving.is_none(), "{name}: no worker took the copy");
            let said = p
                .near
                .error
                .clone()
                .or(p.near.toast.as_ref().map(|t| t.text.clone()));
            assert!(said.is_some(), "{name}: refused, saying why");
            assert!(p.near.song.shadow().is_some());
        }
        assert_eq!(
            p.host.project().content_hash(),
            p.near.project().content_hash()
        );
    }
}

#[test]
fn what_a_window_runs_on_a_worker_is_sent_and_what_is_this_pc_s_own_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_new_song(folder.path());
    let name = xirius_session::export::sanitize(&host.project().name);
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.near
        .song
        .run("track.add.audio", json!({"name": "Undone"}))
        .unwrap();
    p.settle();
    // An undo the window runs on a worker goes to the host.
    p.near
        .io_command_on_worker("history.undo", serde_json::Map::new());
    assert!(p.near.saving.is_none(), "no worker took the copy");
    p.settle();
    assert!(
        track_named(&p.host, "Undone").is_none(),
        "undone on the host"
    );
    // Ctrl+S: the host saves its own song, there.
    assert!(p.near.start_save());
    assert!(p.near.saving.is_none() && p.near.file_request.is_none());
    p.until_heard(|p| p.host.song.dir().is_some() || p.near.error.is_some());
    assert_eq!(p.near.error, None);
    assert_eq!(
        p.host.song.dir(),
        Some(folder.path().join("Songs").join(&name))
    );
    assert!(p.near.song.dir().is_none(), "nothing saved here");
    // No draft or autosave of the copy here, and no question about saving it.
    p.near
        .song
        .run("track.add.audio", json!({"name": "Kept there"}))
        .unwrap();
    p.settle();
    p.near.keep_beat(xirius_core::store::now_ms() + 120_000);
    assert!(p.near.song.record_dir().is_none(), "no draft of the copy");
    assert!(p.near.saving.is_none());
    assert_eq!(p.near.save_ask(), None);
    // Opening this PC's song, recording and the AI's edits are refused, saying why.
    p.near.error = None;
    p.near.toast = None;
    assert!(!p.near.request_open(crate::opening::Request::New));
    assert!(p.near.song.shadow().is_some(), "the host's song stays");
    let said = |s: &Studio| s.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();
    assert!(
        said(&p.near).contains("ほかの PC の曲を操作している"),
        "{}",
        said(&p.near)
    );
    p.near.toast = None;
    // Refused at once: the screen is drawn again with why, and nothing records.
    assert!(p.near.toggle_record());
    assert!(p.near.transport.take.is_none());
    assert!(said(&p.near).contains("録音"), "{}", said(&p.near));
    let (job, answer) = xirius_mcp::Job::new(
        "track.add.audio",
        json!({"name": "By the AI"}).as_object().unwrap().clone(),
        xirius_core::session::RunOptions::human(),
    );
    p.near.ai_job(job);
    assert!(answer.recv().unwrap().is_err(), "the AI's edit is refused");
    for _ in 0..50 {
        p.step();
    }
    assert!(track_named(&p.host, "By the AI").is_none());
    assert!(track_named(&p.near, "By the AI").is_none());
}

/// The AI asks this PC while it shows the host's song in a window (UI-391): a look at the song
/// is answered from the copy here, a look that needs this PC's player or files and an edit are
/// refused saying why, and nothing stops the window.
#[test]
fn the_ais_looks_at_the_hosts_song_are_answered_here_and_the_rest_refused() {
    use xirius_core::command::Handler;
    let mut p = Pair::new();
    p.near.bind_window_io();
    assert!(p.near.transport.is_windowed());
    let ask = |s: &mut Studio, name: &str| {
        let (job, answer) = xirius_mcp::Job::new(
            name,
            serde_json::Map::new(),
            xirius_core::session::RunOptions::human(),
        );
        s.ai_job(job);
        answer
            .recv_timeout(Duration::from_secs(10))
            .expect("answered")
    };
    let here = ask(&mut p.near, "track.list").expect("a look at the song is answered");
    let names = |v: &serde_json::Value| v.to_string();
    let mut host = p.host.song.run("track.list", json!({})).unwrap();
    assert_eq!(
        names(&here.data),
        names(&host),
        "the copy is the host's song"
    );
    ask(&mut p.near, "project.get").expect("a look at the song is answered");
    // A look that asks this PC's player or files has nothing of the host's song to say.
    let registry = p.near.song.registry();
    let elsewhere = crate::ai::LOOKS_ONLY
        .iter()
        .copied()
        .find(|name| {
            registry
                .get(name)
                .is_some_and(|d| !matches!(d.handler, Handler::Read(_)))
        })
        .expect("a look the session itself runs");
    let refused = ask(&mut p.near, elsewhere).expect_err(elsewhere);
    assert_eq!(refused.message, crate::ai::FAR_LOOK, "{elsewhere}");
    let refused = ask(&mut p.near, "track.add.audio").expect_err("an edit");
    assert_eq!(refused.message, crate::ai::FAR_EDIT);
    assert!(p.near.saving.is_none());
    assert!(p.near.toast.is_none(), "the screen is told nothing");
    p.settle();
    host = p.host.song.run("track.list", json!({})).unwrap();
    assert_eq!(names(&here.data), names(&host), "nothing was changed");
}

/// On another PC's song this PC records nothing: the record button and its key, and a track's
/// arm from its head, the mixer, the palette or the key, say so at once (the screen is drawn
/// again with it), and the arm stays off there. Taking an arm off goes through.
#[test]
fn record_and_a_tracks_arm_are_refused_at_once_on_another_pcs_song() {
    use crate::mixer::MixerHit;
    use crate::studio::Hit;
    use crate::topbar::BarButton;
    use xirius_core::id::TrackId;
    let refused = format!("{}録音はできません", super::link::OPERATING);
    for windowed in [false, true] {
        let mut p = Pair::new();
        if windowed {
            p.near.bind_window_io();
        }
        p.near
            .song
            .run("track.add.audio", json!({"name": "Arm"}))
            .unwrap();
        p.settle();
        let id: TrackId = track_named(&p.host, "Arm").unwrap().parse().unwrap();
        let armed = |s: &Studio| s.project().tracks[&id].armed;
        assert!(!armed(&p.host), "a new track is not armed");
        let g = p.near.geometry(1440.0, 860.0);
        p.near.select_row(Some(crate::tree::RowKind::Track(id)));
        for way in ["button", "key", "head", "mixer", "binding", "command", "on"] {
            p.near.toast = None;
            let pressed = match way {
                "button" => p.near.transport_press(BarButton::Record),
                "key" => p.near.transport_key("r"),
                "head" => p.near.press(&g, Hit::Arm(id)),
                "mixer" => p.near.mixer_press(&g, MixerHit::Arm(id)),
                // The palette and the arm's key, on the selected track.
                "binding" => p.near.run_binding(&g, "track.arm"),
                "command" => p
                    .near
                    .run_command("track.arm", json!({"ids": [id.to_string()]})),
                _ => p
                    .near
                    .run_command("track.arm", json!({"ids": [id.to_string()], "on": true})),
            };
            assert!(
                pressed,
                "{windowed} {way}: the screen is drawn again at once"
            );
            assert_eq!(
                p.near.toast.as_ref().map(|t| t.text.as_str()),
                Some(refused.as_str()),
                "{windowed} {way}"
            );
            assert!(p.near.transport.take.is_none(), "{windowed} {way}");
            p.settle();
            assert!(!armed(&p.near) && !armed(&p.host), "{windowed} {way}");
        }
        // An arm the host set is taken off from here.
        p.host
            .song
            .run("track.arm", json!({"ids": [id.to_string()], "on": true}))
            .unwrap();
        p.settle();
        assert!(armed(&p.near));
        p.near.toast = None;
        assert!(p.near.press(&g, Hit::Arm(id)));
        p.settle();
        assert!(p.near.toast.is_none(), "{windowed}");
        assert!(
            !armed(&p.near) && !armed(&p.host),
            "{windowed}: taken off there"
        );
    }
}

/// What is refused on another PC's song, or said when its copy is taken again, calls it
/// another PC's song, as everywhere else on the screen: not the host's.
#[test]
fn the_refusals_on_another_pcs_song_call_it_so() {
    let mut p = Pair::new();
    let refused = p
        .near
        .song
        .run("file.rename", json!({"path": "a.wav", "to": "b.wav"}))
        .expect_err("a file of this PC on the host's song");
    for said in [
        refused.as_str(),
        super::more::near::NO_FILES,
        super::link::STRAYED,
    ] {
        assert!(said.contains("ほかの PC の曲"), "{said}");
        assert!(!said.contains("ホスト"), "{said}");
    }
}

/// The AI asks the host while another PC operates it (ARC-063), with a window and without: its
/// looks are answered, and an edit is refused saying another PC operates the song, not that it
/// is being saved.
#[test]
fn the_ais_looks_are_answered_on_a_host_another_pc_operates() {
    let mut p = Pair::new();
    assert!(p.host.remote.operated());
    let before = p.host.project().content_hash();
    for windowed in [false, true] {
        if windowed {
            p.host.bind_window_io();
        }
        let ask = |s: &mut Studio, name: &str| {
            let (job, answer) = xirius_mcp::Job::new(
                name,
                serde_json::Map::new(),
                xirius_core::session::RunOptions::human(),
            );
            s.ai_job(job);
            s.wait_for_save();
            answer
                .recv_timeout(Duration::from_secs(10))
                .expect("answered")
        };
        for look in ["track.list", "project.get"] {
            let r = ask(&mut p.host, look);
            assert!(r.is_ok(), "{look} (window {windowed}): {:?}", r.err());
        }
        // The player's state is the session's to say (a test has no sound going out): it is
        // not refused for the other PC.
        if let Err(e) = ask(&mut p.host, "transport.status") {
            assert!(
                e.message != "保存中です" && e.message != crate::ai::OPERATED_EDIT,
                "window {windowed}: {}",
                e.message
            );
        }
        let refused = ask(&mut p.host, "track.add.audio").expect_err("an edit");
        assert_eq!(
            refused.message,
            crate::ai::OPERATED_EDIT,
            "window {windowed}"
        );
    }
    assert!(p.host.remote.operated(), "the other PC still operates it");
    assert_eq!(p.host.project().content_hash(), before);
    // The other PC's edits go on as before.
    p.near
        .song
        .run("track.add.audio", json!({"name": "After"}))
        .unwrap();
    p.settle_heard();
    assert!(track_named(&p.host, "After").is_some());
}

/// A look the AI asks on a host another PC operates is answered on the worker and goes no
/// further: a refused `transport.status` said 「保存できません」 on the host's screen.
#[test]
fn the_ais_look_on_a_host_another_pc_operates_leaves_the_saved_mark_alone() {
    let mut p = Pair::new();
    p.host.bind_window_io();
    assert!(p.host.remote.operated());
    crate::review_io_tests::looks_leave_the_saved_mark_alone(&mut p.host, "operated");
    assert!(p.host.remote.operated(), "the other PC still operates it");
}

#[test]
fn a_plug_in_state_of_megabytes_holds_back_neither_the_edits_nor_the_sound_on_a_slow_link() {
    use xirius_session::output::OutputMode;
    // About 1 Mbps each way.
    let (mut p, near) = Pair::start_heard(wire::pair_limited(ROUND_TRIP / 2, 125_000), |_| {});
    let heard = near.heard();
    p.near.transport.mode = OutputMode::Silent { paced: true };
    let track = p.near.project().tracks.keys().nth(1).unwrap().to_string();
    let eq = p
        .near
        .song
        .run("plugin.add", json!({"track": track, "name": "EQ"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    p.settle();
    p.near.toggle_play();
    p.until_heard(|p| p.host.transport.playing);
    // The host's plug-in takes a state of 4 MB (as its own window would give it), and an edit
    // comes from the other side right after.
    let state: String = (0..4_000_000)
        .map(|i| char::from(b'A' + (i * 7 % 26) as u8))
        .collect();
    p.host
        .song
        .run("plugin.state.set", json!({"id": eq, "state": state}))
        .unwrap();
    p.step();
    p.near
        .song
        .run("track.volume.set", json!({"ids": [track], "db": -3.0}))
        .unwrap();
    let start = p.now;
    let sound = heard.lock().unwrap().len();
    p.until_heard(|p| {
        p.near.song.shadow().is_some_and(|s| s.waiting() == 0)
            && p.host.project().tracks[&track.parse().unwrap()].volume_db == -3.0
    });
    let took = p.now - start;
    assert!(took < Duration::from_secs(2), "the edit took {took:?}");
    assert!(
        heard.lock().unwrap().len() > sound,
        "the sound went on meanwhile"
    );
    // The state itself comes after, at its pace, and then the songs are the same.
    p.until_heard(|p| {
        p.near.song.shadow().is_some_and(|s| !s.waits())
            && p.host.project().content_hash() == p.near.project().content_hash()
    });
    p.near.toggle_play();
    p.until_heard(|p| !p.host.transport.playing);
}

#[test]
fn an_edit_lands_while_the_host_s_song_keeps_changing() {
    let mut p = Pair::new();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Lands"}))
        .unwrap();
    // The host's song changes by itself at every step (as a knob turned there would).
    let mut at = 0;
    p.until(|p| {
        at += 10;
        p.host.song.run("marker.add", json!({"at": at})).unwrap();
        track_named(&p.host, "Lands").is_some()
    });
    p.settle();
}

#[test]
#[should_panic(expected = "without going through Song::run")]
fn a_change_of_the_copy_that_is_not_sent_fails_a_test() {
    let mut p = Pair::new();
    // Changed in place, as a screen's own state is: the host never hears of it.
    p.near
        .song
        .amend(|song| song.name = "Not sent".into())
        .unwrap();
    p.step();
}

#[test]
fn cut_here_gives_this_device_its_own_song_sound_and_start_screen_back() {
    let mut p = Pair::new();
    assert!(p.near.song.shadow().is_some());
    p.near.remote.disconnect();
    p.step();
    assert!(p.near.remote.near.is_none());
    assert!(p.near.song.shadow().is_none(), "this device's own song");
    assert!(p.near.transport.far.is_none(), "this device's own sound");
    assert!(
        p.near
            .song
            .run("track.add.audio", json!({"name": "Mine"}))
            .is_ok()
    );
    let home = p.near.home.as_ref().expect("the start screen");
    assert_eq!(home.host, None, "this PC's songs");
    p.until(|p| p.host.remote.host.is_none());
    assert!(!p.host.remote.operated());
}

#[test]
fn the_near_side_is_drawn_again_only_when_something_came_and_hears_a_lost_link_once() {
    let mut p = Pair::new();
    p.settle();
    // The lists this side asked for as it linked are answered first (the host reads them in
    // the background, on the real clock): an answer is something to draw.
    p.until_heard(|p| p.near.remote.far.lists_asked() == 0);
    let near_steps = |p: &mut Pair, steps: usize| {
        (0..steps)
            .map(|_| {
                p.now += super::STEP;
                p.host.remote_step(p.now, false);
                p.near.remote_step(p.now, false)
            })
            .filter(|&drawn| drawn)
            .count()
    };
    assert_eq!(near_steps(&mut p, 100), 0, "nothing came: nothing to draw");
    p.host.song.run("marker.add", json!({"at": 960})).unwrap();
    assert!(near_steps(&mut p, 100) > 0, "the host's change is drawn");
    assert_eq!(near_steps(&mut p, 100), 0);
    p.host
        .remote
        .host
        .as_mut()
        .unwrap()
        .wire
        .close(CloseCode::Normal);
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed));
    // Play pressed while the link is down stays pressed: the loss was taken once.
    p.near.transport.playing = true;
    assert_eq!(
        near_steps(&mut p, 100),
        0,
        "a closed link is not drawn again"
    );
    assert!(p.near.transport.playing);
}

#[test]
fn a_device_linked_again_replaces_its_old_link_and_one_operating_another_is_in_use() {
    let mut p = Pair::new();
    let now = p.now;
    // The same device links again: the old link is closed and the new one is used.
    let mut old = p.near.remote.near.take().unwrap();
    let (h, n) = wire::pair(ROUND_TRIP / 2);
    let watch = n.clone();
    p.host.host_linked(vec![Box::new(h)], now);
    p.near.near_linked(Box::new(n), host_id());
    assert!(p.host.remote.host.is_some());
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()) && p.host.remote.operated());
    p.settle();
    assert_eq!(watch.closed_by_them(), None, "the new link stays");
    let later = p.now + Duration::from_secs(10);
    assert!(
        std::iter::from_fn(|| old.wire.recv(later)).any(|e| matches!(e, wire::Event::Closed)),
        "the old link is closed"
    );
    // This device operates another: a device that links to it is told it is in use.
    let (h, n) = wire::pair(ROUND_TRIP / 2);
    let watch = n.clone();
    p.near.host_linked(vec![Box::new(h)], now);
    assert!(p.near.remote.host.is_none());
    assert_eq!(watch.closed_by_them(), Some(CloseCode::Busy));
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

/// The near side's sound as its thread tells it: what came, and the gaps the output found.
fn near_sound(p: &Pair) -> (xirius_session::remote_audio::Stats, u64) {
    let far = p.near.transport.far.as_ref().expect("operating the host");
    let sound = far.sound().expect("the sound thread");
    (sound.stats().unwrap_or_default(), sound.starved())
}

/// The most the machine (not the screens) held each side's sound thread up since the last
/// call: the near side's, the host's.
fn held_up(p: &Pair) -> (super::sound::Late, super::sound::Late) {
    let near = p
        .near
        .transport
        .far
        .as_ref()
        .and_then(|f| f.sound())
        .map_or_else(Default::default, super::sound::NearSound::take_late);
    let host = p
        .host
        .remote
        .host
        .as_ref()
        .and_then(|l| l.op.sound())
        .map_or_else(Default::default, super::sound::HostSound::take_late);
    (near, host)
}

/// The most a sound thread may be held up by the machine during a measure that counts: half
/// of what the near side keeps queued.
const HELD_UP_AT_MOST: Duration = Duration::from_millis(10);

/// Measures tried before the machine is said too busy to measure the sound.
const TRIES: usize = 5;

/// Runs `measure` (what it found wrong, or nothing), again while the machine held a sound
/// thread up longer than [`HELD_UP_AT_MOST`] during it, at most [`TRIES`] times: a busy test
/// machine stops every thread now and then, and the sound with it, whatever this side does.
/// A measure that counts must find nothing wrong; when none counts, the test fails saying so.
/// The screens' own slowness is never a reason to measure again: the threads do not wait
/// for them, and sound fed from the screens' thread would fail.
fn measured(p: &mut Pair, mut measure: impl FnMut(&mut Pair) -> Result<(), String>) {
    let mut held = Vec::new();
    for _ in 0..TRIES {
        held_up(p);
        let found = measure(p);
        let (near, host) = held_up(p);
        if near.total <= HELD_UP_AT_MOST && host.total <= HELD_UP_AT_MOST {
            if let Err(wrong) = found {
                panic!("{wrong}");
            }
            return;
        }
        held.push((near, host));
    }
    panic!(
        "the machine held the sound's threads up past {HELD_UP_AT_MOST:?} in all {TRIES}          measures, so the sound could not be measured (near side, host; each held up, of which the longest wait past its plan and the longest work of a round): {held:?}"
    );
}

/// Each of `found` that is not 0, said.
fn none_of(found: &[(&str, u64)], at: &str) -> Result<(), String> {
    match found.iter().find(|(_, n)| *n != 0) {
        Some((what, n)) => Err(format!("{n} {what}: {at}")),
        None => Ok(()),
    }
}

/// How far behind the host's playhead the near side's is, in seconds.
fn behind(p: &Pair) -> f64 {
    let map = xirius_core::tempo::TempoMap::from_project(&p.host.project());
    map.seconds_at(p.host.playhead) - map.seconds_at(p.near.playhead)
}

/// Plays on the host from the near side until its sound has come for a while.
fn play_heard(p: &mut Pair) {
    use xirius_session::output::OutputMode;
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
            && p.near.playhead > 0
            && p.near.transport.playing
    });
}

#[test]
fn the_host_s_sound_reaches_the_near_side_where_the_host_plays_and_is_not_silent() {
    use xirius_session::remote_audio::Packet;
    let (mut p, near) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    play_heard(&mut p);
    let packets = near.heard().lock().unwrap().clone();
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
    let first = behind(&p);
    assert!(
        (-0.05..1.0).contains(&first),
        "the near side plays {first:.3} s behind the host"
    );
    // Both screens held up, as on a busy PC: the sound goes on without them, with no gap,
    // and the near side is no further behind.
    let hold = Duration::from_millis(1_500);
    measured(&mut p, |p| {
        let (before, starved) = near_sound(p);
        let map = xirius_core::tempo::TempoMap::from_project(&p.host.project());
        let at = |p: &Pair| {
            (
                map.seconds_at(p.host.playhead),
                map.seconds_at(p.near.playhead),
            )
        };
        let (host_was, near_was) = at(p);
        let began = Instant::now();
        std::thread::sleep(hold);
        p.now += hold;
        p.step();
        let wall = began.elapsed().as_secs_f64();
        let (host_is, near_is) = at(p);
        let (after, still) = near_sound(p);
        none_of(
            &[
                ("frames the output ran dry for", still - starved),
                ("dropouts", after.dropouts - before.dropouts),
                ("skipped", after.skipped - before.skipped),
                ("concealed", after.concealed - before.concealed),
            ],
            &format!("{after:?}"),
        )?;
        let held = behind(p);
        if (held - first).abs() >= 0.1 {
            // Which side moved otherwise than the clock did, for the one reading this.
            return Err(format!(
                "after the hold the near side plays {held:.3} s behind the host, {first:.3} s \
                 before; in {wall:.3} s the host moved {:.3} s, the near side {:.3} s",
                host_is - host_was,
                near_is - near_was,
            ));
        }
        Ok(())
    });
    let (after, _) = near_sound(&p);
    // The way stalls instead (a relay can, for a second or more), and gives it all at once:
    // what came late is dropped rather than played late, and the near side is as close again.
    let until = Instant::now() + hold;
    near.hold_sound(until);
    p.until_heard(|p| {
        Instant::now() > until + Duration::from_millis(500)
            && near_sound(p).0.skipped > after.skipped
    });
    let caught = behind(&p);
    assert!(
        (-0.05..1.0).contains(&caught),
        "after the way stalled, the near side plays {caught:.3} s behind the host"
    );
    // The host's player stops in its own time.
    p.near.toggle_play();
    p.until_heard(|p| !p.host.transport.playing);
}

#[test]
fn the_host_s_sound_has_no_gap_while_both_screens_step_slowly_or_stall() {
    let (mut p, near) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    play_heard(&mut p);
    let first = behind(&p);
    measured(&mut p, |p| {
        let (before, starved) = near_sound(p);
        near.take_longest_quiet();
        // The screens step every 50 ms (a heavy song drawing), and once stop for 200 ms;
        // their clock is the real one, as in use.
        let mut last = Instant::now();
        for i in 0..60 {
            let wait = if i == 30 { 200 } else { 50 };
            std::thread::sleep(Duration::from_millis(wait));
            let now = Instant::now();
            p.now += now - last;
            last = now;
            p.host.remote_step(p.now, false);
            p.near.remote_step(p.now, false);
        }
        // Not one frame was missing: none dropped, none concealed, and the output never ran
        // dry.
        let (after, still) = near_sound(p);
        none_of(
            &[
                ("frames the output ran dry for", still - starved),
                ("dropouts", after.dropouts - before.dropouts),
                ("skipped", after.skipped - before.skipped),
                ("concealed", after.concealed - before.concealed),
            ],
            &format!("{after:?}"),
        )?;
        // The host's sound went out all along, the screens stopped or not.
        let quiet = near.take_longest_quiet();
        if quiet > Duration::from_millis(60) {
            return Err(format!("the host sent no sound for {quiet:?}"));
        }
        if after.received <= before.received + 100 {
            return Err(format!("the sound stopped coming: {after:?}"));
        }
        let now_behind = behind(p);
        if (now_behind - first).abs() >= 0.1 {
            return Err(format!(
                "the near side plays {now_behind:.3} s behind the host, {first:.3} s at first"
            ));
        }
        Ok(())
    });
    p.near.toggle_play();
    p.until_heard(|p| !p.host.transport.playing);
}

/// The link lost while the host plays, and made again: the host's sound comes over the new
/// link, on a thread of its own; the old link's ended with it.
#[test]
fn the_host_s_sound_comes_over_a_link_made_again_after_it_was_lost() {
    let (mut p, _) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    play_heard(&mut p);
    let (old, _) = sound_threads(&p);
    let old = old.expect("the sound's thread here");
    p.host
        .remote
        .host
        .as_mut()
        .unwrap()
        .wire
        .close(CloseCode::Normal);
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed) && !p.host.remote.operated());
    assert!(old.upgrade().is_none(), "the old link's sound thread ended");
    linked_again_and_heard(&mut p);
}

/// The new link here before this side heard the old one end (its screen stood still over the
/// loss): the sound is listened to on the new link all the same.
#[test]
fn the_host_s_sound_comes_over_a_link_that_replaced_one_not_yet_heard_to_end() {
    let (mut p, _) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    play_heard(&mut p);
    let (old, _) = sound_threads(&p);
    let old = old.expect("the sound's thread here");
    assert!(!p.near.remote.near.as_ref().unwrap().closed);
    linked_again_and_heard(&mut p);
    assert!(old.upgrade().is_none(), "the old link's sound thread ended");
}

/// Both sides are linked again, the host plays, and its sound comes to this side over the new
/// link.
fn linked_again_and_heard(p: &mut Pair) {
    let (h, n) = wire::pair(ROUND_TRIP / 2);
    let heard = n.heard();
    let now = p.now;
    p.host.host_linked(vec![Box::new(h)], now);
    p.near.near_linked(Box::new(n), host_id());
    // The host stopped as the old link was taken over: played again once this side knows.
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()) && !p.near.transport.playing);
    p.near.toggle_play();
    let sound = |heard: &wire::Heard| {
        heard
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d[0] == proto::Datagram::Sound as u8)
            .count()
    };
    p.until_heard(|_| sound(&heard) > 100);
}

/// The sound threads of both sides alive now: the near side's, the host's.
fn sound_threads(p: &Pair) -> (Option<std::sync::Weak<()>>, Option<std::sync::Weak<()>>) {
    let near = p
        .near
        .transport
        .far
        .as_ref()
        .and_then(|f| f.sound())
        .map(super::sound::NearSound::alive);
    let host = p
        .host
        .remote
        .host
        .as_ref()
        .and_then(|l| l.op.sound())
        .map(super::sound::HostSound::alive);
    (near, host)
}

#[test]
fn no_sound_thread_outlives_a_song_switched_or_the_song_taken_back() {
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::sample();
    host.keep = crate::keep::Keep::at(folder.path().join("keep"));
    let dir = folder.path().join("Other");
    let mut other = Studio::new(crate::song::Song::empty());
    other
        .song
        .run("track.add.audio", json!({"name": "Other"}))
        .unwrap();
    other.song.save_as(&dir).unwrap();
    host.keep
        .remember(&dir, "Other", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    let started = super::sound::started();
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    play_heard(&mut p);
    let (near, host) = sound_threads(&p);
    let (near, host) = (near.unwrap(), host.unwrap());
    assert_eq!(super::sound::started() - started, 2, "one each side");
    // Another song of the host's: the same two threads carry its sound.
    p.until(|p| !p.near.remote.songs().is_empty());
    let number = p.near.remote.songs()[0].number;
    p.near.remote.open_song(number).unwrap();
    p.until_heard(|p| {
        if p.near.remote.question().is_some() {
            p.near.remote.answer(crate::unsaved::Choice::Discard);
        }
        track_named(&p.near, "Other").is_some()
    });
    assert_eq!(super::sound::started() - started, 2, "no other thread");
    assert!(near.upgrade().is_some() && host.upgrade().is_some());
    // Taken back on the host: the host's thread ends with the session, and the near side's
    // once it lets go of the host.
    p.host.remote.take_back();
    p.until(|p| p.host.remote.host.is_none());
    assert!(host.upgrade().is_none(), "the host's sound thread ended");
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed));
    p.near.remote.disconnect();
    p.step();
    assert!(p.near.transport.far.is_none());
    assert!(
        near.upgrade().is_none(),
        "the near side's sound thread ended"
    );
}

#[test]
fn cut_here_while_the_host_plays_ends_both_sound_threads() {
    let mut p = Pair::new();
    play_heard(&mut p);
    let (near, host) = sound_threads(&p);
    let (near, host) = (near.unwrap(), host.unwrap());
    p.near.remote.disconnect();
    p.step();
    assert!(
        near.upgrade().is_none(),
        "the near side's sound thread ended"
    );
    p.until(|p| p.host.remote.host.is_none());
    assert!(host.upgrade().is_none(), "the host's sound thread ended");
}

/// Steps both sides in real time until `done`, for at most a minute: the link's own threads
/// move on their own clock.
pub(crate) fn until_net(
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

/// Two devices on this machine, paired over the loopback, the near side linked to the host
/// (each with the folder of its keys in `folder`).
fn loopback(folder: &std::path::Path) -> (Studio, Studio, super::DeviceId) {
    loopback_with(folder, Studio::sample())
}

/// As [`loopback`], with `host` as the host.
pub(crate) fn loopback_with(
    folder: &std::path::Path,
    mut host: Studio,
) -> (Studio, Studio, super::DeviceId) {
    let mut near = Studio::sample();
    net_at(&mut host, folder, "host");
    net_at(&mut near, folder, "near");
    let hosted = register(&mut host, &mut near);
    near.home = Some(crate::home::Home::default());
    near.remote_choose(Some(hosted));
    // Linked, and the host's list of songs has come: nothing else has changed on either side.
    until_net(&mut host, &mut near, |h, n| {
        h.remote.host.is_some()
            && n.remote
                .link()
                .is_some_and(|l| l.state == super::LinkState::Ready)
            && n.remote.near.as_ref().is_some_and(|l| l.heard > 0)
    });
    assert_eq!(
        near.remote.link().unwrap().route,
        Some(super::Route::Direct)
    );
    (host, near, hosted)
}

/// Remote control of `s` on this machine only, its keys in the folder `name` of `folder`.
pub(crate) fn net_at(s: &mut Studio, folder: &std::path::Path, name: &str) {
    use xirius_remote::{Settings, Store};
    let store = Store::new(folder.join(name));
    let net = super::net::Net::start(Settings::loopback(), store, name.into()).unwrap();
    s.remote.net = Some(Box::new(net));
}

/// `near` is registered with `host` by its code, and may operate it from then on.
pub(crate) fn register(host: &mut Studio, near: &mut Studio) -> super::DeviceId {
    until_net(host, near, |h, n| {
        h.remote.available() && n.remote.available()
    });
    host.remote.set_accepting(true).unwrap();
    accepting_saved(host, near).unwrap();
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
    until_net(host, near, |_, n| {
        paired = n.remote.take_paired();
        paired.is_some()
    });
    let hosted = paired.unwrap().unwrap();
    assert_eq!(near.remote.hosts().len(), 1);
    until_net(host, near, |h, _| !h.remote.take_new_devices().is_empty());
    assert_eq!(host.remote.devices().len(), 1);
    assert!(host.remote.code().is_none(), "the code is used up");
    hosted.id
}

/// A code that ran out stays until the screen closes it, with no time left: the screen says
/// 「期限切れ」 from that, not a code gone without a word.
#[test]
fn a_code_run_out_is_there_with_no_time_left_until_it_is_closed() {
    let mut remote = super::Remote::default();
    let now = Instant::now();
    remote.code = Some(super::OpenCode {
        text: "xirius-pair:2:AAAA".into(),
        until: now,
    });
    assert_eq!(remote.code().map(|c| c.left(now)), Some(Duration::ZERO));
    // Remote control is not running here: that is said, and the code is gone all the same.
    assert!(matches!(remote.close_code(), Err(super::RemoteError::Off)));
    assert!(remote.code().is_none());
}

/// The near side uses the song open on the host, as it is.
fn use_open(host: &mut Studio, near: &mut Studio) {
    near.remote.ask(ToHost::Resend).unwrap();
    until_net(host, near, |h, n| {
        h.remote.operated()
            && n.song.shadow().is_some_and(|s| !s.is_offline())
            && n.project().content_hash() == h.project().content_hash()
    });
}

#[test]
fn two_devices_pair_link_and_edit_over_the_loopback() {
    use xirius_session::output::OutputMode;
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    // Only linked: the host's song and sound are its own, this device's song stays.
    assert!(!host.remote.operated());
    assert!(host.remote.operator().is_none());
    assert_eq!(host.transport.mode, OutputMode::None);
    assert!(near.song.shadow().is_none());
    assert!(near.home.as_ref().is_some_and(|h| h.host == Some(hosted)));
    use_open(&mut host, &mut near);
    assert!(host.remote.operator().is_some());
    near.song
        .run("track.add.audio", json!({"name": "Over the wire"}))
        .unwrap();
    until_net(&mut host, &mut near, |h, n| {
        track_named(h, "Over the wire").is_some()
            && n.song.shadow().is_some_and(|s| s.waiting() == 0)
            && n.project().content_hash() == h.project().content_hash()
    });
    near.remote_choose(None);
    until_net(&mut host, &mut near, |h, _| !h.remote.operated());
    assert_eq!(host.transport.mode, OutputMode::None);
    assert!(host.remote.awake.is_none(), "the computer may sleep again");
    // This device's own song, sound and start screen.
    assert!(near.song.shadow().is_none());
    assert!(near.transport.far.is_none());
    assert!(near.remote.near.is_none());
    assert!(near.home.as_ref().is_some_and(|h| h.host.is_none()));
}

/// The host takes its song back (its 「ここで操作する」): here the song's screen stays, under the
/// card 「<host> で操作しています」 with 「切断」 and 「ここで操作する」, and the link is not made
/// again by itself. 「ここで操作する」 operates the same song again; 「切断」 gives this PC its
/// own song and start screen back.
#[test]
fn taken_back_over_the_loopback_the_song_stays_under_a_card_that_takes_it_again() {
    use super::view::bar::{Button, Card, Spot};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    use_open(&mut host, &mut near);
    // As opening the host's song from the start screen leaves it.
    near.home = None;
    let name = near.remote_host_name(hosted).unwrap();
    let song = host.project().name.clone();
    let hash = host.project().content_hash();
    host.remote.take_back();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        n.remote.link().is_some_and(|l| l.state.is_final()) && n.remote_card().is_some()
    });
    assert_eq!(
        near.remote.link().unwrap().state,
        super::LinkState::Offline(super::OfflineReason::TakenBack),
        "said why, and not trying again"
    );
    // A while later: the same, and no link made again by itself.
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        host.remote_step(Instant::now(), false);
        near.remote_step(Instant::now(), false);
        near.remote_tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(near.home.is_none(), "the song's screen stays");
    assert!(near.song.shadow().is_some(), "the host's song stays shown");
    assert_eq!(near.project().content_hash(), hash);
    assert!(!near.transport.playing);
    assert_eq!(
        near.remote_card(),
        Some(Card::Using {
            who: name.clone(),
            song: song.clone(),
            host: false
        })
    );
    assert_eq!(
        near.remote.link().unwrap().state,
        super::LinkState::Offline(super::OfflineReason::TakenBack)
    );
    assert!(!host.remote.operated());
    assert!(host.remote.host.is_none());
    // 「ここで操作する」, pressed on the card: the same song, operated from here again.
    let g = near.geometry(1440.0, 860.0);
    let press = |s: &mut Studio, b: Button| {
        let r = s.remote_rect(&g, Spot::Button(b)).expect("the button");
        assert!(s.remote_card_press(&g, r.x + r.w / 2.0, r.y + r.h / 2.0));
    };
    press(&mut near, Button::Take);
    until_net(&mut host, &mut near, |h, n| {
        n.remote_tick();
        h.remote.operated()
            && n.song.shadow().is_some_and(|s| !s.is_offline())
            && n.remote_card().is_none()
            && n.project().content_hash() == h.project().content_hash()
    });
    assert_eq!(near.project().name, song);
    assert!(near.home.is_none());
    near.song
        .run("track.add.audio", json!({"name": "Again"}))
        .unwrap();
    until_net(&mut host, &mut near, |h, _| {
        track_named(h, "Again").is_some()
    });
    // Taken back again, and 「切断」 here: this PC's own song and start screen.
    host.remote.take_back();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        matches!(n.remote_card(), Some(Card::Using { host: false, .. }))
    });
    press(&mut near, Button::Cut);
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        n.song.shadow().is_none()
    });
    assert!(near.transport.far.is_none());
    assert!(near.remote.near.is_none());
    assert!(near.home.is_some(), "the start screen");
    assert!(near.remote_card().is_none());
    assert!(!host.remote.operated());
}

/// Taken back, and then the host's Xirius closed: 「ここで操作する」 covers the song at once, and
/// says 「つながりません」 once the one attempt it asked for fails, within the link's bound on an
/// attempt (here measured, and printed).
#[test]
fn take_pressed_after_the_host_closed_covers_at_once_and_gives_up_with_the_attempt() {
    use super::view::bar::{Button, Card, Spot};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, _) = loopback(folder.path());
    use_open(&mut host, &mut near);
    near.home = None;
    host.remote.take_back();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        matches!(n.remote_card(), Some(Card::Using { host: false, .. }))
    });
    // The host's Xirius closes: nothing answers there any more.
    drop(host);
    let g = near.geometry(1440.0, 860.0);
    let r = near.remote_rect(&g, Spot::Button(Button::Take)).unwrap();
    assert!(near.remote_card_press(&g, r.x + r.w / 2.0, r.y + r.h / 2.0));
    let pressed = Instant::now();
    near.remote_tick();
    assert!(near.remote_card_holds(), "covered at once");
    let mut seen = Vec::new();
    let took = loop {
        near.remote_step(Instant::now(), false);
        near.remote_tick();
        let card = near.remote_card().unwrap_or_else(|| {
            panic!(
                "covered all along: {:?} after the press, {:?}, {seen:?}",
                pressed.elapsed(),
                near.remote.link().map(|l| &l.state),
            )
        });
        let kind = match card {
            Card::Veil => "veil",
            Card::Again { .. } => "again",
            Card::Lost { retry: true, .. } => break pressed.elapsed(),
            other => panic!("{other:?}"),
        };
        if seen.last() != Some(&kind) {
            seen.push(kind);
        }
        assert!(pressed.elapsed() < Duration::from_secs(60), "{seen:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    eprintln!(
        "「つながりません」 {:.2} s after the press, by {seen:?}",
        took.as_secs_f64()
    );
    let bound = xirius_remote::Options::default().attempt_timeout;
    assert!(took <= bound + Duration::from_secs(2), "{took:?}");
    assert_eq!(seen.first(), Some(&"veil"));
    // Nothing was waiting for an answer: where the changes are.
    assert_eq!(near.remote_card().unwrap().body(), super::view::bar::KEPT);
}

/// An edit made here as the host took its song back is not answered: once the host cannot be
/// reached, 「つながりません」 says it may not have reached it. With none, where the changes are.
#[test]
fn the_lost_card_counts_the_edits_not_answered_when_the_link_was_cut() {
    use super::view::bar::{Button, Card, KEPT, Spot};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, _) = loopback(folder.path());
    use_open(&mut host, &mut near);
    near.home = None;
    // The host takes it back; this side has not heard yet, and edits.
    host.remote.take_back();
    while host.remote.host.is_some() {
        host.remote_step(Instant::now(), false);
        std::thread::sleep(Duration::from_millis(5));
    }
    near.song
        .run("track.add.audio", json!({"name": "Late"}))
        .unwrap();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        matches!(n.remote_card(), Some(Card::Using { host: false, .. }))
    });
    assert!(track_named(&host, "Late").is_none());
    assert_eq!(near.song.shadow().unwrap().waiting(), 1);
    // The host's Xirius closes; 「ここで操作する」 cannot reach it.
    drop(host);
    let g = near.geometry(1440.0, 860.0);
    let r = near.remote_rect(&g, Spot::Button(Button::Take)).unwrap();
    assert!(near.remote_card_press(&g, r.x + r.w / 2.0, r.y + r.h / 2.0));
    let end = Instant::now() + Duration::from_secs(60);
    let card = loop {
        near.remote_step(Instant::now(), false);
        near.remote_tick();
        if let Some(card @ Card::Lost { .. }) = near.remote_card() {
            break card;
        }
        assert!(Instant::now() < end, "not lost in a minute");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(card.body(), "最後の変更 1 件は届いていないかもしれません");
    assert_ne!(card.body(), KEPT);
}

/// The host's save mark is not shown while the link is cut (taken back, trying again, lost):
/// the host may save or close its song meanwhile. With the link, it shows again.
#[test]
fn the_host_s_save_mark_is_not_shown_while_the_link_is_cut() {
    use super::view::bar::{Button, Card, Spot};
    use crate::keep::SaveMark;
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, _) = loopback(folder.path());
    use_open(&mut host, &mut near);
    near.home = None;
    near.song
        .run("track.add.audio", json!({"name": "Not saved"}))
        .unwrap();
    until_net(&mut host, &mut near, |h, n| {
        track_named(h, "Not saved").is_some() && n.save_mark() == SaveMark::Unsaved
    });
    host.remote.take_back();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        matches!(n.remote_card(), Some(Card::Using { host: false, .. }))
    });
    assert_eq!(near.save_mark(), SaveMark::Hidden, "cut: not said");
    let g = near.geometry(1440.0, 860.0);
    let r = near.remote_rect(&g, Spot::Button(Button::Take)).unwrap();
    assert!(near.remote_card_press(&g, r.x + r.w / 2.0, r.y + r.h / 2.0));
    near.remote_tick();
    assert_eq!(near.save_mark(), SaveMark::Hidden, "connecting: not said");
    until_net(&mut host, &mut near, |h, n| {
        n.remote_tick();
        h.remote.operated() && n.remote_card().is_none()
    });
    until_net(&mut host, &mut near, |_, n| {
        n.save_mark() == SaveMark::Unsaved
    });
}

/// 「閉じる」 on another PC's song (its menu: `project.close`) ends the link as 「切断」 does: this
/// PC's own start screen comes back, and the song stays open on its PC. A notice said on that
/// song is not left on the start screen, and one on the start screen not on the song opened.
#[test]
fn closing_another_pcs_song_cuts_the_link_and_leaves_no_notice_behind() {
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    use_open(&mut host, &mut near);
    near.home = None;
    let song = host.project().name.clone();
    let hash = host.project().content_hash();
    assert!(near.toggle_record());
    assert!(near.toast.is_some(), "the refusal is said");
    let g = near.geometry(1440.0, 860.0);
    near.run_parsed(&g, "project.close".into(), serde_json::Map::new(), false);
    until_net(&mut host, &mut near, |h, n| {
        n.remote_tick();
        n.song.shadow().is_none() && !h.remote.operated()
    });
    assert!(near.home.is_some(), "the start screen");
    assert!(near.opening.is_none(), "nothing of this PC's opens");
    assert!(near.remote.near.is_none());
    assert!(near.transport.far.is_none());
    assert!(
        near.toast.is_none(),
        "the refusal is not left on the start screen"
    );
    assert_eq!(host.project().name, song, "the song stays open there");
    assert_eq!(host.project().content_hash(), hash);
    // Opened again from the start screen: what the start screen said does not follow.
    near.warn("この画面での案内".into(), None);
    near.remote_choose(Some(hosted));
    until_net(&mut host, &mut near, |h, n| {
        h.remote.host.is_some()
            && n.remote
                .link()
                .is_some_and(|l| l.state == super::LinkState::Ready)
    });
    use_open(&mut host, &mut near);
    assert!(
        near.toast.is_none(),
        "the start screen's notice is gone with it"
    );
}

/// The host whose song, saved in `folder`, another PC operates: what that PC edits is not
/// saved yet when `edit`.
fn operated_saved_song(folder: &std::path::Path, edit: bool) -> (Pair, wire::TestWire) {
    let mut host = Studio::new(crate::song::Song::empty());
    host.song
        .run("track.add.audio", json!({"name": "Saved"}))
        .unwrap();
    host.song.save_as(&folder.join("Saved")).unwrap();
    host.after_edit();
    let (h, n) = wire::pair(ROUND_TRIP / 2);
    let watch = n.clone();
    let mut p = Pair::link_to(host, (h, n));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.near.song.shadow().is_some_and(|s| !s.is_offline()));
    p.settle();
    if edit {
        p.near
            .song
            .run("track.add.audio", json!({"name": "Edited there"}))
            .unwrap();
        p.settle();
        p.until(|p| p.host.song.unsaved());
    }
    assert!(p.host.remote.operated());
    (p, watch)
}

/// The window's close the OS asked for (the caption's ×, Alt+F4, the taskbar), as the frame
/// goes through it: true when the window goes.
fn knock_to_close(s: &mut Studio) -> bool {
    use crate::context::key_more::WindowAsk;
    s.close_knock.set(true);
    s.take_window_ask() == Some(WindowAsk::Quit) && s.close_now()
}

/// The person at the host closes its window while another PC operates it, nothing unsaved:
/// the song comes back to this PC as with 「ここで操作する」 and the window goes. The other PC is
/// told this Xirius is no longer there, not that the host's screen took the song.
#[test]
fn the_host_closes_while_another_pc_operates_it() {
    let folder = tempfile::tempdir().unwrap();
    let (mut p, watch) = operated_saved_song(folder.path(), false);
    let mut gone = knock_to_close(&mut p.host);
    for _ in 0..200 {
        if gone {
            break;
        }
        p.step();
        p.host.poll_saving();
        gone = p.host.take_window_ask().is_some() && p.host.close_now();
    }
    assert!(gone, "the window goes");
    assert!(p.host.unsaved.is_none(), "nothing to ask");
    assert!(!p.host.remote.operated());
    assert!(p.host.remote.host.is_none());
    // The window closed: the frame lets go of the device.
    p.host.remote_window_closed();
    assert_eq!(watch.closed_by_them(), Some(CloseCode::NotAccepting));
}

/// The same with an edit of the other PC not saved: 「変更を保存しますか」 shows on the host's
/// screen. 「やめる」 keeps the window, and the song is this PC's to edit; the other PC is told
/// the host's screen took it back, as with 「ここで操作する」.
#[test]
fn the_host_closes_while_operated_and_asks_and_stays_on_cancel() {
    use crate::unsaved::Choice;
    let folder = tempfile::tempdir().unwrap();
    let (mut p, watch) = operated_saved_song(folder.path(), true);
    assert!(!knock_to_close(&mut p.host), "the window stays");
    p.until(|p| {
        p.host.poll_saving();
        p.host.unsaved.is_some() || p.host.saving.is_none() && !p.host.remote.operated()
    });
    assert!(p.host.save_question().is_some(), "「変更を保存しますか」");
    assert!(!p.host.remote.operated(), "the song is back on this PC");
    p.host.answer_save(Choice::Cancel);
    p.until(|_| watch.closed_by_them().is_some());
    assert_eq!(watch.closed_by_them(), Some(CloseCode::TakenBack));
    assert!(p.host.window_ask.is_none(), "the window stays");
    assert!(!p.host.input_blocked(), "this PC can edit");
    assert!(p.host.remote.host.is_none());
    p.host
        .song
        .run("track.add.audio", json!({"name": "Here"}))
        .unwrap();
    assert!(track_named(&p.host, "Here").is_some());
}

/// Over the network: the host's Xirius closes while this PC operates it, and this PC says at
/// once that it cannot reach it (Xirius not running there), on its own start screen.
#[test]
fn the_near_side_hears_at_once_that_the_host_s_xirius_closed() {
    use super::view::{Phase, home};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    use_open(&mut host, &mut near);
    let mut gone = knock_to_close(&mut host);
    let end = Instant::now() + Duration::from_secs(60);
    while !gone {
        assert!(Instant::now() < end, "the window goes in a minute");
        host.remote_step(Instant::now(), false);
        host.poll_saving();
        if host.unsaved.is_some() {
            host.answer_save(crate::unsaved::Choice::Discard);
        }
        gone = host.take_window_ask().is_some() && host.close_now();
        std::thread::sleep(Duration::from_millis(5));
    }
    host.remote_window_closed();
    let at = Instant::now();
    until_net(&mut host, &mut near, |_, n| {
        n.remote_tick();
        n.remote.link().is_some_and(|l| l.state.is_final()) && n.song.shadow().is_none()
    });
    assert!(at.elapsed() < Duration::from_secs(10), "at once");
    let state = near.remote.link().unwrap().state.clone();
    assert_eq!(Phase::of(&state), Phase::Unreachable, "{state:?}");
    assert!(near.home.as_ref().is_some_and(|h| h.host == Some(hosted)));
    assert_eq!(
        home::dead_why(&near, Phase::Unreachable),
        Some(home::UNREACHABLE_WHY)
    );
}

/// Taken back while only linked (the start screen, no song of the host's open): the start
/// screen says the host's screen took it, not that the host cannot be reached.
#[test]
fn taken_back_on_the_start_screen_says_the_host_took_it() {
    use super::view::{Phase, home};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    host.remote.take_back();
    until_net(&mut host, &mut near, |_, n| {
        n.remote.link().is_some_and(|l| l.state.is_final())
    });
    near.remote_step(Instant::now(), false);
    near.remote_tick();
    assert!(near.song.shadow().is_none());
    assert!(near.home.as_ref().is_some_and(|h| h.host == Some(hosted)));
    let said = home::dead_why(&near, Phase::Taken).expect("why");
    assert_ne!(said, home::UNREACHABLE_WHY);
    assert_eq!(said, home::TAKEN_BACK_WHY);
}

/// Waits for what the application FIFO holds, as leaving does: a device dropped closes there,
/// and frees the folder of its keys once it is done.
pub(crate) fn until_closed() {
    let end = Instant::now() + Duration::from_secs(60);
    while crate::ancillary_io::pending() {
        assert!(Instant::now() < end, "the device closed in a minute");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The window closes: the device closes on the application FIFO (which leaving waits for), not
/// on the screen's thread. The other PC hears the link end, and once the FIFO is done the
/// folder of the keys is free for the next start.
#[test]
fn a_closed_window_closes_the_device_on_the_fifo_and_frees_its_folder() {
    use xirius_remote::{Settings, Store};
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, _) = loopback(folder.path());
    use_open(&mut host, &mut near);
    host.remote_window_closed();
    assert!(host.remote.net.is_none());
    let end = Instant::now() + Duration::from_secs(60);
    while crate::ancillary_io::pending() {
        assert!(Instant::now() < end, "the device closed in a minute");
        std::thread::sleep(Duration::from_millis(5));
    }
    until_net(&mut host, &mut near, |_, n| {
        n.remote
            .link()
            .is_some_and(|l| l.state != super::LinkState::Ready)
    });
    let store = Store::new(folder.path().join("host"));
    host.remote.net = Some(Box::new(
        super::net::Net::start(Settings::loopback(), store, "host".into()).unwrap(),
    ));
    until_net(&mut host, &mut near, |h, _| {
        assert!(h.remote.failed.is_none(), "{:?}", h.remote.failed);
        h.remote.available()
    });
}

/// 「取り消す」 and 「一覧から外す」 save their lists on the link's threads: the screen's call
/// returns once it is asked, the end comes once, and the lists on the disk are the new ones.
#[test]
fn a_revocation_and_a_host_taken_off_are_saved_on_the_link_s_threads() {
    use xirius_remote::Store;
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    let device = host.remote.devices()[0].id;
    host.remote.revoke(device).unwrap();
    let mut saved = None;
    until_net(&mut host, &mut near, |h, n| {
        saved = saved.take().or_else(|| h.remote.take_saved());
        saved.is_some() && n.remote.link().is_some_and(|l| l.state.is_final())
    });
    assert!(matches!(saved, Some(Ok(()))));
    assert!(host.remote.take_saved().is_none(), "said once");
    assert!(host.remote.devices().is_empty());
    let allowed = Store::new(folder.path().join("host")).allowed().unwrap();
    assert!(allowed.peers().iter().all(|p| p.revoked));
    // A PC not on the list is said so at once.
    assert!(matches!(
        host.remote.revoke(hosted),
        Err(super::RemoteError::Unknown)
    ));
    near.remote.forget_host(hosted).unwrap();
    let mut saved = None;
    until_net(&mut host, &mut near, |_, n| {
        saved = n.remote.take_saved();
        saved.is_some()
    });
    assert!(matches!(saved, Some(Ok(()))));
    assert!(near.remote.hosts().is_empty());
    let hosts = Store::new(folder.path().join("near")).hosts().unwrap();
    assert!(hosts.peers().is_empty());
}

/// Closes `s`'s device as the window closing does, and starts it again in the same folder.
fn start_again(s: &mut Studio, other: &mut Studio, folder: &std::path::Path, name: &str) {
    use xirius_remote::{Settings, Store};
    s.remote_window_closed();
    let end = Instant::now() + Duration::from_secs(60);
    while crate::ancillary_io::pending() {
        assert!(Instant::now() < end, "the device closed in a minute");
        std::thread::sleep(Duration::from_millis(5));
    }
    let store = Store::new(folder.join(name));
    s.remote.net = Some(Box::new(
        super::net::Net::start(Settings::loopback(), store, name.into()).unwrap(),
    ));
    until_net(s, other, |s, _| s.remote.available());
    // Same machine: the other side is told where this one listens now.
    let here = s.remote.device().unwrap();
    for addr in here.local_addrs() {
        other
            .remote
            .device()
            .unwrap()
            .guest()
            .add_direct_address(here.id(), addr);
    }
}

/// The host's Xirius goes down as a killed process does, its song's mark left, and starts again
/// on what it kept in `keep`: on its start screen. Returns the one gone.
fn go_down(host: &mut Studio, keep: std::path::PathBuf) -> Studio {
    let empty = || Studio::new(crate::song::Song::empty());
    let mut gone = std::mem::replace(host, empty());
    gone.keep.settle_recent();
    let dir = gone.song.record_dir();
    let song = std::mem::replace(&mut gone.song, crate::song::Song::empty());
    song.simulate_crash();
    if let Some(dir) = dir {
        std::fs::write(dir.join("session.lock"), u32::MAX.to_string()).unwrap();
    }
    host.start_keeping(crate::keep::Keep::at(keep));
    host.wait_for_open_for_test();
    assert!(host.home_shown(), "nothing opens by itself");
    gone
}

/// Opens the song in `dir` on `s`, as the person there does.
fn opens(s: &mut Studio, dir: &std::path::Path) {
    s.finish_file_request_sync(crate::studio::FileRequest::Open, dir);
    assert_eq!(s.error, None);
    assert_eq!(s.song.record_dir().as_deref(), Some(dir));
}

/// Waits for the save of 「ほかの PC からの操作を許可」 to end, and returns how.
fn accepting_saved(host: &mut Studio, near: &mut Studio) -> Result<(), super::RemoteError> {
    let mut saved = None;
    until_net(host, near, |h, _| {
        saved = h.remote.take_saved();
        saved.is_some()
    });
    saved.unwrap().map_err(|(list, e)| {
        assert_eq!(list, super::net::List::Accepting);
        e
    })
}

/// 「ほかの PC からの操作を許可」 is kept on the disk: Xirius started again takes the PC it
/// registered without a code when it was on, and no PC when it was off.
#[test]
fn the_permission_to_be_operated_stays_as_it_was_when_xirius_starts_again() {
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, hosted) = loopback(folder.path());
    start_again(&mut host, &mut near, folder.path(), "host");
    assert!(host.remote.accepting(), "on as it was");
    near.remote.connect(hosted).unwrap();
    until_net(&mut host, &mut near, |h, n| {
        h.remote.host.is_some()
            && n.remote
                .link()
                .is_some_and(|l| l.state == super::LinkState::Ready)
    });
    host.remote.set_accepting(false).unwrap();
    accepting_saved(&mut host, &mut near).unwrap();
    start_again(&mut host, &mut near, folder.path(), "host");
    assert!(!host.remote.accepting(), "off as it was");
    near.remote.connect(hosted).unwrap();
    // Turned away at the handshake: the near side tries again later.
    until_net(&mut host, &mut near, |_, n| {
        n.remote
            .link()
            .is_some_and(|l| matches!(l.state, super::LinkState::Reconnecting { .. }))
    });
    assert!(host.remote.host.is_none(), "no PC was taken");
    near.remote.disconnect();
    // Started again after an update another PC asked for, turned off meanwhile: it stays off.
    let store = xirius_remote::Store::new(folder.path().join("host"));
    store
        .save_resume(&xirius_remote::Resume {
            from: "0.0.1".into(),
            at: xirius_remote::store::now_secs(),
        })
        .unwrap();
    start_again(&mut host, &mut near, folder.path(), "host");
    assert!(
        !store.dir().join("resume.json").exists(),
        "the note was read"
    );
    assert!(!host.remote.accepting(), "off as it was before the update");
}

/// A broken file of 「ほかの PC からの操作を許可」 starts it off, and turning it on again mends
/// it. One that cannot be written is said on the screen, and the setting stays as it was set.
#[test]
fn a_broken_permission_file_starts_off_and_one_not_written_is_said() {
    let folder = tempfile::tempdir().unwrap();
    let (mut host, mut near, _) = loopback(folder.path());
    let store = xirius_remote::Store::new(folder.path().join("host"));
    let file = store.dir().join("accepting.json");
    std::fs::write(&file, b"{\"on\":").unwrap();
    start_again(&mut host, &mut near, folder.path(), "host");
    assert!(!host.remote.accepting(), "broken: off");
    host.remote.set_accepting(true).unwrap();
    accepting_saved(&mut host, &mut near).unwrap();
    assert!(store.accepting(), "mended");
    // A folder where the file goes: it cannot be written.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    host.remote.set_accepting(false).unwrap();
    until_net(&mut host, &mut near, |h, _| {
        h.remote_tick();
        h.toast.is_some()
    });
    let toast = host.toast.take().unwrap();
    assert!(toast.alert);
    assert!(
        toast.text.starts_with("遠隔の設定を読み書きできません"),
        "{}",
        toast.text
    );
    assert!(!host.remote.accepting(), "off as it was set");
}

#[test]
fn a_window_that_does_not_open_the_device_has_nothing_of_it() {
    let mut s = Studio::sample();
    // A script's window, which has no way to open it: what is asked for is refused.
    assert!(!s.remote_start_tick().started);
    assert!(matches!(
        s.remote.set_accepting(true),
        Err(super::RemoteError::Off)
    ));
    assert!(s.remote.net.is_none());
    assert!(!s.remote.available());
    assert!(!s.remote_step(Instant::now(), false));
    assert!(!s.remote.active());
    assert!(s.remote.devices().is_empty());
    assert!(s.remote.hosts().is_empty());
    assert!(matches!(s.remote.open_code(), Err(super::RemoteError::Off)));
    assert!(s.remote.link().is_none());
    assert!(s.song.shadow().is_none(), "the song is this device's own");
    // Playing here starts no sound thread of the remote's.
    let started = super::sound::started();
    s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
    s.toggle_play();
    s.remote_step(Instant::now(), false);
    s.toggle_play();
    assert_eq!(super::sound::started(), started);
}

/// A host as its window is: the song open there, its sound prepared behind the scenes
/// (`windowed`) and ready before the other device uses it.
fn windowed_host(host: &mut Studio) {
    use xirius_session::output::OutputMode;
    host.transport.mode = OutputMode::Silent { paced: true };
    host.transport.bind_window();
    host.prepare_song();
    let end = Instant::now() + Duration::from_secs(60);
    while host.sound_preparing() {
        host.poll_preparing();
        // Plug-ins this PC does not have: 「続ける」, as the person would.
        host.prepare_continue();
        assert!(
            Instant::now() < end,
            "the song never prepared: {:?}",
            host.preparing
                .as_ref()
                .map(|c| (&c.failure, c.failures.len(), c.background))
        );
        std::thread::yield_now();
    }
    assert!(host.transport.is_live(), "ready before it is used");
}

/// The song open on the host is used as it is: its player, let go as the sound turns to
/// this side, is prepared again as in the window, and the first play plays once it is.
#[test]
fn the_first_play_of_the_song_open_on_a_windowed_host_plays() {
    use xirius_session::output::OutputMode;
    let (mut p, _) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), windowed_host);
    p.near.transport.mode = OutputMode::Silent { paced: true };
    p.near.toggle_play();
    p.until_heard(|p| p.host.transport.playing && p.near.playhead > 0);
    assert!(p.near.transport.playing, "lit as it plays");
    assert!(p.near.error.is_none(), "{:?}", p.near.error);
}

/// While the host's player is prepared, the transport's asks are taken as they come and the
/// last one is what it does once it is ready: played from where it was moved to, or stopped.
#[test]
fn what_is_asked_while_the_host_s_sound_is_prepared_is_done_once_it_is_ready() {
    use xirius_remote::proto::Play;
    let at = 1920 * 4;
    for stop in [false, true] {
        let mut p = Pair::link(wire::pair(ROUND_TRIP / 2));
        windowed_host(&mut p.host);
        // The song is used, and played, moved and maybe stopped, in one go.
        p.near.remote.ask(ToHost::Resend).unwrap();
        p.near
            .remote
            .ask(ToHost::Play(Play::Play { at: 0 }))
            .unwrap();
        p.near.remote.ask(ToHost::Play(Play::Seek { at })).unwrap();
        if stop {
            p.near.remote.ask(ToHost::Play(Play::Pause)).unwrap();
        }
        p.until(|p| p.host.remote.host.as_ref().is_some_and(|l| l.op.using()));
        assert!(p.host.sound_preparing(), "asked while it is prepared");
        p.until_heard(|p| !p.host.sound_preparing() && p.host.transport.is_live());
        for _ in 0..20 {
            p.step();
        }
        assert_eq!(p.host.transport.playing, !stop, "stopped: {stop}");
        if stop {
            assert_eq!(p.host.playhead, at);
        } else {
            assert_eq!(p.host.transport.from, at, "played from where it was moved");
        }
        p.until(|p| p.near.transport.playing == !stop);
    }
}

/// A play the host cannot start, its player failing as it is prepared, is said on this side,
/// and the button lit as it was pressed goes back.
#[test]
fn a_play_the_host_cannot_start_is_said_and_the_button_goes_back() {
    use xirius_session::output::OutputMode;
    let mut p = Pair::link(wire::pair(ROUND_TRIP / 2));
    windowed_host(&mut p.host);
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| p.host.remote.host.as_ref().is_some_and(|l| l.op.using()));
    // Prepared again as the song is used, and failing as a sound device can.
    let card = p.host.preparing.as_mut().expect("prepared as it is used");
    card.failure = Some("出力を開けません".into());
    p.until(|p| p.near.transport.far.is_some());
    p.near.transport.mode = OutputMode::Silent { paced: true };
    p.near.toggle_play();
    assert!(p.near.transport.playing, "lit at once");
    p.until(|p| p.near.error.is_some() && !p.near.transport.playing);
    assert_eq!(p.near.error.as_deref(), Some("出力を開けません"));
    assert!(!p.host.transport.playing);
}

/// Stopped, the near side goes back to where it played from, as with this PC's own song.
#[test]
fn stopping_the_host_s_song_goes_back_to_where_it_played_from() {
    let (mut p, _) = Pair::start_heard(wire::pair(ROUND_TRIP / 2), |_| {});
    let at = 1920 * 4;
    p.near.seek(at);
    play_heard(&mut p);
    assert!(p.near.playhead > at);
    p.near.stop_transport();
    assert_eq!(p.near.playhead, at, "back at once");
    p.until_heard(|p| !p.host.transport.playing && p.host.playhead == at);
    p.until(|p| p.near.playhead == at && !p.near.transport.playing);
}

/// The device comes up on threads of its own after the window opened: the step that takes it
/// says the screen changed, so that 「ほかの PC を追加…」 shows then, not at whatever draws the
/// window next.
#[test]
fn the_step_that_takes_the_device_as_it_comes_up_says_the_screen_changed() {
    use xirius_remote::{Settings, Store};
    let folder = tempfile::tempdir().unwrap();
    let mut s = Studio::sample();
    let store = Store::new(folder.path().join("host"));
    s.remote.net = Some(Box::new(
        super::net::Net::start(Settings::loopback(), store, "host".into()).unwrap(),
    ));
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let changed = s.remote_step(Instant::now(), false);
        if s.remote.available() {
            assert!(changed, "the step that took the device redraws");
            break;
        }
        assert!(Instant::now() < end, "the device came up");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!s.remote_step(Instant::now(), false), "once");
}

mod open;
mod press;
mod resume;
