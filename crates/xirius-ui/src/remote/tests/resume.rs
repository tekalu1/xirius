//! The link lost and made again (ARC-065): the network cut at a moment chosen (whatever was
//! on its way, either way, is lost), then a new link, as the network side makes one once the
//! host is there again. Both songs come out the same, and nothing the near side asked runs
//! twice on the host.

use super::*;

/// Bulk items come this much later than the operation stream: a whole song can be cut while
/// it arrives.
const BULK_LATER: Duration = Duration::from_millis(300);

/// A pair linked over a way the test can cut, the song open on the host used.
fn cuttable() -> (Pair, wire::TestWire) {
    Pair::start_heard(wire::pair_with(ROUND_TRIP / 2, BULK_LATER), |_| {})
}

/// As [`cuttable`], the host's song saved in `folder` (a version is saved beside it).
fn cuttable_saved(folder: &std::path::Path) -> (Pair, wire::TestWire) {
    let mut host = Studio::sample();
    host.song.save_as(&folder.join("Song")).unwrap();
    let (h, n) = wire::pair_with(ROUND_TRIP / 2, BULK_LATER);
    let way = n.clone();
    let mut p = Pair::link_to(host, (h, n));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| resumed(p));
    (p, way)
}

/// The network goes now, and both sides hear it.
fn cut(p: &mut Pair, way: &wire::TestWire) {
    way.cut(p.now);
    p.until(|p| {
        p.near.remote.near.as_ref().is_some_and(|n| n.closed) && !p.host.remote.operated()
    });
}

/// The network is back: a new link, as the network side makes one. Returns its way.
fn relink(p: &mut Pair) -> wire::TestWire {
    let (h, n) = wire::pair_with(ROUND_TRIP / 2, BULK_LATER);
    let way = n.clone();
    let now = p.now;
    p.host.host_linked(vec![Box::new(h)], now);
    p.near.near_linked(Box::new(n), host_id());
    way
}

/// The near side has the host's song again and edits it.
fn resumed(p: &Pair) -> bool {
    p.near.song.shadow().is_some_and(|s| !s.is_offline())
}

/// Links again and waits until the song is back and everything sent is answered.
fn resume(p: &mut Pair) -> wire::TestWire {
    let way = relink(p);
    p.until(|p| resumed(p));
    p.settle();
    way
}

/// Tracks of `name` in `s`'s song.
fn named(s: &Studio, name: &str) -> usize {
    s.project()
        .tracks
        .values()
        .filter(|t| t.name == name)
        .count()
}

fn dropped(p: &Pair) -> usize {
    p.near.remote.near.as_ref().map_or(0, |n| n.dropped)
}

/// An edit and a save cut on their way there, run there with their answer cut on its way
/// back, or answered: once the link is back each has run on the host once, and the two songs
/// are the same. While the link is down the edit stays shown, and a new edit is refused,
/// saying why.
#[test]
fn an_edit_and_a_save_cut_anywhere_on_their_way_run_once_when_the_link_is_back() {
    // Steps of the test's clock: the round trip is 20 of them.
    for at in 0..=24 {
        let folder = tempfile::tempdir().unwrap();
        let (mut p, way) = cuttable_saved(folder.path());
        let versions = p.host.song.versions().len();
        let name = format!("Cut {at}");
        p.near
            .song
            .run("track.add.audio", json!({"name": name}))
            .unwrap();
        p.near.run_command("version.save", json!({"name": name}));
        assert_eq!(p.near.error, None);
        for _ in 0..at {
            p.step();
        }
        cut(&mut p, &way);
        assert_eq!(named(&p.near, &name), 1, "{at}: the edit stays shown");
        p.near.run_command("track.add.audio", json!({"name": "While down"}));
        assert_eq!(p.near.error.as_deref(), Some(crate::remote::near::OFFLINE), "{at}");
        assert_eq!(named(&p.near, "While down"), 0, "{at}");
        p.near.error = None;
        resume(&mut p);
        assert_eq!(named(&p.host, &name), 1, "{at}: run once there");
        assert_eq!(p.host.song.versions().len(), versions + 1, "{at}: saved once");
        assert_eq!(named(&p.near, &name), 1, "{at}");
        assert_eq!(
            p.host.project().content_hash(),
            p.near.project().content_hash(),
            "{at}"
        );
        assert_eq!(dropped(&p), 0, "{at}");
        assert_eq!(p.near.error, None, "{at}");
    }
}

