use super::*;
use crate::{browser_io_tests::Release, song::Song, studio::Studio};
use std::sync::mpsc;
use xirius_session::output::{DeviceOutput, SharedStream};

#[test]
fn recording_directory_creation_is_writer_owned_and_stop_keeps_responding() {
    let root = tempfile::tempdir().unwrap();
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    let track = s
        .song
        .run("track.add.audio", serde_json::json!({"name":"A"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    s.song.toggle_arm(track).unwrap();
    s.transport.mode = OutputMode::Silent { paced: true };
    s.transport.bind_window();
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let release = Release::new();
    let gate = release.0.clone();
    let prefix = root.path().to_path_buf();
    let ui = std::thread::current().id();
    let (tx, entered) = mpsc::channel();
    let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "record_directory" && path.starts_with(&prefix) {
            assert_ne!(std::thread::current().id(), ui);
            tx.send(()).unwrap();
            let held = gate.0.lock().unwrap();
            drop(gate.1.wait_while(held, |done| !*done).unwrap());
        }
        Ok(())
    }));
    s.toggle_record();
    assert!(s.transport.recording, "{:?}", s.error);
    entered.recv_timeout(Duration::from_secs(20)).unwrap();
    s.finish_take();
    assert!(s.transport.finishing_take);
    assert!(s.transport.take.is_some());
    s.geometry(880.0, 600.0);
    s.idle();
    s.tick();
    assert!(s.transport.finishing_take);
    release.release();
    while s.transport.finishing_take {
        s.poll_finished_take();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(s.error.is_none(), "{:?}", s.error);
    assert!(s.transport.take.is_none());
}

#[test]
fn a_live_material_update_keeps_recording_and_mix_commands_responsive() {
    let root = crate::shot::TestFolder::new("xirius-ui-prep-live-");
    let wav = root.path().join("source.wav");
    let base = root.path().join("base.wav");
    xirius_session::export::write_wav(&wav, &[0.0; 2048], &[0.0; 2048], 22_050, 16).unwrap();
    xirius_session::export::write_wav(
        &base,
        &vec![0.25; 480_000],
        &vec![0.25; 480_000],
        48_000,
        16,
    )
    .unwrap();
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    let track = s
        .song
        .run("track.add.audio", serde_json::json!({"name":"A"}))
        .unwrap()["id"]
        .clone();
    s.song
        .run(
            "clip.import",
            serde_json::json!({"file":base, "track":track}),
        )
        .unwrap();
    let id: xirius_core::id::TrackId = track.as_str().unwrap().parse().unwrap();
    // The direct Session calls below measure audio preparation with the browser closed.
    s.browser.open = false;
    s.song.toggle_arm(id).unwrap();
    s.transport.mode = OutputMode::Silent { paced: true };
    s.transport.bind_window();
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline, "initial preparation watchdog");
        std::thread::yield_now();
    }
    s.toggle_record();
    assert!(s.transport.recording, "{:?}", s.error);
    assert!(s.transport.host().unwrap().is_recording());
    while s.transport.take_output_peak()[0] < 0.1 {
        assert!(Instant::now() < deadline, "real playback watchdog");
        std::thread::yield_now();
    }
    s.song
        .run(
            "clip.import",
            serde_json::json!({"file":wav, "track":track}),
        )
        .unwrap();
    let release = Release::new();
    let gate = release.0.clone();
    let prefix = root.path().to_path_buf();
    let (tx, entered) = mpsc::channel();
    let once = AtomicBool::new(false);
    let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "prepare_decode" && path.starts_with(&prefix) && !once.swap(true, Ordering::SeqCst)
        {
            tx.send(std::thread::current().id()).unwrap();
            let held = gate.0.lock().unwrap();
            drop(gate.1.wait_while(held, |done| !*done).unwrap());
        }
        Ok(())
    }));
    let project = s.project();
    s.transport.sync(&project, s.song.dir());
    assert!(s.transport.host().unwrap().preparation_target().is_none());
    assert_ne!(
        entered.recv_timeout(Duration::from_secs(20)).unwrap(),
        std::thread::current().id()
    );
    assert!(s.transport.host().unwrap().is_recording());
    assert!(s.transport.playing && s.transport.recording);
    assert!(s.preparing.is_none());
    let _g = s.geometry(880.0, 600.0);
    s.idle();
    s.tick();
    s.song
        .run("track.mute", serde_json::json!({"ids":[track],"on":true}))
        .unwrap();
    s.transport.sync(&s.project(), s.song.dir());
    // Observe actual output, after callbacks process the cheap mix command,
    // while decode is still gated and the real recorder remains attached.
    let start = s.transport.host_mut().unwrap().poll().frame;
    s.transport.take_output_peak();
    while s.transport.host_mut().unwrap().poll().frame < start + 2048 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    s.transport.take_output_peak();
    let start = s.transport.host_mut().unwrap().poll().frame;
    while s.transport.host_mut().unwrap().poll().frame < start + 1024 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(s.transport.take_output_peak(), [0.0; 2]);
    assert!(s.transport.host().unwrap().is_recording());
    assert!(s.transport.take.is_some());
    release.release();
    while s.transport.host().unwrap().swap_pending() {
        s.poll_swap();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(s.transport.playing && s.transport.recording);
    assert!(!s.transport.preparing());
    s.finish_take();
    while s.transport.finishing_take {
        s.poll_finished_take();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(s.error.is_none(), "{:?}", s.error);
    assert!(s.transport.take.is_none());
    s.transport.reset();
    // The imported files' peaks go in the song's folder: it goes after them.
    xirius_session::peaks::wait();
}

struct HeldOutput {
    audio: Option<xirius_engine::AudioEngine>,
    entered: mpsc::Sender<std::thread::ThreadId>,
    release: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

#[test]
fn a_window_rec_waits_for_input_on_a_worker_and_stop_cancels_the_pending_rec() {
    let root = tempfile::tempdir().unwrap();
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    let track = s
        .song
        .run("track.add.audio", serde_json::json!({"name":"REC"}))
        .unwrap()["id"]
        .clone();
    let id = track.as_str().unwrap().parse().unwrap();
    s.song.toggle_arm(id).unwrap();
    let release = Release::new();
    let gate = release.0.clone();
    let (tx, entered) = mpsc::channel();
    let mut drivers = quiet_drivers();
    drivers.shared_in = Arc::new(move |rate, _, _| {
        tx.send(std::thread::current().id()).unwrap();
        let held = gate.0.lock().unwrap();
        drop(gate.1.wait_while(held, |done| !*done).unwrap());
        Ok(xirius_session::output::DeviceInput::new(
            "fixture input".into(),
            false,
            Arc::new(std::sync::atomic::AtomicU64::new(1)),
            Box::new(xirius_engine::record::MockInput::sine(
                f64::from(rate),
                220.0,
                0.1,
            )),
        ))
    });
    s.transport.mode = OutputMode::Device;
    s.transport.set_drivers(drivers);
    s.transport.bind_window();
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    s.toggle_record();
    assert_ne!(
        entered.recv_timeout(Duration::from_secs(30)).unwrap(),
        std::thread::current().id()
    );
    assert!(s.transport.pending_record);
    for _ in 0..16 {
        s.tick();
        s.idle();
        let _geometry = s.geometry(880.0, 600.0);
        assert!(!s.transport.recording);
        assert!(!s.transport.host().unwrap().is_recording());
    }
    s.stop_transport();
    release.release();
    while !s.transport.host().unwrap().is_watching() {
        s.tick();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!s.transport.pending_record);
    assert!(
        !s.transport.recording,
        "a late input cannot start a cancelled REC"
    );
    s.toggle_record();
    assert!(s.transport.recording, "{:?}", s.error);
    let from = s.transport.host_mut().unwrap().poll().frame;
    while s.transport.host_mut().unwrap().poll().frame < from + 2048 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    s.finish_take();
    while s.transport.finishing_take {
        s.poll_finished_take();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(s.error.is_none(), "{:?}", s.error);
    assert!(s.transport.take.is_none());
    assert!(s.preparing.is_none());
    s.transport.reset();
}

#[test]
fn cancellation_wins_over_an_already_completed_unclaimed_player_and_retires_it_off_ui() {
    let root = crate::shot::TestFolder::new("xirius-ui-prep-cancel-won-");
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    s.transport.mode = OutputMode::Device;
    let release = Release::new();
    let gate = release.0.clone();
    let (tx, entered) = mpsc::channel();
    let mut drivers = quiet_drivers();
    drivers.shared_out = Arc::new(move |audio, _, _| {
        let entered = tx.clone();
        let release = gate.clone();
        DeviceOutput::open_with(audio, move |audio| {
            Ok(Box::new(HeldOutput {
                audio: Some(audio),
                entered,
                release,
            }))
        })
        .map(Output::Device)
    });
    s.transport.set_drivers(drivers);
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(20);
    // Do not poll/adopt the prepared job. This establishes the exact race,
    // independently of how fast output construction was.
    while !s.transport.prepared_start.as_ref().unwrap().job.ready() {
        assert!(Instant::now() < deadline, "completed candidate watchdog");
        std::thread::yield_now();
    }
    assert!(s.prepare_key("escape"));
    assert_ne!(
        entered.recv_timeout(Duration::from_secs(20)).unwrap(),
        std::thread::current().id()
    );
    assert!(s.poll_preparing());
    assert!(s.preparing.as_ref().unwrap().cancelling);
    assert!(s.transport.host().is_none());
    assert!(!s.transport.playing);
    release.release();
    while s.preparing.is_some() || s.opening.is_some() {
        s.poll_preparing();
        s.poll_opening();
        assert!(
            Instant::now() < deadline,
            "completed candidate retirement watchdog"
        );
        std::thread::yield_now();
    }
    assert!(s.transport.host().is_none());
    assert!(s.song.dir().is_none());
}
impl SharedStream for HeldOutput {
    fn name(&self) -> String {
        "held test output".into()
    }
    fn lost(&self) -> xirius_engine::device::Lost {
        Default::default()
    }
    fn stop(mut self: Box<Self>) -> Option<xirius_engine::AudioEngine> {
        self.entered.send(std::thread::current().id()).unwrap();
        let held = self.release.0.lock().unwrap();
        drop(self.release.1.wait_while(held, |done| !*done).unwrap());
        self.audio.take()
    }
}

#[test]
fn zero_tracks_and_retiring_output_never_hold_the_ui_or_reopen_before_stop_completes() {
    let root = crate::shot::TestFolder::new("xirius-ui-prep-zero-");
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    s.transport.mode = OutputMode::Device;
    let release = Release::new();
    let gate = release.0.clone();
    let (tx, entered) = mpsc::channel();
    let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = opens.clone();
    let mut drivers = quiet_drivers();
    drivers.shared_out = Arc::new(move |audio, _, _| {
        count.fetch_add(1, Ordering::SeqCst);
        let tx = tx.clone();
        let gate = gate.clone();
        DeviceOutput::open_with(audio, move |audio| {
            Ok(Box::new(HeldOutput {
                audio: Some(audio),
                entered: tx,
                release: gate,
            }))
        })
        .map(Output::Device)
    });
    s.transport.set_drivers(drivers);
    s.prepare_song();
    assert_eq!(s.preparing.as_ref().unwrap().progress.units.len(), 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline, "initial output watchdog");
        std::thread::yield_now();
    }
    assert!(s.transport.host().is_some());
    assert!(!s.transport.playing, "preparation never starts playback");
    s.transport.reset();
    let stopped_on = entered.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_ne!(stopped_on, std::thread::current().id());
    assert!(s.transport.host().is_none());
    s.prepare_song();
    for size in [(1280.0, 800.0), (900.0, 600.0)] {
        let g = s.geometry(size.0, size.1);
        assert!(s.poll_preparing());
        assert_eq!(s.preparing.as_ref().unwrap().layout(g.size).rect.w, 300.0);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
    }
    s.prepare_key("escape");
    assert!(s.preparing.as_ref().unwrap().cancelling);
    assert!(s.poll_preparing());
    assert!(
        s.preparing.is_some(),
        "old output still belongs to its stop worker"
    );
    release.release();
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() || s.opening.is_some() {
        s.poll_preparing();
        s.poll_opening();
        assert!(Instant::now() < deadline, "stop cleanup watchdog");
        std::thread::yield_now();
    }
    assert!(s.song.dir().is_none());
    assert!(s.transport.host().is_none());
    assert_eq!(
        opens.load(Ordering::SeqCst),
        1,
        "cancelled output creation is never adopted or reopened"
    );
}

pub(crate) fn quiet_drivers() -> Drivers {
    Drivers {
        exclusive_out: None,
        shared_out: Arc::new(|audio, _, _| {
            Ok(Output::Silent(xirius_session::output::SilentOutput::start(
                audio, true,
            )))
        }),
        exclusive_in: None,
        shared_in: Arc::new(|_, _, _| Err("no test input".into())),
        devices: Arc::new(Vec::new),
    }
}

fn missing_plugin(s: &mut Studio, track: serde_json::Value) {
    s.song.run("plugin.add", serde_json::json!({
        "track":track, "name":"Missing", "format":"vst3", "uid":"00000000000000000000000000000000"
    })).unwrap();
}

#[test]
fn missing_hosted_plugin_is_an_explicit_failure_without_changing_the_song() {
    let _records = crate::shot::CrashRecords::new();
    let mut s = Studio::new(Song::empty());
    let track = s
        .song
        .run(
            "track.add.audio",
            serde_json::json!({"name":"Main thread only"}),
        )
        .unwrap()["id"]
        .clone();
    missing_plugin(&mut s, track);
    let mut entry: xirius_plugins::Entry = serde_json::from_value(serde_json::json!({
        "uid":"00000000000000000000000000000000", "name":"Main only", "vendor":"Fixture",
        "kind":"effect", "format":"vst3", "category":"Fx", "version":"1", "path":"unused.vst3"
    }))
    .unwrap();
    assert!(
        !entry.requires_process_main,
        "older catalogues remain readable"
    );
    entry.requires_process_main = true;
    let entry: xirius_plugins::Entry =
        serde_json::from_str(&serde_json::to_string(&entry).unwrap()).unwrap();
    assert!(entry.requires_process_main);
    s.transport.set_catalog(Arc::new(Catalog {
        entries: vec![entry],
        failures: Vec::new(),
    }));
    s.transport.mode = OutputMode::Device;
    s.transport.set_drivers(quiet_drivers());
    let before = s.project();
    s.prepare_song();
    wait_failed(&mut s, 1);
    let reason = &s.preparing.as_ref().unwrap().failures[0].reason;
    assert!(reason.contains("unused.vst3"), "{reason}");
    assert!(Arc::ptr_eq(&before, &s.project()));
    assert!(
        before
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .all(|p| p.isolation.is_separate())
    );
    assert!(s.transport.host().is_none());
}

fn wait_failed(s: &mut Studio, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        s.poll_preparing();
        let card = s.preparing.as_ref().expect("failure keeps the veil");
        assert!(card.failure.is_none(), "{:?}", card.failure);
        if card.failures.len() == count {
            return;
        }
        assert!(Instant::now() < deadline, "failure watchdog");
        std::thread::yield_now();
    }
}

#[test]
fn retry_preparation_uses_the_catalog_published_after_the_failure() {
    crate::plugin_reload_shots::require_plugin_host();
    let _records = crate::shot::CrashRecords::new();
    let entries = xirius_plugins::probe(&crate::plugin_fixture_shots::fixture_path()).unwrap();
    let entry = &entries[0];
    let mut s = Studio::new(Song::empty());
    let track = s
        .song
        .run("track.add.audio", serde_json::json!({"name":"Scan"}))
        .unwrap()["id"]
        .clone();
    s.song
        .run(
            "plugin.add",
            serde_json::json!({
                "track": track, "name": entry.name, "uid": entry.uid, "format": "vst3",
            }),
        )
        .unwrap();
    s.transport.mode = OutputMode::Device;
    s.transport.set_drivers(quiet_drivers());
    s.use_plugins(Catalog::default());
    s.prepare_song();
    wait_failed(&mut s, 1);

    s.use_plugins(Catalog {
        entries,
        failures: Vec::new(),
    });
    s.prepare_retry();
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() {
        s.poll_preparing();
        if let Some(card) = &s.preparing {
            assert!(
                card.failure.is_none() && card.failures.is_empty(),
                "{card:?}"
            );
        }
        assert!(Instant::now() < deadline, "retry watchdog");
        std::thread::yield_now();
    }
    assert!(s.transport.host().unwrap().unavailable_tracks().is_empty());
}

#[test]
fn a_window_on_demand_silent_start_blocks_before_its_first_frame_without_decoding_on_ui() {
    let root = crate::shot::TestFolder::new("xirius-ui-prep-silent-");
    let wav = root.path().join("source.wav");
    xirius_session::export::write_wav(&wav, &[0.0; 2048], &[0.0; 2048], 22_050, 16).unwrap();
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    s.song
        .run("clip.import", serde_json::json!({"file":wav}))
        .unwrap();
    s.transport.mode = OutputMode::Silent { paced: true };
    s.transport.bind_window();
    let release = Release::new();
    let gate = release.0.clone();
    let prefix = root.path().to_path_buf();
    let (tx, entered) = mpsc::channel();
    let once = AtomicBool::new(false);
    let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "prepare_decode" && path.starts_with(&prefix) && !once.swap(true, Ordering::SeqCst)
        {
            tx.send(std::thread::current().id()).unwrap();
            let held = gate.0.lock().unwrap();
            drop(gate.1.wait_while(held, |done| !*done).unwrap());
        }
        Ok(())
    }));
    let project = s.project();
    assert!(s.transport.start_host(&project, s.song.dir()).is_err());
    assert!(
        s.preparing.is_none(),
        "the first frame has not created the card yet"
    );
    assert!(s.input_blocked());
    assert!(!s.run_command("track.add.audio", serde_json::json!({"name":"blocked"})));
    assert!(!s.start_save());
    assert!(!s.toggle_play());
    assert!(!s.toggle_record());
    assert!(!s.request_open(crate::opening::Request::New));
    assert!(Arc::ptr_eq(&project, &s.project()));
    assert_ne!(
        entered.recv_timeout(Duration::from_secs(20)).unwrap(),
        std::thread::current().id()
    );
    assert!(
        s.prepare_key("escape"),
        "Esc is accepted even before the first painted frame"
    );
    assert!(s.preparing.as_ref().unwrap().cancelling);
    release.release();
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() || s.opening.is_some() {
        s.poll_preparing();
        s.poll_opening();
        assert!(Instant::now() < deadline, "silent start cleanup watchdog");
        std::thread::yield_now();
    }
    assert!(s.song.dir().is_none());
    assert!(s.transport.host().is_none());
}

