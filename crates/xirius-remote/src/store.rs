//! The device key, the registered devices, and whether they may connect.
//!
//! Nothing here touches the disk until it is asked to: [`Store::new`] only remembers the folder,
//! and the key is made by the first [`Store::device_key_or_create`]. The files are readable by
//! the current user only, kept the way the MCP endpoint's token is (MCP-007).

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use iroh::{PublicKey, RelayUrl, SecretKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

const KEY_FILE: &str = "key";
const ALLOWED_FILE: &str = "allowed.json";
const HOSTS_FILE: &str = "hosts.json";
const LOCK_FILE: &str = "lock";
const RESUME_FILE: &str = "resume.json";
const ACCEPTING_FILE: &str = "accepting.json";
/// Whether devices may connect is a few bytes; anything larger is not ours.
const ACCEPTING_LIMIT: u64 = 1024;
/// A list is a few hundred bytes per device; anything this large is not one of ours.
const LIST_LIMIT: u64 = 1 << 20;
/// A note older than this is not an update's: it is thrown away unread.
pub const RESUME_FOR: u64 = 15 * 60;
/// The longest device name kept, in characters.
pub const NAME_LIMIT: usize = 64;

/// The folder the remote files live in: `Xirius/remote` under the same base as the MCP
/// endpoint (`%LOCALAPPDATA%` on Windows, `~/Library/Application Support` on macOS, the XDG
/// state folder elsewhere).
pub fn default_dir() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base =
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")));
    Ok(base
        .ok_or_else(|| io::Error::other("遠隔の保存先が見つかりません"))?
        .join("Xirius")
        .join("remote"))
}

