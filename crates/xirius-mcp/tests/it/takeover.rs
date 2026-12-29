//! PRJ-036: the MCP server holds its song open across commands, and another PC may take the song
//! meanwhile. The server finds that out between two commands: it keeps what was not saved as a
//! draft of its own, writes none of the files the PCs share, and says where the song is. One
//! folder stands for the two a service keeps the same.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use xirius_core::command::{Args, CommandDef, Handler, Output, Risk};
use xirius_core::session::holder::{Pc, PcId};
use xirius_core::session::{AiPermission, Confirm, RunOptions, RunResult};
use xirius_core::store::{Store, VersionKind};
use xirius_core::{CmdResult, ExtContext, Extension, Project, Registry, Session};
use xirius_mcp::gateway::lock;
use xirius_mcp::{Gateway, Host, Scope};

/// The files of a song's folder every PC writes, when it has the song.
const SHARED: [&str; 4] = [
    "project.json",
    "manifest.toml",
    "view.json",
    "cli-selection.json",
];

fn pc(n: u32) -> Arc<Pc> {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).unwrap();
    Arc::new(Pc::new(id, format!("PC-{n}")))
}

fn add(s: &mut Session, name: &str) {
    s.run_value(
        "track.add.audio",
        json!({ "name": name }),
        &RunOptions::human(),
    )
    .unwrap();
}

/// A saved song, closed.
fn saved(dir: &Path) {
    let mut s = Session::create(dir, Project::new("Night Walk")).unwrap();
    add(&mut s, "saved");
    s.save().unwrap();
}

fn server_of(session: Session) -> (Arc<Mutex<Session>>, Gateway) {
    let song = Arc::new(Mutex::new(session));
    let mut s = lock(&song);
    s.set_ai_permission(AiPermission::Save).unwrap();
    s.set_confirm(Confirm {
        destructive: false,
        save: false,
    });
    drop(s);
    let gw = Gateway::new(song.clone(), "claude", Scope::Edit);
    (song, gw)
}

fn call(gw: &Gateway, tool: &str, args: Value) -> (Value, bool) {
    gw.call(tool, args.as_object().unwrap()).unwrap()
}

fn ok(gw: &Gateway, tool: &str, args: Value) -> Value {
    let (v, error) = call(gw, tool, args);
    assert!(!error, "{tool}: {v}");
    v
}

/// The song opened on the other PC, taking it from `song`.
fn take(dir: &Path, song: &Session) -> Session {
    let opening = song.opening().expect("a mark").to_string();
    Session::open_as(
        dir,
        Arc::new(Registry::standard()),
        pc(2),
        Some(opening.as_str()),
    )
    .unwrap()
}

fn shared(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    SHARED
        .iter()
        .map(|f| (PathBuf::from(f), std::fs::read(dir.join(f)).ok()))
        .collect()
}

fn names(p: &Project) -> Vec<String> {
    let mut n: Vec<String> = p
        .tracks
        .values()
        .map(|t| t.name.clone())
        .filter(|n| n != "Master")
        .collect();
    n.sort();
    n
}

/// The drafts kept in the folder, each as its tracks.
fn drafts(dir: &Path) -> Vec<Vec<String>> {
    let store = Store::new(dir);
    store
        .list_versions()
        .unwrap()
        .iter()
        .filter(|v| v.kind == VersionKind::Auto)
        .map(|v| names(&store.read_version(&v.id).unwrap()))
        .collect()
}

fn told(v: &Value) -> String {
    let text = v.to_string();
    assert!(text.contains("PC-2 で開いたままです"), "{text}");
    assert!(text.contains("画面で開くと引き継げます"), "{text}");
    text
}

#[test]
fn a_song_taken_between_two_commands_is_let_go_with_a_draft_and_the_next_one_is_told() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    saved(&dir);
    let (song, gw) = server_of(Session::open(&dir).unwrap());
    ok(&gw, "track_add_audio", json!({"name": "by the AI"}));

    let mut other = take(&dir, &lock(&song));
    add(&mut other, "on the other PC");
    other.save().unwrap();
    let before = shared(&dir);

    // An edit, a read and a save: each is told, and none is done.
    for (tool, args) in [
        ("track_add_audio", json!({"name": "too late"})),
        ("track_list", json!({})),
        ("project_save", json!({})),
    ] {
        let (v, error) = call(&gw, tool, args);
        assert!(error, "{tool}: {v}");
        told(&v);
    }
    assert!(lock(&song).has_left());
    assert_eq!(shared(&dir), before, "the other PC's to write");
    assert!(
        drafts(&dir).contains(&vec!["by the AI".into(), "saved".into()]),
        "{:?}",
        drafts(&dir)
    );
    // The other PC goes on.
    add(&mut other, "after");
    other.save().unwrap();
    assert_eq!(
        names(&Store::new(&dir).read_project().unwrap()),
        ["after", "by the AI", "on the other PC", "saved"]
    );
}

#[test]
fn a_song_another_pc_has_open_is_not_opened_for_an_ai() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    saved(&dir);
    let _other = Session::open_as(&dir, Arc::new(Registry::standard()), pc(2), None).unwrap();
    let e = Session::open(&dir).err().expect("not opened");
    told(&json!(e.message));
}