#[test]
fn retry_discards_a_material_failure_that_returns_after_the_new_player_is_ready() {
    let root = crate::shot::TestFolder::new("xirius-ui-prep-retry-");
    let wav = root.path().join("source.wav");
    xirius_session::export::write_wav(&wav, &[0.0; 2048], &[0.0; 2048], 48_000, 16).unwrap();
    let mut s = Studio::new(Song::empty());
    s.song.save_as(&root.path().join("song")).unwrap();
    s.song
        .run("clip.import", serde_json::json!({"file":wav}))
        .unwrap();
    let release = Release::new();
    let gate = release.0.clone();
    let (tx, entered) = mpsc::channel();
    let (done, retired) = mpsc::channel();
    let once = AtomicBool::new(false);
    let prefix = root.path().to_path_buf();
    let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
        if op == "prepare_decode" && path.starts_with(&prefix) && !once.swap(true, Ordering::SeqCst)
        {
            tx.send(()).unwrap();
            let held = gate.0.lock().unwrap();
            drop(gate.1.wait_while(held, |done| !*done).unwrap());
            done.send(()).unwrap();
            return Err(std::io::Error::other("old material failure"));
        }
        Ok(())
    }));
    s.transport.mode = OutputMode::Device;
    s.transport.set_drivers(quiet_drivers());
    s.prepare_song();
    entered.recv_timeout(Duration::from_secs(20)).unwrap();
    // Exercise the transport boundary directly while an obsolete worker is held.
    assert!(s.transport.retry_preparation(&s.project(), s.song.dir()));
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(
            Instant::now() < deadline,
            "replacement preparation watchdog"
        );
        std::thread::yield_now();
    }
    assert!(s.transport.host().unwrap().unavailable_tracks().is_empty());
    release.release();
    retired.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(!s.poll_preparing());
    assert!(s.error.is_none());
    assert!(s.transport.host().unwrap().unavailable_tracks().is_empty());
    xirius_session::peaks::wait();
}

