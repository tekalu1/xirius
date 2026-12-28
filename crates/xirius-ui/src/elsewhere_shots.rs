//! `--script elsewhere`: a song open on another PC (PRJ-036): the question before it is taken
//! over, as it says that the other PC cannot close it now, for a song of another PC that is open
//! here, and with long names; the notice once it opened from what had come, and the one on the
//! start screen of the PC that let it go. The other PC is a session of its own on this one, with
//! the song's folder shared. Run once dark and once with `--light`. Silent; no OS input.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use xirius_core::Session;
use xirius_core::session::RunOptions;
use xirius_core::session::holder::{Pc, PcId};
use xirius_session::commands::shared_registry;

use crate::elsewhere::{ElsewhereAsk, RECORDING, THIS_PC};
use crate::opening::Request;
use crate::shot::{Act, Play, Shot, run_for};
use crate::studio::{FileRequest, Geometry, Studio};
use crate::unsaved::Pending;

const fn stage(n: u8) -> Act {
    Act::Stage(Play::Laid(play), n)
}

pub const SHOTS: &[Shot] = &[
    Shot {
        name: "els01-ask",
        acts: &[Act::Reset, stage(0)],
    },
    Shot {
        name: "els02-recording",
        acts: &[Act::Reset, stage(1)],
    },
    Shot {
        name: "els03-this-pc",
        acts: &[Act::Reset, stage(2)],
    },
    Shot {
        name: "els04-long-names",
        acts: &[Act::Reset, stage(3)],
    },
    Shot {
        name: "els05-opened",
        acts: &[Act::Reset, stage(4)],
    },
    Shot {
        name: "els06-let-go",
        acts: &[stage(5)],
    },
];

const SONG: &str = "夜の散歩";
const STUDIO: &str = "スタジオの PC";
const LAPTOP: &str = "ノート PC";
const LONG_SONG: &str = "夜明け前のうた（仮）をギターとピアノで録り直したバージョン その3 最終";
const LONG_PC: &str = "2 階の奥の部屋でミックスに使っている大きいほうのデスクトップ PC";

thread_local! {
    /// The song's folder of the shot before.
    static FOLDER: RefCell<PathBuf> = const { RefCell::new(PathBuf::new()) };
}

fn pc(n: u32, name: &str) -> Arc<Pc> {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).expect("twelve digits");
    Arc::new(Pc::new(id, name))
}

fn play(s: &mut Studio, g: &Geometry, n: u8) {
    s.transport.mode = xirius_session::output::OutputMode::Silent { paced: true };
    s.resized(g);
    match n {
        0 => drop(asked(s, STUDIO)),
        1 => reworded(s, |ask| ask.refused = Some(RECORDING.into())),
        2 => reworded(s, |ask| ask.pc = THIS_PC.into()),
        3 => reworded(s, |ask| {
            ask.name = LONG_SONG.into();
            ask.pc = LONG_PC.into();
        }),
        4 => {
            let there = asked(s, STUDIO);
            s.answer_unsaved(true);
            run_for(s, 30.0, |s| {
                s.opening.is_none() && s.toast.is_some() && !s.input_blocked()
            });
            assert!(s.toast.as_ref().is_some_and(|t| t.alert), "{:?}", s.error);
            assert!(
                s.song.session().unsaved(),
                "it goes on from what was not saved"
            );
            drop(there);
        }
        _ => {
            // Another PC takes the song open here.
            let dir = FOLDER.with_borrow(PathBuf::clone);
            let opening = s.song.session().opening().map(str::to_string);
            let there =
                Session::open_as(&dir, shared_registry(), pc(3, LAPTOP), opening.as_deref())
                    .expect("taken over");
            // The marks are looked at while the window idles.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while (s.home.is_none() || s.opening.is_some()) && std::time::Instant::now() < end {
                s.idle();
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            assert!(s.home.is_some() && s.toast.is_some(), "{:?}", s.error);
            drop(there);
        }
    }
}

/// A song saved on the PC `name`, edited there since and still open, asked for here: the
/// question is up. The session is the other PC's.
fn asked(s: &mut Studio, name: &str) -> Session {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let root =
        crate::shot::script_dir(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join(format!(
                "elsewhere-ui-{}-{n}",
                crate::shot::fixture_run_id()
            ));
    let dir = root.join(SONG);
    let mut there =
        Session::with_registry((*s.project()).clone(), shared_registry()).on_pc(pc(2, name));
    there.amend(|p| p.name = SONG.into()).expect("named");
    there.save_as(&dir).expect("saved");
    // The audio the sample's clips play.
    let silence = vec![0.0; 48_000];
    for name in ["vocal_take1.wav", "guitar_di.wav"] {
        let file = dir.join(name);
        xirius_session::export::write_wav(&file, &silence, &silence, 48_000, 16).expect("written");
    }
    there
        .run(
            "track.add.audio",
            serde_json::json!({ "name": "Harmony" })
                .as_object()
                .expect("a map"),
            &RunOptions::default(),
        )
        .expect("edited");
    there.flush_writes();
    FOLDER.set(dir.clone());
    assert!(s.request_open(Request::File(FileRequest::Open, dir)));
    run_for(s, 30.0, |s| s.unsaved.is_some());
    assert!(s.elsewhere_question().is_some(), "{:?}", s.error);
    there
}

/// The question [`asked`], with other words.
fn reworded(s: &mut Studio, words: impl FnOnce(&mut ElsewhereAsk)) {
    drop(asked(s, STUDIO));
    let Some(Pending::Elsewhere(mut ask)) = s.unsaved.take().map(|q| q.pending) else {
        panic!("the question is up");
    };
    words(&mut ask);
    s.ask_unsaved(Pending::Elsewhere(ask));
}