/// A save the host's window runs on its worker, the link cut while it runs: it finishes there
/// once, and once the link is back the song comes with it and nothing goes again.
#[test]
fn a_save_running_on_the_host_s_worker_as_the_link_is_cut_finishes_once() {
    let folder = tempfile::tempdir().unwrap();
    let (mut p, way) = cuttable_saved(folder.path());
    p.host.bind_window_io();
    let versions = p.host.song.versions().len();
    p.near.run_command("version.save", json!({"name": "Mid"}));
    p.near
        .song
        .run("track.add.audio", json!({"name": "After the save"}))
        .unwrap();
    p.until(|p| p.host.saving.is_some());
    cut(&mut p, &way);
    resume(&mut p);
    assert_eq!(p.host.song.versions().len(), versions + 1);
    assert_eq!(named(&p.host, "After the save"), 1);
    assert_eq!(p.near.error, None);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// Edits sent one after another, the link cut between them: those that came ran, the others
/// go once the link is back, in their order.
#[test]
fn edits_cut_in_the_middle_of_their_row_go_on_from_the_first_that_did_not_come() {
    for at in [3, 8, 13, 18] {
        let (mut p, way) = cuttable();
        // One edit every 4 steps; the round trip is 20.
        let mut steps = 0;
        'row: for i in 0..5 {
            p.near
                .song
                .run("track.add.audio", json!({"name": format!("Row {i}")}))
                .unwrap();
            for _ in 0..4 {
                if steps == at {
                    break 'row;
                }
                p.step();
                steps += 1;
            }
        }
        cut(&mut p, &way);
        let made: Vec<_> = (0..5)
            .filter(|i| named(&p.near, &format!("Row {i}")) == 1)
            .collect();
        let came = (0..5)
            .filter(|i| named(&p.host, &format!("Row {i}")) == 1)
            .count();
        assert!(came < made.len(), "{at}: some had not come: {came}");
        resume(&mut p);
        for i in &made {
            assert_eq!(named(&p.host, &format!("Row {i}")), 1, "{at}: {i}");
        }
        // In their order, as made here.
        let order: Vec<_> = p
            .host
            .project()
            .tracks
            .values()
            .filter(|t| t.name.starts_with("Row "))
            .map(|t| t.name.clone())
            .collect();
        let wanted: Vec<_> = made.iter().map(|i| format!("Row {i}")).collect();
        assert_eq!(order, wanted, "{at}");
        assert_eq!(
            p.host.project().content_hash(),
            p.near.project().content_hash()
        );
    }
}

/// The whole song cut while it comes back: the link made again sends it again, and the edit
/// that waited goes once.
#[test]
fn a_whole_song_cut_as_it_comes_back_is_sent_again_and_the_edit_waiting_goes_once() {
    let (mut p, way) = cuttable();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Waiting"}))
        .unwrap();
    cut(&mut p, &way);
    let way = relink(&mut p);
    // The host uses the song again and the whole song is on its way: cut it there.
    p.until(|p| p.host.remote.operated());
    p.step();
    assert!(!resumed(&p), "the song had not come");
    cut(&mut p, &way);
    assert_eq!(named(&p.host, "Waiting"), 0);
    resume(&mut p);
    assert_eq!(named(&p.host, "Waiting"), 1);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// An edit that waited while the link was down, on a track the host's person removed
/// meanwhile: it no longer applies. It is counted and said, and the two songs are the host's.
#[test]
fn an_edit_the_host_s_song_no_longer_has_a_place_for_is_counted_and_said() {
    let (mut p, way) = cuttable();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Gone"}))
        .unwrap();
    p.settle();
    let track = track_named(&p.near, "Gone").unwrap();
    p.near
        .song
        .run("track.volume.set", json!({"ids": [track], "db": -6.0}))
        .unwrap();
    cut(&mut p, &way);
    p.host
        .song
        .run("track.delete", json!({"ids": [track]}))
        .unwrap();
    resume(&mut p);
    assert_eq!(track_named(&p.near, "Gone"), None);
    assert_eq!(dropped(&p), 1);
    assert_eq!(p.near.error, Some(crate::remote::link::dropped_text(1)));
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// Cut while the host plays: the host's player stops with the device gone, and once the link
/// is back this side shows it as it is there, the songs the same; played again, its sound
/// comes again.
#[test]
fn cut_while_the_host_plays_both_sides_agree_once_the_link_is_back_and_it_plays_again() {
    let (mut p, way) = cuttable();
    play_heard(&mut p);
    cut(&mut p, &way);
    assert!(!p.near.transport.playing);
    resume(&mut p);
    p.until_heard(|p| p.near.transport.playing == p.host.transport.playing);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
    if p.near.transport.playing {
        p.near.toggle_play();
        p.until_heard(|p| !p.host.transport.playing && !p.near.transport.playing);
    }
    let before = p
        .near
        .transport
        .far
        .as_ref()
        .and_then(|f| f.stats())
        .map_or(0, |s| s.received);
    p.near.toggle_play();
    p.until_heard(|p| {
        p.host.transport.playing
            && p.near
                .transport
                .far
                .as_ref()
                .and_then(|f| f.stats())
                .is_some_and(|s| s.received > before + 100)
    });
}

/// The link cut again and again, at every kind of moment: as edits go, as their answers come
/// back, as the host's own changes come, and as the whole song comes back. Each edit made
/// here is on the host once, and the songs are the same.
#[test]
fn a_link_cut_again_and_again_leaves_one_song_with_each_edit_once() {
    let (mut p, mut way) = cuttable();
    let mut made = Vec::new();
    for round in 0..16usize {
        for i in 0..3 {
            let name = format!("R{round}-{i}");
            p.near
                .song
                .run("track.add.audio", json!({"name": name}))
                .unwrap();
            made.push(name);
            p.step();
        }
        if round % 4 == 1 {
            // The host's own change, on its way when the link goes.
            p.host
                .song
                .run("marker.add", json!({"at": 960 * (round as i64 + 1)}))
                .unwrap();
        }
        // Somewhere from before anything came to after the answers came back.
        for _ in 0..(round * 7) % 26 {
            p.step();
        }
        cut(&mut p, &way);
        if round % 3 == 2 {
            // The host's person edits while the link is down.
            p.host
                .song
                .run("marker.add", json!({"at": 480 + 960 * round as i64}))
                .unwrap();
        }
        way = relink(&mut p);
        if round % 5 == 3 {
            // Down again while the whole song comes back.
            p.until(|p| p.host.remote.operated());
            p.step();
            cut(&mut p, &way);
            way = relink(&mut p);
        }
        p.until(|p| resumed(p));
    }
    p.settle();
    for name in &made {
        assert_eq!(named(&p.host, name), 1, "{name}");
    }
    assert_eq!(dropped(&p), 0);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}