#[test]
fn partial_and_all_failures_continue_only_with_failed_track_identities_silent() {
    for all in [false, true] {
        let mut s = Studio::new(Song::empty());
        let mut failed = Vec::new();
        // Duplicate long names cannot be used to attribute failures.
        let name = "同じ名前・長いトラック名🎹".repeat(30);
        for i in 0..3 {
            let id = s
                .song
                .run("track.add.audio", serde_json::json!({"name":name}))
                .unwrap()["id"]
                .clone();
            if all || i != 1 {
                failed.push(id.as_str().unwrap().parse::<TrackId>().unwrap());
                missing_plugin(&mut s, id);
            }
        }
        let project = s.project();
        s.transport.mode = OutputMode::Device;
        s.transport.set_catalog(Arc::new(Catalog::default()));
        s.transport.set_drivers(quiet_drivers());
        s.prepare_song();
        wait_failed(&mut s, failed.len());
        let card = s.preparing.as_ref().unwrap();
        assert_eq!(card.progress.done, 3 - failed.len());
        assert!(
            card.failures
                .iter()
                .all(|f| !f.reason.is_empty() && failed.contains(&f.track.unwrap()))
        );
        let layout = card.layout((960.0, 600.0));
        assert!(layout.proceed.is_some());
        assert!(layout.retry.is_some());
        assert!(
            s.transport.host().is_none(),
            "candidate is held before output adoption"
        );
        s.prepare_continue();
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.preparing.is_some() {
            s.poll_preparing();
            assert!(Instant::now() < deadline, "continue watchdog");
            std::thread::yield_now();
        }
        assert!(
            Arc::ptr_eq(&project, &s.project()),
            "continuing never edits the song"
        );
        let unavailable = s.transport.host().unwrap().unavailable_tracks();
        assert_eq!(unavailable.len(), failed.len());
        for id in failed {
            assert!(s.sound_unavailable(id));
        }
        assert!(!s.transport.playing);
    }
}