/// The folder holding this device's key and its two lists: the devices allowed to operate this
/// one, and the hosts this one can operate.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Remembers the folder. Creates nothing.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Store { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// This device's key, if one was made.
    pub fn device_key(&self) -> io::Result<Option<SecretKey>> {
        let file = match private_file(&self.dir.join(KEY_FILE), false) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::with_capacity(33);
        let read = file.take(33).read_to_end(&mut bytes);
        let key = match (read, <[u8; 32]>::try_from(bytes.as_slice())) {
            (Ok(_), Ok(mut raw)) => {
                let key = SecretKey::from_bytes(&raw);
                raw.zeroize();
                Ok(Some(key))
            }
            (Err(e), _) => Err(e),
            (Ok(_), Err(_)) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "端末の鍵のファイルが壊れています",
            )),
        };
        bytes.zeroize();
        key
    }

    /// This device's key, made and saved the first time.
    pub fn device_key_or_create(&self) -> io::Result<SecretKey> {
        if let Some(key) = self.device_key()? {
            return Ok(key);
        }
        fs::create_dir_all(&self.dir)?;
        let key = SecretKey::generate();
        let mut raw = key.to_bytes();
        let path = self.dir.join(KEY_FILE);
        let temp = temp_path(&path)?;
        let written = (|| {
            let mut file = private_file(&temp, true)?;
            file.write_all(&raw)?;
            file.sync_all()?;
            drop(file);
            // A link does not replace a key another instance saved first.
            fs::hard_link(&temp, &path)
        })();
        raw.zeroize();
        let _ = fs::remove_file(&temp);
        match written {
            Ok(()) => Ok(key),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self
                .device_key()?
                .ok_or_else(|| io::Error::other("端末の鍵を読めません")),
            Err(e) => Err(e),
        }
    }

    /// The devices that may operate this one. Missing means none.
    pub fn allowed(&self) -> io::Result<PeerList> {
        read_list(&self.dir.join(ALLOWED_FILE))
    }

    pub fn save_allowed(&self, list: &PeerList) -> io::Result<()> {
        write_list(&self.dir, &self.dir.join(ALLOWED_FILE), list)
    }

    /// The hosts this device can operate. Missing means none.
    pub fn hosts(&self) -> io::Result<PeerList> {
        read_list(&self.dir.join(HOSTS_FILE))
    }

    pub fn save_hosts(&self, list: &PeerList) -> io::Result<()> {
        write_list(&self.dir, &self.dir.join(HOSTS_FILE), list)
    }

    /// Whether registered devices may connect, as the person last set it. Off when it was
    /// never saved, or the file cannot be read, is broken or is too large.
    pub fn accepting(&self) -> bool {
        let Ok(file) = private_file(&self.dir.join(ACCEPTING_FILE), false) else {
            return false;
        };
        let mut text = Vec::new();
        if file
            .take(ACCEPTING_LIMIT + 1)
            .read_to_end(&mut text)
            .is_err()
            || text.len() as u64 > ACCEPTING_LIMIT
        {
            return false;
        }
        serde_json::from_slice::<Accepting>(&text).is_ok_and(|a| a.on)
    }

    /// Keeps whether registered devices may connect, for [`Store::accepting`].
    pub fn save_accepting(&self, on: bool) -> io::Result<()> {
        write_list(&self.dir, &self.dir.join(ACCEPTING_FILE), &Accepting { on })
    }

    /// What was left of the remote link when Xirius last closed, for deciding whether it opens
    /// again as Xirius starts. Reads only: a folder that is not there is not made. It waits for
    /// the disk: not for the screen's thread.
    pub fn kept(&self) -> Kept {
        Kept {
            accepting: self.accepting(),
            // A list that cannot be read is one somebody uses: opening the link says why.
            hosts: self.hosts().map_or(true, |l| !l.peers().is_empty()),
        }
    }

    /// Leaves the note an update asked from another device reads as Xirius starts again
    /// (ARC-066).
    pub fn save_resume(&self, note: &Resume) -> io::Result<()> {
        write_list(&self.dir, &self.dir.join(RESUME_FILE), note)
    }

    /// Throws the note away (the update did not go ahead).
    pub fn drop_resume(&self) -> io::Result<()> {
        match fs::remove_file(self.dir.join(RESUME_FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Takes the note once: it is gone after this. `None` when there is none, it cannot be
    /// read, or it is older than [`RESUME_FOR`] (`now` in seconds since the Unix epoch).
    pub fn take_resume(&self, now: u64) -> Option<Resume> {
        let path = self.dir.join(RESUME_FILE);
        let file = private_file(&path, false).ok()?;
        let mut text = Vec::new();
        let read = file.take(LIST_LIMIT + 1).read_to_end(&mut text);
        let _ = fs::remove_file(&path);
        read.ok()?;
        let note: Resume = serde_json::from_slice(&text).ok()?;
        (note.at <= now && now - note.at <= RESUME_FOR).then_some(note)
    }

    /// Takes the folder for this process, so a second Xirius cannot write the lists from an
    /// older copy (and drop a revocation). `None` if another process or endpoint holds it.
    pub(crate) fn lock(&self) -> io::Result<Option<DirLock>> {
        fs::create_dir_all(&self.dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(DirLock(Mutex::new(Some(file))))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// What [`Store::kept`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// Registered devices may connect.
    pub accepting: bool,
    /// A host this device may operate is registered (or the list cannot be read).
    pub hosts: bool,
}

impl Kept {
    /// Whether the remote link opens as Xirius starts. The devices allowed do not count: with
    /// accepting off none of them may connect.
    pub fn used(self) -> bool {
        self.accepting || self.hosts
    }
}

/// The folder's lock, released by [`DirLock::release`] or when dropped.
pub(crate) struct DirLock(Mutex<Option<File>>);

impl DirLock {
    pub(crate) fn release(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// Whether a key may connect on `xirius-remote/1`. A revoked key is refused until it redeems a
/// new pairing code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Allowed,
    Revoked,
    Unknown,
}

/// A registered device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub key: PublicKey,
    /// Shown to the person. Control characters are dropped ([`clean_name`]).
    pub name: String,
    /// Seconds since the Unix epoch.
    pub added: u64,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub last_seen: Option<u64>,
    /// Kept with a mark rather than removed, so the key stays refused until it pairs again.
    #[serde(default)]
    pub revoked: bool,
    /// The relay the host was reached through (hosts only; empty with the default relays, which
    /// are found again through the DNS).
    #[serde(default)]
    pub relay: Option<RelayUrl>,
}

/// A list of registered devices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerList {
    #[serde(default)]
    peers: Vec<Peer>,
}

impl PeerList {
    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    pub fn get(&self, key: &PublicKey) -> Option<&Peer> {
        self.peers.iter().find(|p| p.key == *key)
    }

    pub fn standing(&self, key: &PublicKey) -> Standing {
        match self.get(key) {
            Some(p) if p.revoked => Standing::Revoked,
            Some(_) => Standing::Allowed,
            None => Standing::Unknown,
        }
    }

    /// Registers a key, or renames it if it is already registered. Called only after a valid
    /// pairing code was redeemed, so a revoked key is registered again: the mark is removed and
    /// `added` is today.
    pub fn add(&mut self, key: PublicKey, name: &str, relay: Option<RelayUrl>) -> &Peer {
        let name = clean_name(name);
        let at = match self.peers.iter().position(|p| p.key == key) {
            Some(i) => i,
            None => {
                self.peers.push(Peer {
                    key,
                    name: String::new(),
                    added: now(),
                    last_seen: None,
                    revoked: false,
                    relay: None,
                });
                self.peers.len() - 1
            }
        };
        let p = &mut self.peers[at];
        if p.revoked {
            p.revoked = false;
            p.added = now();
        }
        p.name = name;
        p.relay = relay;
        p
    }

    /// Marks a key revoked. `false` if it was not registered.
    pub fn revoke(&mut self, key: &PublicKey) -> bool {
        match self.peers.iter_mut().find(|p| p.key == *key) {
            Some(p) => {
                p.revoked = true;
                true
            }
            None => false,
        }
    }

    /// Takes a key off the list. `false` if it was not on it.
    pub fn remove(&mut self, key: &PublicKey) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.key != *key);
        self.peers.len() != before
    }

    /// Records that a key connected now.
    pub fn touch(&mut self, key: &PublicKey) {
        if let Some(p) = self.peers.iter_mut().find(|p| p.key == *key) {
            p.last_seen = Some(now());
        }
    }

    /// Updates where a host was reached.
    pub fn set_relay(&mut self, key: &PublicKey, relay: Option<RelayUrl>) {
        if let Some(p) = self.peers.iter_mut().find(|p| p.key == *key) {
            p.relay = relay;
        }
    }
}

/// A device's name as shown: control and direction-override characters removed, trimmed, and
/// at most [`NAME_LIMIT`] characters.
pub fn clean_name(name: &str) -> String {
    let bidi = |c: char| matches!(c as u32, 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069);
    name.chars()
        .filter(|&c| !c.is_control() && !bidi(c))
        .collect::<String>()
        .trim()
        .chars()
        .take(NAME_LIMIT)
        .collect()
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn read_list(path: &Path) -> io::Result<PeerList> {
    let file = match private_file(path, false) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(PeerList::default()),
        Err(e) => return Err(e),
    };
    let mut text = Vec::new();
    file.take(LIST_LIMIT + 1).read_to_end(&mut text)?;
    if text.len() as u64 > LIST_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "登録した端末の一覧が大きすぎます",
        ));
    }
    serde_json::from_slice(&text)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "登録した端末の一覧を読めません"))
}

