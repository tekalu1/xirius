//! Which PC has a song open, when a service keeps its folder the same on several (PRJ-036).
//!
//! No lock of the OS reaches another PC, so each PC leaves a mark of its own in the song's
//! folder, `pc-<id>/open.json`, and only ever writes that one. A mark carries a turn, one more
//! than the greatest its writer saw: the mark with the greatest turn is the holder's, and a PC
//! that sees a greater one than its own lets the song go. No clock is compared; the times are
//! there to be shown.
//!
//! The marks come late, out of order and in part. One that cannot be read counts as not there
//! yet, and is read again. A mark is never removed: gone would look the same as not come yet.
//!
//! [`Held`] looks at the marks for an open song on a thread of its own, so that nothing the
//! person does waits for a drive that does not answer.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::opening::io as fs;
use crate::error::{CmdError, CmdResult};
use crate::store::{LaneId, Place, Stamp, Store, VersionInfo, now_ms, sha256_hex};

/// The mark's file, in the PC's folder.
pub const MARK: &str = "open.json";
const FORMAT: u32 = 1;
/// How often an open song's marks are looked at.
pub const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How long a write to the song's shared files waits for a look at the marks, in the time this
/// PC was awake. Past it, what was read last decides.
pub const LOOK_LIMIT: Duration = Duration::from_secs(1);
/// How long opening a song waits for the marks, once it knows which there are.
const READ_LIMIT: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 5000 });
/// How long a mark that is there and cannot be read, or a list of the PCs that cannot be made,
/// is tried as a song is opened.
const AGAIN_FOR: Duration = Duration::from_secs(1);
/// How long after a mark that could not be written is tried again.
pub(super) const REWRITE_EVERY: Duration = Duration::from_secs(10);

// ---- the PC ---------------------------------------------------------------

/// A PC's id: 12 hex digits, made at random once.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PcId([u8; 12]);

impl PcId {
    pub fn parse(s: &str) -> Option<PcId> {
        let b: [u8; 12] = s.as_bytes().try_into().ok()?;
        b.iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            .then_some(PcId(b))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }

    /// The first six digits, which name what this PC made next to another's.
    pub fn short(&self) -> &str {
        &self.as_str()[..6]
    }

    /// The PC's folder in a song's.
    pub fn folder(&self) -> String {
        format!("{PREFIX}{}", self.as_str())
    }

    /// The PC whose folder `name` is. A copy a service made (`pc-… (1)`) is nobody's.
    pub fn of_folder(name: &str) -> Option<PcId> {
        PcId::parse(name.strip_prefix(PREFIX)?)
    }

    fn of_hash(text: &str) -> PcId {
        PcId::parse(&sha256_hex(text.as_bytes())[..12]).expect("hex digits")
    }
}

const PREFIX: &str = "pc-";

impl fmt::Display for PcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl fmt::Debug for PcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl From<PcId> for String {
    fn from(id: PcId) -> String {
        id.as_str().to_string()
    }
}
impl TryFrom<String> for PcId {
    type Error = String;
    fn try_from(s: String) -> Result<PcId, String> {
        PcId::parse(&s).ok_or_else(|| format!("`{s}` is not a PC's id"))
    }
}

/// 128 random bits in hex.
fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut seed = format!("{}-{}", now_ms(), std::process::id());
    for _ in 0..4 {
        // Each has keys of its own from the OS's random numbers.
        let h = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        seed.push_str(&format!("-{h:016x}"));
    }
    sha256_hex(seed.as_bytes())[..32].to_string()
}

/// The PC a session runs on, as its marks name it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Pc {
    pub id: PcId,
    /// The name shown on the other PCs.
    pub name: String,
}

static THIS: OnceLock<Arc<Pc>> = OnceLock::new();
static DEVICE: Mutex<Option<String>> = Mutex::new(None);

/// What tells this PC among those registered to operate it, for its marks: the hash of its
/// public key, never the key (the folder may be shared with people who have none). None while
/// the remote is not used.
pub fn set_device(device: Option<String>) {
    *DEVICE.lock().unwrap_or_else(PoisonError::into_inner) = device;
}

