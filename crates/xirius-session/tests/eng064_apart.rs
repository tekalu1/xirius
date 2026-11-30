//! The plugins that run in host processes of their own are asked for together when a song's
//! player starts (ENG-064): the first step returns while the hosts are opening, and every
//! host reaches the fixture's gate before any of them can answer.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use xirius_core::id::{Node, PluginId, TrackId};
use xirius_core::model::{Plugin, PluginIsolation, PluginKind, Project, Track, TrackKind};
use xirius_engine::server::find_host;
use xirius_plugins::{Catalog, probe};
use xirius_session::{host::HostConfig, plugins::Isolation, starting::Starting};

mod crash_records;
use crash_records::CrashRecords;

const PLUGINS: u64 = 4;

#[test]
fn plugins_in_hosts_of_their_own_open_at_once() {
    let _records = CrashRecords::new();
    let Some(exe) = find_host() else {
        eprintln!("opening in hosts needs the plugin host binary");
        return;
    };
    xirius_test_vst3::fixture_marker();
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let entries = probe(&xirius_test_vst3::fixture_path(&deps)).unwrap();
    let uid = entries[0].uid.clone();
    let catalog = Arc::new(Catalog {
        entries,
        failures: Vec::new(),
    });
    let mut p = Project::new("apart");
    for i in 0..PLUGINS {
        let id = TrackId(100 + i);
        let mut t = Track::new(id, TrackKind::Audio, format!("T{i}"));
        t.inserts.push(Plugin {
            pad_outputs: Default::default(),
            samples: Vec::new(),
            id: PluginId(1 + i),
            name: format!("Test {i}"),
            kind: PluginKind::Effect,
            format: "vst3".into(),
            uid: uid.clone(),
            bypass: false,
            deactivated: false,
            params: BTreeMap::new(),
            state: None,
            isolation: PluginIsolation::Dedicated,
            sidechain: None,
            note_source: None,
            preset: None,
        });
        p.tracks.insert(id, Arc::new(t));
        p.root.push(Node::Track(id));
    }
    let gate = tempfile::tempdir().unwrap();
    let hold = gate.path().join("hold");
    std::fs::write(&hold, b"").unwrap();
    // SAFETY: the only test of this binary; the hosts it starts inherit the gate directory.
    unsafe { std::env::set_var("XIRIUS_TEST_VST3_OPEN_GATE", gate.path()) };
    let mut s = Starting::new(
        &p,
        HostConfig {
            catalog: Some(catalog),
            isolation: Some(Isolation::PerPlugin(Some(exe))),
            ..Default::default()
        },
    );
    let ready = s.step();
    let deadline = Instant::now() + Duration::from_secs(30);
    let entered = loop {
        let entered = std::fs::read_dir(gate.path())
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "entered"))
            .count() as u64;
        if entered == PLUGINS || Instant::now() >= deadline {
            break entered;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let done = s.progress().done;
    std::fs::remove_file(hold).unwrap();
    assert!(!ready, "the first step only asks");
    assert_eq!(done, 0, "the hosts are still opening");
    assert_eq!(entered, PLUGINS, "every host starts before any can answer");

    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.step() {
        assert!(Instant::now() < deadline, "{:?}", s.progress());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.progress().done as u64, PLUGINS);
    let (host, _audio, warnings) = s.finish(&p).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    for id in 1..=PLUGINS {
        assert!(host.plugin_timings().opened(id).is_some());
    }
}