#[test]
fn master_failure_never_offers_continue_and_retry_uses_a_new_result() {
    let mut s = Studio::new(Song::empty());
    let master = s
        .project()
        .tracks
        .keys()
        .find(|id| id.is_master())
        .unwrap()
        .to_string();
    missing_plugin(&mut s, serde_json::json!(master));
    s.transport.mode = OutputMode::Device;
    s.transport.set_catalog(Arc::new(Catalog::default()));
    s.transport.set_drivers(quiet_drivers());
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        s.poll_preparing();
        if s.preparing.as_ref().unwrap().failure.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "master failure watchdog");
        std::thread::yield_now();
    }
    assert!(
        s.preparing
            .as_ref()
            .unwrap()
            .layout((960.0, 600.0))
            .proceed
            .is_none()
    );
    s.prepare_continue();
    assert!(s.transport.host().is_none());
    // Changing the test's source directly models a newly available dependency;
    // user mutations remain blocked behind the failure card.
    let id = s
        .project()
        .tracks
        .values()
        .find(|t| t.id.is_master())
        .unwrap()
        .inserts[0]
        .id;
    s.song
        .run("plugin.remove", serde_json::json!({"ids":[id.to_string()]}))
        .unwrap();
    s.prepare_retry();
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline, "master retry watchdog");
        std::thread::yield_now();
    }
    assert!(s.transport.host().is_some());
    assert!(s.transport.host().unwrap().unavailable_tracks().is_empty());
}