/// The file of [`Store::accepting`].
#[derive(Serialize, Deserialize)]
struct Accepting {
    on: bool,
}

/// What Xirius, closed to put in an update another device asked for, picks up as it starts
/// again (ARC-066): it takes devices again, and the device that asked opens the song.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    /// The version that closed: starting again in it means the update did not take.
    pub from: String,
    /// When it closed, in seconds since the Unix epoch.
    pub at: u64,
}

/// Seconds since the Unix epoch, as the notes keep time.
pub fn now_secs() -> u64 {
    now()
}

fn write_list<T: Serialize>(dir: &Path, path: &Path, list: &T) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let text = serde_json::to_vec_pretty(list).map_err(io::Error::other)?;
    let temp = temp_path(path)?;
    let result = (|| {
        let mut file = private_file(&temp, true)?;
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn temp_path(path: &Path) -> io::Result<PathBuf> {
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| io::Error::other("乱数を得られません"))?;
    Ok(path.with_extension(format!("{}.tmp", data_encoding::HEXLOWER.encode(&nonce))))
}

/// Opens a file only the current user can read, narrowing its permissions even if they were
/// widened. The same protection as the MCP endpoint's file (xirius-ui, MCP-007).
pub(crate) fn private_file(path: &Path, new: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    if new {
        opts.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // WRITE_DAC permits replacing the inherited ACL before writing any secret.
        opts.access_mode(0x80000000 | 0x40000000 | 0x00040000);
    }
    let file = opts.open(path)?;
    protect(&file)?;
    Ok(file)
}

#[cfg(unix)]
fn protect(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn protect(file: &File) -> io::Result<()> {
    use std::{os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree},
        Security::{Authorization::*, *},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // All buffers and handles live through their native calls. The ACL contains only
    // this process user's SID and disables inheritance, including on existing files.
    unsafe {
        let mut token = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut bytes = 0;
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut bytes);
        let mut buf = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), bytes, &mut bytes);
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(error);
        }
        let sid = (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let mut text = ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid_text = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid_text})")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut descriptor = ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ok = SetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if ok == 0 {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("remote"));
        (dir, store)
    }

    #[test]
    fn the_key_is_made_once_and_read_back() {
        let (_d, store) = store();
        assert!(store.device_key().unwrap().is_none());
        assert!(!store.dir().exists());
        let made = store.device_key_or_create().unwrap();
        let again = store.device_key_or_create().unwrap();
        assert_eq!(made.public(), again.public());
        assert_eq!(store.device_key().unwrap().unwrap().public(), made.public());
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(store.dir()).unwrap().count(), 1);
    }

    #[test]
    fn a_damaged_key_is_an_error_that_shows_no_bytes() {
        let (_d, store) = store();
        store.device_key_or_create().unwrap();
        fs::write(store.dir().join(KEY_FILE), [7u8; 31]).unwrap();
        let e = store.device_key().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(!format!("{e} {e:?}").contains("7, 7"));
        assert!(store.device_key_or_create().is_err());
    }

    #[test]
    fn debug_shows_no_key_and_no_folder() {
        let (_d, store) = store();
        let key = store.device_key_or_create().unwrap();
        let shown = format!("{store:?} {key:?}");
        assert!(!shown.contains(&data_encoding::HEXLOWER.encode(&key.to_bytes())));
        assert!(!shown.contains("remote"));
    }

    #[test]
    fn the_lists_keep_names_dates_and_revocations() {
        let (_d, store) = store();
        assert!(store.allowed().unwrap().peers().is_empty());
        let a = SecretKey::generate().public();
        let b = SecretKey::generate().public();
        let mut list = PeerList::default();
        assert_eq!(list.add(a, "  laptop\u{202E}\n ", None).name, "laptop");
        list.add(b, "tablet", None);
        list.touch(&a);
        assert!(list.revoke(&b));
        assert!(!list.revoke(&SecretKey::generate().public()));
        store.save_allowed(&list).unwrap();
        let read = store.allowed().unwrap();
        assert_eq!(read, list);
        assert_eq!(read.get(&a).unwrap().name, "laptop");
        assert!(read.get(&a).unwrap().last_seen.is_some());
        assert!(read.get(&a).unwrap().added > 0);
        assert_eq!(read.standing(&a), Standing::Allowed);
        assert_eq!(read.standing(&b), Standing::Revoked);
        assert_eq!(
            read.standing(&SecretKey::generate().public()),
            Standing::Unknown
        );
        assert!(store.hosts().unwrap().peers().is_empty());

        // Adding again (after a new pairing code) registers the revoked key anew.
        let mut list = read;
        let again = list.add(b, "tablet 2", None).clone();
        assert!(!again.revoked);
        assert_eq!(again.name, "tablet 2");
        assert_eq!(list.standing(&b), Standing::Allowed);
        assert_eq!(list.peers().len(), 2);
    }

    #[test]
    fn the_folder_is_held_by_one_at_a_time() {
        let (_d, store) = store();
        let first = store.lock().unwrap().unwrap();
        assert!(store.lock().unwrap().is_none());
        assert!(Store::new(store.dir()).lock().unwrap().is_none());
        first.release();
        let again = store.lock().unwrap().unwrap();
        drop(again);
        assert!(store.lock().unwrap().is_some());
    }

    #[test]
    fn broken_and_oversized_lists_are_errors() {
        let (_d, store) = store();
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(store.dir().join(ALLOWED_FILE), b"{\"peers\":[{").unwrap();
        assert_eq!(
            store.allowed().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::write(
            store.dir().join(ALLOWED_FILE),
            vec![b' '; LIST_LIMIT as usize + 1],
        )
        .unwrap();
        assert_eq!(
            store.allowed().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn an_update_s_note_is_read_once_and_not_when_old_or_broken() {
        let (_d, store) = store();
        let now = 1_000_000;
        assert_eq!(store.take_resume(now), None);
        let note = Resume {
            from: "1.1.0".into(),
            at: now - 60,
        };
        store.save_resume(&note).unwrap();
        assert_eq!(store.take_resume(now), Some(note.clone()));
        assert_eq!(store.take_resume(now), None, "once");
        // Older than a quarter of an hour, or from a clock ahead: not an update's.
        for at in [now - RESUME_FOR - 1, now + 5] {
            store.save_resume(&Resume { at, ..note.clone() }).unwrap();
            assert_eq!(store.take_resume(now), None);
            assert!(!store.dir().join(RESUME_FILE).exists(), "thrown away");
        }
        fs::write(store.dir().join(RESUME_FILE), b"{\"from\":").unwrap();
        assert_eq!(store.take_resume(now), None);
        assert!(!store.dir().join(RESUME_FILE).exists());
        store.save_resume(&note).unwrap();
        store.drop_resume().unwrap();
        store.drop_resume().unwrap();
        assert_eq!(store.take_resume(now), None);
    }

    #[test]
    fn accepting_is_kept_and_off_when_missing_broken_or_too_large() {
        let (_d, store) = store();
        assert!(!store.accepting());
        assert!(!store.dir().exists(), "reading makes nothing");
        store.save_accepting(true).unwrap();
        assert!(store.accepting());
        store.save_accepting(false).unwrap();
        assert!(!store.accepting());
        let path = store.dir().join(ACCEPTING_FILE);
        for broken in [
            &b"{\"on\":"[..],
            b"true",
            b"{\"on\":1}",
            format!("{{\"on\":true{}}}", " ".repeat(2048)).as_bytes(),
        ] {
            fs::write(&path, broken).unwrap();
            assert!(!store.accepting());
        }
        // Saved again, it is read again.
        store.save_accepting(true).unwrap();
        assert!(store.accepting());
    }

    #[test]
    fn names_lose_control_and_direction_characters_and_are_cut() {
        assert_eq!(clean_name("\u{1b}[31mstudio\u{7}"), "[31mstudio");
        assert_eq!(clean_name("a\u{2066}b\u{200F}c"), "abc");
        assert_eq!(clean_name(&"x".repeat(500)).chars().count(), NAME_LIMIT);
        assert_eq!(clean_name("   "), "");
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_owner_only_even_after_permissions_were_widened() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, store) = store();
        store.device_key_or_create().unwrap();
        let path = store.dir().join(KEY_FILE);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        store.device_key().unwrap().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_key_file_acl_is_protected_and_grants_only_the_current_user() {
        use std::{os::windows::io::AsRawHandle, ptr};
        use windows_sys::Win32::{
            Foundation::{CloseHandle, LocalFree},
            Security::{Authorization::*, *},
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        let (_d, store) = store();
        store.device_key_or_create().unwrap();
        let file = private_file(&store.dir().join(KEY_FILE), false).unwrap();
        unsafe {
            let mut token = ptr::null_mut();
            assert_ne!(
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
                0
            );
            let mut bytes = 0;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut bytes);
            let mut buf = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
            let ok =
                GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), bytes, &mut bytes);
            CloseHandle(token);
            assert_ne!(ok, 0);
            let user = (*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid;
            let mut acl = ptr::null_mut();
            let mut sd = ptr::null_mut();
            assert_eq!(
                GetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut acl,
                    ptr::null_mut(),
                    &mut sd
                ),
                0
            );
            let mut control = 0;
            let mut revision = 0;
            assert_ne!(
                GetSecurityDescriptorControl(sd, &mut control, &mut revision),
                0
            );
            assert_ne!(control & SE_DACL_PROTECTED, 0);
            assert!(!acl.is_null());
            assert_eq!((*acl).AceCount, 1);
            let mut ace = ptr::null_mut();
            assert_ne!(GetAce(acl, 0, &mut ace), 0);
            let ace = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!(ace.Header.AceType, 0);
            assert_ne!(
                EqualSid(user, ptr::addr_of!(ace.SidStart).cast_mut().cast()),
                0
            );
            LocalFree(sd);
        }
    }
}
