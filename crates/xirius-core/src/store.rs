//! The song on disk: a folder you can read and diff.
//!
//! ```text
//! Song.xirius/
//!   manifest.toml        format version, name, AI permission, which history step was saved
//!   project.json         the song (pretty-printed): tracks, clips, notes, tempo ...
//!   history/index.json   the steps (who, what, when; a long argument as its length) and the cursor
//!   history/<n>.json     the song after step n (compact; long strings point to history/blobs/)
//!   history/blobs/<sha>  long strings (>= 4 KB, such as plugin states) stored once by SHA-256
//!   history/lanes/<k>/   the history of another process that has the song open at the same time
//!                        (index.json, <n>.json, lane.json, session.lock), sharing history/blobs/
//!   history/lanes/<k>.lock  held (an OS file lock) while a process uses history lane k
//!   versions/index.json  named versions and automatic save points
//!   versions/<id>.json   the song at that version
//!   backups/project-<ms>.json  project.json as it was before the AI wrote over it (the last 20)
//!   pc-<id>/open.json    a PC's mark: whether it has the song open, and since which turn
//!   pc-<id>/             the history/, versions/ and session.lock of a PC that came after the
//!                        first (the same inside), and received.json, the song another PC handed
//!                        to it over the network
//! ```
//!
//! Every file is written to a temporary name, flushed, then renamed over the
//! target, so a crash leaves either the old file or the new one, never half
//! of each. A state file is written before the index that mentions it, so an
//! interrupted step costs at most that one step. The blobs a state points to are
//! written before the state. A state whose blob is missing or does not match its
//! hash cannot be read: undoing to it fails with an error, and opening a song whose
//! last state is such falls back to `project.json` (the saved song never points to
//! blobs). The states an undone or dropped step left, and the blobs no kept state
//! points to, are removed by the next save ([`Store::prune_blobs`]).
//!
//! Two processes with the song open (the screen and the `xirius` program, PRJ-023) each keep
//! their own history: the first in `history/`, the others in `history/lanes/<k>/`. A process
//! removes only the state files of its own lane, and a blob only when no state file of any lane
//! points to it. Writing a state holds `history/lanes/blobs.lock` shared, and the blob pruning
//! holds it alone, so a blob written for a state that is not yet on disk is never removed.
//!
//! On two PCs that a service keeps the folder the same on (PRJ-036), each PC writes its history
//! and versions in a [`Place`] of its own and only reads the others'. `project.json`,
//! `manifest.toml` and `view.json` are shared: a store that belongs to an open song writes them
//! only while its PC still has the song ([`crate::session::holder`]).
//!
//! The AI writes over `project.json` only through [`Store::overwrite_project`] (AI-018): the file
//! has to still be the one the session knows by its SHA-256, a copy goes to `backups/` and is
//! read back first, and the new file is read back after.

use crate::session::opening::io::{self as fs, File};
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{CmdError, CmdResult, ErrorCode};
use crate::model::Project;
use crate::session::holder::{self, Held, PcId};
use crate::session::{AiPermission, RELOAD, Step, is_zero};

pub const FORMAT: &str = "xirius-project";
pub const FORMAT_VERSION: u32 = 3;
/// Format version for `history/<n>.json` with content-addressed `history/blobs/<sha256>` (PRJ-021).
pub const HISTORY_FORMAT_VERSION: u32 = 4;
/// Strings at least this long in `history/<n>.json` are stored in `history/blobs/<sha256>`.
pub const BLOB_MIN_BYTES: usize = 4096;
/// What [`Store::read_state_unresolved`] leaves in place of a blob's text: no path or name can
/// be it.
pub const UNREAD_BLOB: &str = "\0$blob";

