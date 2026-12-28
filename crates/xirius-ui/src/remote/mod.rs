//! Operating this Xirius from another device, and another Xirius from this one (ARC-063,
//! ARC-064).
//!
//! [`Remote`] is what the screens read and press. The device (its key, its folder, its endpoint)
//! opens only on a PC that uses it: as Xirius starts, where other PCs were let operate this one
//! or a host is registered; and otherwise once the person turns 「ほかの PC からの操作を許可」 on
//! or presses 「追加」 with a code. Until then it holds nothing (no key, no folder, no socket, no
//! timer, nothing sent) and every list is empty. Opened, it stays open until Xirius closes.
//!
//! The host side lets a registered device operate the open song; the near side (this device
//! operating another) keeps a copy of the host's song for the screens to draw, sends the edits
//! and plays the sound the host sends back.
//!
//! Nothing here shows a key, a pairing code or a path of the host in `Debug` or in an error.

use std::fmt;
use std::time::{Duration, Instant};

pub use xirius_remote::{LinkState, OfflineReason};

use wire::Wire as _;

pub(crate) mod awake;
pub(crate) mod far;
pub(crate) mod host;
pub(crate) mod knobs;
pub(crate) mod link;
pub(crate) mod more;
pub(crate) mod near;
pub(crate) mod net;
pub(crate) mod sound;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod update;
pub mod view;
pub(crate) mod wire;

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
    /// The round trip to the host as the connection measured it, while it is ready and has one.
    pub rtt: Option<Duration>,
    /// Since when the host has said nothing, once that has gone on for
    /// [`xirius_remote::proto::SILENT_AFTER`] on a link that is up: the host does not answer
    /// (its screen held up, or the link about to be found lost), and no edit is taken.
    pub silent_since: Option<Instant>,
}

/// A song of the host's recent list. Only its name and time are sent; the host opens it by its
/// number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SongRow {
    pub number: u32,
    pub name: String,
    /// When it was last saved, in seconds since the Unix epoch.
    pub saved: u64,
    /// The host's mark of where it is kept.
    pub(crate) place: u64,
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
    /// The host could not open it (why was said, without a path): the start screen stays,
    /// until another song is asked for.
    Failed,
}

/// A question the host's song asks before it is replaced, shown on this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// The song open on the host has changes not saved: 「変更を保存しますか」.
    Unsaved { name: String, new_song: bool },
    /// The song asked for is open on `pc`, which does not close it now when there is a `why`
    /// (PRJ-036).
    Elsewhere {
        name: String,
        pc: String,
        why: Option<String>,
    },
}

/// Which song is open on a host, as another device's copy of it knows it (ARC-065): new for
/// each song opened or made there ([`crate::studio::Studio::song_replaced_with`]), and each
/// time Xirius starts. A copy of another song, or of one the host may have forgotten edits
/// of, sends none of its edits again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SongMark(pub(crate) u64);

impl Default for SongMark {
    fn default() -> SongMark {
        SongMark(xirius_remote::proto::new_mark())
    }
}

/// Remote control on this device: the host side and the near side. See the module.
#[derive(Default)]
pub struct Remote {
    /// The device and its links; `None` until it opens.
    net: Option<Box<net::Net>>,
    /// Why remote control could not start.
    failed: Option<String>,
    /// Another device operates this one.
    pub(crate) host: Option<link::HostLink>,
    /// It uses a song: kept here too, as the link is out of [`Remote::host`] while it steps.
    in_use: bool,
    /// The last edit another device's copy had run here: kept across its links, so an edit it
    /// sends again after the link came back runs only if it did not before (ARC-065).
    pub(crate) ran: Option<xirius_remote::proto::Ran>,
    /// The song open on this device, as another device's copy of it knows it.
    pub(crate) song_mark: SongMark,
    /// This device operates another.
    pub(crate) near: Option<link::NearLink>,
    /// The host that took its song back while this device operated it: the song stays shown
    /// under its card, until this device takes it again or lets it go.
    kept: Option<DeviceId>,
    /// 「ここで操作する」 was pressed: the next step ends the session.
    take_back: bool,
    /// The link of the device that operated this one, its song taken back as this window
    /// closes ([`crate::studio::Studio::take_back_to_close`]): it says why it ends once the
    /// close goes through or stops.
    parting: Option<Box<dyn wire::Wire>>,
    /// When the song last moved on, from a frame or from the timer: they never both move it
    /// on within [`STEP`].
    advanced_at: Option<Instant>,
    code: Option<OpenCode>,
    new_devices: Vec<PeerRow>,
    paired: Option<Result<PeerRow, RemoteError>>,
    view: Option<LinkView>,
    /// The computer does not sleep by itself while it is operated.
    awake: Option<awake::Awake>,
    /// The peaks, meters, lists and plugins sent while operated ([`more`]).
    pub(crate) served: more::host::Served,
    /// The host's peaks, meters, lists and plugins while operating it ([`more`]).
    pub(crate) far: more::near::Far,
    /// The whole songs that came from a host, over every link: how the screen knows the song it
    /// asked for is here, however quickly it came.
    pub(crate) wholes: u64,
    /// Where a song never saved goes, being saved as another device asked.
    pub(crate) first_save: Option<std::path::PathBuf>,
    /// Where such a song was saved, until the other device is told.
    pub(crate) saved: Option<std::path::PathBuf>,
    /// When the save refused last was said, if it still was as the host was asked to save its
    /// song ([`Studio::far_saved`](crate::studio::Studio::far_saved)).
    pub(crate) refused_before: Option<Instant>,
    /// Updates other devices asked of this one ([`update`]).
    pub(crate) serving: update::host::Serving,
    /// The update this device asked of a host, followed ([`update`]).
    pub(crate) following: Option<update::near::Following>,
    /// The song to open again on the host, which started again (for its update, or after it
    /// went down), and since when.
    pub(crate) reopen: Option<(update::near::Wanted, Instant)>,
    /// How the device opens here ([`crate::studio::Studio::remote_start_tick`]); `None` in a
    /// script's window, which never opens it.
    opener: Option<Opener>,
    /// What was asked before the device was up, done once it is.
    asked: Asked,
}