fn device() -> Option<String> {
    DEVICE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

impl Pc {
    pub fn new(id: PcId, name: impl Into<String>) -> Pc {
        Pc {
            id,
            name: name.into(),
        }
    }

    /// This PC. Its id is read (made the first time) once in a process, unless [`ID_VARIABLE`]
    /// gives it.
    pub fn this() -> Arc<Pc> {
        THIS.get_or_init(|| {
            let name = ["COMPUTERNAME", "HOSTNAME"]
                .iter()
                .find_map(|k| std::env::var(k).ok())
                .filter(|n| !n.trim().is_empty());
            let given = std::env::var(ID_VARIABLE).ok();
            let given = given.and_then(|id| PcId::parse(id.trim()));
            let id = given.or_else(|| kept_id(&id_folder())).unwrap_or_else(|| {
                // No file can be kept here: the same id every time all the same, or each run
                // would be a PC of its own and find the last one's song open elsewhere.
                let user = ["USERNAME", "USER"]
                    .iter()
                    .find_map(|k| std::env::var(k).ok())
                    .unwrap_or_default();
                PcId::of_hash(&format!("{}\n{user}", name.clone().unwrap_or_default()))
            });
            Arc::new(Pc::new(id, name.unwrap_or_else(|| "PC".into())))
        })
        .clone()
    }
}

/// The variable that gives a process its PC's id, so that one PC can be two for a test. No file
/// is then read or made.
pub const ID_VARIABLE: &str = "XIRIUS_PC_ID";

/// Where the id is kept: a folder that stays on this PC. The settings (`%APPDATA%`) may be
/// carried to another one, and two PCs with one id would each take the other's marks for their
/// own. `XIRIUS_CONFIG_DIR` has no say: a program given settings of its own (an AI's MCP server)
/// is still on this PC, where the OS's lock keeps it apart from the window.
fn id_folder() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Xirius"));
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library/Application Support/Xirius"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .map(|p| p.join("xirius"));
    base.unwrap_or_else(|| std::env::temp_dir().join("Xirius"))
}

/// The id in `dir/pc-id`, made there the first time. Of two processes that make it at once,
/// one's stands: the file appears whole, under its name, once.
fn kept_id(dir: &Path) -> Option<PcId> {
    let path = dir.join("pc-id");
    let read = || PcId::parse(std::fs::read_to_string(&path).ok()?.trim());
    if let Some(id) = read() {
        return Some(id);
    }
    std::fs::create_dir_all(dir).ok()?;
    let tmp = dir.join(format!("pc-id.tmp{}", random_hex()));
    std::fs::write(&tmp, &random_hex()[..12]).ok()?;
    // A link does not take the place of a file that is there. Where there are no links, or the
    // file there holds no id, a rename does.
    if std::fs::hard_link(&tmp, &path).is_err() && read().is_none() {
        let _ = std::fs::rename(&tmp, &path);
    }
    let _ = std::fs::remove_file(&tmp);
    read()
}

// ---- the marks --------------------------------------------------------------

/// Where a PC's history and versions are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    /// At the top of the song's folder, as before there were marks.
    Song,
    /// In the PC's own folder.
    Own,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opened {
    Open,
    Closed,
    /// Closed for another PC to go on: what it left is where the song goes on from.
    Handed,
}

/// What a PC that let the song go left, which tells whether all of it has come.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Last {
    /// The SHA-256 of the song handed over ([`song_hash`]). Of one closed, that of the file
    /// `project.json`: what was saved.
    pub sha256: String,
    /// When its last edit was made, or when it was saved.
    pub at_ms: u64,
    /// The version that keeps what was not saved there when the song handed over does not go on
    /// from it (another process had saved the song since), as the other PCs list it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aside: Option<String>,
    /// The SHA-256 of the file `project.json` the song handed over goes on from
    /// ([`super::Left::base`]): a save made since is another. None of one closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// `pc-<id>/open.json`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Mark {
    pub format: u32,
    pub pc: PcId,
    pub name: String,
    #[serde(default)]
    pub device: Option<String>,
    pub files: Files,
    pub turn: u64,
    /// This opening of the song, 128 random bits in hex.
    pub opening: String,
    pub state: Opened,
    /// None while the song is open, and after it was closed for another PC had taken it: what is
    /// saved may be that one's.
    #[serde(default)]
    pub left: Option<Last>,
    /// The number of the first version this opening may make in its place. The song goes on from
    /// a draft only when it is one of these: an older one is of an opening before, or was put
    /// aside as this one began. None goes on from any when this is missing.
    #[serde(default)]
    pub first_version: Option<u64>,
    /// When the song was opened or let go. No two marks are compared by it: only what the same PC
    /// saved, which its own clock timed, is before or after the song it handed over.
    #[serde(default)]
    pub at_ms: u64,
}