#[test]
fn output_and_global_graph_failures_do_not_offer_silent_continuation() {
    for graph in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let prefix = root.path().to_path_buf();
        let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if graph && op == "prepare_graph" && path.starts_with(&prefix) {
                return Err(std::io::Error::other("graph failed"));
            }
            Ok(())
        }));
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        s.transport.mode = OutputMode::Device;
        let mut drivers = quiet_drivers();
        drivers.shared_out = Arc::new(|_, _, _| Err("output failed".into()));
        s.transport.set_drivers(drivers);
        s.prepare_song();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            s.poll_preparing();
            let card = s.preparing.as_ref().unwrap();
            if let Some(reason) = &card.failure {
                assert!(
                    reason.contains(if graph {
                        "graph failed"
                    } else {
                        "output failed"
                    }),
                    "{reason}"
                );
                assert!(card.layout((960.0, 600.0)).proceed.is_none());
                break;
            }
            assert!(Instant::now() < deadline, "global failure watchdog");
            std::thread::yield_now();
        }
        s.prepare_continue();
        assert!(s.transport.host().is_none());
        assert!(s.preparing.is_some());
    }
}

#[test]
fn dropping_the_window_transport_returns_before_a_held_output_stop() {
    let mut s = Studio::new(Song::empty());
    s.transport.mode = OutputMode::Device;
    let release = Release::new();
    let gate = release.0.clone();
    let (tx, entered) = mpsc::channel();
    let mut drivers = quiet_drivers();
    drivers.shared_out = Arc::new(move |audio, _, _| {
        let entered = tx.clone();
        let release = gate.clone();
        DeviceOutput::open_with(audio, move |audio| {
            Ok(Box::new(HeldOutput {
                audio: Some(audio),
                entered,
                release,
            }))
        })
        .map(Output::Device)
    });
    s.transport.set_drivers(drivers);
    s.prepare_song();
    let deadline = Instant::now() + Duration::from_secs(20);
    while s.preparing.is_some() {
        s.poll_preparing();
        assert!(Instant::now() < deadline, "output creation watchdog");
        std::thread::yield_now();
    }
    let (returned, ack) = mpsc::channel();
    let ui = std::thread::current().id();
    let cleanup = std::thread::spawn(move || {
        // Release even on failure; only the failure watchdog depends on time.
        let release = release;
        let result = ack.recv_timeout(Duration::from_secs(20));
        release.release();
        result.expect("Transport::drop waited on output stop");
        assert_ne!(entered.recv_timeout(Duration::from_secs(20)).unwrap(), ui);
    });
    drop(s);
    returned.send(()).unwrap();
    cleanup.join().unwrap();
}

