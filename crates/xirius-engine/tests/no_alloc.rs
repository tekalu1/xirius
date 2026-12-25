//! The audio-thread path must not touch the allocator (ARC-003, ENG-004). This binary installs
//! assert_no_alloc's allocator, which counts allocations made inside `AudioEngine::render`.

use std::sync::Arc;

use assert_no_alloc::{AllocDisabler, reset_violation_count, violation_count};
use xirius_engine::builtin::{Delay, Gain, Sine, SineSynth};
use xirius_engine::click::Click;
use xirius_engine::engine::{self, EngineConfig};
use xirius_engine::{
    AudioData, AudioIo, BusSpec, CTRL_PITCH_BEND, Command, KeyFrom, KeySourceSpec, KeySpec,
    MixSpec, NoteEvent, NoteKind, Plan, ProcessSetup, Processor, Region, RenderMode, SendSpec,
    TimedNote, Timeline, TrackSlot, TrackSpec,
};

struct RoutedTone;

impl Processor for RoutedTone {
    fn name(&self) -> &str {
        "routed tone"
    }
    fn prepare(&mut self, _: &ProcessSetup) {}
    fn process(&mut self, io: &mut AudioIo<'_>, _: &[NoteEvent]) {
        io.clear();
        let n = io.frames();
        let route = io.pad_routes.as_deref_mut().unwrap().first_mut().unwrap();
        route.left[..n].fill(0.3);
        route.right[..n].fill(0.3);
    }
}

#[test]
fn a_routed_pad_and_its_bus_render_without_audio_thread_allocation() {
    let mut kit = TrackSpec::new("kit", Box::new(RoutedTone));
    kit.pad_outputs.push((0, 0, 0));
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 64,
        mode: RenderMode::Realtime,
    };
    let plan = Plan::build(
        MixSpec {
            tracks: vec![TrackSlot::New(kit)],
            buses: vec![BusSpec::new("pad")],
            ..MixSpec::default()
        },
        setup,
        None,
    )
    .unwrap();
    let (mut audio, _) = engine::create(plan, EngineConfig::default());
    let mut out = [0.0f32; 128];
    reset_violation_count();
    for _ in 0..40 {
        audio.render(&mut out, 2);
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().any(|x| *x != 0.0));
}

#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

fn spec() -> MixSpec {
    let mut sine = TrackSpec::new("sine", Box::new(Sine::new(220.0, 0.3)));
    sine.inserts = vec![Box::new(Gain::new(0.8))];
    sine.sends = vec![SendSpec {
        bus: 0,
        level: 0.4,
        pre_fader: true,
    }];
    let mut synth = TrackSpec::new("synth", Box::new(SineSynth::new()));
    synth.sends = vec![SendSpec {
        bus: 0,
        level: 0.4,
        pre_fader: false,
    }];
    let mut bus = BusSpec::new("fx");
    bus.inserts = vec![Box::new(Delay::new(4800))];
    let mut keyed = TrackSpec::new("keyed", Box::new(Sine::new(330.0, 0.2)));
    keyed.inserts = vec![Box::new(Gain::new(0.9))];
    keyed.keys = vec![KeySpec {
        insert: 0,
        plugin: 9001,
        on: true,
        sources: vec![
            KeySourceSpec {
                id: 9101,
                from: KeyFrom::Track(0),
                pre: true,
                level: 0.6,
            },
            KeySourceSpec {
                id: 9102,
                from: KeyFrom::Bus(0),
                pre: false,
                level: 0.3,
            },
        ],
    }];
    MixSpec {
        tracks: vec![
            TrackSlot::New(sine),
            TrackSlot::New(synth),
            TrackSlot::New(keyed),
        ],
        buses: vec![bus],
        ..MixSpec::default()
    }
}