impl Mark {
    /// The greater is the holder's. Two PCs that did not see each other may take the same
    /// turn; the opening then decides, the same way on both.
    fn rank(&self) -> (u64, &str) {
        (self.turn, &self.opening)
    }

    pub fn beats(&self, other: &Mark) -> bool {
        self.rank() > other.rank()
    }

    pub fn place(&self) -> Place {
        match self.files {
            Files::Song => Place::Song,
            Files::Own => Place::Pc(self.pc),
        }
    }

    fn opened(pc: &Pc, place: Place, turn: u64, first_version: Option<u64>) -> Mark {
        Mark {
            format: FORMAT,
            pc: pc.id,
            name: pc.name.clone(),
            device: device(),
            files: if place == Place::Song {
                Files::Song
            } else {
                Files::Own
            },
            turn,
            opening: random_hex(),
            state: Opened::Open,
            left: None,
            first_version,
            at_ms: now_ms(),
        }
    }
}

/// The SHA-256 of the song as [`Last`] gives it.
pub fn song_hash(p: &crate::model::Project) -> String {
    sha256_hex(&serde_json::to_vec(p).unwrap_or_default())
}

fn mark_path(dir: &Path, pc: PcId) -> PathBuf {
    dir.join(pc.folder()).join(MARK)
}

/// The mark of `pc`. None when there is none, or it cannot be read (yet).
fn read_mark(dir: &Path, pc: PcId) -> Option<Mark> {
    mark_in(&fs::read(mark_path(dir, pc)).ok()?, pc)
}

/// The mark of `pc` that `bytes` hold. None when they are half of one.
fn mark_in(bytes: &[u8], pc: PcId) -> Option<Mark> {
    serde_json::from_slice::<Mark>(bytes)
        .ok()
        .filter(|m| m.pc == pc)
}

/// [`read_mark`] for a song about to be opened. A mark that is there but cannot be read (half
/// written, or held for a moment by the service that brings it) is tried for a while: taken for
/// none, the song would be opened and written to under the PC that has it.
fn read_mark_well(dir: &Path, pc: PcId) -> Option<Mark> {
    let until = Instant::now() + AGAIN_FOR;
    loop {
        let mark = read_mark(dir, pc);
        let gone = || matches!(fs::there(&mark_path(dir, pc)), Ok(false));
        if mark.is_some() || Instant::now() >= until || gone() {
            return mark;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The mark `pc` has on the disk, read here and now (its own, which no service brings). An error
/// when there is one that cannot be read.
pub(super) fn own_mark(dir: &Path, pc: PcId) -> CmdResult<Option<Mark>> {
    let mark = read_mark(dir, pc);
    if mark.is_none() && fs::there(&mark_path(dir, pc))? {
        return Err(CmdError::io("この PC の印を読み込めません"));
    }
    Ok(mark)
}

/// Writes `mark`. A service may have the old one open for a moment as it takes it up, which
/// refuses the rename: it is tried a few times.
pub(super) fn write_mark(dir: &Path, mark: &Mark) -> CmdResult<()> {
    let bytes = serde_json::to_vec_pretty(mark).map_err(|e| CmdError::io(e.to_string()))?;
    let path = mark_path(dir, mark.pc);
    let mut tries = 0;
    loop {
        match crate::store::write_inside(dir, &path, &bytes) {
            Err(e) if tries < 4 && e.io_kind == Some(std::io::ErrorKind::PermissionDenied) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20 << tries));
            }
            done => return done,
        }
    }
}