#[test]
fn native_material_gates_keep_preparation_input_and_cancel_responsive_until_cleanup() {
    for op in [
        "prepare_decode",
        "prepare_convert",
        "prepare_prime",
        "prepare_graph",
    ] {
        let root = crate::shot::TestFolder::new("xirius-ui-prep-gates-");
        let wav = root.path().join("source.wav");
        let large = op == "prepare_prime";
        let audio = vec![0.1; if large { 4_200_000 } else { 2048 }];
        xirius_session::export::write_wav(
            &wav,
            &audio,
            &audio,
            if large { 48_000 } else { 22_050 },
            16,
        )
        .unwrap();
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        s.song
            .run("clip.import", serde_json::json!({"file":wav}))
            .unwrap();
        s.transport.mode = OutputMode::Device;
        s.transport.set_drivers(quiet_drivers());
        let release = Release::new();
        let gate = release.0.clone();
        let watch = root.path().to_path_buf();
        let seen = AtomicBool::new(false);
        let (tx, entered) = mpsc::channel();
        let ui = std::thread::current().id();
        let observe = xirius_core::io_test::observe(Arc::new(move |event, path| {
            if event == op && path.starts_with(&watch) && !seen.swap(true, Ordering::SeqCst) {
                tx.send(std::thread::current().id()).unwrap();
                let held = gate.0.lock().unwrap();
                drop(gate.1.wait_while(held, |done| !*done).unwrap());
            }
            Ok(())
        }));
        s.prepare_song();
        assert!(s.preparing.as_ref().unwrap().background);
        let deadline = Instant::now() + Duration::from_secs(30);
        let worker = loop {
            s.poll_preparing();
            if let Ok(thread) = entered.try_recv() {
                break thread;
            }
            assert!(
                Instant::now() < deadline,
                "{op} entry watchdog: {:?}",
                s.error
            );
            std::thread::yield_now();
        };
        assert_ne!(worker, ui);
        assert!(s.transport.host().is_none());
        let original = s.project();
        for size in [(1200.0, 800.0), (880.0, 600.0)] {
            let g = s.geometry(size.0, size.1);
            assert!(s.poll_preparing());
            assert!(!s.run_command("track.add.audio", serde_json::json!({"name":"blocked"})));
            assert!(s.key(&g, "s", true, false));
            assert!(!s.toggle_play());
            assert!(!s.toggle_record());
            let layout = s.preparing.as_ref().unwrap().layout(g.size);
            assert!(layout.rect.right() <= size.0);
        }
        assert!(Arc::ptr_eq(&original, &s.project()));
        assert!(s.prepare_key("escape"));
        assert!(s.preparing.as_ref().unwrap().cancelling);
        assert!(s.poll_preparing());
        assert!(s.preparing.is_some(), "{op}: cleanup is still held");
        let card = s.preparing.as_ref().unwrap();
        let now = Instant::now();
        assert_eq!(card.bar(now), card.bar(now + Duration::from_secs(10)));
        release.release();
        let deadline = Instant::now() + Duration::from_secs(30);
        while s.preparing.is_some() || s.opening.is_some() {
            s.poll_preparing();
            s.poll_opening();
            assert!(Instant::now() < deadline, "{op} cleanup watchdog");
            std::thread::yield_now();
        }
        assert!(s.song.dir().is_none(), "{op}: cancellation closes the song");
        assert!(s.transport.host().is_none());
        assert!(!s.transport.playing);
        drop(observe);
    }
}