#[test]
fn render_commands_and_plan_swap_do_not_allocate() {
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(spec(), setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    for i in 0..200u32 {
        control
            .send(Command::TrackGain {
                track: 0,
                gain: (i % 10) as f32 / 10.0,
            })
            .ok()
            .unwrap();
        control
            .send(Command::Note {
                track: 1,
                kind: if i % 2 == 0 {
                    NoteKind::On {
                        pitch: 60 + (i % 12) as u8,
                        velocity: 0.8,
                    }
                } else {
                    NoteKind::Off {
                        pitch: 60 + (i % 12) as u8,
                    }
                },
            })
            .ok()
            .unwrap();
        if i % 50 == 25 {
            let mut s = spec();
            s.tracks[0] = TrackSlot::Keep(0);
            control.swap(s).unwrap();
        }
        control
            .send(Command::KeyOn {
                plugin: 9001,
                on: i % 20 < 10,
            })
            .ok()
            .unwrap();
        control
            .send(Command::KeyLevel {
                send: 9101,
                level: (i % 8) as f32 / 8.0,
            })
            .ok()
            .unwrap();
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().any(|s| *s != 0.0));
}

fn timeline(shift: u64) -> Timeline {
    let notes = (0..64u64)
        .flat_map(|i| {
            let pitch = 48 + (i % 24) as u8;
            [
                TimedNote {
                    frame: shift + i * 700,
                    kind: NoteKind::On {
                        pitch,
                        velocity: 0.7,
                    },
                },
                TimedNote {
                    frame: shift + i * 700 + 300,
                    kind: NoteKind::Off { pitch },
                },
            ]
        })
        .collect();
    let data = Arc::new(AudioData {
        left: vec![0.1; 20_000],
        right: vec![0.1; 20_000],
    });
    let region = Region {
        start: 1000,
        len: 15_000,
        offset: 100,
        gain: 0.5,
        data,
        shape: Default::default(),
    };
    Timeline::new(notes, vec![region])
}

#[test]
fn transport_loop_seek_and_timeline_swaps_do_not_allocate() {
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let mut s = spec();
    if let TrackSlot::New(t) = &mut s.tracks[1] {
        t.timeline = timeline(0);
    }
    let (mut audio, mut control) = engine::create(
        Plan::build(s, setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    control
        .send(Command::SetLoop(Some((2_000, 9_000))))
        .ok()
        .unwrap();
    control.send(Command::Play).ok().unwrap();
    reset_violation_count();
    for i in 0..300u64 {
        match i % 40 {
            10 => control.send(Command::Seek(i * 37)).ok().unwrap(),
            20 => control
                .send(Command::SetTimeline {
                    track: 1,
                    timeline: Box::new(timeline(i)),
                })
                .ok()
                .unwrap(),
            25 => control.send(Command::Stop).ok().unwrap(),
            26 => control.send(Command::Play).ok().unwrap(),
            30 => control
                .send(Command::BusMute {
                    bus: 0,
                    mute: i % 80 == 30,
                })
                .ok()
                .unwrap(),
            // The metronome on and off; the old one goes back through the garbage queue.
            35 => {
                let click = (i % 80 == 35)
                    .then(|| Box::new(Click::new(48_000.0, vec![(0, 0)], 3_000.0, 4, 0.5)));
                control.send(Command::SetClick(click)).ok().unwrap()
            }
            _ => {}
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert_eq!(audio.leaked_plans(), 0);
    assert!(audio.is_playing());
}

/// Every built-in with a processor (PLG-016): the instruments on tracks of their own, the
/// effects in a row on a track that always sounds, while notes play and every value moves.
#[test]
fn the_builtins_do_not_allocate_while_their_values_move() {
    use xirius_engine::stock;
    use xirius_params::{BUILTINS, Kind};
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let mut handles = Vec::new();
    let mut tracks = Vec::new();
    let mut effects = Vec::new();
    let mut compressor = None;
    for def in BUILTINS {
        let Some((p, h)) = stock::create(def.uid) else {
            continue;
        };
        handles.push(h);
        match def.kind {
            Kind::Instrument => tracks.push(TrackSlot::New(TrackSpec::new(def.name, p))),
            Kind::Effect => {
                if def.uid == "compressor" {
                    compressor = Some(effects.len());
                }
                effects.push(p)
            }
        }
    }
    assert!(!handles.is_empty());
    let mut fx = TrackSpec::new("fx", Box::new(Sine::new(220.0, 0.5)));
    fx.inserts = effects;
    // The Compressor takes the first instrument as its key (PLG-071), filtered, listened to
    // and switched between Int and Ext as its values move.
    fx.keys = vec![KeySpec {
        insert: compressor.unwrap(),
        plugin: 71,
        on: true,
        sources: vec![KeySourceSpec {
            id: 1,
            from: KeyFrom::Track(0),
            pre: false,
            level: 1.0,
        }],
    }];
    tracks.push(TrackSlot::New(fx));
    let n = tracks.len();
    let spec = MixSpec {
        tracks,
        ..MixSpec::default()
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(spec, setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    for i in 0..400u32 {
        if i % 5 == 0 {
            for h in &handles {
                for (k, p) in h.def().params.iter().enumerate() {
                    let v = f64::from((i / 5 + k as u32 * 3) % 11) / 10.0;
                    assert!(h.set(p.id, v));
                }
                h.set_tempo(80.0 + f64::from(i % 90));
                // Watched by a window most of the time, which reads what it shows (ENG-072).
                let probe = h.probe();
                probe.watch(i % 40 < 30);
                probe.take_peaks();
                // The EQ's analyser rings, every tap, read now and then (ENG-073).
                probe.set_tap(stock::Tap::ALL[(i / 5 % 4) as usize]);
                if i % 10 == 0 {
                    probe.take_samples(&mut Vec::new(), &mut Vec::new());
                }
            }
            let on = i % 15 != 10;
            control
                .send(Command::KeyOn { plugin: 71, on })
                .ok()
                .unwrap();
        }
        for track in 0..n {
            let pitch = 36 + ((i + track as u32 * 5) % 48) as u8;
            let kind = if i % 3 == 2 {
                NoteKind::Off { pitch }
            } else {
                NoteKind::On {
                    pitch,
                    velocity: 0.3 + (i % 7) as f32 / 10.0,
                }
            };
            control.send(Command::Note { track, kind }).ok().unwrap();
            // Bend, the sustain pedal going down and up, and the modulation wheel.
            let moves = [
                NoteKind::control(CTRL_PITCH_BEND, (i as i32 * 977) % 16_384 - 8_192),
                NoteKind::control(64, if i % 7 < 4 { 127 } else { 0 }),
                NoteKind::control(1, (i as i32 * 13) % 128),
            ];
            let kind = moves[(i as usize + track) % moves.len()];
            control.send(Command::Note { track, kind }).ok().unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().all(|s| s.is_finite()));
    assert!(out.iter().any(|s| *s != 0.0));
}

#[test]
fn the_check_would_catch_an_allocation() {
    reset_violation_count();
    let v = assert_no_alloc::assert_no_alloc(|| vec![0u8; 16]);
    assert_eq!(v.len(), 16);
    assert!(violation_count() > 0);
}

#[test]
fn recording_audio_and_midi_does_not_allocate() {
    use xirius_engine::record::{AudioLane, MockInput, MockMidi, RecordSpec, Recorder, Thru};
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(spec(), setup, None).unwrap(),
        EngineConfig::default(),
    );
    let tmp = tempfile::Builder::new()
        .prefix("xirius-noalloc-rec-")
        .tempdir()
        .unwrap();
    let dir = tmp.path().to_path_buf();
    let files = dir.clone();
    let mono = dir.clone();
    let (rec, capture) = Recorder::start(RecordSpec {
        sample_rate: 48_000,
        lanes: vec![
            AudioLane {
                channels: vec![0, 1],
                path: Box::new(move |k| files.join(format!("{k}.wav"))),
            },
            AudioLane {
                channels: vec![1],
                path: Box::new(move |k| mono.join(format!("{k}-mono.wav"))),
            },
        ],
        midi: true,
        latency: 300,
        midi_latency: 300,
        align: Box::new(|f| f.div_ceil(25) * 25),
        ring_seconds: 1.0,
        thru: vec![
            Thru {
                track: 1,
                port: None,
                transpose: 0,
                velocity: 0,
            },
            Thru {
                track: 0,
                port: Some(0),
                transpose: 0,
                velocity: 0,
            },
        ],
    })
    .unwrap();
    let events = (0..400u64)
        .map(|i| (i * 500, [if i % 2 == 0 { 0x90 } else { 0x80 }, 60, 90]))
        .collect();
    control
        .send(Command::SetInput(Some(Box::new(MockInput::loopback(
            300, 256,
        )))))
        .ok()
        .unwrap();
    control
        .send(Command::SetMidiInput(Some(Box::new(MockMidi::new(events)))))
        .ok()
        .unwrap();
    control
        .send(Command::SetLoop(Some((0, 30_000))))
        .ok()
        .unwrap();
    control.send(Command::Play).ok().unwrap();
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    control.send(Command::Record(Some(capture))).ok().unwrap();
    for i in 0..200u64 {
        if i == 150 {
            control.send(Command::Stop).ok().unwrap();
            control.send(Command::Record(None)).ok().unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(!audio.is_recording());
    let r = rec.finish(std::time::Duration::from_secs(5));
    assert!(r.detached && r.errors.is_empty(), "{:?}", r.errors);
    assert!(r.takes.len() > 1, "the loop made laps");
    assert!(r.takes.iter().any(|t| !t.midi.is_empty()));
}

/// The files a built-in reads move through the ring without allocating on the audio thread
/// (ENG-077): polling a new set, playing its slots and handing the old set back.
#[test]
fn stock_devices_taking_file_sets_do_not_allocate() {
    use xirius_engine::stock;
    use xirius_engine::stock::files::FileSlot;
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let (sampler, h_sampler) = stock::create("sampler").unwrap();
    let (kit, h_kit) = stock::create("drum-kit").unwrap();
    let mut s = spec();
    s.tracks.clear();
    let mut a = TrackSpec::new("smp", sampler);
    a.timeline = timeline(0);
    let mut b = TrackSpec::new("kit", kit);
    b.timeline = timeline(1_000_000);
    s.tracks = vec![TrackSlot::New(a), TrackSlot::New(b)];
    let (mut audio, mut control) = engine::create(
        Plan::build(s, setup, None).unwrap(),
        EngineConfig::default(),
    );
    // The sets handed over, made before the counted part: both channels filled, one slot
    // with a file each.
    let set = |hz: f64| {
        let n = 4_800;
        vec![Some(FileSlot::new(
            "tone_C3.wav",
            Arc::new(AudioData {
                left: (0..n)
                    .map(|i| (i as f64 * hz * std::f64::consts::TAU / 48_000.0).sin() as f32)
                    .collect(),
                right: (0..n)
                    .map(|i| (i as f64 * hz * std::f64::consts::TAU / 48_000.0).sin() as f32)
                    .collect(),
            }),
        ))]
    };
    let sets: Vec<Vec<Option<FileSlot>>> = (0..600).map(|i| set(220.0 + i as f64)).collect();
    let mut out = vec![0.0f32; 1000 * 2];
    let mut sounded = false;
    control.send(Command::Play).ok().unwrap();
    reset_violation_count();
    for (i, set) in sets.iter().enumerate() {
        if i % 7 == 0 {
            // Handing a set in is off the audio thread, so its allocation does not count.
            assert_no_alloc::permit_alloc(|| {
                h_sampler.set_files(set.clone());
                h_kit.set_files(set.clone());
            });
        }
        if i % 50 == 0 {
            // A pad's note for the kit (slot 0 answers 36).
            control
                .send(Command::Note {
                    track: 1,
                    kind: NoteKind::On {
                        pitch: 36,
                        velocity: 0.8,
                    },
                })
                .ok()
                .unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
        sounded |= out.iter().any(|s| *s != 0.0);
    }
    assert_eq!(violation_count(), 0);
    // The voices actually played the files while the sets were swapped.
    assert!(sounded);
}

/// The splitter's branches (ENG-074): branches of different latency, one nested, while their
/// values move, a branch mutes and comes back, and the plan is swapped with the track kept. A
/// plug-in in a branch hears a sidechain key (ENG-079).
#[test]
fn split_branches_and_their_values_do_not_allocate() {
    use xirius_engine::split::{BranchSpec, SplitProc};
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let split_spec = || {
        let inner = SplitProc::new(
            10,
            vec![
                BranchSpec::new(11, vec![(111, Box::new(Delay::new(300)))]),
                BranchSpec::new(12, vec![(121, Box::new(Gain::new(0.5)))]),
            ],
        );
        let split = SplitProc::new(
            1,
            vec![
                BranchSpec::new(2, vec![(201, Box::new(Delay::new(777)))]),
                BranchSpec::new(3, vec![(301, Box::new(Gain::new(0.7)))]),
                BranchSpec::new(4, vec![(10, Box::new(inner))]),
            ],
        );
        let mut t = TrackSpec::new("split", Box::new(Sine::new(220.0, 0.3)));
        t.inserts = vec![Box::new(Gain::new(0.9)), Box::new(split)];
        let mut bus = BusSpec::new("fx");
        bus.inserts = vec![Box::new(SplitProc::new(
            5,
            vec![
                BranchSpec::new(6, vec![(601, Box::new(Delay::new(64)))]),
                BranchSpec::new(7, vec![]),
            ],
        ))];
        t.sends = vec![SendSpec {
            bus: 0,
            level: 0.5,
            pre_fader: false,
        }];
        // The same on the audio thread itself, without a prefetch worker.
        let mut home = TrackSpec::new("home", Box::new(Sine::new(330.0, 0.3)));
        home.inserts = vec![Box::new(SplitProc::new(
            8,
            vec![
                BranchSpec::new(9, vec![(901, Box::new(Delay::new(500)))]),
                BranchSpec::new(13, vec![]),
            ],
        ))];
        home.prefetch = false;
        // A plug-in in a branch hears a key (ENG-079).
        home.keys = vec![KeySpec {
            insert: 0,
            plugin: 901,
            on: true,
            sources: vec![KeySourceSpec {
                id: 1,
                from: KeyFrom::Track(0),
                pre: false,
                level: 0.5,
            }],
        }];
        MixSpec {
            tracks: vec![TrackSlot::New(t), TrackSlot::New(home)],
            buses: vec![bus],
            ..MixSpec::default()
        }
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(split_spec(), setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    for i in 0..200u32 {
        for node in [2, 4, 6, 9, 11] {
            control
                .send(Command::BranchGain {
                    node,
                    gain: (i % 10) as f32 / 10.0,
                    pan: (i % 5) as f32 / 2.0 - 1.0,
                    mute: (i + node as u32) % 7 < 3,
                })
                .ok()
                .unwrap();
        }
        if i % 50 == 25 {
            let mut s = split_spec();
            s.tracks[0] = TrackSlot::Keep(0);
            control.swap(s).unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().any(|s| *s != 0.0));
}

/// A splitter has no upper limit of branches (MIX-045, approved 2026-11-06): 64 of them, each
/// with its own insert, while every value moves, half mute and come back, and the plan is
/// swapped with the track kept.
#[test]
fn sixty_four_branches_and_their_values_do_not_allocate() {
    use xirius_engine::split::{BranchSpec, SplitProc};
    const N: u64 = 64;
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let wide = || {
        let branches = (0..N)
            .map(|i| {
                let fx: Box<dyn xirius_engine::Processor> = if i % 2 == 0 {
                    Box::new(Gain::new(0.5))
                } else {
                    Box::new(Delay::new(32 * (i as usize + 1)))
                };
                BranchSpec::new(100 + i, vec![(1000 + i, fx)])
            })
            .collect();
        let mut t = TrackSpec::new("wide", Box::new(Sine::new(220.0, 0.3)));
        t.inserts = vec![Box::new(SplitProc::new(1, branches))];
        let mut home = TrackSpec::new("home", Box::new(Sine::new(330.0, 0.3)));
        home.inserts = vec![Box::new(SplitProc::new(
            2,
            (0..N)
                .map(|i| BranchSpec::new(200 + i, Vec::new()))
                .collect(),
        ))];
        home.prefetch = false;
        MixSpec {
            tracks: vec![TrackSlot::New(t), TrackSlot::New(home)],
            ..MixSpec::default()
        }
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(wide(), setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    for i in 0..100u32 {
        for node in (100..100 + N)
            .chain(200..200 + N)
            .filter(|n| (*n + u64::from(i)) % 4 == 0)
        {
            control
                .send(Command::BranchGain {
                    node,
                    gain: (i % 10) as f32 / 10.0,
                    pan: (i % 5) as f32 / 2.0 - 1.0,
                    // every other value sent mutes, the rest come back
                    mute: (u64::from(i) + node) % 8 == 0,
                })
                .ok()
                .unwrap();
        }
        if i % 40 == 20 {
            let mut s = wide();
            s.tracks[0] = TrackSlot::Keep(0);
            control.swap(s).unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().any(|s| *s != 0.0));
}

/// Adding and taking away branches as the song plays (MIX-045 review L3): the plan of a
/// track whose splitter grows from 64 to 65, falls to 63 and comes back to 64 (the undo) is
/// built on the control side and swapped in, with a splitter nested in a branch, while the
/// values of the other track's 64 keep moving. The audio thread neither allocates nor
/// leaks a plan.
#[test]
fn branches_added_and_taken_away_as_it_plays_do_not_allocate() {
    use xirius_engine::split::{BranchSpec, SplitProc};
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let split = |node: u64, n: u64| -> Box<dyn xirius_engine::Processor> {
        let branches = (0..n)
            .map(|i| {
                let fx: Box<dyn xirius_engine::Processor> = match i % 3 {
                    0 => Box::new(Gain::new(0.5)),
                    1 => Box::new(Delay::new(32 * (i as usize + 1))),
                    // a splitter in a branch, its own branches holding an insert or none
                    _ => Box::new(SplitProc::new(
                        node * 1_000_000 + 500_000 + i,
                        vec![
                            BranchSpec::new(
                                node * 10_000_000 + i * 10,
                                vec![(node * 10_000_000 + i * 10 + 1, Box::new(Gain::new(0.7)))],
                            ),
                            BranchSpec::new(node * 10_000_000 + i * 10 + 2, Vec::new()),
                        ],
                    )),
                };
                BranchSpec::new(node * 1000 + i, vec![(node * 1_000_000 + i, fx)])
            })
            .collect();
        Box::new(SplitProc::new(node, branches))
    };
    let spec = |n: u64, keep_home: bool| {
        let mut t = TrackSpec::new("wide", Box::new(Sine::new(220.0, 0.3)));
        t.inserts = vec![split(1, n)];
        let home = if keep_home {
            TrackSlot::Keep(1)
        } else {
            let mut home = TrackSpec::new("home", Box::new(Sine::new(330.0, 0.3)));
            home.inserts = vec![split(2, 64)];
            home.prefetch = false;
            TrackSlot::New(home)
        };
        MixSpec {
            tracks: vec![TrackSlot::New(t), home],
            ..MixSpec::default()
        }
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(spec(64, false), setup, None).unwrap(),
        EngineConfig::default(),
    );
    control.send(Command::Play).ok().unwrap();
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    let mut swaps = 0;
    for i in 0..240u32 {
        for node in (2000..2000 + 64).filter(|n| (*n + u64::from(i)) % 4 == 0) {
            control
                .send(Command::BranchGain {
                    node,
                    gain: (i % 10) as f32 / 10.0,
                    pan: (i % 5) as f32 / 2.0 - 1.0,
                    mute: (u64::from(i) + node) % 8 == 0,
                })
                .ok()
                .unwrap();
        }
        // 64 → 65 (added) → 63 (two taken away) → 64 (undone), and once more
        if i % 30 == 15 {
            let n = [65, 63, 64, 65, 63, 64, 65, 64][(i / 30) as usize];
            control.swap(spec(n, true)).unwrap();
            swaps += 1;
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(swaps, 8);
    assert_eq!(violation_count(), 0);
    assert_eq!(audio.leaked_plans(), 0);
    assert!(audio.is_playing());
    assert!(out.iter().any(|s| *s != 0.0));
}

/// The browser's audition (BRW-020): one file after another on the kept plan, each played to
/// the end it stops at by itself, cut short by the next, or stopped.
#[test]
fn the_audition_cueing_files_and_ending_them_does_not_allocate() {
    use xirius_engine::audition;
    let setup = ProcessSetup {
        sample_rate: f64::from(audition::RATE),
        max_block: audition::MAX_BLOCK,
        mode: RenderMode::Realtime,
    };
    let (mut audio, mut control) =
        engine::create(audition::plan(setup).unwrap(), EngineConfig::default());
    let file = |n: usize, v: f32| {
        Arc::new(AudioData {
            left: vec![v; n],
            right: vec![-v; n],
        })
    };
    let mut out = vec![0.0f32; 1000 * 2];
    let mut ended = 0;
    reset_violation_count();
    for i in 0..300u32 {
        match i % 30 {
            0 => assert!(audition::cue(&mut control, file(2_500, 0.3), u64::from(i))),
            12 => assert!(audition::cue(&mut control, file(40_000, 0.2), u64::from(i))),
            20 => assert!(audition::halt(&mut control)),
            _ => {}
        }
        audio.render(&mut out, 2);
        control.poll(|ev| {
            if let xirius_engine::EngineEvent::Transport { playing: false, .. } = ev {
                ended += 1;
            }
        });
    }
    assert_eq!(violation_count(), 0);
    assert_eq!(audio.leaked_plans(), 0);
    assert!(ended > 0, "the short file stopped by itself");
    assert!(!audio.is_playing());
}

#[test]
fn preview_bus_switch_stop_and_underrun_do_not_allocate() {
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let (mut audio, control) = engine::create(
        xirius_engine::audition::plan(setup).unwrap(),
        EngineConfig::default(),
    );
    let port = control.audition();
    let mut out = [0.0; 512];
    let samples = [0.25; 8192];
    reset_violation_count();
    for serial in 1..20 {
        port.start(serial);
        port.feed(serial, &samples, &samples);
        audio.render(&mut out, 2);
        assert!(
            out.iter().any(|x| *x > 0.0),
            "stopped transport still previews"
        );
        port.stop();
        audio.render(&mut out, 2);
        assert!(out.iter().all(|x| *x == 0.0), "queued old sound is stopped");
        audio.render(&mut out, 2);
    }
    assert_eq!(violation_count(), 0);
}

/// A multi-instrument (ENG-075): notes routed to layers by range, note-offs to the layers that
/// took them, the layers' values changed and a kept plan swapped in.
#[test]
fn a_multi_instrument_routing_notes_and_its_layer_values_does_not_allocate() {
    use xirius_engine::multi::{LayerSpec, MultiProc};
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 256,
        mode: RenderMode::Realtime,
    };
    let spec = || {
        let mut low = LayerSpec::new(2, Box::new(SineSynth::new()), Vec::new());
        low.keys = (0, 59);
        let mut high = LayerSpec::new(
            3,
            Box::new(SineSynth::new()),
            vec![(31, Box::new(Delay::new(300)))],
        );
        high.keys = (60, 127);
        high.transpose = 12;
        let mut soft = LayerSpec::new(4, Box::new(SineSynth::new()), Vec::new());
        soft.velocity = (1, 63);
        let mut t = TrackSpec::new("multi", Box::new(MultiProc::new(1, vec![low, high, soft])));
        t.prefetch = false;
        MixSpec {
            tracks: vec![TrackSlot::New(t)],
            ..MixSpec::default()
        }
    };
    let (mut audio, mut control) = engine::create(
        Plan::build(spec(), setup, None).unwrap(),
        EngineConfig::default(),
    );
    let mut out = vec![0.0f32; 1000 * 2];
    reset_violation_count();
    for i in 0..200u32 {
        let pitch = 40 + (i % 40) as u8;
        control
            .send(Command::Note {
                track: 0,
                kind: NoteKind::On {
                    pitch,
                    velocity: (i % 127) as f32 / 127.0,
                },
            })
            .ok()
            .unwrap();
        if i >= 3 {
            control
                .send(Command::Note {
                    track: 0,
                    kind: NoteKind::Off {
                        pitch: 40 + ((i - 3) % 40) as u8,
                    },
                })
                .ok()
                .unwrap();
        }
        for node in [2, 3, 4] {
            control
                .send(Command::BranchGain {
                    node,
                    gain: (i % 10) as f32 / 10.0,
                    pan: (i % 5) as f32 / 2.0 - 1.0,
                    mute: (i + node as u32) % 7 < 3,
                })
                .ok()
                .unwrap();
        }
        if i % 50 == 25 {
            let mut s = spec();
            s.tracks[0] = TrackSlot::Keep(0);
            control.swap(s).unwrap();
        }
        audio.render(&mut out, 2);
        control.poll(|_| {});
    }
    assert_eq!(violation_count(), 0);
    assert!(out.iter().any(|s| *s != 0.0));
}

#[test]
fn heard_one_frame_loops_and_overflow_do_not_allocate() {
    let setup = ProcessSetup {
        sample_rate: 48_000.0,
        max_block: 64,
        mode: RenderMode::Realtime,
    };
    let (mut audio, mut control) = engine::create(
        xirius_engine::audition::plan(setup).unwrap(),
        EngineConfig::default(),
    );
    let tap = audio.set_heard_tap(64, 64);
    control.send(Command::SetLoop(Some((0, 1)))).ok().unwrap();
    control.send(Command::Play).ok().unwrap();
    reset_violation_count();
    audio.render(&mut [0.0; 256], 2);
    assert_eq!(violation_count(), 0);
    assert_eq!(tap.dropped_frames(), 64);
}