/// Whether another PC than this one ever opened the song in `dir`, or that cannot be told. Its
/// history may not have come yet, so what no state here names may still be in use there: nothing
/// is cleaned up without being asked.
pub fn shared(dir: &Path) -> bool {
    match pcs(dir) {
        Ok(all) => all.iter().any(|&pc| pc != Pc::this().id),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The PCs with a folder in the song's, whether or not their mark has come.
pub(crate) fn pcs(dir: &Path) -> std::io::Result<Vec<PcId>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        out.extend(entry?.file_name().to_str().and_then(PcId::of_folder));
    }
    out.sort_unstable();
    Ok(out)
}

/// [`pcs`] for a song about to be opened, tried for a while.
fn pcs_well(dir: &Path) -> std::io::Result<Vec<PcId>> {
    let until = Instant::now() + AGAIN_FOR;
    loop {
        match pcs(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
    }
}

/// The marks in a song's folder, as they were read.
#[derive(Clone, Default, Debug)]
pub struct Marks {
    /// Every PC with a folder there.
    pub pcs: Vec<PcId>,
    pub read: Vec<Mark>,
}

impl Marks {
    /// Reads them, each apart from the others: one that does not come keeps none waiting.
    ///
    /// Which PCs there are is waited for till the opening that asked is cancelled, and an error
    /// when it cannot be told: without it the song would be opened as if no other PC ever had
    /// it, and written to where the first PC writes.
    pub fn read(dir: &Path) -> CmdResult<Marks> {
        let at = dir.to_path_buf();
        let pcs = Apart::start(move || pcs_well(&at))
            .done()?
            .unwrap_or_else(|| pcs_well(dir))
            .map_err(|e| {
                CmdError::io(format!(
                    "{} を開いている PC を確かめられませんでした: {e}",
                    dir.display()
                ))
            })?;
        let until = Instant::now() + READ_LIMIT;
        let reads: Vec<_> = pcs
            .iter()
            .map(|&pc| {
                let at = dir.to_path_buf();
                Apart::start(move || read_mark_well(&at, pc))
            })
            .collect();
        let mut read = Vec::new();
        for r in reads {
            read.extend(r.wait(until)?.flatten());
        }
        Ok(Marks { pcs, read })
    }

    pub fn holder(&self) -> Option<&Mark> {
        self.read.iter().max_by(|a, b| a.rank().cmp(&b.rank()))
    }

    pub fn of(&self, pc: PcId) -> Option<&Mark> {
        self.read.iter().find(|m| m.pc == pc)
    }

    /// The holder's mark when it is another PC's than `me`.
    pub fn elsewhere(&self, me: PcId) -> Option<&Mark> {
        self.holder().filter(|m| m.pc != me)
    }
}

/// The mark of the PC that has the song in `dir` open, when it is another than `me` and has not
/// handed it over: what is asked before a song is opened. It may wait for the drive.
pub fn open_elsewhere(dir: &Path, me: PcId) -> CmdResult<Option<Mark>> {
    let marks = Marks::read(dir)?;
    let Some(m) = marks.elsewhere(me).filter(|m| m.state == Opened::Open) else {
        return Ok(None);
    };
    // Handed over the network, and its mark not come yet. One that cannot be read now is asked
    // about.
    let got = matches!(super::onward::received(dir, me, &m.opening), Ok(Some(_)));
    Ok((!got).then(|| m.clone()))
}

/// What a command or an opening is told while another PC has the song.
pub fn open_on(name: &str) -> CmdError {
    CmdError::conflict(format!(
        "この曲は {name} で開いたままです。Xirius の画面で開くと引き継げます"
    ))
}

// ---- reads that may not come back ---------------------------------------------

/// Work on a thread of its own, which the one that wants it waits for only so long. A file a
/// service has not brought yet is brought when it is read, and that may take minutes or fail;
/// the thread is then left to end by itself.
pub(super) struct Apart<T>(Option<mpsc::Receiver<T>>);

impl<T: Send + 'static> Apart<T> {
    pub(super) fn start(f: impl FnOnce() -> T + Send + 'static) -> Apart<T> {
        let (tx, rx) = mpsc::channel();
        let made = std::thread::Builder::new()
            .name("xirius-song-read".into())
            .spawn(move || {
                let _ = tx.send(f());
            });
        Apart(made.is_ok().then_some(rx))
    }

    /// What it gave, or none when it had not by `until`. An error once the opening is
    /// cancelled, however long the read still takes.
    pub(super) fn wait(self, until: Instant) -> CmdResult<Option<T>> {
        self.wait_for(Some(until))
    }

    /// [`Apart::wait`] for as long as it takes.
    fn done(self) -> CmdResult<Option<T>> {
        self.wait_for(None)
    }

    fn wait_for(self, until: Option<Instant>) -> CmdResult<Option<T>> {
        const STEP: Duration = Duration::from_millis(20);
        let Some(rx) = self.0 else { return Ok(None) };
        loop {
            super::opening::check()?;
            let left = until.map_or(STEP, |t| t.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(left.min(STEP)) {
                Ok(v) => return Ok(Some(v)),
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => {}
                Err(_) => return Ok(None),
            }
        }
    }
}

// ---- the watch ------------------------------------------------------------------

/// How long a wait for the marks sleeps at a time.
const STEP: Duration = Duration::from_millis(20);
/// The most that counts between two looks at an [`Awake`]: a busy PC wakes a sleep of [`STEP`]
/// within it, and one that slept, or a process that was stopped, does not.
const MOST: Duration = Duration::from_millis(100);

/// The time gone by while this process ran, as far as somebody waited in steps of [`STEP`]. What
/// goes by asleep does not count: the marks that came meanwhile have not been looked at yet.
struct Awake {
    at: Instant,
    ran: Duration,
}

impl Default for Awake {
    fn default() -> Awake {
        Awake {
            at: Instant::now(),
            ran: Duration::ZERO,
        }
    }
}

impl Awake {
    fn now(&mut self) -> Duration {
        let now = Instant::now();
        self.ran += now.saturating_duration_since(self.at).min(MOST);
        self.at = now;
        self.ran
    }
}

/// A mark as it was last read.
#[derive(Default)]
struct Seen {
    stamp: Option<Stamp>,
    mark: Option<Mark>,
    /// When it was read, until it has been read again [`super::STAMP_SETTLES`] later: a write
    /// in the same tick of a coarse clock leaves the same size and time.
    unsettled: Option<Instant>,
    /// A read that has not come back.
    reading: Option<(Option<Stamp>, mpsc::Receiver<Option<Mark>>)>,
}

#[derive(Default)]
struct Watch {
    /// Looks asked for, and the last of them a look that began after it has answered.
    asked: u64,
    answered: u64,
    awake: Awake,
    /// When the look under way began, by `awake`: how long it has been waited for.
    since: Option<Duration>,
    stopped: bool,
    /// The mark that beats this opening's.
    taken: Option<Mark>,
    looks: u64,
    reads: u64,
}

/// A song this process has open, as far as the other PCs are concerned: its mark, and a thread
/// that looks whether another PC has taken the song. Each look lists the song's folder and asks
/// for the size and time of the marks; a mark is read only when those changed. The thread ends
/// with the last one that has this.
pub struct Held(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    mine: Mark,
    /// The mark may be on the disk. It may not while the song it says this PC has is not in this
    /// PC's history: the PC that has it would let it go for one that cannot go on from there.
    claimed: AtomicBool,
    watch: Mutex<Watch>,
    wake: Condvar,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.lock().stopped = true;
        self.0.wake.notify_all();
    }
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Held({}, turn {})",
            self.mine().opening,
            self.mine().turn
        )
    }
}