thread_local! {
    static FILES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many files the stores have read on this thread: what a step opens, counted (the tests
/// of REC-026, where every file opened may take seconds on a slow drive).
pub fn files_read() -> u64 {
    FILES_READ.with(|n| n.get())
}

fn count_read() {
    FILES_READ.with(|n| n.set(n.get() + 1));
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Writes `bytes` to `path` so that `path` is never left half-written.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> CmdResult<()> {
    write_whole(path, bytes, |folder| fs::create_dir_all(folder))
}

/// [`atomic_write`] of a file of the song in `dir` ([`make_inside`]).
pub(crate) fn write_inside(dir: &Path, path: &Path, bytes: &[u8]) -> CmdResult<()> {
    write_whole(path, bytes, |folder| make_inside(dir, folder))
}

/// Makes `folder` in the song's folder `dir`, with those between the two. `dir` itself only a new
/// save makes: thrown away or moved while the song is open, it would come back with no song in it.
pub(crate) fn make_inside(dir: &Path, folder: &Path) -> std::io::Result<()> {
    if folder == dir {
        return Ok(());
    }
    let make = || match fs::create_dir(folder) {
        Err(_) if folder.is_dir() => Ok(()),
        done => done,
    };
    match make() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match folder.parent() {
            Some(up) if up != dir && up.starts_with(dir) => {
                make_inside(dir, up)?;
                make()
            }
            _ => Err(e),
        },
        done => done,
    }
}

fn write_whole(
    path: &Path,
    bytes: &[u8],
    make: impl FnOnce(&Path) -> std::io::Result<()>,
) -> CmdResult<()> {
    crate::session::opening::before("write", path)?;
    crate::session::saving::check()?;
    if let Some(parent) = path.parent() {
        make(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = (|| -> std::io::Result<()> {
        crate::session::opening::before("create", &tmp)?;
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(CmdError::from)
}

/// The SHA-256 of `bytes`, in lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Copies of `project.json` the AI's saves keep in `backups/` (AI-018).
pub const BACKUP_KEEP: usize = 20;

/// What a write over `project.json` kept aside and what it wrote (AI-018).
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Overwrite {
    /// The copy of the old `project.json`, relative to the song folder.
    pub backup: String,
    /// SHA-256 of `project.json` before the write.
    pub before: String,
    /// SHA-256 of `project.json` after the write.
    pub after: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub name: String,
    pub saved_at_ms: u64,
    /// The history step (absolute number) `project.json` was written at.
    pub saved_step: u64,
    pub ai_permission: AiPermission,
    pub next_version: u64,
}

#[derive(Serialize, Deserialize)]
struct ProjectFile {
    format_version: u32,
    project: Project,
}

#[derive(Serialize, Deserialize)]
struct RawProjectFile {
    format_version: u32,
    /// Of a state of the history: [`HistoryIndex::id`].
    #[serde(default, skip_serializing_if = "is_zero")]
    id: u64,
    project: Value,
}

fn project_bytes(p: &Project, pretty: bool) -> CmdResult<Vec<u8>> {
    let f = ProjectFile {
        format_version: FORMAT_VERSION,
        project: p.clone(),
    };
    if pretty {
        serde_json::to_vec_pretty(&f)
    } else {
        serde_json::to_vec(&f)
    }
    .map_err(|e| CmdError::io(e.to_string()))
}

pub(crate) fn extract_blobs(v: &mut Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) if s.len() >= BLOB_MIN_BYTES => {
            let hash = sha256_hex(s.as_bytes());
            let text = std::mem::take(s);
            out.push((hash.clone(), text));
            *v = json!({ "$blob": hash });
        }
        Value::Array(a) => {
            for item in a {
                extract_blobs(item, out);
            }
        }
        Value::Object(o) => {
            for val in o.values_mut() {
                extract_blobs(val, out);
            }
        }
        _ => {}
    }
}

fn collect_blob_refs(v: &Value, used: &mut HashSet<String>) {
    match v {
        Value::Object(o) => {
            if let Some(hash) = blob_ref(o) {
                used.insert(hash.to_string());
                return;
            }
            for val in o.values() {
                collect_blob_refs(val, used);
            }
        }
        Value::Array(a) => {
            for item in a {
                collect_blob_refs(item, used);
            }
        }
        _ => {}
    }
}

/// The tag of a version at the top of the folder, seen from a PC whose place is another.
const SONG_TAG: &str = "song";

/// A version's ID: `v` and a number for one of this place, and `-` with the first digits of the
/// PC's id (or [`SONG_TAG`]) after it for one of another. So it can only name a file in a
/// `versions/` of the song.
pub(crate) fn split_version_id(id: &str) -> Option<(u64, Option<&str>)> {
    let rest = id.strip_prefix('v')?;
    let (number, tag) = match rest.split_once('-') {
        Some((n, t)) => (n, Some(t)),
        None => (rest, None),
    };
    let digits = !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit());
    let tagged = tag.is_none_or(|t| {
        t == SONG_TAG || t.len() == 6 && t.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    });
    if !digits || !tagged {
        return None;
    }
    Some((number.parse().ok()?, tag))
}

/// Each `{"$blob": "<hash>"}` in `v` as [`UNREAD_BLOB`], for [`Store::read_state_unresolved`].
fn leave_blobs(v: &mut Value, rel: &str) -> CmdResult<()> {
    match v {
        Value::Object(o) => {
            if let Some(hash) = blob_ref(o) {
                if !is_valid_blob_hash(hash) {
                    return Err(Store::corrupt(rel, "不正な blob ハッシュ"));
                }
                *v = Value::String(UNREAD_BLOB.into());
                return Ok(());
            }
            for val in o.values_mut() {
                leave_blobs(val, rel)?;
            }
        }
        Value::Array(a) => {
            for item in a {
                leave_blobs(item, rel)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A blob's name is the SHA-256 of its text in lowercase hex, so it can only name a file in
/// `history/blobs/`.
pub(crate) fn is_valid_blob_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The hash in `{"$blob": "<hash>"}`, the one shape `extract_blobs` writes. A song's own map
/// may hold the key `$blob` (a parameter's name), but its value is never a string.
pub(crate) fn blob_ref(o: &serde_json::Map<String, Value>) -> Option<&str> {
    match o.get("$blob") {
        Some(Value::String(hash)) if o.len() == 1 => Some(hash),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionKind {
    /// Named by the user.
    Named,
    /// A save point made on a timer.
    Auto,
    /// The saved state kept aside before a crash recovery replaced it.
    BeforeCrash,
    /// Where another process that had the song open at the same time left it (PRJ-023).
    OtherProcess,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct VersionInfo {
    pub id: String,
    pub name: String,
    pub kind: VersionKind,
    pub created_ms: u64,
    /// An automatic one of edits the song did not go on from: another PC took it, or it was
    /// opened without them. These are counted apart from the ones the timer makes, which would
    /// push them out within minutes (PRJ-036).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
}

/// The automatic ones of `all` (in the order they were made) beyond the newest `keep` of the
/// timer's, and beyond the newest `keep` of those of edits left.
pub(crate) fn drafts_over(all: &[VersionInfo], keep: usize) -> Vec<String> {
    let mut over = Vec::new();
    for left in [false, true] {
        let of = |v: &&VersionInfo| v.kind == VersionKind::Auto && v.left == left;
        let cut = all.iter().filter(of).count().saturating_sub(keep);
        over.extend(all.iter().filter(of).take(cut).map(|v| v.id.clone()));
    }
    over
}

impl VersionInfo {
    /// Its number, when it is of the place it was listed from.
    pub fn own_number(&self) -> Option<u64> {
        match split_version_id(&self.id)? {
            (n, None) => Some(n),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HistoryIndex {
    /// Absolute number of the oldest kept state.
    pub first: u64,
    /// Absolute number of the state the song is at.
    pub cursor: u64,
    /// `steps[i]` made state `first + i + 1`.
    pub steps: Vec<Step>,
    /// Highest id counter seen, so ids stay unique after an undo.
    #[serde(default)]
    pub id_floor: u64,
    /// Where the histories before this one ended that could not be read as the song was opened,
    /// though they are there and not broken:
    /// numbers below `first`. The states below `first` stay until each of these is read and kept
    /// as a version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<u64>,
    /// [`HistoryIndex::id`] of the state `first`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub first_id: u64,
}

/// A number no other state of a history has. Never 0.
pub(crate) fn new_state_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    random.max(1)
}

impl HistoryIndex {
    /// Which state `n` it names, written with the state too: a number is used again once its step
    /// is undone, and where a service brings the files one at a time, the state there may be of
    /// another time than this list (PRJ-036). 0 for one an older Xirius made.
    pub fn id(&self, n: u64) -> u64 {
        match n.checked_sub(self.first) {
            Some(0) => self.first_id,
            Some(i) => self.steps.get(i as usize - 1).map_or(0, |s| s.id),
            None => 0,
        }
    }

    /// The oldest state that `at` came from by edits: `project.json` as it was read took the place
    /// of the song there, and nothing of the states before it need be in the ones after.
    pub fn root(&self, at: u64) -> u64 {
        let steps = at.saturating_sub(self.first) as usize;
        let steps = &self.steps[..steps.min(self.steps.len())];
        let read = steps
            .iter()
            .rposition(|s| s.from_file || s.command == RELOAD);
        self.first + read.map_or(0, |i| i as u64 + 1)
    }

    /// The number of its last state.
    pub fn last(&self) -> u64 {
        self.first + self.steps.len() as u64
    }
}

/// What [`Store::project_stamp`] reads of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Whose history and versions, in a folder several PCs write to: each PC writes in one and only
/// reads the others (PRJ-036). The first PC keeps them where they always were, so a song of one
/// PC, and an older Xirius, find nothing changed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Place {
    /// The top of the song's folder.
    Song,
    /// `pc-<id>/`.
    Pc(PcId),
}

impl Place {
    /// `rel` in this place, relative to the song folder.
    pub fn rel(self, rel: &str) -> String {
        match self {
            Place::Song => rel.to_string(),
            Place::Pc(id) => format!("{}/{rel}", id.folder()),
        }
    }

    /// The folder that holds its `history/` and `versions/`.
    pub fn base(self, dir: &Path) -> PathBuf {
        match self {
            Place::Song => dir.to_path_buf(),
            Place::Pc(id) => dir.join(id.folder()),
        }
    }

    /// The version `id` of this place as the others list it.
    pub(crate) fn version_id(&self, id: &str) -> String {
        let tag = match self {
            Place::Song => SONG_TAG,
            Place::Pc(pc) => pc.short(),
        };
        format!("{id}-{tag}")
    }
}

/// A history lane of a place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LaneId {
    pub place: Place,
    pub k: u32,
}

impl LaneId {
    /// The PC whose own place it is in; none at the top of the song's folder.
    pub fn pc(self) -> Option<PcId> {
        match self.place {
            Place::Song => None,
            Place::Pc(id) => Some(id),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    pub dir: PathBuf,
    pub place: Place,
    /// The history lane this store writes steps to: 0 is `history/`, k is `history/lanes/<k>/`.
    pub lane: u32,
    /// The song as this process has it open; none for a store that only looks at a folder.
    held: Option<Arc<Held>>,
}

/// The folder holding the other processes' history lanes and their lock files (PRJ-023).
pub const LANES: &str = "history/lanes";
const BLOBS_LOCK: &str = "blobs.lock";

fn lane_rel(lane: u32) -> String {
    if lane == 0 {
        "history".to_string()
    } else {
        format!("{LANES}/{lane}")
    }
}

/// Opens (making it when missing) a file used only for its OS lock. Lock files are never
/// removed: removing one another process has open would let a third lock a new file.
pub fn open_lock(path: &Path) -> std::io::Result<File> {
    lock_file(path, |folder| fs::create_dir_all(folder))
}

/// [`open_lock`] of a lock of the song in `dir` ([`make_inside`]).
pub(crate) fn open_lock_inside(dir: &Path, path: &Path) -> std::io::Result<File> {
    lock_file(path, |folder| make_inside(dir, folder))
}

fn lock_file(
    path: &Path,
    make: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<File> {
    crate::session::opening::before("lock", path)?;
    if let Some(parent) = path.parent() {
        make(parent)?;
    }
    crate::session::opening::before("lock_open", path)?;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// What is in `dir`: nothing when it is not there, an error when it cannot be told.
pub(crate) fn list_dir(dir: &Path) -> CmdResult<Vec<fs::DirEntry>> {
    let fail = |e: std::io::Error| {
        CmdError::from(e).with_context(format!("{} の中を確かめられません", dir.display()))
    };
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|e| e.map_err(fail)).collect(),
        Err(e) if fs::none_there(e.kind()) => Ok(Vec::new()),
        Err(e) => Err(fail(e)),
    }
}

/// The numbered state files (`<n>.json`) in `dir`.
fn numbered_states(dir: &Path) -> CmdResult<Vec<(u64, PathBuf)>> {
    let numbered = |entry: fs::DirEntry| {
        let name = entry.file_name().into_string().ok()?;
        let n = name.strip_suffix(".json")?.parse::<u64>().ok()?;
        Some((n, entry.path()))
    };
    Ok(list_dir(dir)?.into_iter().filter_map(numbered).collect())
}

#[derive(Serialize, Deserialize)]
struct LaneFile {
    saved_step: u64,
}

impl Store {
    pub fn read_view(&self) -> CmdResult<crate::session::View> {
        if !self.there("view.json")? {
            return Ok(crate::session::View::default());
        }
        serde_json::from_slice(&self.read_bytes("view.json")?)
            .map_err(|e| Self::corrupt("view.json", e))
    }

    /// Whether the file `rel` of the song's folder is there; an error when that cannot be told.
    fn there(&self, rel: &str) -> CmdResult<bool> {
        fs::there(&self.p(rel))
            .map_err(|e| CmdError::from(e).with_context(format!("{rel} を確かめられません")))
    }

    pub fn write_view(&self, view: &crate::session::View) -> CmdResult<()> {
        self.check_held()?;
        let bytes = serde_json::to_vec_pretty(view).map_err(|e| CmdError::io(e.to_string()))?;
        self.write("view.json", &bytes)
    }
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store::in_lane(dir, 0)
    }

    /// The song in `dir`, writing its history steps to lane `lane` (PRJ-023).
    pub fn in_lane(dir: impl Into<PathBuf>, lane: u32) -> Store {
        Store::at(
            dir,
            LaneId {
                place: Place::Song,
                k: lane,
            },
        )
    }

    /// The song in `dir`, with the history and the versions of `lane`'s place.
    pub fn at(dir: impl Into<PathBuf>, lane: LaneId) -> Store {
        Store {
            dir: dir.into(),
            place: lane.place,
            lane: lane.k,
            held: None,
        }
    }

    pub fn lane_id(&self) -> LaneId {
        LaneId {
            place: self.place,
            k: self.lane,
        }
    }

    /// Every place there is in the song's folder, the top first.
    pub fn places(dir: &Path) -> CmdResult<Vec<Place>> {
        let pcs = match holder::pcs(dir) {
            Ok(pcs) => pcs,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(CmdError::from(e)
                    .with_context(format!("{} の中を確かめられません", dir.display())));
            }
        };
        let pcs = pcs.into_iter().map(Place::Pc);
        Ok([Place::Song].into_iter().chain(pcs).collect())
    }

    /// Every history in the song's folder: each lane of each place.
    pub fn histories(dir: &Path) -> CmdResult<Vec<Store>> {
        let mut all = Vec::new();
        for place in Store::places(dir)? {
            let lanes = Store::at(dir, LaneId { place, k: 0 }).lanes()?;
            all.extend(
                lanes
                    .into_iter()
                    .map(|k| Store::at(dir, LaneId { place, k })),
            );
        }
        Ok(all)
    }

    /// Whether this is lane 0 at the top, whose saved step is the manifest's.
    pub(crate) fn is_first(&self) -> bool {
        self.lane == 0 && self.place == Place::Song
    }

    pub(crate) fn set_held(&mut self, held: Option<Arc<Held>>) {
        self.held = held;
    }

    pub(crate) fn held(&self) -> Option<&Arc<Held>> {
        self.held.as_ref()
    }

    /// Another PC may have taken the song: the files the PCs share are its to write. Looks at
    /// the marks first, for no longer than [`holder::LOOK_LIMIT`].
    fn check_held(&self) -> CmdResult<()> {
        match self.held.as_ref().and_then(|h| h.look(holder::LOOK_LIMIT)) {
            Some(m) => Err(holder::open_on(&m.name)),
            None => Ok(()),
        }
    }

    pub fn is_song(dir: &Path) -> bool {
        fs::metadata(dir.join("manifest.toml")).is_ok_and(|m| m.is_file())
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> CmdResult<()> {
        write_inside(&self.dir, &self.p(rel), bytes)
    }

    fn read_bytes(&self, rel: &str) -> CmdResult<Vec<u8>> {
        count_read();
        fs::read(self.p(rel))
            .map_err(|e| CmdError::from(e).with_context(format!("{rel} を読み込めません")))
    }

    fn corrupt(rel: &str, e: impl std::fmt::Display) -> CmdError {
        CmdError::new(ErrorCode::Corrupt, format!("{rel} が破損しています: {e}"))
    }

    // ---- manifest and project ------------------------------------------

    pub fn read_manifest(&self) -> CmdResult<Manifest> {
        let text = String::from_utf8(self.read_bytes("manifest.toml")?)
            .map_err(|e| Self::corrupt("manifest.toml", e))?;
        let m: Manifest = toml::from_str(&text).map_err(|e| Self::corrupt("manifest.toml", e))?;
        if m.format != FORMAT {
            return Err(Self::corrupt("manifest.toml", "Xirius の曲ではありません"));
        }
        if m.format_version > FORMAT_VERSION {
            return Err(CmdError::new(
                ErrorCode::Corrupt,
                format!(
                    "新しい形式（バージョン {}）の曲のため、このアプリでは開けません",
                    m.format_version
                ),
            ));
        }
        Ok(m)
    }

    pub fn write_manifest(&self, m: &Manifest) -> CmdResult<()> {
        let text = toml::to_string_pretty(m).map_err(|e| CmdError::io(e.to_string()))?;
        self.write("manifest.toml", text.as_bytes())
    }

    /// Writes `m` over a manifest another process may also write (PRJ-023): the version
    /// counter never goes back, and a process in a lane other than 0 keeps the saved step on
    /// disk (its own steps are not in `history/`), as does one of another place.
    pub fn update_manifest(&self, m: &Manifest) -> CmdResult<()> {
        self.check_held()?;
        let _guard = self.lock_versions()?;
        let mut m = m.clone();
        match self.read_manifest() {
            Ok(disk) => {
                m.next_version = m.next_version.max(disk.next_version);
                if !self.is_first() {
                    m.saved_step = disk.saved_step;
                }
            }
            // One that is there and cannot be read now is not written over.
            Err(e) if e.io_kind.is_some_and(|k| !fs::none_there(k)) => {
                return Err(e);
            }
            Err(_) => {}
        }
        self.write_manifest(&m)
    }

    /// The manifest after a version was added, for its number. The list says which numbers are
    /// taken too, so a song another PC has taken, whose manifest is not written, loses nothing.
    pub(crate) fn count_version(&self, m: &Manifest) -> CmdResult<()> {
        match self.update_manifest(m) {
            Err(_) if self.held.as_ref().is_some_and(|h| h.taken().is_some()) => Ok(()),
            done => done,
        }
    }

    pub fn read_project(&self) -> CmdResult<Project> {
        Ok(self.read_project_report()?.0)
    }

    /// `project.json`, repaired the way a song is read (PRJ-026), with the
    /// rows of what the repair changed.
    pub fn read_project_report(&self) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>)> {
        self.read_project_file("project.json")
    }

    /// `project.json` with the SHA-256 of the bytes it was read from, read once, so the two
    /// cannot come from different writes (UI-289).
    pub fn read_project_hashed(&self) -> CmdResult<(Project, String)> {
        let (p, _, hash) = self.read_project_hashed_report()?;
        Ok((p, hash))
    }

    /// [`Store::read_project_hashed`], also giving the repair rows.
    pub fn read_project_hashed_report(
        &self,
    ) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>, String)> {
        let bytes = self.read_bytes("project.json")?;
        let (p, rows) = Self::parse_project("project.json", &bytes)?;
        Ok((p, rows, sha256_hex(&bytes)))
    }

    fn read_project_file(
        &self,
        rel: &str,
    ) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>)> {
        Self::parse_project(rel, &self.read_bytes(rel)?)
    }

    pub(crate) fn parse_project(
        rel: &str,
        bytes: &[u8],
    ) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>)> {
        let mut f: ProjectFile =
            serde_json::from_slice(bytes).map_err(|e| Self::corrupt(rel, e))?;
        if f.format_version > FORMAT_VERSION {
            return Err(Self::corrupt(rel, "新しい形式"));
        }
        let rows = f.project.fix_racks();
        // The keys first, so the macro controls set the song's keys (the fifth review's low 4).
        f.project.fix_param_keys();
        f.project.settle_controls();
        f.project.snap_lanes();
        if f.format_version < 3 {
            f.project.migrate_folder_rows();
        }
        f.project
            .validate()
            .map_err(|e| Self::corrupt(rel, e.message))?;
        Ok((f.project, rows))
    }

    pub fn write_project(&self, p: &Project) -> CmdResult<()> {
        self.check_held()?;
        self.write_project_file("project.json", p, true)
    }

    fn write_project_file(&self, rel: &str, p: &Project, pretty: bool) -> CmdResult<()> {
        self.write(rel, &project_bytes(p, pretty)?)
    }

    /// The size and modification time of `project.json` (none when there is no such file):
    /// what tells, without reading it, that the file may have changed (PRJ-025).
    pub fn project_stamp(&self) -> CmdResult<Option<Stamp>> {
        match fs::metadata(self.p("project.json")) {
            Ok(m) => Ok(Some(Stamp {
                len: m.len(),
                modified: m.modified().ok(),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CmdError::from(e).with_context("project.json を読み込めません")),
        }
    }

    /// The SHA-256 of `project.json` as it is on disk (none when there is no such file).
    pub fn project_hash(&self) -> CmdResult<Option<String>> {
        match fs::read(self.p("project.json")) {
            Ok(bytes) => Ok(Some(sha256_hex(&bytes))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CmdError::from(e).with_context("project.json を読み込めません")),
        }
    }

    /// `project.json` as it is on disk, when it is still the file `expected` (its SHA-256) says.
    pub fn check_project(&self, expected: &str) -> CmdResult<Vec<u8>> {
        let bytes = fs::read(self.p("project.json")).map_err(|e| {
            CmdError::conflict(format!(
                "project.json を読み込めないため、上書きを中止しました: {e}"
            ))
        })?;
        if sha256_hex(&bytes) != expected {
            return Err(CmdError::conflict(
                "project.json が開いた後にほかで書き換えられているため、上書きを中止しました",
            ));
        }
        Ok(bytes)
    }

    /// Writes `p` over `project.json` the way the AI may (AI-018): only when the file is still
    /// `expected`, after a copy of it is in `backups/` and reads back the same, and reading the
    /// new file back must give what was written, or the copy goes back in its place.
    pub fn overwrite_project(&self, p: &Project, expected: &str) -> CmdResult<Overwrite> {
        self.check_held()?;
        self.overwrite_project_with(p, expected, &mut |path, bytes| {
            write_inside(&self.dir, path, bytes)
        })
    }

    fn overwrite_project_with(
        &self,
        p: &Project,
        expected: &str,
        write: &mut dyn FnMut(&Path, &[u8]) -> CmdResult<()>,
    ) -> CmdResult<Overwrite> {
        let old = self.check_project(expected)?;
        let before = sha256_hex(&old);
        let backup = self.backup_name()?;
        let backup_path = self.p(&backup);
        write(&backup_path, &old)?;
        if fs::read(&backup_path).map(|b| sha256_hex(&b)).ok() != Some(before.clone()) {
            let _ = fs::remove_file(&backup_path);
            return Err(CmdError::io(format!(
                "控え {backup} を読み戻すとハッシュが合わないため、上書きを中止しました"
            )));
        }
        let new = project_bytes(p, true)?;
        let after = sha256_hex(&new);
        let path = self.p("project.json");
        let written = write(&path, &new);
        if written.is_err() || fs::read(&path).map(|b| sha256_hex(&b)).ok() != Some(after.clone()) {
            let back = write(&path, &old);
            let restored = back.is_ok()
                && fs::read(&path).map(|b| sha256_hex(&b)).ok() == Some(before.clone());
            return Err(CmdError::io(if restored {
                format!(
                    "書いた project.json を読み戻すとハッシュが合わないため、元に戻しました（控え: {backup}）"
                )
            } else {
                format!(
                    "書いた project.json を読み戻すとハッシュが合わず、元にも戻せませんでした。控え {backup} から戻してください"
                )
            }));
        }
        self.prune_backups(BACKUP_KEEP);
        Ok(Overwrite {
            backup,
            before,
            after,
        })
    }

    /// `backups/project-<ms>.json`, a millisecond later when that name is taken.
    fn backup_name(&self) -> CmdResult<String> {
        let mut ms = now_ms();
        loop {
            let rel = format!("backups/project-{ms:013}.json");
            if !self.there(&rel)? {
                return Ok(rel);
            }
            ms += 1;
        }
    }

    /// The copies in `backups/`, oldest first.
    pub fn backups(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.p("backups"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("project-") && n.ends_with(".json"))
            .map(|n| format!("backups/{n}"))
            .collect();
        names.sort();
        names
    }

    fn prune_backups(&self, keep: usize) {
        let names = self.backups();
        for old in &names[..names.len().saturating_sub(keep)] {
            let _ = fs::remove_file(self.p(old));
        }
    }

    // ---- history ---------------------------------------------------------

    /// The folder of this store's history lane, relative to the song folder.
    pub fn history_rel(&self) -> String {
        self.place.rel(&lane_rel(self.lane))
    }

    fn blob_rel(&self, name: &str) -> String {
        self.place.rel(&format!("history/blobs/{name}"))
    }

    fn state_rel(&self, abs: u64) -> String {
        format!("{}/{abs}.json", self.history_rel())
    }

    fn index_rel(&self) -> String {
        format!("{}/index.json", self.history_rel())
    }

    /// Writes state `abs`, whose [`HistoryIndex::id`] is `id`.
    pub fn write_state(&self, abs: u64, id: u64, p: &Project) -> CmdResult<()> {
        let mut v = serde_json::to_value(p).map_err(|e| CmdError::io(e.to_string()))?;
        let mut blobs = Vec::new();
        extract_blobs(&mut v, &mut blobs);
        // Held from the first blob until the state that points to them is on disk, so that
        // another process's pruning (which holds it alone) does not take a blob away between.
        let _shared = if blobs.is_empty() {
            None
        } else {
            Some(self.lock(BLOBS_LOCK, false)?)
        };
        for (hash, text) in blobs {
            // Same name, same text: a blob already there is kept. One cut short or made over
            // by hand is written again (a full check would read every blob on every edit).
            let blob_path = self.p(&self.blob_rel(&hash));
            if !fs::metadata(&blob_path).is_ok_and(|m| m.len() == text.len() as u64) {
                write_inside(&self.dir, &blob_path, text.as_bytes())?;
            }
        }
        let f = RawProjectFile {
            format_version: HISTORY_FORMAT_VERSION,
            id,
            project: v,
        };
        let bytes = serde_json::to_vec(&f).map_err(|e| CmdError::io(e.to_string()))?;
        self.write(&self.state_rel(abs), &bytes)
    }

    pub fn read_state(&self, abs: u64) -> CmdResult<Project> {
        Ok(self.read_state_report(abs)?.0)
    }

    /// State `abs` as `index` names it; none when the one there is of another time. An older
    /// Xirius writes a list, or a state, without the ids: the number alone names it then.
    pub fn read_state_of(&self, index: &HistoryIndex, abs: u64) -> CmdResult<Option<Project>> {
        let (p, _, id) = self.read_state_whole(abs)?;
        let named = index.id(abs);
        Ok((id == named || id == 0 || named == 0).then_some(p))
    }

    /// A history state, repaired the way a song is read (PRJ-026), with the
    /// rows of what the repair changed.
    pub fn read_state_report(
        &self,
        abs: u64,
    ) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>)> {
        let (p, rows, _) = self.read_state_whole(abs)?;
        Ok((p, rows))
    }

    fn read_state_whole(
        &self,
        abs: u64,
    ) -> CmdResult<(Project, Vec<crate::track_preset::Adjust>, u64)> {
        let rel = self.state_rel(abs);
        let bytes = self.read_bytes(&rel)?;
        let mut f: RawProjectFile =
            serde_json::from_slice(&bytes).map_err(|e| Self::corrupt(&rel, e))?;
        match f.format_version {
            1 | FORMAT_VERSION => {}
            2 | HISTORY_FORMAT_VERSION => self.resolve_blobs(&mut f.project, &rel)?,
            _ => return Err(Self::corrupt(&rel, "新しい形式")),
        }
        let mut p: Project =
            serde_json::from_value(f.project).map_err(|e| Self::corrupt(&rel, e))?;
        let rows = p.fix_racks();
        p.fix_param_keys();
        p.settle_controls();
        p.snap_lanes();
        if f.format_version < 3 {
            p.migrate_folder_rows();
        }
        p.validate().map_err(|e| Self::corrupt(&rel, e.message))?;
        Ok((p, rows, f.id))
    }

    /// A history state with the blobs it points to left unread: each long text held in
    /// `history/blobs/` is [`UNREAD_BLOB`] (not read, nor its SHA-256 checked). Enough for what
    /// names the files of the clips (REC-026), whose paths are shorter than a blob's text; one
    /// that is `UNREAD_BLOB` was not, and is read with [`Store::read_state`].
    ///
    /// Use it only to collect the files the clips name. Nothing else in it holds: it is not
    /// repaired (the racks) nor checked as a song ([`Project::validate`]), and every long text
    /// in it is `UNREAD_BLOB`; a song made from it is not one that was.
    pub fn read_state_unresolved(&self, abs: u64) -> CmdResult<Project> {
        let rel = self.state_rel(abs);
        let bytes = self.read_bytes(&rel)?;
        let mut f: RawProjectFile =
            serde_json::from_slice(&bytes).map_err(|e| Self::corrupt(&rel, e))?;
        match f.format_version {
            1 | FORMAT_VERSION => {}
            2 | HISTORY_FORMAT_VERSION => leave_blobs(&mut f.project, &rel)?,
            _ => return Err(Self::corrupt(&rel, "新しい形式")),
        }
        serde_json::from_value(f.project).map_err(|e| Self::corrupt(&rel, e))
    }

    fn resolve_blobs(&self, v: &mut Value, rel: &str) -> CmdResult<()> {
        match v {
            Value::Object(o) => {
                if let Some(hash) = blob_ref(o) {
                    if !is_valid_blob_hash(hash) {
                        return Err(Self::corrupt(rel, "不正な blob ハッシュ"));
                    }
                    let blob_rel = self.blob_rel(hash);
                    count_read();
                    let bytes = fs::read(self.p(&blob_rel)).map_err(|e| {
                        let text = format!("{blob_rel} を読み込めません: {e}");
                        let mut fail = Self::corrupt(rel, text);
                        fail.io_kind = Some(e.kind());
                        fail
                    })?;
                    if sha256_hex(&bytes) != hash {
                        return Err(Self::corrupt(
                            rel,
                            format!("{blob_rel} のハッシュが一致しません"),
                        ));
                    }
                    let text = String::from_utf8(bytes).map_err(|e| Self::corrupt(rel, e))?;
                    *v = Value::String(text);
                    return Ok(());
                }
                for val in o.values_mut() {
                    self.resolve_blobs(val, rel)?;
                }
            }
            Value::Array(a) => {
                for item in a {
                    self.resolve_blobs(item, rel)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Removes this lane's state files outside `first..=last`, and the files in `history/blobs/`
    /// that neither a kept state of this lane nor any state file of another lane points to
    /// (PRJ-021, PRJ-023), with the temporary files a crash left there. With `before`, the states
    /// below `first` stay ([`HistoryIndex::unread`]) and what they point to: one that still
    /// cannot be read ends it with an error before a blob goes.
    pub fn prune_blobs(&self, first: u64, last: u64, before: bool) -> CmdResult<usize> {
        let mut kept: Vec<u64> = (first..=last).collect();
        for (n, path) in numbered_states(&self.p(&self.history_rel()))? {
            if n < first && before {
                kept.push(n);
            } else if n < first || n > last {
                let _ = fs::remove_file(path);
            }
        }
        let blobs_dir = self.p(&self.place.rel("history/blobs"));
        if !blobs_dir.is_dir() {
            return Ok(0);
        }
        let _alone = self.lock(BLOBS_LOCK, true)?;
        let mut used = HashSet::new();
        for abs in kept {
            let rel = self.state_rel(abs);
            Self::collect_state_refs(&rel, &self.read_bytes(&rel)?, &mut used)?;
        }
        for lane in self.lanes()? {
            if lane == self.lane {
                continue;
            }
            for (_, path) in numbered_states(&self.p(&self.place.rel(&lane_rel(lane))))? {
                match fs::read(&path) {
                    Ok(bytes) => {
                        Self::collect_state_refs(&path.display().to_string(), &bytes, &mut used)?
                    }
                    // The other process removed it (an undone step it dropped).
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(CmdError::io(format!(
                            "{} を読み込めません: {e}",
                            path.display()
                        )));
                    }
                }
            }
        }
        let mut removed = 0;
        for entry in fs::read_dir(&blobs_dir).map_err(|e| CmdError::io(e.to_string()))? {
            let entry = entry.map_err(|e| CmdError::io(e.to_string()))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // A temporary file is what a write cut off by a crash left: one in the middle of
            // its write holds the lock shared, so none is now.
            if (name.contains(".tmp") || !used.contains(&name))
                && entry.file_type().is_ok_and(|t| t.is_file())
                && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn collect_state_refs(rel: &str, bytes: &[u8], used: &mut HashSet<String>) -> CmdResult<()> {
        let f: RawProjectFile = serde_json::from_slice(bytes).map_err(|e| Self::corrupt(rel, e))?;
        if matches!(f.format_version, 2 | HISTORY_FORMAT_VERSION) {
            collect_blob_refs(&f.project, used);
        }
        Ok(())
    }

    /// The history lanes of this place that have a folder: 0 (`history/`) and every
    /// `history/lanes/<k>/`.
    pub fn lanes(&self) -> CmdResult<Vec<u32>> {
        let mut lanes = vec![0];
        for e in list_dir(&self.p(&self.place.rel(LANES)))? {
            let k = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
            if let Some(k) = k.filter(|&k| k != 0)
                && e.file_type()?.is_dir()
            {
                lanes.push(k);
            }
        }
        lanes.sort_unstable();
        Ok(lanes)
    }

    /// Takes the OS lock on `history/lanes/<name>`, waiting for it: alone, or shared with the
    /// others that take it shared. It is let go when the returned file is dropped.
    fn lock(&self, name: &str, alone: bool) -> CmdResult<File> {
        let path = self.p(&self.place.rel(&format!("{LANES}/{name}")));
        let f = open_lock_inside(&self.dir, &path)?;
        crate::session::opening::before("lock_acquire", &path)?;
        if alone { f.lock() } else { f.lock_shared() }.map_err(CmdError::from)?;
        Ok(f)
    }

    /// The step `project.json` was last written at by this lane. The first PC's lane 0 has it
    /// in the manifest, the others in `lane.json`. None when that does not say; an error when it
    /// is there and cannot be read.
    pub fn saved_step(&self) -> CmdResult<Option<u64>> {
        if self.is_first() {
            return self.read_manifest().map(|m| Some(m.saved_step));
        }
        let rel = format!("{}/lane.json", self.history_rel());
        match self.read_bytes(&rel) {
            Ok(bytes) => Ok(serde_json::from_slice::<LaneFile>(&bytes)
                .ok()
                .map(|f| f.saved_step)),
            Err(e) if e.io_kind.is_some_and(fs::none_there) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Keeps [`Store::saved_step`] where [`Store::update_manifest`] does not.
    pub fn write_saved_step(&self, saved_step: u64) -> CmdResult<()> {
        if self.is_first() {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&LaneFile { saved_step })
            .map_err(|e| CmdError::io(e.to_string()))?;
        self.write(&format!("{}/lane.json", self.history_rel()), &bytes)
    }

    /// Removes the folder of history lane `lane` (not 0), which no process holds any more.
    pub fn remove_lane(&self, lane: u32) -> CmdResult<()> {
        if lane == 0 {
            return Ok(());
        }
        let path = self.p(&self.place.rel(&lane_rel(lane)));
        match fs::remove_dir_all(&path) {
            Ok(()) => Ok(()),
            Err(e) if fs::none_there(e.kind()) => Ok(()),
            Err(e) => Err(CmdError::io(format!(
                "{} を消せません: {e}",
                path.display()
            ))),
        }
    }

    /// The format of the state file `abs`, when it can be read.
    pub fn state_format(&self, abs: u64) -> Option<u32> {
        #[derive(Deserialize)]
        struct Format {
            format_version: u32,
        }
        let bytes = fs::read(self.p(&self.state_rel(abs))).ok()?;
        serde_json::from_slice::<Format>(&bytes)
            .ok()
            .map(|f| f.format_version)
    }

    /// The numbers of the state files in this lane, in order, whether or not its index names them.
    pub fn states(&self) -> CmdResult<Vec<u64>> {
        let all = numbered_states(&self.p(&self.history_rel()))?;
        let mut all: Vec<u64> = all.into_iter().map(|(n, _)| n).collect();
        all.sort_unstable();
        Ok(all)
    }

    /// Whether this lane has a history: an index, or states whose index is gone.
    pub(crate) fn has_history(&self) -> CmdResult<bool> {
        Ok(self.there(&self.index_rel())? || !self.states()?.is_empty())
    }

    /// The states of this lane that may still be asked for, given its index: those it names, and
    /// those before it that were not read yet ([`HistoryIndex::unread`]). All when it has none.
    pub fn kept_states(&self, index: Option<&HistoryIndex>) -> CmdResult<Vec<u64>> {
        let Some(index) = index else {
            return self.states();
        };
        let mut all = Vec::new();
        if !index.unread.is_empty() {
            all = self.states()?;
            all.retain(|&n| n < index.first);
        }
        all.extend(index.first..=index.last());
        Ok(all)
    }

    pub fn remove_state(&self, abs: u64) {
        let _ = fs::remove_file(self.p(&self.state_rel(abs)));
    }

    pub fn write_index(&self, idx: &HistoryIndex) -> CmdResult<()> {
        let bytes = serde_json::to_vec(idx).map_err(|e| CmdError::io(e.to_string()))?;
        self.write(&self.index_rel(), &bytes)
    }

    /// Lets the history of this lane go: the next session in it starts one from the song. No state
    /// stays: one without an index is where a history ended that is not kept yet.
    pub(crate) fn remove_history(&self) {
        if fs::remove_file(self.p(&self.index_rel())).is_ok() {
            for abs in self.states().unwrap_or_default() {
                self.remove_state(abs);
            }
        }
    }

    pub fn read_index(&self) -> CmdResult<Option<HistoryIndex>> {
        let rel = self.index_rel();
        if !self.there(&rel)? {
            return Ok(None);
        }
        let bytes = self.read_bytes(&rel)?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Self::corrupt(&rel, e))
    }

    // ---- versions --------------------------------------------------------

    /// The versions of every place, each place's in the order they were made. Another PC's list
    /// that cannot be read (yet) is left out.
    pub fn list_versions(&self) -> CmdResult<Vec<VersionInfo>> {
        #[cfg(any(test, feature = "test-io"))]
        crate::io_test::before("store_version_list", &self.dir)?;
        let mut all = self.own_versions()?;
        let mut others = false;
        for place in Store::places(&self.dir)? {
            if place == self.place {
                continue;
            }
            let other = Store::at(&self.dir, LaneId { place, k: 0 });
            for mut v in other.own_versions().unwrap_or_default() {
                v.id = place.version_id(&v.id);
                all.push(v);
                others = true;
            }
        }
        if others {
            // Only to be shown: the clocks of two PCs say nothing for sure.
            all.sort_by_key(|v| v.created_ms);
        }
        Ok(all)
    }

    /// The versions of this place alone. An error when its list cannot be read.
    pub fn own_versions(&self) -> CmdResult<Vec<VersionInfo>> {
        let rel = self.place.rel("versions/index.json");
        if !self.there(&rel)? {
            return Ok(Vec::new());
        }
        let bytes = self.read_bytes(&rel)?;
        serde_json::from_slice(&bytes).map_err(|e| Self::corrupt(&rel, e))
    }

    /// The file of version `id`, relative to the song folder.
    pub fn version_rel(&self, id: &str) -> CmdResult<String> {
        let Some((n, tag)) = split_version_id(id) else {
            return Err(CmdError::invalid(format!(
                "バージョンの ID `{id}` が正しくありません（v1・v2 の形式）"
            )));
        };
        let place = match tag {
            None => Some(self.place),
            Some(SONG_TAG) => Some(Place::Song),
            Some(t) => Store::places(&self.dir)?
                .into_iter()
                .find(|p| matches!(p, Place::Pc(id) if id.short() == t)),
        };
        let place = place
            .ok_or_else(|| CmdError::not_found(format!("バージョン {id} が見つかりません")))?;
        Ok(place.rel(&format!("versions/v{n}.json")))
    }

    fn write_versions(&self, v: &[VersionInfo]) -> CmdResult<()> {
        let bytes = serde_json::to_vec_pretty(v).map_err(|e| CmdError::io(e.to_string()))?;
        self.write(&self.place.rel("versions/index.json"), &bytes)
    }

    /// Writes the song as a new version and adds it to the list. Its number is `number` (from
    /// `Manifest::next_version`), or the one after the highest in the list when another process
    /// took that number first (PRJ-023).
    pub fn add_version(
        &self,
        number: u64,
        name: &str,
        kind: VersionKind,
        p: &Project,
    ) -> CmdResult<VersionInfo> {
        let _guard = self.lock_versions()?;
        self.add(number, name, kind, false, p)
    }

    /// Keeps `p`, edits the song does not go on from, as a draft called `name`. When the newest
    /// of the timer's or of the ones left holds it already, that one is it from now on.
    pub fn keep_left(&self, number: u64, name: &str, p: &Project) -> CmdResult<VersionInfo> {
        let _guard = self.lock_versions()?;
        let mut all = self.own_versions()?;
        let Some(i) = self.draft_in(&all, name, p) else {
            return self.add(number, name, VersionKind::Auto, true, p);
        };
        if !std::mem::replace(&mut all[i].left, true) {
            self.write_versions(&all)?;
        }
        Ok(all.swap_remove(i))
    }

    /// The draft called `name` that holds `p` and can be read, as [`Store::keep_left`] looks for
    /// it. Nothing is written.
    pub(crate) fn draft_of(&self, name: &str, p: &Project) -> Option<VersionInfo> {
        let mut all = self.own_versions().ok()?;
        let i = self.draft_in(&all, name, p)?;
        Some(all.swap_remove(i))
    }

    fn draft_in(&self, all: &[VersionInfo], name: &str, p: &Project) -> Option<usize> {
        [false, true].into_iter().find_map(|left| {
            let newest = all
                .iter()
                .rposition(|v| v.kind == VersionKind::Auto && v.name == name && v.left == left)?;
            let held = self.read_listed_version(&all[newest]);
            held.is_ok_and(|q| crate::session::alike(&q, p))
                .then_some(newest)
        })
    }

    /// Writes a version and lists it. The list is locked.
    fn add(
        &self,
        number: u64,
        name: &str,
        kind: VersionKind,
        left: bool,
        p: &Project,
    ) -> CmdResult<VersionInfo> {
        let mut all = self.own_versions()?;
        let number = all
            .iter()
            .filter_map(VersionInfo::own_number)
            .fold(number, |n, used| n.max(used + 1));
        let info = VersionInfo {
            id: format!("v{number}"),
            name: name.to_string(),
            kind,
            created_ms: now_ms(),
            left,
        };
        self.write_project_file(&self.version_rel(&info.id)?, p, true)?;
        all.push(info.clone());
        self.write_versions(&all)?;
        Ok(info)
    }

    /// Held while the version list or the manifest is read and written back, so that two
    /// processes do not write over each other's change.
    pub(crate) fn lock_versions(&self) -> CmdResult<File> {
        let path = self.p(&self.place.rel("versions/index.lock"));
        let f = open_lock_inside(&self.dir, &path)?;
        crate::session::opening::before("lock_acquire", &path)?;
        f.lock()?;
        Ok(f)
    }

    pub fn read_version(&self, id: &str) -> CmdResult<Project> {
        self.version_rel(id)?;
        let all = self.list_versions()?;
        let Some(info) = all.iter().find(|v| v.id == id) else {
            return Err(CmdError::not_found(format!(
                "バージョン {id} が見つかりません"
            )));
        };
        self.read_listed_version(info)
    }

    /// A version from [`Store::list_versions`], read without reading the list again (REC-026:
    /// the cleanup reads every version of the list it read once).
    pub fn read_listed_version(&self, info: &VersionInfo) -> CmdResult<Project> {
        Ok(self.read_project_file(&self.version_rel(&info.id)?)?.0)
    }

    /// Keeps only the newest `keep` automatic versions the timer made, and the newest `keep` of
    /// edits left.
    pub fn prune_auto(&self, keep: usize) -> CmdResult<()> {
        self.prune(|all| drafts_over(all, keep))
    }

    /// Keeps only the newest `keep` named versions called `name` (the ones explicit saves
    /// leave, PRJ-032).
    pub fn prune_named(&self, name: &str, keep: usize) -> CmdResult<()> {
        self.prune(|all| {
            let of = |v: &&VersionInfo| v.kind == VersionKind::Named && v.name == name;
            let cut = all.iter().filter(of).count().saturating_sub(keep);
            all.iter()
                .filter(of)
                .take(cut)
                .map(|v| v.id.clone())
                .collect()
        })
    }

    /// Drops the versions of this place `which` names.
    fn prune(&self, which: impl Fn(&[VersionInfo]) -> Vec<String>) -> CmdResult<()> {
        let _guard = self.lock_versions()?;
        let mut all = self.own_versions()?;
        let drop = which(&all);
        if drop.is_empty() {
            return Ok(());
        }
        all.retain(|v| !drop.contains(&v.id));
        self.write_versions(&all)?;
        for id in drop {
            let _ = fs::remove_file(self.p(&self.version_rel(&id)?));
        }
        Ok(())
    }

    /// Copies every version into another song folder, where all are of one place: the ones of
    /// other PCs get numbers of their own. One of another PC that has not all come is left out.
    pub fn copy_versions_to(&self, other: &Store) -> CmdResult<()> {
        let all = self.list_versions()?;
        let mut next = all
            .iter()
            .filter_map(VersionInfo::own_number)
            .max()
            .unwrap_or(0);
        let mut copied = Vec::new();
        for v in all {
            let own = v.own_number().is_some();
            let mut to = v.clone();
            if !own {
                next += 1;
                to.id = format!("v{next}");
            }
            let from = self.p(&self.version_rel(&v.id)?);
            if !own && !fs::there(&from)? {
                continue;
            }
            make_inside(&other.dir, &other.p(&other.place.rel("versions")))?;
            crate::session::saving::copy_file_atomic(&from, &other.p(&other.version_rel(&to.id)?))?;
            copied.push(to);
        }
        if !copied.is_empty() {
            other.write_versions(&copied)?;
        }
        Ok(())
    }

    pub fn new_manifest(name: &str, saved_step: u64, ai: AiPermission) -> Manifest {
        Manifest {
            format: FORMAT.to_string(),
            format_version: FORMAT_VERSION,
            name: name.to_string(),
            saved_at_ms: now_ms(),
            saved_step,
            ai_permission: ai,
            next_version: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song folder holding `project.json` for `Project::new(name)`, and that file's hash.
    fn song(name: &str) -> (tempfile::TempDir, Store, String) {
        let tmp = tempfile::Builder::new()
            .prefix("xirius-store-test-")
            .tempdir()
            .unwrap();
        let store = Store::new(tmp.path());
        store.write_project(&Project::new(name)).unwrap();
        let hash = store.project_hash().unwrap().unwrap();
        (tmp, store, hash)
    }

    fn on_disk(store: &Store) -> Vec<u8> {
        fs::read(store.dir.join("project.json")).unwrap()
    }

    /// Writes as asked, except the `bad`th write (from 1), which loses its last byte.
    fn flaky(bad: usize) -> impl FnMut(&Path, &[u8]) -> CmdResult<()> {
        let mut n = 0;
        move |path, bytes| {
            n += 1;
            let keep = if n == bad {
                bytes.len() - 1
            } else {
                bytes.len()
            };
            atomic_write(path, &bytes[..keep])
        }
    }

    /// A number reads back as the number written, to the last bit: a song saved and opened
    /// again is the same song (ARC-050). serde_json's default parse read this one a step off.
    #[test]
    fn a_number_reads_back_to_the_last_bit() {
        let (_tmp, store, _) = song("a");
        let mut p = store.read_project().unwrap();
        let level = 0.46275642631951835;
        for t in p.tracks.values_mut() {
            std::sync::Arc::make_mut(t).volume_db = level;
        }
        store.write_project(&p).unwrap();
        let back = store.read_project().unwrap();
        assert!(!back.tracks.is_empty());
        for t in back.tracks.values() {
            assert_eq!(t.volume_db.to_bits(), f64::to_bits(level));
        }
    }

    #[test]
    fn a_backup_that_reads_back_wrong_stops_the_write_before_it_starts() {
        let (_tmp, store, hash) = song("a");
        let old = on_disk(&store);
        let e = store
            .overwrite_project_with(&Project::new("b"), &hash, &mut flaky(1))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Io);
        assert!(e.message.contains("控え"), "{}", e.message);
        assert_eq!(on_disk(&store), old, "the song is as it was");
        assert!(store.backups().is_empty(), "the bad copy is not kept");
    }

    #[test]
    fn a_song_file_that_reads_back_wrong_is_put_back_from_the_backup() {
        let (_tmp, store, hash) = song("a");
        let old = on_disk(&store);
        let e = store
            .overwrite_project_with(&Project::new("b"), &hash, &mut flaky(2))
            .unwrap_err();
        assert!(e.message.contains("元に戻しました"), "{}", e.message);
        assert_eq!(on_disk(&store), old, "the old file is back");
        let backups = store.backups();
        assert_eq!(backups.len(), 1, "the copy stays");
        assert_eq!(fs::read(store.dir.join(&backups[0])).unwrap(), old);
    }

    #[test]
    fn the_last_twenty_backups_are_kept() {
        let (_tmp, store, mut hash) = song("a");
        let mut first = Vec::new();
        for i in 0..BACKUP_KEEP + 3 {
            let done = store
                .overwrite_project(&Project::new(format!("v{i}")), &hash)
                .unwrap();
            if i < 3 {
                first.push(done.backup.clone());
            }
            assert_eq!(Some(done.after.clone()), store.project_hash().unwrap());
            hash = done.after;
        }
        let kept = store.backups();
        assert_eq!(kept.len(), BACKUP_KEEP);
        for gone in &first {
            assert!(!kept.contains(gone), "{gone} should have gone");
        }
    }
}
