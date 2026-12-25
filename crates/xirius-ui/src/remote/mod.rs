//! Operating this Xirius from another device, and another Xirius from this one (ARC-063,
//! ARC-064).
//!
//! [`Remote`] is what the screens read and press. It is off unless `remote.preview` is set in
//! the settings file by hand; while it is off it holds nothing (no keys, no endpoint, no timer,
//! nothing sent) and every list is empty.
//!
//! The host side lets a registered device operate the open song; the near side (this device
//! operating another) keeps a copy of the host's song for the screens to draw, sends the edits
//! and plays the sound the host sends back.
//!
//! Nothing here shows a key, a pairing code or a path of the host in `Debug` or in an error.

use std::fmt;
use std::time::{Duration, Instant};

pub use xirius_remote::{LinkState, OfflineReason};

pub mod view;

/// A registered device: one that may operate this one, or one this one may operate. Its
/// public key; shown short.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId(xirius_remote::PublicKey);

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceId")
            .field(&self.0.fmt_short().to_string())
            .finish()
    }
}

/// A row of the registered devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerRow {
    pub id: DeviceId,
    /// The name the device gave when it registered.
    pub name: String,
    /// When it registered, in seconds since the Unix epoch.
    pub added: u64,
    /// When it last connected, in seconds since the Unix epoch.
    pub last_seen: Option<u64>,
}

/// A pairing code open on this host, for the screen to show. The text is the secret; it is
/// left out of `Debug`.
pub struct OpenCode {
    text: String,
    until: Instant,
}

impl OpenCode {
    /// The code to read out or paste on the other device.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// How long the code stays good, zero once it has run out.
    pub fn left(&self, now: Instant) -> Duration {
        self.until.saturating_duration_since(now)
    }
}

impl fmt::Debug for OpenCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenCode").finish_non_exhaustive()
    }
}

/// Why something asked of [`Remote`] was not done, for the screen to say.
#[derive(Debug)]
pub enum RemoteError {
    /// Remote control is off on this device.
    Off,
    /// The pasted code is not a pairing code, or is from a newer Xirius.
    Code(xirius_remote::CodeError),
    /// Redeeming the code failed.
    Pair(xirius_remote::PairError),
    /// The link or the store of devices failed.
    Link(xirius_remote::LinkError),
    /// No registered device has this id.
    Unknown,
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Off => f.write_str("遠隔操作は切になっています"),
            RemoteError::Code(e) => e.fmt(f),
            RemoteError::Pair(e) => e.fmt(f),
            RemoteError::Link(e) => e.fmt(f),
            RemoteError::Unknown => f.write_str("登録されていない端末です"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// How a link reaches the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Straight to the host's address.
    Direct,
    /// Through the relay server.
    Relay,
}

/// The link to the host this device operates, for the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkView {
    pub host: DeviceId,
    pub state: LinkState,
    /// When the next attempt starts, while [`LinkState::Reconnecting`] waits.
    pub retry_at: Option<Instant>,
    /// How the link reaches the host, while it is ready.
    pub route: Option<Route>,
    /// Edits that were waiting for the host's answer when the link was lost, and were dropped.
    pub dropped: usize,
}

/// A song of the host's recent list. Only its name and time are sent; the host opens it by its
/// number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongRow {
    pub number: u32,
    pub name: String,
    /// When it was last saved, in seconds since the Unix epoch.
    pub saved: u64,
}

/// How far opening a song of the host has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// The host is opening the song; nothing has arrived yet.
    Asked,
    /// The song is arriving: `received` of `total` bytes.
    Song { received: u64, total: u64 },
    /// The song is shown and plays; the plug-ins' states and the like still arrive.
    Extras { received: u64, total: u64 },
}

/// A question the host's song asks before it is replaced, shown on this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// The song open on the host has changes not saved: 「変更を保存しますか」.
    Unsaved { name: String, new_song: bool },
}

/// Remote control on this device: the host side and the near side. See the module.
#[derive(Debug, Default)]
pub struct Remote {}

impl Remote {
    /// Whether remote control is on and running on this device.
    pub fn available(&self) -> bool {
        false
    }

    // ---- This device as a host ----

    /// Whether registered devices may connect.
    pub fn accepting(&self) -> bool {
        false
    }

    /// Lets registered devices connect, or turns them away (closing the one connected).
    pub fn set_accepting(&mut self, _on: bool) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// Opens a new pairing code, replacing the one open.
    pub fn open_code(&mut self) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// The pairing code open now.
    pub fn code(&self) -> Option<&OpenCode> {
        None
    }

    /// Throws the open pairing code away.
    pub fn close_code(&mut self) {}

    /// The devices that may operate this one.
    pub fn devices(&self) -> Vec<PeerRow> {
        Vec::new()
    }

    /// Stops a device from operating this one, closing its link if it is connected.
    pub fn revoke(&mut self, _id: DeviceId) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// The devices registered since the last call, to tell the user.
    pub fn take_new_devices(&mut self) -> Vec<PeerRow> {
        Vec::new()
    }

    /// The name of the device operating this one now.
    pub fn operator(&self) -> Option<String> {
        None
    }

    /// 「ここで操作する」: answers what the operating device is waiting for, closes its link and
    /// gives the song, the sound output and the input back to this device.
    pub fn take_back(&mut self) {}

    // ---- This device operating a host ----

    /// The hosts this device may operate.
    pub fn hosts(&self) -> Vec<PeerRow> {
        Vec::new()
    }

    /// Removes a host from the list, closing the link to it.
    pub fn forget_host(&mut self, _id: DeviceId) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// Starts redeeming a pasted pairing code. A code that cannot be read is refused at once;
    /// otherwise the outcome comes from [`Remote::take_paired`].
    pub fn pair(&mut self, _text: &str) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// Whether a code is being redeemed.
    pub fn pairing(&self) -> bool {
        false
    }

    /// The outcome of the code redeemed last, once.
    pub fn take_paired(&mut self) -> Option<Result<PeerRow, RemoteError>> {
        None
    }

    /// Starts operating a host, closing the link to another.
    pub fn connect(&mut self, _id: DeviceId) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// Stops operating the host.
    pub fn disconnect(&mut self) {}

    /// The link to the host, while there is one.
    pub fn link(&self) -> Option<&LinkView> {
        None
    }

    /// The host's recent songs.
    pub fn songs(&self) -> &[SongRow] {
        &[]
    }

    /// Asks the host to open a song of its recent list.
    pub fn open_song(&mut self, _number: u32) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// Asks the host to open a new song.
    pub fn new_song(&mut self) -> Result<(), RemoteError> {
        Err(RemoteError::Off)
    }

    /// How far opening a song has come, while it opens.
    pub fn opening(&self) -> Option<Opening> {
        None
    }

    /// What the host asks before it replaces its song.
    pub fn question(&self) -> Option<&Question> {
        None
    }

    /// Answers [`Remote::question`].
    pub fn answer(&mut self, _choice: crate::unsaved::Choice) {}
}