impl Held {
    /// Takes the song in `store` for `pc`: its mark goes in, with the turn after the greatest
    /// there is. While another process of this PC has the song open and nobody has taken it
    /// since, this one joins that opening. The caller holds a lane there.
    ///
    /// A folder that cannot be written to has no mark, and the song opens all the same. Without
    /// `claim` none is written till [`Held::claim`].
    pub(super) fn take(store: &Store, pc: &Pc, marks: &Marks, claim: bool) -> Arc<Held> {
        let locked = store.lock_versions();
        // This PC's own mark as it is now: another of its processes may have written it.
        let own = own_mark(&store.dir, pc.id).ok().flatten();
        let own = own.or_else(|| marks.of(pc.id).cloned());
        let top = marks
            .read
            .iter()
            .filter(|m| m.pc != pc.id)
            .chain(&own)
            .max_by(|a, b| a.rank().cmp(&b.rank()));
        let joined = own.as_ref().filter(|m| {
            m.state == Opened::Open
                && top.is_some_and(|t| t.opening == m.opening)
                && super::lane::others_here(&store.dir, store.place, Some(store.lane_id()))
        });
        let mine = match joined {
            Some(m) => m.clone(),
            None => {
                // What the opening put aside is in the list by now.
                let first = store.own_versions().ok().map(|all| {
                    let numbers = all.iter().filter_map(VersionInfo::own_number);
                    numbers.max().unwrap_or(0) + 1
                });
                let turn = top.map_or(0, |t| t.turn) + 1;
                let mine = Mark::opened(pc, store.place, turn, first);
                if claim && locked.is_ok() {
                    let _ = write_mark(&store.dir, &mine);
                }
                mine
            }
        };
        drop(locked);
        let inner = Arc::new(Inner {
            dir: store.dir.clone(),
            mine,
            claimed: AtomicBool::new(claim),
            watch: Mutex::default(),
            wake: Condvar::new(),
        });
        let watched = inner.clone();
        let _ = std::thread::Builder::new()
            .name("xirius-holder".into())
            .spawn(move || watch(&watched));
        Arc::new(Held(inner))
    }

