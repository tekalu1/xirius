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
    p.until(|p| p.near.remote.near.as_ref().is_some_and(|n| n.closed) && !p.host.remote.operated());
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
        p.near
            .run_command("track.add.audio", json!({"name": "While down"}));
        assert_eq!(
            p.near.error.as_deref(),
            Some(crate::remote::near::OFFLINE),
            "{at}"
        );
        assert_eq!(named(&p.near, "While down"), 0, "{at}");
        p.near.error = None;
        resume(&mut p);
        assert_eq!(named(&p.host, &name), 1, "{at}: run once there");
        assert_eq!(
            p.host.song.versions().len(),
            versions + 1,
            "{at}: saved once"
        );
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
/// once (while the link is down, or after it is back), and once the link is back the song
/// comes with it and nothing goes again.
#[test]
fn a_save_running_on_the_host_s_worker_as_the_link_is_cut_finishes_once() {
    for done_while_down in [true, false] {
        let folder = tempfile::tempdir().unwrap();
        let (mut p, way) = cuttable_saved(folder.path());
        p.host.bind_window_io();
        // Read from the disk: a window reads its list of versions later, on a worker.
        let kept = |s: &Studio| {
            s.song
                .session()
                .store()
                .unwrap()
                .list_versions()
                .unwrap()
                .len()
        };
        let versions = kept(&p.host);
        p.near.run_command("version.save", json!({"name": "Mid"}));
        p.near
            .song
            .run("track.add.audio", json!({"name": "After the save"}))
            .unwrap();
        p.until(|p| p.host.saving.is_some());
        cut(&mut p, &way);
        // The window goes on with its worker, the link down or back. What is asked over the new
        // link waits for the save, and the edits sent again run on the worker too.
        if done_while_down {
            p.host.wait_for_save();
            relink(&mut p);
        } else {
            relink(&mut p);
            p.until_heard(|p| p.host.remote.operated());
            p.host.wait_for_save();
        }
        p.until_heard(|p| resumed(p));
        p.settle_heard();
        assert_eq!(kept(&p.host), versions + 1, "{done_while_down}");
        assert_eq!(named(&p.host, "After the save"), 1, "{done_while_down}");
        assert_eq!(p.near.error, None, "{done_while_down}");
        assert_eq!(
            p.host.project().content_hash(),
            p.near.project().content_hash(),
            "{done_while_down}"
        );
    }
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

/// The first clip of `s`'s song.
fn first_clip(s: &Studio) -> String {
    s.project()
        .tracks
        .values()
        .find_map(|t| t.clips.first().map(|c| c.id.to_string()))
        .expect("the sample has clips")
}

fn has_clip(s: &Studio, id: &str) -> bool {
    s.project()
        .tracks
        .values()
        .any(|t| t.clips.iter().any(|c| c.id.to_string() == id))
}

/// The host's song is replaced by the one in `dir`, as when it is opened there.
fn open_on_host(p: &mut Pair, dir: &std::path::Path) {
    p.host.song.open(dir).unwrap();
    p.host.song_replaced(Ok(None));
}

/// Edits on their way as the link is cut (before they came, after they ran with their answers
/// cut, and as the history move after them goes), and the host's person opens another song
/// meanwhile, whose ids are the same: none of them goes to it. How many were not sent again
/// is said here, and both sides have the other song as it is.
#[test]
fn edits_kept_while_the_link_was_down_do_not_go_to_another_song_opened_on_the_host() {
    // Steps of the test's clock: the round trip is 20 of them.
    for at in [0, 15, 25] {
        let folder = tempfile::tempdir().unwrap();
        let other = folder.path().join("Other");
        Studio::sample().song.save_as(&other).unwrap();
        let (mut p, way) = cuttable();
        let clip = first_clip(&p.near);
        p.near
            .song
            .run("clip.delete", json!({"ids": [clip]}))
            .unwrap();
        p.near
            .song
            .run("track.add.audio", json!({"name": "Kept"}))
            .unwrap();
        p.near.song.run("history.undo", json!({})).unwrap();
        for _ in 0..at {
            p.step();
        }
        cut(&mut p, &way);
        let waiting = p.near.song.shadow().unwrap().waiting();
        assert!(waiting > 0, "{at}: something waits");
        open_on_host(&mut p, &other);
        let opened = p.host.project().content_hash();
        assert!(has_clip(&p.host, &clip), "{at}: the same ids");
        resume(&mut p);
        assert_eq!(
            p.host.project().content_hash(),
            opened,
            "{at}: none went to it"
        );
        assert_eq!(dropped(&p), waiting, "{at}");
        assert_eq!(
            p.near.error,
            Some(crate::remote::link::reopened_text(waiting)),
            "{at}"
        );
        assert_eq!(
            p.host.project().content_hash(),
            p.near.project().content_hash(),
            "{at}"
        );
        // Edits go on as before, on this song.
        p.near.error = None;
        p.near
            .song
            .run("track.add.audio", json!({"name": "After"}))
            .unwrap();
        p.settle();
        assert_eq!(named(&p.host, "After"), 1, "{at}");
    }
}

/// An edit that ran on the host, its answer cut on its way back, and Xirius on the host
/// started again with the song as it kept it: the host no longer knows what it took, so
/// nothing is sent again, it is said, and the edit is in the song once.
#[test]
fn an_edit_whose_answer_was_cut_is_not_sent_again_to_a_host_started_again() {
    let folder = tempfile::tempdir().unwrap();
    let (mut p, way) = cuttable_saved(folder.path());
    p.near
        .song
        .run("track.add.audio", json!({"name": "Once"}))
        .unwrap();
    // Run there; its answer is on its way back.
    p.until(|p| named(&p.host, "Once") == 1);
    cut(&mut p, &way);
    assert_eq!(p.near.song.shadow().unwrap().waiting(), 1);
    // The host's Xirius ends and starts again, the song as it was kept with the edit.
    let kept = folder.path().join("Kept");
    p.host.song.save_as(&kept).unwrap();
    let mut again = Studio::sample();
    again.song.open(&kept).unwrap();
    again.song_replaced(Ok(None));
    p.host = again;
    resume(&mut p);
    assert_eq!(named(&p.host, "Once"), 1, "not run twice");
    assert_eq!(dropped(&p), 1);
    assert_eq!(p.near.error, Some(crate::remote::link::reopened_text(1)));
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// A press on the metronome in the top bar of `s`'s window.
fn press_metronome(s: &mut Studio) {
    use crate::{studio::Hit, topbar::BarButton};
    let g = s.geometry(1440.0, 860.0);
    let (x, y) = s.center_of(&g, Hit::Bar(BarButton::Metronome)).unwrap();
    s.screen_press(&g, x, y, 1, Default::default(), None);
}

/// The metronome as the host has it and as the near side's top bar shows it.
fn metronomes(p: &Pair) -> (bool, bool) {
    (p.host.transport.metronome, p.near.bar_view().metronome)
}

/// The metronome turned on or off here goes on as it was when the link is back, though Xirius
/// on the host started again meanwhile and starts with it off: it is never shown off here on
/// the way. What a person turned it to on the host stands, whether Xirius started again there
/// or not.
#[test]
fn the_metronome_goes_on_as_it_was_unless_a_person_changed_it_on_the_host() {
    // (presses here before the cut, started again, presses there meanwhile, then on or off)
    for (here, again, there, on) in [
        (1, true, 0, true),
        (2, true, 0, false),
        (1, true, 1, true),
        (1, true, 2, false),
        (2, true, 1, true),
        (1, false, 0, true),
        (1, false, 1, false),
        (2, false, 1, true),
    ] {
        let case = format!("{here} {again} {there}");
        let folder = tempfile::tempdir().unwrap();
        let (mut p, way) = cuttable_saved(folder.path());
        for n in 0..here {
            press_metronome(&mut p.near);
            p.until(|p| p.host.transport.metronome == (n % 2 == 0));
        }
        // What the host says of it is here.
        for _ in 0..40 {
            p.step();
        }
        cut(&mut p, &way);
        if again {
            let kept = folder.path().join("Kept");
            p.host.song.save_as(&kept).unwrap();
            let mut started = Studio::sample();
            started.song.open(&kept).unwrap();
            started.song_replaced(Ok(None));
            p.host = started;
        }
        for _ in 0..there {
            press_metronome(&mut p.host);
        }
        relink(&mut p);
        for _ in 0..200 {
            p.step();
            let shown = metronomes(&p).1;
            assert!(shown == (here == 1) || shown == on, "{case}: on the way");
            assert!(there > 0 || shown == on, "{case}: never otherwise");
        }
        assert!(resumed(&p), "{case}");
        assert_eq!(metronomes(&p), (on, on), "{case}");
        // The button here does what it says from then on.
        press_metronome(&mut p.near);
        p.until(|p| metronomes(p) == (!on, !on));
    }
}

/// A host linked for the first time is shown as it is there: this PC's own metronome does not
/// go to it.
#[test]
fn this_pc_s_own_metronome_does_not_go_to_a_host() {
    let mut p = Pair::link(wire::pair(ROUND_TRIP / 2));
    press_metronome(&mut p.near);
    assert!(p.near.transport.metronome);
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| resumed(p));
    for _ in 0..60 {
        p.step();
    }
    assert_eq!(metronomes(&p), (false, false));
}

/// Edits made here while another song asked for opens on the host, the link up: they were
/// made on the song that goes, and none of them lands on the one that opens.
#[test]
fn edits_made_while_another_song_opens_on_the_host_do_not_land_on_it() {
    let folder = tempfile::tempdir().unwrap();
    let mut host = Studio::sample();
    host.keep = crate::keep::Keep::at(folder.path().join("keep"));
    let other = folder.path().join("Other");
    Studio::sample().song.save_as(&other).unwrap();
    host.keep
        .remember(&other, "Other", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
    p.near.remote.ask(ToHost::Resend).unwrap();
    p.until(|p| resumed(p));
    p.until(|p| p.near.remote.songs().iter().any(|s| s.name == "Other"));
    let number = p
        .near
        .remote
        .songs()
        .iter()
        .find(|s| s.name == "Other")
        .unwrap()
        .number;
    p.near.remote.open_song(number).unwrap();
    // The ask is on its way first; these follow it.
    p.step();
    let clip = first_clip(&p.near);
    p.near
        .song
        .run("clip.delete", json!({"ids": [clip]}))
        .unwrap();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Late"}))
        .unwrap();
    p.until_heard(|p| {
        if p.near.remote.question().is_some() {
            p.near.remote.answer(crate::unsaved::Choice::Discard);
        }
        p.host.song.dir().as_deref() == Some(other.as_path())
            && p.near.remote.opening().is_none()
            && resumed(p)
    });
    p.settle();
    assert_eq!(named(&p.host, "Late"), 0);
    assert!(has_clip(&p.host, &clip));
    assert_eq!(dropped(&p), 2);
    assert_eq!(p.near.error, Some(crate::remote::link::reopened_text(2)));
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

/// One step of the near side alone: the host's screen is held up (a heavy job, a PC gone to
/// sleep) and reads nothing, the network still up.
fn near_only(p: &mut Pair) {
    p.now += crate::remote::STEP;
    p.near.remote_step(p.now, false);
}

/// The near side says the host does not answer.
fn silent(p: &Pair) -> bool {
    p.near
        .remote
        .link()
        .is_some_and(|l| l.silent_since.is_some())
}

/// The host's screen held up, the network still up: a few seconds without a word from it,
/// and this side says it does not answer and takes no new edit. What was sent before stays
/// shown and waits; once the host goes on it is answered, once, and edits are taken again.
#[test]
fn a_host_that_says_nothing_for_seconds_is_said_not_to_answer_and_takes_no_new_edit() {
    let (mut p, _) = cuttable();
    p.near
        .song
        .run("track.add.audio", json!({"name": "Sent"}))
        .unwrap();
    let held = p.now;
    // The host said it is there at most a little before: not long enough yet.
    while p.now < held + Duration::from_millis(2_500) {
        near_only(&mut p);
    }
    assert!(!silent(&p), "a few seconds are not enough");
    p.near
        .run_command("track.add.audio", json!({"name": "Before"}));
    assert_eq!(p.near.error, None);
    while p.now < held + Duration::from_secs(6) {
        near_only(&mut p);
    }
    assert!(silent(&p), "said not to answer");
    p.near
        .run_command("track.add.audio", json!({"name": "While silent"}));
    assert_eq!(p.near.error.as_deref(), Some(crate::remote::near::SILENT));
    assert_eq!(named(&p.near, "While silent"), 0, "not shown, so not lost");
    assert_eq!(named(&p.near, "Sent"), 1, "what was sent stays shown");
    assert_eq!(named(&p.near, "Before"), 1);
    assert_eq!(p.near.song.shadow().map(|s| s.waiting()), Some(2));
    p.near.error = None;
    // The host goes on.
    p.until(|p| !silent(p));
    p.settle();
    assert_eq!(named(&p.host, "Sent"), 1);
    assert_eq!(named(&p.host, "Before"), 1);
    assert_eq!(named(&p.host, "While silent"), 0);
    p.near
        .run_command("track.add.audio", json!({"name": "After"}));
    assert_eq!(p.near.error, None);
    p.settle();
    assert_eq!(named(&p.host, "After"), 1);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// Saved, then the host's screen held up, then an edit and Ctrl+S before this side says the
/// host does not answer: the mark never says saved while an edit waits for its answer, says
/// saving while the save does, and is not shown while the host does not answer, as while the
/// link is cut. Once the host goes on, the mark is the host's again, and the edit is saved.
#[test]
fn the_save_mark_never_says_saved_while_an_edit_waits_for_the_host() {
    use crate::keep::SaveMark;
    let folder = tempfile::tempdir().unwrap();
    // Saved: just saved, the mark says saving a moment, as on any PC.
    let saved = |p: &Pair| {
        let m = p.near.save_mark();
        p.host.save_mark() == m && [SaveMark::Saved, SaveMark::Saving].contains(&m)
    };
    let (mut p, _) = cuttable_saved(folder.path());
    // Saved, there and here.
    assert!(p.near.start_save());
    p.settle();
    p.until(|p| saved(p));
    // The host's screen is held up.
    let held = p.now;
    near_only(&mut p);
    p.near
        .run_command("track.add.audio", json!({"name": "Unanswered"}));
    assert_eq!(p.near.error, None);
    assert_eq!(named(&p.near, "Unanswered"), 1);
    assert_eq!(
        p.near.save_mark(),
        SaveMark::Unsaved,
        "an edit the host has not answered is not saved"
    );
    near_only(&mut p);
    assert_eq!(p.near.save_mark(), SaveMark::Unsaved);
    // Ctrl+S: said as this PC's own save is while it is on its way.
    assert!(p.near.start_save());
    assert_eq!(p.near.error, None);
    assert_eq!(p.near.save_mark(), SaveMark::Saving);
    while p.now < held + Duration::from_millis(2_000) {
        near_only(&mut p);
        assert_eq!(p.near.save_mark(), SaveMark::Saving);
    }
    assert!(!silent(&p));
    // Said not to answer: no mark, as while the link is cut.
    while p.now < held + Duration::from_secs(6) {
        near_only(&mut p);
    }
    assert!(silent(&p), "said not to answer");
    assert_eq!(p.near.save_mark(), SaveMark::Hidden);
    // The host goes on: its mark again, the edit there and saved.
    p.until(|p| !silent(p));
    p.settle();
    p.until(|p| saved(p));
    assert_eq!(named(&p.host, "Unanswered"), 1);
    assert_eq!(
        p.host.project().content_hash(),
        p.near.project().content_hash()
    );
}

/// Linked and left alone for a long while, its song used or not, nothing played: the host
/// has nothing to say, and this side never says it does not answer.
#[test]
fn a_host_with_nothing_to_say_is_never_said_not_to_answer() {
    for used in [false, true] {
        let mut p = if used {
            cuttable().0
        } else {
            Pair::link(wire::pair(ROUND_TRIP / 2))
        };
        let end = p.now + Duration::from_secs(30);
        while p.now < end {
            p.step();
            assert!(!silent(&p), "used: {used}");
        }
        assert!(!p.near.transport.playing && !p.host.transport.playing);
    }
}

/// The host cannot prepare the sound of the song used from here, and its card waits for a
/// person at the host: another song asked for from here, or a new one, replaces it there,
/// nobody at the host needed.
#[test]
fn a_song_whose_sound_the_host_cannot_prepare_gives_way_to_another_asked_from_here() {
    use xirius_session::output::OutputMode;
    for new in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let failing = folder.path().join("Failing");
        let prefix = failing.clone();
        let _observe = xirius_core::io_test::observe(std::sync::Arc::new(move |op, path| {
            if op == "prepare_graph" && path.starts_with(&prefix) {
                return Err(std::io::Error::other("graph failed"));
            }
            Ok(())
        }));
        let mut host = Studio::sample();
        host.keep = crate::keep::Keep::at(folder.path().join("keep"));
        host.song.save_as(&failing).unwrap();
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
        host.transport.mode = OutputMode::Silent { paced: true };
        host.transport.bind_window();
        let mut p = Pair::link_to(host, wire::pair(ROUND_TRIP / 2));
        p.near.remote.ask(ToHost::Resend).unwrap();
        p.until_heard(|p| {
            p.host
                .preparing
                .as_ref()
                .is_some_and(|c| c.failure.is_some())
        });
        p.until(|p| p.near.remote.songs().iter().any(|s| s.name == "Other"));
        if new {
            p.near.remote.new_song().unwrap();
        } else {
            let number = p
                .near
                .remote
                .songs()
                .iter()
                .find(|s| s.name == "Other")
                .unwrap()
                .number;
            p.near.remote.open_song(number).unwrap();
        }
        p.until_heard(|p| {
            if p.near.remote.question().is_some() {
                p.near.remote.answer(crate::unsaved::Choice::Discard);
            }
            p.host.song.dir().as_deref() != Some(failing.as_path())
                && p.near.remote.opening().is_none()
                && resumed(p)
                && !p.host.sound_preparing()
        });
        p.settle();
        assert_eq!(named(&p.near, "Other"), usize::from(!new), "new: {new}");
        assert!(p.host.preparing.is_none(), "new: {new}");
        assert!(p.host.transport.is_live(), "new: {new}");
    }
}

/// Played as soon as the link is back, on a host as its window is: the player let go as the
/// link went is prepared again as the song is used again, the play plays, and its sound comes
/// over the new link, not the one cut.
#[test]
fn played_at_once_as_the_link_is_back_a_windowed_host_plays_over_the_new_link() {
    let (mut p, way) =
        Pair::start_heard(wire::pair_with(ROUND_TRIP / 2, BULK_LATER), windowed_host);
    play_heard(&mut p);
    cut(&mut p, &way);
    let cut_heard = way.heard().lock().unwrap().len();
    let again = relink(&mut p);
    p.until(|p| p.host.remote.host.as_ref().is_some_and(|l| l.op.using()));
    assert!(p.host.sound_preparing(), "prepared again as it is used");
    p.until(|p| resumed(p));
    assert!(!p.near.transport.playing);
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
    assert!(p.near.transport.playing);
    assert!(p.near.error.is_none(), "{:?}", p.near.error);
    let sound = again
        .heard()
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d[0] == proto::Datagram::Sound as u8)
        .count();
    assert!(sound > 100, "over the new link: {sound}");
    assert_eq!(
        way.heard().lock().unwrap().len(),
        cut_heard,
        "none on the cut one"
    );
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

/// As [`cuttable_saved`], the host's song in its list of recent ones, and before it a newer one
/// of the same name.
/// Returns the folder the host keeps things in, and the other song's.
fn cuttable_kept(
    folder: &std::path::Path,
) -> (Pair, wire::TestWire, std::path::PathBuf, std::path::PathBuf) {
    let (mut p, way) = cuttable_saved(folder);
    let (keep, other) = (folder.join("keep"), folder.join("Other"));
    let mut o = Studio::new(crate::song::Song::empty());
    o.song.save_as(&other).unwrap();
    drop(o);
    p.host.keep = crate::keep::Keep::at(keep.clone());
    let song = p.host.song.record_dir().unwrap();
    for dir in [&song, &other] {
        let now = xirius_core::store::now_ms();
        p.host.keep.remember(dir, "Song", false, now);
    }
    p.host.keep.settle_recent();
    (p, way, keep, other)
}

/// An edit cut on its way there or back as Xirius on the host goes down: the song opened again
/// there has it once or not at all, it is not sent again, and it is said as before.
#[test]
fn an_edit_cut_as_the_host_goes_down_is_said_once_its_song_is_open_again() {
    for at in [0, 5, 15] {
        let folder = tempfile::tempdir().unwrap();
        let (mut p, way, keep, _) = cuttable_kept(folder.path());
        let song = p.host.song.record_dir();
        p.near
            .song
            .run("track.add.audio", json!({"name": "Once"}))
            .unwrap();
        for _ in 0..at {
            p.step();
        }
        let ran = named(&p.host, "Once");
        assert_eq!(ran, usize::from(at == 15), "{at}");
        cut(&mut p, &way);
        super::go_down(&mut p.host, keep);
        relink(&mut p);
        p.until_heard(|p| resumed(p) && p.near.remote.opening().is_none());
        assert_eq!(p.host.song.record_dir(), song, "{at}");
        assert_eq!(dropped(&p), 1, "{at}");
        assert_eq!(p.near.error, Some(crate::remote::link::reopened_text(1)));
        p.settle();
        assert_eq!(named(&p.host, "Once"), ran, "{at}: not run again");
        assert_eq!(named(&p.near, "Once"), ran, "{at}");
    }
}

/// Edits not answered as the host went down, and the song is gone from there: the start screen
/// says both that it did not open and how many may not have reached it.
#[test]
fn edits_waiting_for_a_song_that_does_not_open_again_are_said_too() {
    let folder = tempfile::tempdir().unwrap();
    let (mut p, way, keep, _) = cuttable_kept(folder.path());
    let song = p.host.song.record_dir().unwrap();
    for _ in 0..2 {
        p.near
            .song
            .run("track.add.audio", json!({"name": "Lost"}))
            .unwrap();
    }
    cut(&mut p, &way);
    super::go_down(&mut p.host, keep);
    std::fs::remove_dir_all(&song).unwrap();
    relink(&mut p);
    p.until_heard(|p| p.near.home_shown());
    assert!(p.near.song.shadow().is_none());
    assert_eq!(
        p.near.error.as_deref(),
        Some("曲を開けませんでした。最後の変更 2 件は届いていないかもしれません")
    );
    assert_eq!(dropped(&p), 2);
}

/// Somebody at the host opens another song at any moment while this side finds the host on its
/// start screen and asks for its own song again: theirs stays, and is the one shown here.
#[test]
fn a_song_opened_at_the_host_while_this_side_asks_for_its_own_again_stays() {
    let mut late = 0;
    for at in 0..=36 {
        let folder = tempfile::tempdir().unwrap();
        let (mut p, way, keep, other) = cuttable_kept(folder.path());
        cut(&mut p, &way);
        super::go_down(&mut p.host, keep);
        relink(&mut p);
        for _ in 0..at {
            p.step();
        }
        if p.host.opening.is_some() || p.host.home.is_none() {
            // This side's song was asked for first.
            late += 1;
            continue;
        }
        super::opens(&mut p.host, &other);
        p.until_heard(|p| resumed(p) && p.near.remote.opening().is_none());
        for _ in 0..60 {
            p.step();
        }
        p.settle();
        assert_eq!(p.host.song.record_dir().as_deref(), Some(&*other), "{at}");
        assert_eq!(p.near.error, None, "{at}");
    }
    assert!((1..30).contains(&late), "both ways were tried: {late}");
}