// ---- audio that comes after the song (PRJ-036) ------------------------------------

/// A saved song with a clip on each of two tracks, the second one's file not come yet.
struct Late {
    _root: crate::shot::TestFolder,
    s: Studio,
    /// The track whose file is late, and the file: where it goes, and what is in it.
    track: TrackId,
    file: PathBuf,
    whole: Vec<u8>,
}

impl Late {
    fn new(tag: &str) -> Late {
        let root = crate::shot::TestFolder::new(&format!("xirius-ui-late-{tag}-"));
        let mut s = Studio::new(Song::empty());
        s.song.save_as(&root.path().join("song")).unwrap();
        let mut tracks = Vec::new();
        for (name, level) in [("here", 0.0), ("late", 0.25)] {
            let wav = root.path().join(format!("{name}.wav"));
            let sound = vec![level; 48_000 * 20];
            xirius_session::export::write_wav(&wav, &sound, &sound, 48_000, 16).unwrap();
            let id = s
                .song
                .run("track.add.audio", serde_json::json!({"name": name}))
                .unwrap()["id"]
                .clone();
            let import = serde_json::json!({"file": wav, "track": id});
            s.song.run("clip.import", import).unwrap();
            tracks.push(id.as_str().unwrap().parse::<TrackId>().unwrap());
        }
        s.song.save().unwrap();
        let pool = xirius_session::file_ops::pool(&s.project(), s.song.dir().as_deref());
        let late = pool.iter().find(|e| e.file.contains("late")).unwrap();
        let file = late.path.clone();
        let whole = std::fs::read(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        s.transport.mode = OutputMode::Silent { paced: true };
        s.transport.bind_window();
        s.prepare_song();
        wait_failed(&mut s, 1);
        Late {
            _root: root,
            s,
            track: tracks[1],
            file,
            whole,
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Studio) -> bool) {
        let end = Instant::now() + Duration::from_secs(40);
        while !done(&mut self.s) {
            assert!(Instant::now() < end, "{what}");
            if self.s.preparing.is_some() {
                self.s.poll_preparing();
            } else {
                self.s.poll_swap();
            }
            self.s.idle();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Long enough for the files to be read again, and again as they were.
    fn wait(&mut self) {
        let end = Instant::now() + Duration::from_millis(3500);
        self.until("a while", |_| Instant::now() >= end);
    }

    fn left_out(&self) -> Vec<TrackId> {
        let host = self.s.transport.host().unwrap();
        host.unavailable_tracks().keys().copied().collect()
    }

    fn sounds(&mut self) {
        self.s.transport.take_output_peak();
        self.until("the late track sounds", |s| {
            s.transport.take_output_peak()[0] > 0.1
        });
    }

    fn silent(&mut self) {
        self.s.transport.take_output_peak();
        self.wait();
        assert_eq!(self.s.transport.take_output_peak(), [0.0; 2]);
    }

    fn end(mut self) {
        assert!(self.s.error.is_none(), "{:?}", self.s.error);
        self.s.transport.reset();
        xirius_session::peaks::wait();
    }
}

#[test]
fn a_song_whose_audio_comes_while_the_card_asks_opens_by_itself() {
    let mut l = Late::new("card");
    l.wait();
    let card = l.s.preparing.as_ref().unwrap();
    assert_eq!(card.failures.len(), 1, "it asks for as long as it is gone");
    std::fs::write(&l.file, &l.whole).unwrap();
    l.until("opened", |s| s.preparing.is_none());
    assert!(l.left_out().is_empty());
    assert!(!l.s.transport.playing, "nothing plays by itself");
    l.s.toggle_play();
    l.sounds();
    l.end();
}

#[test]
fn a_track_left_out_sounds_once_its_audio_has_come_while_the_song_plays() {
    let mut l = Late::new("plays");
    l.s.prepare_continue();
    l.until("opened", |s| s.preparing.is_none());
    l.s.toggle_play();
    l.silent();
    assert_eq!(l.left_out(), [l.track]);

    // Cut short, it cannot be read: the track stays out, and the song plays on.
    std::fs::write(&l.file, &l.whole[..20]).unwrap();
    l.silent();
    assert_eq!(l.left_out(), [l.track]);
    assert!(l.s.transport.playing);
    assert!(!l.s.transport.host().unwrap().has_failed_graph());

    std::fs::write(&l.file, &l.whole).unwrap();
    l.sounds();
    assert!(l.left_out().is_empty());
    assert!(!l.s.sound_unavailable(l.track));
    assert!(l.s.transport.playing, "it was not stopped for it");
    l.end();
}

#[test]
fn a_clip_whose_audio_is_gone_when_it_is_edited_sounds_once_it_is_back() {
    let mut l = Late::new("edited");
    std::fs::write(&l.file, &l.whole).unwrap();
    l.until("opened", |s| s.preparing.is_none());
    l.s.toggle_play();
    l.sounds();

    std::fs::remove_file(&l.file).unwrap();
    let clip = l.s.project().tracks[&l.track].clips[0].id;
    assert!(l.s.run_command(
        "clip.gain.set",
        serde_json::json!({"ids": [clip], "by": -1.0})
    ));
    l.until("said", |s| s.error.take().is_some());
    l.silent();
    assert!(l.left_out().is_empty(), "only its clip is silent");
    std::fs::write(&l.file, &l.whole).unwrap();
    l.sounds();
    l.end();
}

#[test]
fn a_waveform_drawn_as_missing_is_read_once_its_file_has_come() {
    use crate::wave::{Look, look};
    let mut l = Late::new("wave");
    l.s.prepare_continue();
    l.until("opened", |s| s.preparing.is_none());
    let store = xirius_session::peaks::store_dir(l.s.song.dir().as_deref());
    let file = l.file.clone();
    let missing = |_: &mut Studio| matches!(look(&file, &store), Look::Missing);
    l.until("missing", missing);
    l.wait();
    assert!(matches!(look(&file, &store), Look::Missing));
    let came = crate::wave::came();
    std::fs::write(&l.file, &l.whole).unwrap();
    l.until("drawn", |_| matches!(look(&file, &store), Look::Ready(_)));
    assert_ne!(
        crate::wave::came(),
        came,
        "a picture kept of it is painted again"
    );
    l.end();
}

#[test]
fn a_track_left_out_waits_for_a_mix_that_can_be_made_and_is_tried_once_for_its_files() {
    let mut l = Late::new("failed");
    l.s.prepare_continue();
    l.until("opened", |s| s.preparing.is_none());
    // A plug-in that is not on this PC: no mix can be made while it is in the song.
    let id = serde_json::json!(l.track.to_string());
    missing_plugin(&mut l.s, id);
    let here = l.s.project();
    let here = here.tracks.values().find(|t| t.name == "here").unwrap().id;
    missing_plugin(&mut l.s, serde_json::json!(here.to_string()));
    l.s.transport.sync(&l.s.project(), l.s.song.dir());
    let failed = |s: &mut Studio| s.transport.host().unwrap().has_failed_graph();
    l.until("failed", failed);
    l.s.error = None;

    std::fs::write(&l.file, &l.whole).unwrap();
    l.until("tried", |s| s.error.take().is_some());
    l.wait();
    assert!(l.s.error.is_none(), "once, for the files that came");
    assert!(failed(&mut l.s));
    assert_eq!(l.left_out(), [l.track]);

    // It comes in with the next mix that can be made.
    for _ in 0..2 {
        let undone = l.s.song.run("history.undo", serde_json::json!({}));
        undone.unwrap();
    }
    l.s.transport.sync(&l.s.project(), l.s.song.dir());
    l.until("made", |s| {
        let host = s.transport.host().unwrap();
        host.unavailable_tracks().is_empty() && !host.has_failed_graph()
    });
    l.s.error = None;
    l.s.toggle_play();
    l.sounds();
    l.end();
}