    pub fn mine(&self) -> &Mark {
        &self.0.mine
    }

    pub(super) fn claimed(&self) -> bool {
        self.0.claimed.load(Ordering::Acquire)
    }

    /// The song is in this PC's history now: the mark goes in. False when it could already, or
    /// another PC has taken the song meanwhile.
    pub(super) fn claim(&self) -> bool {
        let first = !self.0.claimed.swap(true, Ordering::AcqRel) && self.taken().is_none();
        if first {
            let _ = write_mark(&self.0.dir, &self.0.mine);
        }
        first
    }

    /// Is this opening's mark the one on the disk?
    pub(super) fn written(&self) -> bool {
        read_mark(&self.0.dir, self.0.mine.pc).is_some_and(|m| m.opening == self.0.mine.opening)
    }

    /// The mark of the opening that took the song from this one, as last seen. Reads nothing.
    /// It is this PC's own mark when it handed the song over from another of its processes.
    pub fn taken(&self) -> Option<Mark> {
        self.0.lock().taken.clone()
    }

    /// [`Held::taken`] after a look that begins now, waited for no longer than `limit`: past
    /// it, what was seen last answers. A look that was waited for that long is not waited for
    /// again.
    pub fn look(&self, limit: Duration) -> Option<Mark> {
        let mut w = self.0.lock();
        w.asked += 1;
        let ticket = w.asked;
        self.0.wake.notify_all();
        let until = w.awake.now() + limit;
        while w.answered < ticket && !w.stopped {
            let now = w.awake.now();
            if now >= until || w.since.is_some_and(|t| now - t > limit) {
                break;
            }
            w = self
                .0
                .wake
                .wait_timeout(w, STEP)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        w.taken.clone()
    }

    /// How many looks were made, and how many times a mark was read.
    pub fn looked(&self) -> (u64, u64) {
        let w = self.0.lock();
        (w.looks, w.reads)
    }

    /// Ends the watch. A look under way is given a moment, so that a folder about to be moved
    /// or removed is not open here; one that hangs is left.
    pub(super) fn stop(&self) {
        let mut w = self.0.lock();
        w.stopped = true;
        self.0.wake.notify_all();
        let _ = self
            .0
            .wake
            .wait_timeout_while(w, Duration::from_millis(200), |w| w.since.is_some());
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, Watch> {
        self.watch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes this opening's mark again when it is not there: the first try may have failed. A look
    /// may only have read it too late, and the song may be let go of by now, so it is read again
    /// under the lock the song is let go of with.
    fn write_again(&self) {
        if !self.claimed.load(Ordering::Acquire) {
            return;
        }
        let place = self.mine.place();
        // Where nothing can be locked it is written all the same: letting go then writes none.
        let _locked = Store::at(&self.dir, LaneId { place, k: 0 }).lock_versions();
        if self.lock().stopped {
            return;
        }
        let pc = self.mine.pc;
        let missing = match fs::read(mark_path(&self.dir, pc)) {
            Ok(bytes) => mark_in(&bytes, pc).is_none_or(|m| self.mine.beats(&m)),
            Err(e) => fs::none_there(e.kind()),
        };
        if missing {
            let _ = write_mark(&self.dir, &self.mine);
        }
    }
}

/// The thread of a [`Held`], until it is stopped.
fn watch(h: &Inner) {
    let mut seen: BTreeMap<PcId, Seen> = BTreeMap::new();
    let mut rewritten: Option<Instant> = None;
    let mut answered = 0;
    loop {
        let asked = {
            let mut w = h.lock();
            w.answered = answered;
            w.since = None;
            h.wake.notify_all();
            let (mut w, _) = h
                .wake
                .wait_timeout_while(w, LOOK_EVERY, |w| !w.stopped && w.asked == w.answered)
                .unwrap_or_else(PoisonError::into_inner);
            if w.stopped {
                return;
            }
            w.since = Some(w.awake.now());
            w.looks += 1;
            w.asked
        };
        let reads = look(&h.dir, &mut seen);
        let own = seen.get(&h.mine.pc).and_then(|s| s.mark.as_ref());
        if own.is_none_or(|m| h.mine.beats(m))
            && rewritten.is_none_or(|t| t.elapsed() >= REWRITE_EVERY)
        {
            rewritten = Some(Instant::now());
            h.write_again();
        }
        let taken = seen
            .values()
            .filter_map(|s| s.mark.as_ref())
            .filter(|m| {
                m.beats(&h.mine) || (m.opening == h.mine.opening && m.state == Opened::Handed)
            })
            .max_by(|a, b| a.rank().cmp(&b.rank()))
            .cloned();
        let mut w = h.lock();
        w.reads += reads;
        if taken.is_some() {
            w.taken = taken;
        }
        answered = asked;
    }
}

/// One look at the marks in `dir`; how many were read. A PC whose mark was seen keeps it when
/// the file goes or cannot be read: a song taken stays taken. The marks this look begins to read
/// have [`LOOK_LIMIT`] to come, together: a write that waits for the look gives them no less.
fn look(dir: &Path, seen: &mut BTreeMap<PcId, Seen>) -> u64 {
    for pc in pcs(dir).unwrap_or_default() {
        seen.entry(pc).or_default();
    }
    let mut begun = Vec::new();
    for (&pc, s) in seen.iter_mut().filter(|(_, s)| s.reading.is_none()) {
        let stamp = fs::metadata(mark_path(dir, pc)).ok().map(|m| Stamp {
            len: m.len(),
            modified: m.modified().ok(),
        });
        let settle = match s.unsettled {
            Some(at) => at.elapsed() >= super::STAMP_SETTLES,
            None => false,
        };
        if stamp.is_none() || (stamp == s.stamp && !settle) {
            continue;
        }
        begun.push(pc);
        let at = dir.to_path_buf();
        // On a thread of its own: one mark that does not come hides no other.
        if let Some(rx) = Apart::start(move || read_mark(&at, pc)).0 {
            s.reading = Some((stamp, rx));
        }
    }
    let mut awake = Awake::default();
    for (pc, s) in seen.iter_mut() {
        let Some((stamp, rx)) = &s.reading else {
            continue;
        };
        // Only the look that began the read waits for it.
        let got = loop {
            let mine = begun.contains(pc);
            let got = rx.recv_timeout(if mine { STEP } else { Duration::ZERO });
            let waits = mine && matches!(got, Err(RecvTimeoutError::Timeout));
            if !waits || awake.now() >= LOOK_LIMIT {
                break got;
            }
        };
        match got {
            Err(RecvTimeoutError::Timeout) => {}
            got => {
                let mark = got.ok().flatten();
                let again = *stamp == s.stamp && s.unsettled.is_some();
                s.stamp = *stamp;
                s.reading = None;
                // One that cannot be read is read again until it can.
                s.unsettled = (mark.is_none() || !again).then(Instant::now);
                if mark.is_some() {
                    s.mark = mark;
                }
            }
        }
    }
    begun.len() as u64
}

#[cfg(test)]
mod tests;
