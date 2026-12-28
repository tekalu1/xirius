//! The plugin scan behind the insert list and the browser (PLG-021).
//!
//! The screen runs the same command as the CLI and MCP, `plugin.rescan --background`. Each
//! bundle is opened in a child process (this program with `__scan-plugin`), so a plugin
//! that crashes is one failure in the list and the scan goes on. The screen does not wait:
//! [`Studio::tick`] asks `export.status` a few times a second, and when the job is done
//! the insert list and the browser read the list again.
//!
//! Both places that show a running scan can stop it: `export.cancel` on the job ends the
//! processes still opening a bundle, and the list keeps the bundles opened by then.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use xirius_core::id::TrackId;
use xirius_plugins::{CHILD_ARG, Catalog, ChildProgram, ScanOptions};

use crate::popup::{Action, Choice, PopupKind};
use crate::studio::Studio;

/// How often a running scan is asked how far it got.
const POLL: Duration = Duration::from_millis(100);

/// The insert list's choice that scans again.
pub const RESCAN: &str = "plugin-rescan";
/// The insert list's choice that stops the running scan.
pub const STOP: &str = "plugin-scan-stop";
/// The insert list's first choice: a splitter where the effect would go (MIX-044).
pub const SPLITTER: &str = "rack-splitter";

#[cfg(test)]
mod menu_io_tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    #[test]
    fn unchanged_scan_progress_does_not_request_a_frame() {
        let mut studio = Studio::sample();
        studio.pose_scan(3, 20);
        assert!(!studio.poll_plugin_scan());
        assert!(!studio.poll_plugin_scan());
    }

    #[test]
    fn catalog_and_preset_menu_reads_are_worker_owned_and_keep_events_responding() {
        for operation in ["plugin_menu_catalog", "preset_menu_list"] {
            std::thread::spawn(move || {
                let root = tempfile::tempdir().unwrap();
                let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
                    cache: root.path().join("catalog.json"),
                    ..ScanOptions::default()
                }));
                let ui = std::thread::current().id();
                // This gate observes menu reads; do not start an unrelated browser index job.
                s.browser.open = false;
                let release = crate::browser_io_tests::Release::new();
                let gate = release.0.clone();
                let cache = s.song.plugin_cache().to_owned();
                // Studio's test Session gives presets a private, per-song directory.
                let preset_dir = s.song.run("track.preset.list", json!({})).unwrap()["dir"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let preset_dir = std::path::PathBuf::from(preset_dir);
                let (entered_tx, entered) = mpsc::channel();
                let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
                    if op == operation && (path == cache || path == preset_dir) {
                        assert_ne!(ui, std::thread::current().id());
                        let _ = entered_tx.send(());
                        let held = gate.0.lock().unwrap();
                        drop(gate.1.wait_while(held, |done| !*done).unwrap());
                    }
                    Ok(())
                }));
                s.bind_window_io();
                xirius_session::host::mark_window_thread();
                if operation == "plugin_menu_catalog" {
                    s.insert_pick(TrackId::MASTER);
                } else {
                    s.song.run("track.preset.list", json!({})).unwrap();
                }
                entered.recv_timeout(Duration::from_secs(20)).unwrap();
                for _ in 0..24 {
                    s.insert_list();
                    s.song.run("track.preset.list", json!({})).unwrap();
                    s.idle();
                    s.tick();
                    s.geometry(900.0, 600.0);
                }
                release.release();
                let deadline = Instant::now() + Duration::from_secs(20);
                while s.mixer.scan.catalog_read.is_some() {
                    s.poll_plugin_scan();
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
            })
            .join()
            .unwrap();
        }
    }

    #[test]
    fn a_command_worker_background_scan_refreshes_the_menu_after_its_job_finishes() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
            dirs: Vec::new(),
            cache: root.path().join("catalog.json"),
            ..ScanOptions::default()
        }));
        s.bind_window_io();
        s.io_command_on_worker(
            "plugin.rescan",
            json!({"background":true}).as_object().unwrap().clone(),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.saving.is_some() {
            s.poll_saving();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(
            s.mixer.scan.job.is_some(),
            "completion keeps the background continuation"
        );
        while s.mixer.scan.job.is_some() || s.mixer.scan.catalog_read.is_some() {
            s.poll_plugin_scan();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(s.mixer.scan.cache_current, Some(true));
        assert!(s.mixer.catalog.is_some());
        assert!(s.error.is_none(), "{:?}", s.error);
    }

    #[test]
    fn the_windowed_insert_list_rescans_on_the_songs_owner() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
            dirs: Vec::new(),
            cache: root.path().join("catalog.json"),
            ..ScanOptions::default()
        }));
        crate::transport::mark_window_thread();
        s.bind_window_io();
        s.mixer_pick(PopupKind::Insert(TrackId::MASTER), RESCAN);
        assert!(s.error.is_none(), "{:?}", s.error);
        // A second pick while the owner has it starts nothing more.
        s.mixer_pick(PopupKind::Insert(TrackId::MASTER), RESCAN);
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.saving.is_some() {
            s.poll_saving();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(s.mixer.scan.running(), "{:?}", s.mixer.scan.error);
        assert!(s.mixer.scan.error.is_none() && s.error.is_none());
        while s.mixer.scan.job.is_some() || s.mixer.scan.catalog_read.is_some() {
            s.poll_plugin_scan();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(s.mixer.scan.cache_current, Some(true));
        assert!(s.mixer.scan.error.is_none(), "{:?}", s.mixer.scan.error);
    }

    /// A windowed studio scanning no folders into a list of its own.
    fn windowed(root: &std::path::Path) -> Studio {
        let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
            dirs: Vec::new(),
            cache: root.join("catalog.json"),
            ..ScanOptions::default()
        }));
        crate::transport::mark_window_thread();
        s.bind_window_io();
        s
    }

    fn owner_done(s: &mut Studio) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.saving.is_some() {
            s.poll_saving();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    /// Frames until the scan and the list it leaves are done; no scan failed on the way.
    fn scan_done(s: &mut Studio) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.mixer.scan.running() || s.mixer.scan.catalog_read.is_some() {
            s.tick();
            assert!(s.mixer.scan.error.is_none(), "{:?}", s.mixer.scan.error);
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(s.mixer.scan.cache_current, Some(true));
        assert!(s.error.is_none(), "{:?}", s.error);
    }

    /// Frames until the song asked for is in place or the opening is called off; the scan's
    /// job is never another one on the way.
    fn opened(s: &mut Studio, first: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.opening.is_some() {
            s.poll_opening();
            assert!(s.mixer.scan.job.as_ref().is_none_or(|job| job == first));
            assert!(Instant::now() < deadline, "the song never opened");
            std::thread::yield_now();
        }
    }

    /// [`scan_done`], with the scan the first job's to its end: it is not asked again.
    fn same_scan_done(s: &mut Studio, first: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.mixer.scan.running() || s.mixer.scan.catalog_read.is_some() {
            s.tick();
            assert!(s.mixer.scan.queued.is_none() && s.mixer.scan.sent.is_none());
            assert!(s.mixer.scan.job.as_ref().is_none_or(|job| job == first));
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        scan_done(s);
    }

    /// A windowed studio whose scan's job runs; the job's name.
    fn scanning(root: &std::path::Path) -> (Studio, String) {
        let mut s = windowed(root);
        s.start_plugin_scan().unwrap();
        owner_done(&mut s);
        let first = s.mixer.scan.job.clone().expect("the job runs");
        (s, first)
    }

    #[test]
    fn running_scan_does_not_request_frames_between_status_samples() {
        let root = tempfile::tempdir().unwrap();
        let release = crate::browser_io_tests::Release::new();
        let gate = release.0.clone();
        let cache = root.path().join("catalog.json");
        let (tx, entered) = mpsc::channel();
        let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "plugin_scan" && path == cache {
                let _ = tx.send(());
                drop(
                    gate.1
                        .wait_while(gate.0.lock().unwrap(), |done| !*done)
                        .unwrap(),
                );
            }
            Ok(())
        }));
        let (mut studio, _) = scanning(root.path());
        entered.recv_timeout(Duration::from_secs(20)).unwrap();
        studio.mixer.scan.polled = Some(Instant::now());
        assert!(!studio.poll_plugin_scan());
        assert!(!studio.poll_plugin_scan());
        // The worker is still held while polling is checked. Let it finish writing its
        // catalog before the folder goes, or it can recreate the folder after cleanup.
        release.release();
        scan_done(&mut studio);
        drop(studio);
        root.close().unwrap();
    }

    #[test]
    fn a_scan_status_poll_waits_for_the_session_owner_during_open() {
        let root = crate::shot::TestFolder::new("xirius-ui-scan-poll-open-");
        let song = root.path().join("song");
        crate::song::Song::empty().save_as(&song).unwrap();
        let (mut s, first) = scanning(root.path());
        let release = crate::browser_io_tests::Release::new();
        let gate = release.0.clone();
        let target = song.clone();
        let (tx, entered) = mpsc::channel();
        let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "writer" && path == target {
                let _ = tx.send(());
                drop(
                    gate.1
                        .wait_while(gate.0.lock().unwrap(), |done| !*done)
                        .unwrap(),
                );
            }
            Ok(())
        }));
        assert!(s.request_open_file(crate::studio::FileRequest::Open, &song));
        let end = Instant::now() + Duration::from_secs(20);
        while entered.try_recv().is_err() {
            assert!(Instant::now() < end);
            s.poll_opening();
            std::thread::yield_now();
        }
        assert!(s.opening.is_some());

        // The independent scan timer can fire while the open worker owns the session.
        s.poll_plugin_scan();
        assert_eq!(s.mixer.scan.job.as_deref(), Some(first.as_str()));
        assert!(s.mixer.scan.error.is_none(), "{:?}", s.mixer.scan.error);

        release.release();
        opened(&mut s, &first);
        same_scan_done(&mut s, &first);
    }

    #[test]
    fn a_scan_running_when_an_opening_is_called_off_goes_on_and_nothing_fails() {
        let root = tempfile::tempdir().unwrap();
        let (mut s, first) = scanning(root.path());
        assert!(s.request_open(crate::opening::Request::New));
        s.cancel_opening();
        opened(&mut s, &first);
        same_scan_done(&mut s, &first);
        // Called off once its job is under way as well.
        let (mut s, first) = scanning(root.path());
        assert!(s.request_open(crate::opening::Request::New));
        s.poll_opening();
        s.cancel_opening();
        opened(&mut s, &first);
        same_scan_done(&mut s, &first);
    }

    #[test]
    fn a_scan_running_through_one_song_after_another_goes_on_and_nothing_fails() {
        let root = crate::shot::TestFolder::new("xirius-ui-scan-songs-");
        let song = root.path().join("song");
        crate::song::Song::empty().save_as(&song).unwrap();
        let (mut s, first) = scanning(root.path());
        for request in [
            crate::opening::Request::New,
            crate::opening::Request::File(crate::studio::FileRequest::Open, song.clone()),
            crate::opening::Request::Sample,
            crate::opening::Request::New,
        ] {
            let file = match &request {
                crate::opening::Request::File(_, path) => Some(path.clone()),
                _ => None,
            };
            let before = s.project();
            assert!(s.request_open(request));
            opened(&mut s, &first);
            assert!(s.mixer.scan.error.is_none(), "{:?}", s.mixer.scan.error);
            assert!(s.error.is_none(), "{:?}", s.error);
            assert!(!Arc::ptr_eq(&before, &s.project()), "the song is in place");
            if let Some(file) = file {
                assert_eq!(s.song.dir(), Some(file), "the song opened is the one asked");
            }
        }
        // Closed to the start screen as well.
        assert!(s.close_to_home());
        opened(&mut s, &first);
        assert!(s.home_shown());
        same_scan_done(&mut s, &first);
        assert!(root.path().join("catalog.json").exists());
    }

    /// Should a song's job go with it all the same (a session made anew, as only tests do), the
    /// scan ends with the list as it was: not asked again over the one let go.
    #[test]
    fn a_scan_whose_job_went_with_the_song_ends_and_nothing_fails() {
        let root = crate::shot::TestFolder::new("xirius-ui-scan-lost-job-");
        let (mut s, _) = scanning(root.path());
        s.new_song_sync();
        s.poll_plugin_scan();
        assert!(!s.mixer.scan.running(), "not asked for again");
        assert!(!s.browser.scanning);
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.mixer.scan.catalog_read.is_some() {
            s.poll_plugin_scan();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(s.mixer.scan.error.is_none(), "{:?}", s.mixer.scan.error);
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(s.mixer.catalog.is_some());
        // The scan let go of still writes its list into the folder as it ends (with no plugin
        // folders, always): it is in place, and nothing more is written, before the folder goes.
        while !root.path().join("catalog.json").exists() {
            assert!(Instant::now() < deadline, "the scan never wrote its list");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_automatic_scan_leaves_the_screen_as_it_was() {
        let root = crate::shot::TestFolder::new("xirius-ui-scan-");
        let mut s = windowed(root.path());
        s.mixer.scan.auto = true;
        let g = s.geometry(1280.0, 720.0);
        s.open_palette(&g);
        s.error = Some("起動時の誤り".into());
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.saving.is_none() {
            s.poll_plugin_scan();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        owner_done(&mut s);
        assert!(s.mixer.scan.job.is_some());
        assert_eq!(s.error.as_deref(), Some("起動時の誤り"));
        assert!(s.palette.is_some());
        assert!(s.toast.is_none());
        // The scan writes its list into the folder: it ends, and the list is read, before the
        // folder goes.
        while s.mixer.scan.running() || s.mixer.scan.catalog_read.is_some() {
            s.poll_plugin_scan();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    /// The start screen with its inputs watched, as a device had them watched before the start
    /// screen stopped doing so (`poll_io`), its list scanned by itself: what the scan and the
    /// sound for the inputs leave over it, apart from that.
    fn home(root: &std::path::Path) -> Studio {
        let mut s = Studio::new(crate::song::Song::empty_after(
            &crate::song::Song::sample_with(ScanOptions {
                dirs: Vec::new(),
                cache: root.join("catalog.json"),
                ..ScanOptions::default()
            }),
        ));
        crate::transport::mark_window_thread();
        s.bind_window_io();
        s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
        s.transport.observe_inputs = true;
        s.home = Some(crate::home::Home::default());
        s.mixer.scan.auto = true;
        assert!(s.home_shown());
        s
    }

    /// Frames until the scan, the list it leaves and the sound for the inputs are done; then
    /// what is still left over the start screen.
    fn home_done(s: &mut Studio) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.saving.is_some()
            || s.mixer.scan.running()
            || s.mixer.scan.catalog_read.is_some()
            || s.sound_preparing()
            || !s.mixer.scan.checked
        {
            if Instant::now() >= deadline {
                return vec!["the scan and the sound never ended".into()];
            }
            s.tick();
            std::thread::yield_now();
        }
        for _ in 0..8 {
            s.tick();
        }
        let mut left = Vec::new();
        if !s.home_shown() {
            left.push("the start screen went".into());
        }
        if s.preparing.is_some() {
            left.push("the card is up".into());
        }
        if s.input_blocked() {
            left.push("the veil is up".into());
        }
        left
    }

    #[test]
    fn the_start_screen_is_left_clear_whatever_the_scan_and_the_sound_end_in() {
        struct Row {
            name: &'static str,
            setup: fn(&mut Studio),
            check: fn(&Studio) -> Vec<String>,
        }
        let rows = [
            Row {
                name: "the automatic scan ends",
                setup: |_| {},
                check: |s| {
                    let mut bad = Vec::new();
                    if s.error.is_some() {
                        bad.push(format!("error {:?}", s.error));
                    }
                    if s.mixer.scan.cache_current != Some(true) {
                        bad.push(format!("list {:?}", s.mixer.scan.cache_current));
                    }
                    if s.mixer.scan.error.is_some() {
                        bad.push(format!("scan error {:?}", s.mixer.scan.error));
                    }
                    if !s.transport.host().is_some_and(|h| h.is_watching()) {
                        bad.push("the inputs are not watched once the sound is ready".into());
                    }
                    bad
                },
            },
            Row {
                name: "the automatic scan fails",
                setup: |s| s.save_test_failure = true,
                check: |s| {
                    let mut bad = Vec::new();
                    if s.error.is_some() {
                        bad.push(format!("error {:?}", s.error));
                    }
                    if s.mixer.scan.error.as_deref() != Some("保存できません") {
                        bad.push(format!("scan error {:?}", s.mixer.scan.error));
                    }
                    bad
                },
            },
            Row {
                name: "the sound cannot be prepared",
                setup: |s| s.transport.fail_start = Some("開けません".into()),
                check: |s| {
                    let mut bad = Vec::new();
                    // Said as the failure it is, not as the sound being prepared.
                    if s.error.as_deref() != Some("開けません") {
                        bad.push(format!("error {:?}", s.error));
                    }
                    if s.transport.is_live() {
                        bad.push("the sound is live".into());
                    }
                    bad
                },
            },
        ];
        let mut failures = Vec::new();
        for row in &rows {
            let root = tempfile::tempdir().unwrap();
            let mut s = home(root.path());
            (row.setup)(&mut s);
            let mut bad = home_done(&mut s);
            bad.extend((row.check)(&s));
            if !bad.is_empty() {
                failures.push(format!("{}: {bad:?}", row.name));
            }
        }
        assert!(
            failures.is_empty(),
            "start screen left unclear: {failures:#?}"
        );
    }

    #[test]
    fn a_new_song_made_during_the_automatic_scan_is_left_clear() {
        let root = tempfile::tempdir().unwrap();
        let release = crate::browser_io_tests::Release::new();
        let gate = release.0.clone();
        let cache = root.path().join("catalog.json");
        // An empty scan can finish between frames. Hold its worker after the job is
        // created, so New is pressed after the owner answers and while scanning.
        let _observe = xirius_core::io_test::observe(Arc::new(move |op, path| {
            if op == "plugin_scan" && path == cache {
                drop(
                    gate.1
                        .wait_while(gate.0.lock().unwrap(), |done| !*done)
                        .unwrap(),
                );
            }
            Ok(())
        }));
        let mut s = home(root.path());
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.mixer.scan.job.is_none() {
            s.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        // 新規 on the start screen, as its button does.
        assert!(!s.input_blocked(), "the owner has returned the scan job");
        s.start_leaving(crate::saving::Leave::New);
        release.release();
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.home_shown()
            || s.saving.is_some()
            || s.opening.is_some()
            || s.mixer.scan.running()
            || s.mixer.scan.catalog_read.is_some()
            || s.sound_preparing()
        {
            s.tick();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        for _ in 0..8 {
            s.tick();
        }
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(s.preparing.is_none() && !s.input_blocked());
    }

    #[test]
    fn a_scan_asked_while_the_window_is_held_starts_once_it_is_free() {
        let root = tempfile::tempdir().unwrap();
        let mut s = windowed(root.path());
        s.save_test_delay = Duration::from_millis(50);
        s.io_command_on_worker(
            "prefs.set",
            json!({"key":"ui.theme","value":"light"})
                .as_object()
                .unwrap()
                .clone(),
        );
        s.mixer_pick(PopupKind::Insert(TrackId::MASTER), RESCAN);
        assert!(s.mixer.scan.running(), "the press is kept");
        assert!(s.browser.scanning, "the browser says so as the list does");
        s.save_test_delay = Duration::ZERO;
        owner_done(&mut s);
        s.poll_plugin_scan();
        assert!(s.browser.scanning);
        owner_done(&mut s);
        assert!(s.mixer.scan.job.is_some());
        scan_done(&mut s);
        assert!(!s.browser.scanning);
    }

    #[test]
    fn a_scan_stopped_before_it_starts_leaves_the_browser_as_the_list() {
        let root = tempfile::tempdir().unwrap();
        let mut s = windowed(root.path());
        s.save_test_delay = Duration::from_millis(50);
        s.io_command_on_worker(
            "prefs.set",
            json!({"key":"ui.theme","value":"light"})
                .as_object()
                .unwrap()
                .clone(),
        );
        s.mixer_pick(PopupKind::Insert(TrackId::MASTER), RESCAN);
        assert!(s.mixer.scan.running() && s.browser.scanning);
        s.stop_plugin_scan();
        assert!(!s.mixer.scan.running());
        assert!(!s.browser.scanning);
        s.save_test_delay = Duration::ZERO;
        owner_done(&mut s);
        s.poll_plugin_scan();
        assert!(!s.mixer.scan.running() && !s.browser.scanning);
    }

    #[test]
    fn a_scan_the_songs_owner_refuses_is_said_where_scans_fail() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
            dirs: Vec::new(),
            cache: root.path().join("catalog.json"),
            ..ScanOptions::default()
        }));
        s.bind_window_io();
        s.save_test_failure = true;
        s.start_plugin_scan().unwrap();
        assert!(s.browser.scanning);
        s.wait_for_save();
        assert!(!s.mixer.scan.running());
        assert!(!s.browser.scanning);
        assert_eq!(s.mixer.scan.error.as_deref(), Some("保存できません"));
        // Said there only, not again as the window's error.
        assert!(s.error.is_none(), "{:?}", s.error);
    }

    #[test]
    fn an_explicit_catalog_reload_discards_a_late_pre_scan_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Studio::new(crate::song::Song::sample_with(ScanOptions {
            cache: root.path().join("catalog.json"),
            ..ScanOptions::default()
        }));
        s.bind_window_io();
        let release = crate::browser_io_tests::Release::new();
        let gate = release.0.clone();
        let (tx, entered) = mpsc::channel();
        s.mixer.scan.catalog_read = Some(
            xirius_session::background::Job::spawn("old-catalog", move || {
                tx.send(()).unwrap();
                let held = gate.0.lock().unwrap();
                drop(gate.1.wait_while(held, |done| !*done).unwrap());
                Ok((Catalog::default(), true))
            })
            .unwrap(),
        );
        entered.recv_timeout(Duration::from_secs(20)).unwrap();
        s.reload_catalog_later();
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.mixer.scan.catalog_read.is_some() {
            s.poll_catalog();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(
            s.mixer.scan.cache_current,
            Some(false),
            "new cache is missing"
        );
        release.release();
        for _ in 0..32 {
            s.poll_catalog();
        }
        assert_eq!(s.mixer.scan.cache_current, Some(false));
    }
}

/// Where this program looks for plugins: the standard folders and cache, each bundle
/// opened by this program in a child process.
pub fn options() -> ScanOptions {
    ScanOptions {
        program: std::env::current_exe().ok().map(|program| ChildProgram {
            program,
            args: vec![CHILD_ARG.to_string()],
        }),
        ..ScanOptions::default()
    }
}

#[derive(Default)]
pub struct PluginScan {
    catalog_read: Option<xirius_session::background::Job<(Catalog, bool)>>,
    cache_current: Option<bool>,
    announce_catalog: bool,
    /// Scan by itself when there is no list yet (the real window; tests leave it off).
    pub auto: bool,
    checked: bool,
    pub(crate) job: Option<String>,
    pub done: u64,
    pub total: u64,
    /// The bundle it opens now (PLG-059); empty until it says.
    pub file: String,
    /// Why the last scan failed.
    pub error: Option<String>,
    polled: Option<Instant>,
    /// Asked to stop; ending.
    pub stopping: bool,
    /// Asked for while the window's input was held: started once it is free.
    queued: Option<Asked>,
    /// On the song's owner until it answers with the job, whose start is not said.
    sent: Option<Asked>,
    /// The song was replaced while the job ran: its next answer says whether the job went
    /// with the song that was closed.
    replaced: bool,
}

/// A scan the screen asked for: the command's arguments, and the unusable plugin it opens
/// again (shown so once its job runs).
#[derive(Clone)]
pub(crate) struct Asked {
    args: serde_json::Value,
    retry: Option<std::path::PathBuf>,
}

impl Asked {
    fn whole() -> Asked {
        Asked {
            args: json!({ "background": true }),
            retry: None,
        }
    }

    /// A scan the palette or the AI asked for, asked again the same way.
    pub(crate) fn from_args(raw: &serde_json::Map<String, serde_json::Value>) -> Asked {
        Asked {
            args: serde_json::Value::Object(raw.clone()),
            retry: None,
        }
    }

    fn args(&self) -> serde_json::Map<String, serde_json::Value> {
        self.args.as_object().cloned().unwrap_or_default()
    }
}

impl PluginScan {
    /// A job runs, or one asked for has not started yet.
    pub fn running(&self) -> bool {
        self.job.is_some() || self.sent.is_some() || self.queued.is_some()
    }

    /// `スキャン中 12 / 295` once the number of bundles is known.
    fn progress_text(&self) -> String {
        if self.stopping {
            "中止しています…".to_string()
        } else if self.total == 0 {
            "検索中".to_string()
        } else {
            format!("スキャン中 {} / {}", self.done.min(self.total), self.total)
        }
    }
}

impl Studio {
    /// Starts `plugin.rescan --background`; a scan already running is left to finish.
    pub fn start_plugin_scan(&mut self) -> Result<(), String> {
        self.start_scan(Asked::whole())
    }

    /// Scans the unusable plugin `at` (an index into the browser's list of them) again; the
    /// rest of the list stays as it is.
    pub fn retry_plugin(&mut self, at: usize) -> Result<(), String> {
        let Some(bad) = self.browser.bad.get(at) else {
            return Ok(());
        };
        if self.mixer.scan.running() {
            return Ok(());
        }
        let path = bad.path.clone();
        self.start_scan(Asked {
            args: json!({ "background": true, "path": path.to_string_lossy() }),
            retry: Some(path),
        })
    }

    fn start_scan(&mut self, asked: Asked) -> Result<(), String> {
        if self.mixer.scan.running() {
            return Ok(());
        }
        // In the window the song's owner runs it (PRJ-031); the end of that run follows the job
        // (`scan_answered`) or says why it did not start (`scan_not_started`). Asked while
        // something else holds the window, it starts once that is done.
        if self.transport.is_windowed() {
            self.browser_scan(Some(&asked));
            if self.input_blocked() {
                self.mixer.scan.queued = Some(asked);
            } else {
                self.rescan_on_worker(asked.args());
                self.mixer.scan.sent = Some(asked);
            }
            self.refresh_insert_list();
            return Ok(());
        }
        // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
        let data = self.song.run("plugin.rescan", asked.args.clone())?;
        self.track_scan(&data, Some(asked))
    }

    /// The scan the screen asked the song's owner for, if that is what it ran: answered by
    /// [`Studio::scan_answered`], without the toast and the clean-up of other commands.
    pub(crate) fn scan_sent(&mut self) -> Option<Asked> {
        self.mixer.scan.sent.take()
    }

    /// The song's owner started the scan the screen asked for: its rows say how it goes.
    pub(crate) fn scan_answered(&mut self, data: &serde_json::Value, asked: Asked) {
        if data["state"] == "running" {
            if let Err(error) = self.track_scan(data, Some(asked)) {
                self.scan_not_started(error);
            }
        } else {
            self.browser_scan(None);
            self.reload_catalog_later();
        }
        self.refresh_insert_list();
    }

    /// The song's owner could not start the scan: said where a failed scan is said.
    pub(crate) fn scan_not_started(&mut self, error: String) {
        self.mixer.scan.error = Some(error);
        self.browser_scan(None);
        self.refresh_insert_list();
    }

    /// The browser's scanning row, as the inserts' list and the settings show it
    /// ([`PluginScan::running`]): from the time a scan is asked for, not once its job comes.
    fn browser_scan(&mut self, asked: Option<&Asked>) {
        self.browser.scanning = asked.is_some();
        self.browser.scan_stopping = false;
        (self.browser.scan_done, self.browser.scan_total) = (0, 0);
        self.browser.retrying = asked.and_then(|a| a.retry.clone());
    }

    pub(crate) fn track_scan(
        &mut self,
        data: &serde_json::Value,
        asked: Option<Asked>,
    ) -> Result<(), String> {
        let job = data["job"].as_str().ok_or("plugin.rescan gave no job")?;
        let scan = &mut self.mixer.scan;
        if scan.job.as_deref() == Some(job) {
            return Ok(());
        }
        scan.job = Some(job.to_string());
        (scan.done, scan.total, scan.error, scan.polled) = (0, 0, None, None);
        scan.stopping = false;
        scan.replaced = false;
        self.browser.scanning = true;
        self.browser.scan_stopping = false;
        (self.browser.scan_done, self.browser.scan_total) = (0, 0);
        self.browser.retrying = asked.and_then(|a| a.retry);
        Ok(())
    }

    /// Another song is in this one's place (PLG-021). The song's owner keeps its session, and
    /// the scan's job with it, so the job goes on. Should it have gone with the song that was
    /// closed, its next answer says so and the scan ends there; nothing has failed.
    pub(crate) fn scan_song_replaced(&mut self) {
        let scan = &mut self.mixer.scan;
        if scan.job.as_deref().is_some_and(|job| job != "pose") {
            scan.replaced = true;
            scan.polled = None;
        }
    }

    /// The job went with the song that was closed: the scan ends with the list as it was left.
    /// It is not asked again, as the one let go may still be writing that list.
    fn scan_lost(&mut self) {
        let scan = &mut self.mixer.scan;
        scan.job = None;
        scan.stopping = false;
        scan.file.clear();
        (scan.done, scan.total, scan.polled) = (0, 0, None);
        self.browser_scan(None);
        self.reload_catalog_later();
        self.refresh_insert_list();
    }

    /// For the screenshots: a scan shown half way, which no frame polls and nothing ends.
    pub(crate) fn pose_scan(&mut self, done: u64, total: u64) {
        let scan = &mut self.mixer.scan;
        scan.job = Some("pose".to_string());
        (scan.done, scan.total, scan.stopping) = (done, total, false);
        scan.polled = Some(Instant::now() + std::time::Duration::from_secs(3600));
        self.browser.scanning = true;
        self.browser.scan_stopping = false;
        (self.browser.scan_done, self.browser.scan_total) = (done, total);
    }

    /// Asks the running scan to stop (`export.cancel`). It ends on a later frame, keeping
    /// what it opened.
    pub fn stop_plugin_scan(&mut self) {
        let Some(job) = self.mixer.scan.job.clone() else {
            // One still waiting for the window is not asked for any more.
            if self.mixer.scan.queued.take().is_some() {
                self.browser_scan(None);
                self.refresh_insert_list();
            }
            return;
        };
        if self.mixer.scan.stopping {
            return;
        }
        // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
        match self.song.run("export.cancel", json!({ "job": job })) {
            Ok(_) => {
                self.mixer.scan.stopping = true;
                self.browser.scan_stopping = true;
                // Asked at once, so the end shows on the next frame.
                self.mixer.scan.polled = None;
                self.refresh_insert_list();
            }
            // The job went with the song that was closed before a frame asked after it.
            Err(_) if self.mixer.scan.replaced => {
                self.mixer.scan.replaced = false;
                self.scan_lost();
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub(crate) fn refresh_insert_list(&mut self) {
        if self.popup.as_ref().is_some_and(|p| {
            matches!(
                p.kind,
                PopupKind::Insert(_)
                    | PopupKind::Instrument(_)
                    | PopupKind::Layer(_)
                    | PopupKind::AraPlugin
            )
        }) {
            self.refresh_popup();
        }
    }

    /// The real window: the list the last scan kept, and a scan of its own when there is none.
    pub fn use_installed_plugins(&mut self) {
        self.mixer.scan.auto = true;
        if self.transport.is_windowed() {
            self.read_catalog_later();
            return;
        }
        let catalog = Catalog::load(self.song.plugin_cache());
        self.use_plugins(catalog);
    }

    /// The insert list and the browser show these plugins.
    pub fn use_plugins(&mut self, catalog: Catalog) {
        self.mixer.scan.catalog_read = None;
        self.mixer.scan.cache_current = Some(true);
        self.browser.set_plugins(&catalog);
        let catalog = Arc::new(catalog);
        self.transport.set_catalog(catalog.clone());
        self.mixer.catalog = Some(catalog);
    }

    /// The plugins the insert list offers; read from the cache when first needed. The player
    /// looks its plugins up in the same list.
    pub(crate) fn plugin_catalog(&mut self) -> Arc<Catalog> {
        if self.transport.is_windowed() {
            self.poll_catalog();
            if self.mixer.catalog.is_none() && self.mixer.scan.error.is_none() {
                self.read_catalog_later();
            }
            // A menu may show built-ins while the list is loading. Do not
            // install this placeholder in Transport: its preparation worker
            // must load the real catalogue when no snapshot is available.
            return self
                .mixer
                .catalog
                .clone()
                .unwrap_or_else(|| Arc::new(Catalog::default()));
        }
        let cache = self.song.plugin_cache();
        let catalog = self
            .mixer
            .catalog
            .get_or_insert_with(|| Arc::new(Catalog::load(cache)))
            .clone();
        self.transport.set_catalog(catalog.clone());
        catalog
    }

    /// Poll the scan without asking for another frame when its visible progress is unchanged.
    pub(crate) fn poll_plugin_scan(&mut self) -> bool {
        let loaded = self.poll_catalog();
        // A running scan still belongs to the session while opening or saving takes it off
        // the UI thread. The presentation session cannot answer its job status.
        if self.opening.is_some() || self.saving.is_some() {
            return loaded;
        }
        let scan = &mut self.mixer.scan;
        if scan.auto && !scan.checked {
            if self.transport.is_windowed() && scan.cache_current.is_none() {
                if scan.error.is_none() {
                    self.read_catalog_later();
                }
                return loaded;
            }
            // The song's owner starts it once the window's input is free again.
            if self.transport.is_windowed() && self.input_blocked() {
                return loaded;
            }
            let scan = &mut self.mixer.scan;
            scan.checked = true;
            let current = if self.transport.is_windowed() {
                scan.cache_current.unwrap_or(false)
            } else {
                xirius_plugins::CacheFile::is_current(self.song.plugin_cache())
            };
            if !current {
                // The frame that starts it only starts it: the next ones read how it goes.
                match self.start_plugin_scan() {
                    Ok(()) => return true,
                    Err(e) => self.mixer.scan.error = Some(e),
                }
            }
        }
        if self.mixer.scan.queued.is_some() {
            if self.transport.is_windowed() && self.input_blocked() {
                return loaded;
            }
            let asked = self.mixer.scan.queued.take().unwrap();
            if let Err(error) = self.start_scan(asked) {
                self.mixer.scan.error = Some(error);
            }
            return true;
        }
        let scan = &mut self.mixer.scan;
        let Some(job) = scan.job.clone() else {
            return loaded;
        };
        if scan.polled.is_some_and(|t| t.elapsed() < POLL) {
            return loaded;
        }
        scan.polled = Some(Instant::now());
        let before = (scan.done, scan.total, scan.file.clone(), scan.stopping);
        // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
        let status = self.song.run("export.status", json!({ "job": job }));
        if std::mem::take(&mut self.mixer.scan.replaced) && status.is_err() {
            self.scan_lost();
            return true;
        }
        let scan = &mut self.mixer.scan;
        let state = match &status {
            Ok(v) => {
                scan.done = v["done"].as_u64().unwrap_or(0);
                scan.total = v["total"].as_u64().unwrap_or(0);
                scan.file = v["file"].as_str().unwrap_or_default().to_string();
                self.browser.scan_done = scan.done;
                self.browser.scan_total = scan.total;
                v["state"].as_str().unwrap_or("failed").to_string()
            }
            Err(_) => "failed".to_string(),
        };
        if state != "running" {
            let again = self.browser.retrying.is_some();
            let scan = &mut self.mixer.scan;
            scan.job = None;
            scan.stopping = false;
            scan.file.clear();
            self.browser.scanning = false;
            self.browser.scan_stopping = false;
            self.browser.retrying = None;
            // A stopped scan kept what it opened: the list is read again all the same.
            if state == "done" || state == "cancelled" {
                if self.transport.is_windowed() {
                    self.mixer.scan.announce_catalog = state == "done" && !again;
                    self.reload_catalog_later();
                    self.refresh_insert_list();
                    return true;
                }
                let catalog = Catalog::load(self.song.plugin_cache());
                let found = catalog.entries.len();
                self.use_plugins(catalog);
                // The settings' plugin page says how many a whole scan found.
                if state == "done"
                    && !again
                    && let Some(ui) = &mut self.settings
                {
                    ui.tell(format!("{found} 個のプラグインが見つかりました"), None);
                }
            } else {
                self.mixer.scan.error = Some(match status {
                    Ok(v) => v["error"].as_str().unwrap_or(&state).to_string(),
                    Err(e) => e,
                });
            }
            self.refresh_insert_list();
            return true;
        }
        let changed = before
            != (
                self.mixer.scan.done,
                self.mixer.scan.total,
                self.mixer.scan.file.clone(),
                self.mixer.scan.stopping,
            );
        if changed {
            self.browser.spin = self.spin();
            self.refresh_insert_list();
        }
        changed | loaded
    }

    pub(crate) fn reload_catalog_later(&mut self) {
        self.mixer.scan.catalog_read = None;
        self.read_catalog_later();
    }
    pub(crate) fn read_catalog_later(&mut self) {
        if self.mixer.scan.catalog_read.is_some() {
            return;
        }
        let cache = self.song.plugin_cache().to_owned();
        match xirius_session::background::Job::spawn("plugin-menu-catalog", move || {
            #[cfg(any(test, feature = "loading-probe"))]
            xirius_core::io_test::before("plugin_menu_catalog", &cache)
                .map_err(|e| e.to_string())?;
            let current = xirius_plugins::CacheFile::is_current(&cache);
            Ok((Catalog::load(&cache), current))
        }) {
            Ok(job) => self.mixer.scan.catalog_read = Some(job),
            Err(error) => self.mixer.scan.error = Some(error),
        }
    }
    fn poll_catalog(&mut self) -> bool {
        let Some(result) = self
            .mixer
            .scan
            .catalog_read
            .as_ref()
            .and_then(xirius_session::background::Job::poll)
        else {
            return false;
        };
        self.mixer.scan.catalog_read = None;
        match result {
            Ok((catalog, current)) => {
                let found = catalog.entries.len();
                self.use_plugins(catalog);
                self.mixer.scan.cache_current = Some(current);
                if std::mem::take(&mut self.mixer.scan.announce_catalog)
                    && let Some(ui) = &mut self.settings
                {
                    ui.tell(format!("{found} 個のプラグインが見つかりました"), None);
                }
                self.refresh_insert_list();
            }
            Err(error) => self.mixer.scan.error = Some(error),
        }
        true
    }

    /// The insert list's menu (UI-320): Splitter (MIX-044), 最近, エフェクト, プラグイン,
    /// with the scan's rows under it (never filtered).
    pub(crate) fn insert_pick(&mut self, t: TrackId) -> crate::pick_list::PickList {
        use crate::pick_list::PickList;
        let catalog = self.plugin_catalog();
        let all = super::insert_choices(&catalog);
        let recent = self.recent_effects();
        let seen: std::collections::HashSet<String> = recent.iter().map(|c| c.to.clone()).collect();
        let all: Vec<_> = all.into_iter().filter(|c| !seen.contains(&c.to)).collect();
        let (builtin, plugins): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|c| c.to.starts_with("builtin:"));
        // no Splitter where the nesting is as deep as it goes
        let after = self.mixer.insert_after.filter(|(x, _)| *x == t);
        let into = self.mixer.insert_into.filter(|(x, ..)| *x == t);
        let at = super::split_at(after, into);
        let p = self.project();
        let fits = p
            .tracks
            .get(&t)
            .is_some_and(|track| xirius_core::commands::split_fits(track, &at));
        let splitter: Vec<Choice> = fits
            .then(|| Choice {
                to: SPLITTER.to_string(),
                label: "Splitter".into(),
            })
            .into_iter()
            .collect();
        let mut list = PickList::grouped(
            vec![
                ("", splitter),
                ("最近", recent),
                ("エフェクト", builtin),
                ("プラグイン", plugins),
            ],
            "effects",
            |to| Action::Pick(to.to_string()),
        )
        .named("見つかりません");
        list.footer = self.scan_footer();
        list
    }

    /// The list menu's footer: how the scan is doing, or the row that scans
    /// again (UI-320: the query never filters these).
    pub(crate) fn scan_footer(&self) -> Vec<crate::pick_list::PickRow> {
        use crate::pick_list::PickRow;
        let scan = &self.mixer.scan;
        if scan.running() {
            let mut out = vec![PickRow::new(scan.progress_text()).note()];
            if !scan.stopping {
                out.push(
                    PickRow::new("スキャンを中止")
                        .icon("close")
                        .act(Action::Pick(STOP.to_string())),
                );
            }
            out
        } else {
            let mut out = Vec::new();
            if let Some(e) = &scan.error {
                out.push(PickRow::new(format!("スキャンに失敗しました: {e}")).note());
            }
            out.push(
                PickRow::new("プラグインを再スキャン")
                    .icon("restore")
                    .act(Action::Pick(RESCAN.to_string())),
            );
            out
        }
    }

    /// The insert list: the effects, and how the scan is doing.
    pub fn insert_list(&mut self) -> Vec<Choice> {
        let catalog = self.plugin_catalog();
        let out = super::insert_choices(&catalog);
        let mut recent = self.recent_effects();
        let rest = out
            .into_iter()
            .filter(|c| !recent.iter().any(|r| r.to == c.to))
            .collect::<Vec<_>>();
        recent.extend(rest);
        self.with_scan_rows(recent)
    }

    /// `out` with how the scan is doing around it: while it runs, its progress and the choice
    /// that stops it on top; otherwise the choice that scans again at the end.
    pub(crate) fn with_scan_rows(&self, mut out: Vec<Choice>) -> Vec<Choice> {
        let scan = &self.mixer.scan;
        let none = out.len() == 1 && out[0].to.is_empty();
        if scan.running() {
            if none {
                out.clear();
            }
            out.insert(
                0,
                Choice {
                    to: String::new(),
                    label: scan.progress_text(),
                },
            );
            if !scan.stopping {
                out.insert(
                    1,
                    Choice {
                        to: STOP.to_string(),
                        label: "スキャンを中止".to_string(),
                    },
                );
            }
        } else {
            if let Some(e) = &scan.error {
                out.push(Choice {
                    to: String::new(),
                    label: format!("スキャンに失敗しました: {e}"),
                });
            }
            out.push(Choice {
                to: RESCAN.to_string(),
                label: "プラグインを再スキャン".to_string(),
            });
        }
        out
    }
}