/// Runs `test.slow`, in the middle of which another PC takes the song, and `test.work`, after
/// which it is at work until [`Extension::at_work`] is told otherwise.
struct Meanwhile {
    took: Arc<Mutex<Option<Session>>>,
    opening: Arc<Mutex<String>>,
    working: Arc<std::sync::atomic::AtomicBool>,
}

impl Extension for Meanwhile {
    fn answers(&self, name: &str) -> bool {
        name == "test.slow"
    }

    fn at_work(&self) -> bool {
        self.working.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn run(&mut self, cx: &ExtContext<'_>, _: &CommandDef, _: &Args, _: bool) -> CmdResult<Output> {
        *self.took.lock().unwrap() = Some(Session::open_as(
            cx.dir.unwrap(),
            Arc::new(Registry::standard()),
            pc(2),
            Some(&self.opening.lock().unwrap()),
        )?);
        Ok(Output::msg("done"))
    }

    fn take_edits(&mut self) -> Vec<(String, Map<String, Value>)> {
        let args = json!({ "name": "made by the slow command" });
        vec![("track.add.audio".into(), args.as_object().unwrap().clone())]
    }
}

struct Slow {
    song: Arc<Mutex<Session>>,
    took: Arc<Mutex<Option<Session>>>,
    working: Arc<std::sync::atomic::AtomicBool>,
}

fn slow(dir: &Path) -> Slow {
    let mut defs = xirius_core::commands::all();
    defs.push(CommandDef {
        name: "test.slow",
        summary: "slow",
        args: Vec::new(),
        history: false,
        risk: Risk::Write,
        handler: Handler::Session,
        screen_only: false,
    });
    let registry = Arc::new(Registry::from_defs(defs));
    let mut s = Session::open_with(dir, registry).unwrap();
    let took = Arc::new(Mutex::new(None));
    let working = Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.add_extension(Box::new(Meanwhile {
        took: took.clone(),
        opening: Arc::new(Mutex::new(s.opening().unwrap().to_string())),
        working: working.clone(),
    }));
    Slow {
        song: Arc::new(Mutex::new(s)),
        took,
        working,
    }
}

fn run(song: &Mutex<Session>, command: &str, args: Value) -> CmdResult<RunResult> {
    Host::run(
        song,
        command,
        args.as_object().unwrap(),
        &RunOptions::human(),
        true,
    )
}

#[test]
fn a_song_taken_in_the_middle_of_a_command_is_let_go_after_it_with_what_it_did() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    saved(&dir);
    let t = slow(&dir);
    let r = run(&t.song, "test.slow", json!({})).expect("it ends as it would");
    assert!(r.message.starts_with("done"), "{}", r.message);
    assert!(!lock(&t.song).has_left(), "not in the middle of a command");
    let before = shared(&dir);

    let e = run(&t.song, "track.list", json!({})).expect_err("told");
    told(&json!(e.message));
    assert_eq!(shared(&dir), before);
    assert!(
        drafts(&dir).contains(&vec!["made by the slow command".into(), "saved".into()]),
        "{:?}",
        drafts(&dir)
    );
    drop(t.took.lock().unwrap().take());
}

/// What the other PC saves meanwhile is not taken in: the song here would then be the other
/// PC's with this one's take on top, and what stops the recording would be refused.
#[test]
fn a_song_that_stays_for_a_recording_takes_nothing_from_the_pc_that_took_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    saved(&dir);
    let t = slow(&dir);
    t.working.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut other = take(&dir, &lock(&t.song));
    add(&mut other, "on the other PC");
    other.save().unwrap();
    let r = run(&t.song, "track.list", json!({})).expect("answered");
    assert!(r.events.is_empty(), "{:?}", r.events);
    assert_eq!(names(lock(&t.song).project()), ["saved"]);
}

/// A recording or an export goes on to its end: only edits are refused till then.
#[test]
fn a_song_taken_while_it_records_is_let_go_once_that_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("song");
    saved(&dir);
    let t = slow(&dir);
    add(&mut lock(&t.song), "not saved");
    t.working.store(true, std::sync::atomic::Ordering::SeqCst);
    run(&t.song, "test.slow", json!({})).unwrap();
    let before = shared(&dir);

    run(&t.song, "track.list", json!({})).expect("a read is answered");
    let e =
        run(&t.song, "track.add.audio", json!({ "name": "too late" })).expect_err("an edit is not");
    told(&json!(e.message));
    let e = run(&t.song, "project.save", json!({})).expect_err("nor a save");
    told(&json!(e.message));
    // The timer does not close it either.
    lock(&t.song).step_aside().unwrap();
    assert!(!lock(&t.song).has_left());

    t.working.store(false, std::sync::atomic::Ordering::SeqCst);
    let e = run(&t.song, "track.list", json!({})).expect_err("let go");
    told(&json!(e.message));
    assert!(lock(&t.song).has_left());
    assert_eq!(shared(&dir), before);
    let want: Vec<String> = ["made by the slow command", "not saved", "saved"]
        .map(String::from)
        .to_vec();
    assert!(drafts(&dir).contains(&want), "{:?}", drafts(&dir));
}