/// Where the device keeps its files, and how it starts: the window's on the network with this
/// person's folder; a test's on this machine, in a folder of its own.
pub(crate) struct Starter {
    /// The folder, not made yet; `Err` where there is no place for it.
    pub(crate) store: Result<xirius_remote::Store, String>,
    pub(crate) net: StartNet,
}

/// Starts the device with the settings, keeping its files in the store.
pub(crate) type StartNet =
    Box<dyn Fn(xirius_remote::Settings, xirius_remote::Store) -> Result<net::Net, String>>;

/// How the device opens, and how far deciding it as the window opened has come.
struct Opener {
    starter: Starter,
    at_start: AtStart,
    /// Registered devices could connect when Xirius last closed: what the switch shows until
    /// the device is up.
    kept_accepting: bool,
    /// The window drives remote control already.
    driven: bool,
}

/// Whether the device opens as Xirius starts.
enum AtStart {
    /// The settings (their relay) are being read.
    Settings,
    /// The folder is being read, in the background.
    Folder(xirius_session::background::Job<xirius_remote::Kept>),
    /// Decided: it opens from now on when it is asked for.
    Decided,
}

/// What the person asked of the device before it was up.
#[derive(Default)]
struct Asked {
    /// 「ほかの PC からの操作を許可」 as it was pressed last.
    accepting: Option<bool>,
    /// 「作成」 of a pairing code.
    code: bool,
    /// The code to redeem.
    pair: Option<xirius_remote::PairCode>,
}

impl Asked {
    /// Whether the device opens for it. Turning devices away needs none: they cannot connect.
    fn opens(&self) -> bool {
        self.accepting == Some(true) || self.pair.is_some()
    }
}

/// What one [`crate::studio::Studio::remote_start_tick`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StartTick {
    /// The settings read came in, or the device opens: the screen shows it.
    pub(crate) changed: bool,
    /// The device opens for the first time: the window drives it from now on.
    pub(crate) started: bool,
}

impl fmt::Debug for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Remote")
            .field("on", &self.net.is_some())
            .field("operated", &self.host.is_some())
            .field("operating", &self.near.is_some())
            .finish_non_exhaustive()
    }
}

/// How often the song, the commands and the sound move on while a session is open, drawn or
/// not (a minimized or locked window draws nothing).
pub(crate) const STEP: Duration = Duration::from_millis(10);

fn row(p: &xirius_remote::Peer) -> PeerRow {
    PeerRow {
        id: DeviceId(p.key),
        name: p.name.clone(),
        added: p.added,
        last_seen: p.last_seen,
    }
}

impl Remote {
    pub(crate) fn device(&self) -> Result<&xirius_remote::Device, RemoteError> {
        self.net
            .as_ref()
            .and_then(|n| n.device.as_deref())
            .ok_or(RemoteError::Off)
    }

    /// Whether the device is up on this PC.
    pub fn available(&self) -> bool {
        self.device().is_ok()
    }

    /// Whether the device is not up but comes up when it is asked for something, or is on its
    /// way: what is asked meanwhile waits for it ([`Asked`]).
    fn comes_up(&self) -> bool {
        self.device().is_err() && (self.opener.is_some() || self.net.is_some())
    }

    /// Why the device could not start (another Xirius holds its folder, no network).
    pub fn failure(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    // ---- This device as a host ----

    /// Whether registered devices may connect, or will as the device comes up.
    pub fn accepting(&self) -> bool {
        match self.device() {
            Ok(d) => d.host().is_accepting(),
            Err(_) => self.asked.accepting.unwrap_or_else(|| {
                self.net.is_some() && self.opener.as_ref().is_some_and(|o| o.kept_accepting)
            }),
        }
    }

    /// Lets registered devices connect, or turns them away (closing the one connected). It is
    /// kept for the next start, saved on the link's threads; [`Remote::take_saved`] says if it
    /// could not be. Turning it on opens the device the first time.
    pub fn set_accepting(&mut self, on: bool) -> Result<(), RemoteError> {
        if self.comes_up() {
            self.asked.accepting = Some(on);
            self.asked.code &= on;
            return Ok(());
        }
        self.within(|d| d.host().set_accepting(on))?;
        if let Some(net) = &self.net {
            net.save(net::List::Accepting, |d| d.host().save_accepting());
        }
        if !on {
            // Turning devices away closes the code too: it is not shown again when they may
            // connect once more.
            self.code = None;
        }
        Ok(())
    }

    /// Runs `f` on the device, where the link's tasks may be started.
    fn within<T>(&self, f: impl FnOnce(&xirius_remote::Device) -> T) -> Result<T, RemoteError> {
        let net = self.net.as_ref().ok_or(RemoteError::Off)?;
        let device = net.device.as_ref().ok_or(RemoteError::Off)?;
        Ok(net.within(|| f(device)))
    }

    /// Opens a new pairing code, replacing the one open. The device still coming up, it opens
    /// as soon as it is.
    pub fn open_code(&mut self) -> Result<(), RemoteError> {
        if self.comes_up() && self.accepting() {
            self.asked.code = true;
            return Ok(());
        }
        let code = self
            .within(|d| d.host().open_pairing())?
            .map_err(RemoteError::Link)?;
        self.code = Some(OpenCode {
            text: code.to_text(),
            until: Instant::now() + xirius_remote::code::CODE_LIFETIME,
        });
        Ok(())
    }

    /// The pairing code open now, until it is closed: one run out says so with no time left,
    /// for the screen to say 「期限切れ」.
    pub fn code(&self) -> Option<&OpenCode> {
        self.code.as_ref()
    }

    /// Throws the open pairing code away. `Err` when remote control is not running, and the
    /// code is closed with it.
    pub fn close_code(&mut self) -> Result<(), RemoteError> {
        self.code = None;
        self.within(|d| d.host().close_pairing())
    }

    /// The devices that may operate this one.
    pub fn devices(&self) -> Vec<PeerRow> {
        match self.device() {
            Ok(d) => d
                .host()
                .allowed()
                .peers()
                .iter()
                .filter(|p| !p.revoked)
                .map(row)
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Stops a device from operating this one, closing its link if it is connected. The list is
    /// saved on the link's threads; [`Remote::take_saved`] says if it could not be.
    pub fn revoke(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        if self.device()?.host().allowed().get(&id.0).is_none() {
            return Err(RemoteError::Unknown);
        }
        if let Some(net) = &self.net {
            net.save(net::List::Allowed, move |d| d.host().revoke(&id.0));
        }
        Ok(())
    }

    /// How a change of a list of PCs (or of 「ほかの PC からの操作を許可」) ended, once each:
    /// `Err` with which and why when it could not be saved.
    pub(crate) fn take_saved(&mut self) -> Option<Result<(), (net::List, RemoteError)>> {
        let done = self.net.as_ref()?.take_saved()?;
        Some(done.map_err(|(list, e)| (list, RemoteError::Link(e))))
    }

    /// The devices registered since the last call, to tell the user.
    pub fn take_new_devices(&mut self) -> Vec<PeerRow> {
        std::mem::take(&mut self.new_devices)
    }

    /// The device operating this one now: one that is linked and has a song in use. A device
    /// that is only linked lists the songs and leaves this screen alone.
    pub fn operator(&self) -> Option<view::Operator> {
        self.host.as_ref().filter(|_| self.in_use)?;
        let named = self.device().ok().and_then(|d| d.host().operator());
        Some(match named {
            Some(p) => view::Operator {
                id: Some(DeviceId(p.key)),
                name: p.name,
            },
            None => view::Operator {
                id: None,
                name: "ほかの端末".to_string(),
            },
        })
    }

    /// 「ここで操作する」: answers what the operating device is waiting for, closes its link and
    /// gives the song, the sound output and the input back to this device.
    pub fn take_back(&mut self) {
        if self.host.is_some() {
            self.take_back = true;
        }
    }

    // ---- This device operating a host ----

    /// The hosts this device may operate.
    pub fn hosts(&self) -> Vec<PeerRow> {
        match self.device() {
            Ok(d) => d.guest().hosts().peers().iter().map(row).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Removes a host from the list, closing the link to it. The list is saved on the link's
    /// threads; [`Remote::take_saved`] says if it could not be (it is put back then).
    pub fn forget_host(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        if self.device()?.guest().hosts().get(&id.0).is_none() {
            return Err(RemoteError::Unknown);
        }
        if self.view.as_ref().is_some_and(|v| v.host == id) {
            self.disconnect();
        }
        if let Some(net) = &self.net {
            net.save(net::List::Hosts, move |d| d.guest().forget(&id.0));
        }
        Ok(())
    }

    /// Starts redeeming a pasted pairing code, opening the device the first time. A code that
    /// cannot be read is refused at once, with nothing opened; otherwise the outcome comes from
    /// [`Remote::take_paired`].
    pub fn pair(&mut self, text: &str) -> Result<(), RemoteError> {
        let code = xirius_remote::PairCode::parse(text).map_err(RemoteError::Code)?;
        if self.comes_up() {
            self.asked.pair = Some(code);
            return Ok(());
        }
        self.device()?;
        if let Some(net) = &mut self.net {
            net.pair(code);
        }
        Ok(())
    }

    /// Whether a code is being redeemed, or waits for the device to come up.
    pub fn pairing(&self) -> bool {
        self.asked.pair.is_some() || self.net.as_ref().is_some_and(|n| n.pairing.is_some())
    }

    /// The device could not come up: what was asked of it is dropped, and the screens go back
    /// to how they were with the reason said ([`Remote::failure`]).
    fn could_not_start(&mut self, why: String) {
        self.failed = Some(why);
        self.net = None;
        self.asked = Asked::default();
    }

    /// The outcome of the code redeemed last, once.
    pub fn take_paired(&mut self) -> Option<Result<PeerRow, RemoteError>> {
        self.paired.take()
    }

    /// Starts operating a host, closing the link to another.
    pub fn connect(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        self.device()?;
        self.disconnect();
        if let Some(net) = &mut self.net {
            net.connect(id.0);
        }
        self.view = Some(LinkView {
            host: id,
            state: LinkState::Connecting,
            retry_at: None,
            route: None,
            dropped: 0,
            rtt: None,
            silent_since: None,
        });
        Ok(())
    }

    /// Stops operating the host. The next step gives this device its own song back.
    pub fn disconnect(&mut self) {
        if let Some(near) = &mut self.near {
            near.wire.close(xirius_remote::CloseCode::Normal);
        }
        if let Some(net) = &mut self.net
            && let Some((_, handle)) = net.link.take()
        {
            handle.stop();
        }
        self.view = None;
    }

    /// The link to the host, while there is one.
    pub fn link(&self) -> Option<&LinkView> {
        self.view.as_ref()
    }

    /// The host's recent songs.
    pub fn songs(&self) -> &[SongRow] {
        self.near.as_ref().map_or(&[], |n| n.songs.as_slice())
    }

    /// Asks the host to open a song of its recent list.
    pub fn open_song(&mut self, number: u32) -> Result<(), RemoteError> {
        self.ask(xirius_remote::proto::ToHost::Open { number })
    }

    /// Asks the host to open a new song.
    pub fn new_song(&mut self) -> Result<(), RemoteError> {
        self.ask(xirius_remote::proto::ToHost::New)
    }

    /// Asks the host, which has no song open, to open the one this device shows again: by its
    /// number in the list, or a new one.
    fn reopen_song(&mut self, number: Option<u32>) -> Result<(), RemoteError> {
        self.ask(xirius_remote::proto::ToHost::Reopen { number })
    }

    fn ask(&mut self, ask: xirius_remote::proto::ToHost) -> Result<(), RemoteError> {
        let near = self.near.as_mut().ok_or(RemoteError::Off)?;
        if near.opening == Some(Opening::Failed) {
            near.opening = None;
        }
        near.asks.push(ask);
        Ok(())
    }

    /// The whole songs that came from a host so far.
    pub fn songs_came(&self) -> u64 {
        self.wholes
    }

    /// How far opening a song has come, while it opens.
    pub fn opening(&self) -> Option<Opening> {
        self.near.as_ref().and_then(|n| n.opening)
    }

    /// What the host asks before it replaces its song, or before it closes for an update.
    pub fn question(&self) -> Option<&Question> {
        self.near
            .as_ref()
            .and_then(|n| n.question.as_ref())
            .or_else(|| self.following.as_ref().and_then(|f| f.question.as_ref()))
    }

    /// Answers [`Remote::question`].
    pub fn answer(&mut self, choice: crate::unsaved::Choice) {
        use xirius_remote::proto::Answer;
        if self.answer_update(choice) {
            return;
        }
        let Some(near) = &mut self.near else {
            return;
        };
        if near.question.take().is_some() {
            if matches!(choice, crate::unsaved::Choice::Cancel) {
                // Nothing opens: no 「開いています」 waits for the host.
                near.opening = None;
            }
            near.asks.push(xirius_remote::proto::ToHost::Answer {
                choice: match choice {
                    crate::unsaved::Choice::Cancel => Answer::Cancel,
                    crate::unsaved::Choice::Discard => Answer::Discard,
                    crate::unsaved::Choice::Save => Answer::Save,
                },
            });
        }
    }

    /// Answers [`Question::Elsewhere`].
    pub fn take_over(&mut self, go: bool) {
        let Some(near) = &mut self.near else {
            return;
        };
        if near.question.take().is_some() {
            if !go {
                near.opening = None;
            }
            near.asks
                .push(xirius_remote::proto::ToHost::TakeOver { go });
        }
    }

    /// Asks the PC of `mark` to close the song in `dir`, when it is one this PC may operate
    /// (PRJ-036). `None` when it is not, or this device is not up.
    pub(crate) fn ask_to_close(
        &self,
        dir: &std::path::Path,
        mark: &xirius_core::session::holder::Mark,
        pc: xirius_core::session::holder::PcId,
    ) -> Option<net::Asking> {
        let device = mark.device.as_deref()?;
        let host = self
            .hosts()
            .into_iter()
            .find(|h| crate::elsewhere::device_mark(&h.id.0) == device)?;
        let (dir, opening) = (dir.to_path_buf(), mark.opening.clone());
        self.net
            .as_ref()?
            .close_song(host.id.0, &mark.opening, move |handed| {
                crate::elsewhere::keep(&dir, pc, &opening, handed);
            })
    }

    /// Whether the device operating this one is the one a song's mark names.
    pub(crate) fn operator_is(&self, device: Option<&str>) -> bool {
        self.device()
            .ok()
            .and_then(|d| d.host().operator())
            .is_some_and(|p| Some(crate::elsewhere::device_mark(&p.key).as_str()) == device)
    }

    /// Whether a session is open, either way: the song moves on every [`STEP`].
    pub(crate) fn active(&self) -> bool {
        self.host.is_some() || self.near.is_some()
    }

    /// Whether another device operates this one, a song in use: this screen takes no edits.
    /// A device that is only linked leaves this screen as it is.
    pub(crate) fn operated(&self) -> bool {
        self.in_use
    }
}

impl crate::studio::Studio {
    /// The window closed: the device closes on the application FIFO, which leaving waits for,
    /// so the other PC is told the link ended.
    pub(crate) fn remote_window_closed(&mut self) {
        // This Xirius is gone: the PC linked to it says at once that it cannot reach it. An
        // update another PC asked for tells it its own way (ARC-066).
        if !self.remote.serving.closing() {
            let why = xirius_remote::CloseCode::NotAccepting;
            if let Some(mut wire) = self.remote.parting.take() {
                wire.close(why);
            }
            if let Some(mut link) = self.remote.host.take() {
                link.wire.close(why);
            }
        }
        self.remote.net = None;
        self.remote.opener = None;
        self.remote.asked = Asked::default();
    }

    /// The person at this PC closes the window while another PC operates it (UI-391): the
    /// song comes back here as with 「ここで操作する」, and the close goes on as it does for
    /// this PC's own song (「変更を保存しますか」 on this screen). The link says why it ends once
    /// that is decided ([`Studio::parting_step`]). An update another PC asked for closes its
    /// own way (ARC-066).
    pub(crate) fn take_back_to_close(&mut self) {
        if !self.remote.operated() || self.remote.serving.closing() {
            return;
        }
        let Some(link) = self.remote.host.take() else {
            return;
        };
        self.end_operated(link.op);
        self.remote.in_use = false;
        self.remote.take_back = false;
        self.remote.awake = None;
        self.remote.parting = Some(link.wire);
    }

    /// The link of a song taken back to close: it waits while the close goes on (a save, the
    /// window about to go), and is closed as 「ここで操作する」 closes it once the close stops
    /// or asks the person here. True when it was closed.
    fn parting_step(&mut self) -> bool {
        use crate::context::key_more::WindowAsk;
        if self.remote.parting.is_none() {
            return false;
        }
        // Whatever has the session, an AI's look too, holds the close up: it goes on after.
        let leaving =
            self.leaving_ready || self.window_ask == Some(WindowAsk::Quit) || self.saving.is_some();
        if leaving && self.unsaved.is_none() {
            return false;
        }
        if let Some(mut wire) = self.remote.parting.take() {
            wire.close(xirius_remote::CloseCode::TakenBack);
        }
        true
    }

    /// The window opens: the device opens where this PC uses it, once the settings and its
    /// folder are read, and otherwise when it is asked for. See [`Studio::remote_start_tick`].
    pub(crate) fn start_remote_once_read(&mut self) {
        self.remote_view.login_system = true;
        self.start_remote_once_read_with(Starter {
            store: xirius_remote::store::default_dir()
                .map(xirius_remote::Store::new)
                .map_err(|e| e.to_string()),
            net: Box::new(|settings, store| {
                net::Net::start(settings, store, device_name()).map_err(|e| e.to_string())
            }),
        });
    }

    /// As [`Studio::start_remote_once_read`], started by `starter`.
    pub(crate) fn start_remote_once_read_with(&mut self, starter: Starter) {
        self.remote.opener = Some(Opener {
            starter,
            at_start: AtStart::Settings,
            kept_accepting: false,
            driven: false,
        });
    }

    /// Every poll of the window: opens the device when this PC uses it. As the window opened,
    /// that is once the settings' first read is in and the folder, read in the background, says
    /// other PCs may operate this one or a host is registered; after that, once the person
    /// turns 「ほかの PC からの操作を許可」 on or adds a PC (tried again each time it could not).
    /// Otherwise nothing is made and nothing is said: no key, no folder, no socket, no timer.
    /// The window's thread never waits for the reads: they are taken when they have come.
    pub(crate) fn remote_start_tick(&mut self) -> StartTick {
        let mut tick = StartTick::default();
        let Some(opener) = &self.remote.opener else {
            return tick;
        };
        let used = match &opener.at_start {
            AtStart::Decided => false,
            AtStart::Settings => {
                tick.changed = self.settings_reload();
                if self.remote_settings_read().is_none() {
                    return tick;
                }
                self.remote_read_folder();
                return tick;
            }
            AtStart::Folder(job) => {
                let Some(kept) = job.poll() else {
                    return tick;
                };
                // Not read at all, nobody is told: it opens when it is asked for.
                let kept = kept.unwrap_or_default();
                if let Some(opener) = &mut self.remote.opener {
                    opener.at_start = AtStart::Decided;
                    opener.kept_accepting = kept.accepting;
                }
                kept.used()
            }
        };
        if self.remote.net.is_some() {
            return tick;
        }
        if !used && !self.remote.asked.opens() {
            // Turned on and off again before it opened: nothing is asked any more.
            self.remote.asked = Asked::default();
            return tick;
        }
        tick.changed = true;
        tick.started = self.remote_open();
        tick
    }

    /// The relay the settings name, once their first read is in.
    fn remote_settings_read(&self) -> Option<String> {
        let settings = self
            .song
            .settings()
            // design-lint: allow(ui-blocking-io) ARC-063: the settings in memory; the read itself is on its own thread.
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        settings
            .first_read_in()
            .then(|| settings.prefs.text(xirius_remote::net::PREF_RELAY))
    }

    /// Reads, in the background, whether this PC used remote control when Xirius last closed.
    fn remote_read_folder(&mut self) {
        let Some(opener) = &mut self.remote.opener else {
            return;
        };
        let store = opener.starter.store.clone();
        opener.at_start = store
            .and_then(|store| {
                xirius_session::background::Job::spawn("remote-kept-read", move || Ok(store.kept()))
            })
            .map_or(AtStart::Decided, AtStart::Folder);
    }

    /// Opens the device, a failure before it forgotten. True when the window is to drive it
    /// from now on (it does already once it opened).
    fn remote_open(&mut self) -> bool {
        self.remote.failed = None;
        self.remote_view.failure_told = None;
        let relay = self.remote_settings_read().unwrap_or_default();
        let Some(opener) = &mut self.remote.opener else {
            return false;
        };
        let started = xirius_remote::Settings::from_relay(&relay)
            .map_err(|e| e.to_string())
            .and_then(|settings| (opener.starter.net)(settings, opener.starter.store.clone()?));
        match started {
            Ok(net) => {
                self.remote.net = Some(Box::new(net));
                !std::mem::replace(&mut opener.driven, true)
            }
            Err(e) => {
                self.remote.could_not_start(e);
                false
            }
        }
    }

    /// The device is up: does what was asked of it before.
    fn remote_do_asked(&mut self) {
        let asked = std::mem::take(&mut self.remote.asked);
        let mut done = Ok(());
        if let Some(on) = asked.accepting {
            done = self.remote.set_accepting(on);
        }
        if asked.code {
            done = done.and_then(|()| self.remote.open_code());
        }
        if let (Some(code), Some(net)) = (asked.pair, self.remote.net.as_mut()) {
            net.pair(code);
        }
        if let Err(e) = done {
            self.remote_settings_tell(e.to_string());
        }
    }

    /// What the network side has for the screen: the device started, a device registered, a
    /// device connecting to operate this one, a code redeemed, the link to a host. True when
    /// the device came up now, or could not: what the screen offers changes with it.
    fn poll_net(&mut self, now: Instant) -> bool {
        let Some(net) = self.remote.net.as_mut() else {
            return false;
        };
        let came = match net.poll_start() {
            Ok(came) => came,
            Err(e) => {
                self.remote.could_not_start(e.to_string());
                return true;
            }
        };
        if came {
            // The songs opened from now on say in their folder which device this one is, so that
            // another PC can ask for them (PRJ-036).
            let device = net.device.as_ref().map(|d| d.id());
            let mark = device.map(|id| crate::elsewhere::device_mark(&id));
            xirius_core::session::holder::set_device(mark);
            self.remote_do_asked();
        }
        self.poll_link_events(now);
        came
    }

    /// The device's events and the link to a host, once it is up.
    fn poll_link_events(&mut self, now: Instant) {
        let Some(net) = self.remote.net.as_mut() else {
            return;
        };
        if let Some(note) = net.resumed.take() {
            self.update_resumed(note);
        }
        let Some(net) = self.remote.net.as_mut() else {
            return;
        };
        let Some(device) = &net.device else {
            return;
        };
        let mut sessions = Vec::new();
        while let Some(event) = device.host().try_event() {
            match event {
                xirius_remote::HostEvent::Paired(peer) => {
                    // The code is used up: the host took it off as it registered the device.
                    self.remote.code = None;
                    self.remote.new_devices.push(row(&peer));
                }
                xirius_remote::HostEvent::Session(session) => sessions.push(net.wire(session)),
                xirius_remote::HostEvent::Update(link) => {
                    self.remote.serving.incoming.push(Box::new(link));
                }
                xirius_remote::HostEvent::Close(link) => {
                    // Taken: closing it may wait for something (PRJ-036).
                    link.closing();
                    self.handing.asked.push(link);
                }
            }
        }
        if let Some(rx) = &net.pairing
            && let Ok(paired) = rx.try_recv()
        {
            net.pairing = None;
            self.remote.paired = Some(paired.map(|p| row(&p)).map_err(RemoteError::Pair));
        }
        let news = net.link.as_mut().map(|(key, handle)| {
            (
                *key,
                handle.state(),
                handle.retry_at(),
                handle.try_session(),
            )
        });
        let mut near_wire = None;
        let mut host = None;
        if let Some((key, state, retry_at, session)) = news {
            host = Some(DeviceId(key));
            near_wire = session.map(|s| net.wire(s));
            let (relayed, rtt) = match (&near_wire, &self.remote.near) {
                (Some(w), _) => (w.relayed(), w.rtt()),
                (None, Some(n)) => (n.wire.relayed(), n.wire.rtt()),
                (None, None) => (false, None),
            };
            let rtt = rtt.filter(|_| state == LinkState::Ready);
            let route = (state == LinkState::Ready).then_some(if relayed {
                Route::Relay
            } else {
                Route::Direct
            });
            let dropped = self.remote.near.as_ref().map_or(0, |n| n.dropped);
            // A link made just now has heard nothing yet, and owes nothing.
            let silent_since = self
                .remote
                .near
                .as_ref()
                .filter(|_| near_wire.is_none() && state == LinkState::Ready)
                .and_then(|n| n.silent_since);
            self.remote.view = Some(LinkView {
                host: DeviceId(key),
                state,
                retry_at,
                route,
                dropped,
                rtt,
                silent_since,
            });
        }
        if let Some(host) = host
            && let Some(wire) = near_wire
        {
            self.near_linked(Box::new(wire), host);
        }
        let sessions = sessions
            .into_iter()
            .map(|w| Box::new(w) as Box<dyn wire::Wire>)
            .collect();
        self.host_linked(sessions, now);
    }

    /// The link to the host is made, or made again. Linked only, this device's song and
    /// screen stay as they are: the host's song shows once one is asked for and comes whole.
    /// Linked again, the song shown stays and the host sends it whole again, and what was
    /// dropped stays counted.
    pub(crate) fn near_linked(&mut self, wire: Box<dyn wire::Wire>, host: DeviceId) {
        let mut link = link::NearLink::new(wire, host);
        // A song kept after it was taken back is the host's again: it comes whole below.
        self.remote.kept = None;
        if let Some(old) = self.remote.near.take() {
            link.dropped = old.dropped;
        }
        // The sound is this link's from now on. The old link may be replaced before its end
        // was heard (a screen that stood still over the loss), its sound thread still there.
        if let Some(far) = &mut self.transport.far {
            far.hang_up();
        }
        if self.song.shadow().is_some() {
            link.again();
            // The host says over this link whether the song is open there.
            self.remote.reopen = None;
        }
        self.remote.near = Some(link);
    }

    /// Devices linked to operate this one. A device linked again replaces its old link (the
    /// old one is closed); while this device operates another, it is in use and says so.
    pub(crate) fn host_linked(&mut self, sessions: Vec<Box<dyn wire::Wire>>, now: Instant) {
        for mut wire in sessions {
            if self.remote.near.is_some() {
                wire.close(xirius_remote::CloseCode::Busy);
                continue;
            }
            if let Some(mut old) = self.remote.host.take() {
                // The gate lets only the same device in again: its new link is the one used.
                old.wire.close(xirius_remote::CloseCode::Normal);
                self.end_operated(old.op);
                self.remote.in_use = false;
            }
            let op = self.begin_operated(now);
            self.remote.host = Some(link::HostLink::new(wire, op, now));
        }
    }

    /// Moves the song on while a session is open: from the timer every [`STEP`] (`drawn`
    /// false), and from each frame drawn. The song moves on once in a step, whichever comes.
    /// True when something changed for the screen.
    pub(crate) fn remote_step(&mut self, now: Instant, drawn: bool) -> bool {
        let came = self.poll_net(now);
        // An update while the versions differ: no session, drawn or not (ARC-066).
        let updated = came | self.update_serve(now) | self.update_follow(now) | self.parting_step();
        // The song a host took back stays until its link goes (「切断」, another PC chosen).
        if let Some(host) = self.remote.kept
            && self.remote.near.is_none()
            && self.remote.view.as_ref().is_none_or(|v| v.host != host)
        {
            self.remote.kept = None;
            self.end_operating(host);
            return true;
        }
        if !self.remote.active() {
            return updated;
        }
        let recent = self
            .remote
            .advanced_at
            .is_some_and(|at| now.saturating_duration_since(at) < STEP / 2);
        if !drawn && !recent {
            self.advance();
        }
        self.remote.advanced_at = Some(now);
        let mut changed = updated;
        if let Some(mut link) = self.remote.host.take() {
            let was = link.op.using();
            self.remote.in_use = was;
            let step = self.host_step(&mut link, now);
            self.remote.in_use = link.op.using();
            let why = if std::mem::take(&mut self.remote.take_back) {
                // The code says it: the operating device does not connect again by itself.
                Some(xirius_remote::CloseCode::TakenBack)
            } else if step.is_err() {
                Some(xirius_remote::CloseCode::Protocol)
            } else {
                link.closed.then_some(xirius_remote::CloseCode::Normal)
            };
            match why {
                Some(why) => {
                    link.wire.close(why);
                    self.end_operated(link.op);
                    self.remote.in_use = false;
                    changed = true;
                }
                None => {
                    changed |= link.op.using() != was;
                    self.remote.host = Some(link);
                }
            }
        }
        // The computer stays awake while a song is in use from another device.
        match (self.remote.operated(), self.remote.awake.is_some()) {
            (true, false) => self.remote.awake = Some(awake::Awake::hold()),
            (false, true) => self.remote.awake = None,
            _ => {}
        }
        if let Some(mut link) = self.remote.near.take() {
            let ended = self
                .remote
                .view
                .as_ref()
                .is_none_or(|v| v.host != link.host || v.state.is_final());
            if ended {
                link.wire.close(xirius_remote::CloseCode::Normal);
                // Taken back by the host's own screen (or by another PC): the song's screen
                // stays here, under the card that says so and offers to take it again.
                let taken = self.remote.view.as_ref().is_some_and(|v| {
                    v.host == link.host && view::Phase::of(&v.state) == view::Phase::Taken
                });
                if taken && self.song.shadow().is_some() {
                    self.near_lost(&mut link);
                    self.remote.kept = Some(link.host);
                } else {
                    self.end_operating(link.host);
                }
                return true;
            }
            for ask in std::mem::take(&mut link.asks) {
                link.wire
                    .send(wire::Frame::Op(xirius_remote::proto::encode(&ask)), now);
            }
            let before = self.near_seen(&link);
            if self.near_step(&mut link, now).is_err() {
                link.wire.close(xirius_remote::CloseCode::Protocol);
            }
            if let Some(view) = self.remote.view.as_mut().filter(|v| v.host == link.host) {
                view.silent_since = link.silent_since.filter(|_| view.state == LinkState::Ready);
            }
            changed |= self.near_seen(&link) != before;
            self.remote.near = Some(link);
        }
        changed
    }

    /// What the screen shows of the near side: it is drawn again only when this moves.
    fn near_seen(&self, link: &link::NearLink) -> link::Seen {
        link::Seen {
            heard: link.heard,
            silent: link.silent_since.is_some(),
            playhead: self.playhead,
            playing: self.transport.playing,
            told: self.transport.far.as_ref().map(|f| f.told().clone()),
        }
    }

    /// Operating the host has ended (cut here, taken back there, refused): this device's own
    /// song, sound and start screen come back. Ended there, the host stays chosen on it and
    /// says why; cut here, this PC is chosen.
    fn end_operating(&mut self, host: DeviceId) {
        self.remote.near = None;
        // Only linked, nothing of this device's had changed, and nothing changes now.
        if self.song.shadow().is_none() {
            return;
        }
        self.remote.reopen = None;
        self.let_song_go(host);
    }

    /// The host's song is not shown here any more: this device's own song, sound and start
    /// screen come back, the host chosen on it while there is a link to it.
    fn let_song_go(&mut self, host: DeviceId) {
        self.song = crate::song::Song::empty_after(&self.song);
        self.transport.far = None;
        self.transport.playing = false;
        // What was said on that song is not left on the start screen.
        self.toast = None;
        let mut home = crate::home::Home::default();
        home.choose(self.remote.view.is_some().then_some(host));
        self.home = Some(home);
        self.after_edit();
    }
}

/// This device's name, shown on the devices it pairs with.
fn device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Xirius".into())
}
