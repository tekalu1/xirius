//! The screens of remote control (UI-391): 設定 › 一般 › ほかの PC on the host, the other PCs
//! on the start screen, the mark in the top bar and the cards while a link is lost, and the card
//! on the host while another PC operates it.
//!
//! Every screen reads [`Source`]: the real [`Remote`], or the stand-in a script of pictures puts
//! in ([`stage::Stage`]), so the pictures never hold a real code or a real device. The settings'
//! section and 「ほかの PC を追加…」 are there for everybody; drawing them, or opening the card,
//! makes nothing and sends nothing (see [`Remote`]).
//!
//! A pairing code is shown cut to its start and put on the clipboard; it never goes in a log, an
//! error, a `Debug` or a picture.

pub mod bar;
pub mod far_open;
pub mod home;
pub mod login;
pub mod settings;
pub mod shots;
pub mod stage;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use super::{
    DeviceId, LinkState, LinkView, OfflineReason, Opening, PeerRow, Question, Remote, RemoteError,
    SongRow,
};
use crate::remote::update::FarUpdate;
use crate::studio::Studio;
use xirius_session::background::Job;

/// What the start screen and the cards call this computer.
pub const THIS_PC: &str = "この PC";

/// The PC operating this one. Two PCs may carry one name: a row is that PC by its id when the
/// id is known, by its name only until then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operator {
    pub id: Option<DeviceId>,
    pub name: String,
}

impl Operator {
    /// Whether `row` is this PC.
    pub fn is(&self, row: &PeerRow) -> bool {
        match self.id {
            Some(id) => id == row.id,
            None => self.name == row.name,
        }
    }
}

/// What the screens read of remote control, and what they ask of it.
pub trait Source {
    /// Why remote control could not start.
    fn failure(&self) -> Option<String>;
    fn accepting(&self) -> bool;
    fn set_accepting(&mut self, on: bool) -> Result<(), RemoteError>;
    fn open_code(&mut self) -> Result<(), RemoteError>;
    /// The open pairing code, and how long it stays good from `now`.
    fn code(&self, now: Instant) -> Option<(&str, Duration)>;
    fn close_code(&mut self) -> Result<(), RemoteError>;
    fn devices(&self) -> Vec<PeerRow>;
    fn revoke(&mut self, id: DeviceId) -> Result<(), RemoteError>;
    fn take_new_devices(&mut self) -> Vec<PeerRow>;
    fn operator(&self) -> Option<Operator>;
    fn take_back(&mut self);
    fn hosts(&self) -> Vec<PeerRow>;
    fn forget_host(&mut self, id: DeviceId) -> Result<(), RemoteError>;
    fn pair(&mut self, text: &str) -> Result<(), RemoteError>;
    fn pairing(&self) -> bool;
    fn take_paired(&mut self) -> Option<Result<PeerRow, RemoteError>>;
    fn connect(&mut self, id: DeviceId) -> Result<(), RemoteError>;
    fn disconnect(&mut self);
    fn link(&self) -> Option<LinkView>;
    fn songs(&self) -> Vec<SongRow>;
    fn open_song(&mut self, number: u32) -> Result<(), RemoteError>;
    fn new_song(&mut self) -> Result<(), RemoteError>;
    /// How far opening a song of the host has come.
    fn opening(&self) -> Option<Opening>;
    /// The PC the host waits for to close that song: its name, and whether it is closing it
    /// (PRJ-036).
    fn waits(&self) -> Option<(String, bool)>;
    /// The whole songs of a host that came here so far: one more, and the song asked for shows.
    fn songs_came(&self) -> u64;
    /// What the host asks before it replaces its song.
    fn question(&self) -> Option<Question>;
    fn answer(&mut self, choice: crate::unsaved::Choice);
    /// Answers the question about a song open on another PC (PRJ-036).
    fn take_over(&mut self, go: bool);
    /// The update asked of the host, while it is followed: the host, (this PC's version, the
    /// host's), and where it is (ARC-066).
    fn far_update(&self) -> Option<(DeviceId, (String, String), FarUpdate)>;
    /// What the host said of updating it from here when it said its version differs.
    fn update_offer(&self, host: DeviceId) -> Option<xirius_remote::update::Offer>;
    /// 「相手の PC を更新」.
    fn update_host(&mut self, host: DeviceId) -> Result<(), RemoteError>;
    /// The card stops showing an update that ended.
    fn forget_update(&mut self);
}

impl Source for Remote {
    fn failure(&self) -> Option<String> {
        Remote::failure(self).map(str::to_string)
    }
    fn accepting(&self) -> bool {
        Remote::accepting(self)
    }
    fn set_accepting(&mut self, on: bool) -> Result<(), RemoteError> {
        Remote::set_accepting(self, on)
    }
    fn open_code(&mut self) -> Result<(), RemoteError> {
        Remote::open_code(self)
    }
    fn code(&self, now: Instant) -> Option<(&str, Duration)> {
        Remote::code(self).map(|c| (c.text(), c.left(now)))
    }
    fn close_code(&mut self) -> Result<(), RemoteError> {
        Remote::close_code(self)
    }
    fn devices(&self) -> Vec<PeerRow> {
        Remote::devices(self)
    }
    fn revoke(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        Remote::revoke(self, id)
    }
    fn take_new_devices(&mut self) -> Vec<PeerRow> {
        Remote::take_new_devices(self)
    }
    fn operator(&self) -> Option<Operator> {
        Remote::operator(self)
    }
    fn take_back(&mut self) {
        Remote::take_back(self)
    }
    fn hosts(&self) -> Vec<PeerRow> {
        Remote::hosts(self)
    }
    fn forget_host(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        Remote::forget_host(self, id)
    }
    fn pair(&mut self, text: &str) -> Result<(), RemoteError> {
        Remote::pair(self, text)
    }
    fn pairing(&self) -> bool {
        Remote::pairing(self)
    }
    fn take_paired(&mut self) -> Option<Result<PeerRow, RemoteError>> {
        Remote::take_paired(self)
    }
    fn connect(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        Remote::connect(self, id)
    }
    fn disconnect(&mut self) {
        Remote::disconnect(self)
    }
    fn link(&self) -> Option<LinkView> {
        Remote::link(self).cloned()
    }
    fn songs(&self) -> Vec<SongRow> {
        Remote::songs(self).to_vec()
    }
    fn open_song(&mut self, number: u32) -> Result<(), RemoteError> {
        Remote::open_song(self, number)
    }
    fn new_song(&mut self) -> Result<(), RemoteError> {
        Remote::new_song(self)
    }
    fn opening(&self) -> Option<Opening> {
        Remote::opening(self)
    }
    fn waits(&self) -> Option<(String, bool)> {
        self.near.as_ref()?.waits.clone()
    }
    fn songs_came(&self) -> u64 {
        Remote::songs_came(self)
    }
    fn question(&self) -> Option<Question> {
        Remote::question(self).cloned()
    }
    fn answer(&mut self, choice: crate::unsaved::Choice) {
        Remote::answer(self, choice)
    }
    fn take_over(&mut self, go: bool) {
        Remote::take_over(self, go)
    }
    fn far_update(&self) -> Option<(DeviceId, (String, String), FarUpdate)> {
        Remote::far_update(self)
    }
    fn update_offer(&self, host: DeviceId) -> Option<xirius_remote::update::Offer> {
        Remote::update_offer(self, host)
    }
    fn update_host(&mut self, host: DeviceId) -> Result<(), RemoteError> {
        Remote::update_host(self, host)
    }
    fn forget_update(&mut self) {
        Remote::forget_update(self)
    }
}

/// What the screens of remote control hold between frames.
/// Why the pairing code shown is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeEnd {
    /// It ran out while it was shown: 「期限切れ」.
    Expired,
    /// A PC was registered with it, and it is good for no other: 「使用済み」.
    Used,
}

#[derive(Default)]
pub struct View {
    /// A script's stand-in for [`Remote`] (pictures only).
    pub stage: Option<stage::Stage>,
    /// The PC the start screen shows: `None` is this one. Always this one at launch.
    pub chosen: Option<DeviceId>,
    /// 「ほかの PC を追加」, while it is open.
    pub add: Option<home::AddCard>,
    /// The mark's menu in the top bar is open.
    pub menu: bool,
    /// The button of a card the keys are on, counted from the left.
    pub focus: usize,
    /// When the link to the host was lost, or the host last said anything when it stopped
    /// answering (it shows how long, and the card waits a second).
    pub lost_since: Option<Instant>,
    /// The link as last drawn: a change of it is drawn when it comes, though nothing else
    /// on the screen moves.
    pub phase_drawn: Option<(DeviceId, Phase)>,
    /// The link was ready once since it was made: a lost link then is a lost song, not a host
    /// that cannot be reached.
    pub was_ready: bool,
    /// A card's 「もう一度」 or 「ここで操作する」 asked for the link: the song is covered from the
    /// press ([`lost_since`](Self::lost_since) is then), and that attempt failing says
    /// 「つながりません」 at once. Until the link is up and the song came over it, or it ends.
    pub asked: bool,
    /// Why the last code shown is gone, said until another is made.
    pub code_end: Option<CodeEnd>,
    /// 「コピー」 was pressed: a check on it until then.
    pub copied_until: Option<Instant>,
    /// What the system last said of starting at sign-in, and when it was read.
    pub login_seen: Option<(Instant, bool)>,
    /// The system's sign-in list being read or, with what was asked, written. Off the
    /// window's thread: macOS answers through `launchctl`.
    pub login_job: Option<(Option<bool>, Job<Option<bool>>)>,
    /// The window is a person's: 「PC の起動時に Xirius を起動」 is the system's own list. A
    /// script's window and the tests never read or write it ([`login_stage`](Self::login_stage)).
    pub login_system: bool,
    /// The stand-in's sign-in switch (pictures and tests).
    pub login_stage: bool,
    /// The sign-in registration was checked against this Xirius's place.
    pub repaired: bool,
    /// A song asked of the host, while it comes.
    pub far_open: Option<far_open::FarOpen>,
    /// Why remote control could not start, as last said.
    pub failure_told: Option<String>,
}

/// How long the card waits before it covers a link that was lost (a short loss only turns the
/// mark).
pub const CARD_AFTER: Duration = Duration::from_secs(1);
/// How long the card says 「つなぎ直しています」 before it lets the person choose.
pub const GIVE_UP: Duration = Duration::from_secs(30);
/// Remote control could not start; the reason follows.
pub const FAILED_TO_START: &str = "ほかの PC との接続を始められませんでした。";
/// A host could not be asked for a link; its name comes before and the reason after.
pub const CANNOT_CONNECT: &str = " につなげません。";
/// How long 「コピー」 keeps its check.
pub const COPIED: Duration = Duration::from_millis(1500);

/// `m:ss`, as 「残り 9:58」 says it.
pub fn mmss(left: Duration) -> String {
    let s = left.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// When `at` (seconds since the epoch) was, as the lists of songs say it.
pub fn ago(at_s: u64) -> String {
    crate::popup::ago(xirius_core::store::now_ms(), at_s.saturating_mul(1000))
}

/// What the screens make of a link's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Ready,
    /// Lost: trying again.
    Again,
    /// The host cannot be reached or stopped taking links. Not trying; on the start screen,
    /// trying too ([`Phase::on_start_screen`]).
    Unreachable,
    /// Another device operates the host.
    Taken,
    /// The host took this device off its list.
    Refused,
    /// This device's Xirius is older than the host's.
    OlderHere,
    /// The host's Xirius is older.
    OlderThere,
}

impl Phase {
    pub fn of(state: &LinkState) -> Phase {
        match state {
            LinkState::Connecting => Phase::Connecting,
            LinkState::Ready => Phase::Ready,
            LinkState::Reconnecting { .. } => Phase::Again,
            // In use there: by another device, or by the person at the host who took it back.
            LinkState::Offline(OfflineReason::Busy | OfflineReason::TakenBack) => Phase::Taken,
            LinkState::Offline(_) => Phase::Unreachable,
            LinkState::Refused => Phase::Refused,
            LinkState::Version { host, local } => {
                // The update's own comparison: a release is later than its pre-releases.
                if xirius_session::update::is_newer(&host.app, &local.app) {
                    Phase::OlderHere
                } else {
                    Phase::OlderThere
                }
            }
        }
    }

    /// As the start screen says it: a link still tried for is one that cannot be reached once
    /// an attempt has failed, so there is always something to do; until then it is on its way.
    pub fn on_start_screen(state: &LinkState) -> Phase {
        match state {
            LinkState::Reconnecting { attempt } if *attempt > 0 => Phase::Unreachable,
            _ => Phase::of(state),
        }
    }

    /// The link is cut for now: the mark in the top bar takes no press.
    pub fn cut(self) -> bool {
        !matches!(self, Phase::Ready)
    }
}

/// The two versions of a link that differs: (this PC's, the host's).
pub fn versions(state: &LinkState) -> Option<(String, String)> {
    match state {
        LinkState::Version { host, local } => Some((local.to_string(), host.to_string())),
        _ => None,
    }
}

impl Studio {
    /// What the screens of remote control read: a script's stand-in, or the real one.
    pub fn remote_src(&self) -> &dyn Source {
        match &self.remote_view.stage {
            Some(s) => s,
            None => &self.remote,
        }
    }

    pub fn remote_src_mut(&mut self) -> &mut dyn Source {
        match &mut self.remote_view.stage {
            Some(s) => s,
            None => &mut self.remote,
        }
    }

    /// The name of a host this device may operate.
    pub fn remote_host_name(&self, id: DeviceId) -> Option<String> {
        self.remote_src()
            .hosts()
            .into_iter()
            .find(|h| h.id == id)
            .map(|h| h.name)
    }

    /// The link to the host is up: what the host says of its song stands.
    pub fn remote_ready(&self) -> bool {
        self.remote_link()
            .is_some_and(|(l, _)| Phase::of(&l.state) == Phase::Ready)
    }

    /// The link to the host, and the name of the host, while there is one.
    pub fn remote_link(&self) -> Option<(LinkView, String)> {
        let link = self.remote_src().link()?;
        let name = self.remote_host_name(link.host).unwrap_or_default();
        Some((link, name))
    }

    /// Closes the pairing code shown, saying so if it could not be.
    fn remote_close_code(&mut self) {
        if let Err(e) = self.remote_src_mut().close_code() {
            self.warn(format!("接続コードを閉じられませんでした（{e}）"), None);
        }
    }

    /// Once a frame: what remote control has to say goes on the screen. True when the screen
    /// changed.
    pub(crate) fn remote_tick(&mut self) -> bool {
        let mut changed = self.remote_failure_tick();
        let now = Instant::now();
        // The host's song closed: this PC's plugins and files come back.
        self.far_settle();
        changed |= self.remote_question_tick();
        changed |= self.remote_opening_tick(crate::wait::now());
        changed |= self.remote_leave_unseen();
        changed |= self.remote_login_tick(now);
        // A device registered, with the code shown: said, with 「取り消す」; the code is used.
        for peer in self.remote_src_mut().take_new_devices() {
            self.remote_registered(peer);
            self.remote_view.code_end = Some(CodeEnd::Used);
            changed = true;
        }
        // A list of PCs, or whether they may connect, changed on the link's threads: it shows
        // as it is now, and one that could not be saved says so (on the settings' page, where
        // it was changed, when open).
        while self.remote_view.stage.is_none()
            && let Some(done) = self.remote.take_saved()
        {
            changed = true;
            if let Err((list, e)) = done {
                let settings = matches!(
                    list,
                    super::net::List::Allowed | super::net::List::Accepting
                );
                if settings && self.settings.is_some() {
                    self.remote_settings_tell(e.to_string());
                } else {
                    self.warn(e.to_string(), None);
                }
            }
        }
        // A code pasted on the start screen was taken or refused.
        if let Some(result) = self.remote_src_mut().take_paired() {
            self.remote_paired(result);
            changed = true;
        }
        // The code goes with the page it is shown on; one run out says so.
        let on_page = self
            .settings
            .as_ref()
            .is_some_and(|ui| ui.section == crate::settings::Section::General);
        let code = self.remote_src().code(now).map(|(_, left)| left);
        match code {
            Some(left) if left.is_zero() => {
                self.remote_close_code();
                self.remote_view.code_end = Some(CodeEnd::Expired);
                changed = true;
            }
            Some(_) if !on_page => {
                self.remote_close_code();
                changed = true;
            }
            _ => {}
        }
        if self
            .remote_view
            .copied_until
            .is_some_and(|until| now >= until)
        {
            self.remote_view.copied_until = None;
            changed = true;
        }
        changed | self.remote_link_tick(now)
    }

    /// Why remote control could not start, said once each time it was tried: on the settings'
    /// page when it is open (it covers the other toast), as a change it could not make.
    fn remote_failure_tick(&mut self) -> bool {
        let failure = self.remote_src().failure();
        if failure == self.remote_view.failure_told {
            return false;
        }
        self.remote_view.failure_told = failure.clone();
        let Some(why) = failure else {
            return false;
        };
        let text = format!("{FAILED_TO_START}{why}");
        if self.settings.is_some() {
            self.remote_settings_tell(text);
        } else {
            self.warn(text, None);
        }
        true
    }

    /// A press asked a host for a link: one refused at once is said (the start screen and the
    /// menu stay as they were).
    pub(crate) fn remote_connect(&mut self, id: DeviceId) {
        if let Err(e) = self.remote_src_mut().connect(id) {
            let name = self.remote_host_name(id).unwrap_or_default();
            self.warn(format!("{name}{CANNOT_CONNECT}{e}"), None);
        }
        // The press draws the link as it is now: an answer that is back before the next look
        // is a change of it, even when it is the one drawn before the press.
        self.remote_view.phase_drawn = self.remote_phase();
    }

    /// The link's state moved: how long it has been lost, and 「つながりました」 when it is back.
    fn remote_link_tick(&mut self, now: Instant) -> bool {
        let phase = self.remote_phase();
        let moved = std::mem::replace(&mut self.remote_view.phase_drawn, phase) != phase;
        moved | self.remote_link_time(now)
    }

    fn remote_phase(&self) -> Option<(DeviceId, Phase)> {
        let link = self.remote_src().link()?;
        Some((link.host, Phase::of(&link.state)))
    }

    fn remote_link_time(&mut self, now: Instant) -> bool {
        let Some((link, name)) = self.remote_link() else {
            let was = self.remote_view.lost_since.take().is_some() || self.remote_view.was_ready;
            self.remote_view.was_ready = false;
            self.remote_view.asked = false;
            self.remote_view.menu = false;
            let opening = self.remote_view.far_open.take().is_some();
            return was | opening;
        };
        let phase = Phase::of(&link.state);
        let waits = self.remote_asked_waits();
        let v = &mut self.remote_view;
        match phase {
            // The host does not answer: counted from when it last said anything.
            Phase::Ready if link.silent_since.is_some() => {
                v.was_ready = true;
                v.asked &= waits;
                if v.lost_since.is_none() {
                    v.lost_since = link.silent_since;
                    v.menu = false;
                    v.focus = 0;
                }
                // The seconds count on the card.
                true
            }
            // Up, the song not here yet: covered as it is from the press.
            Phase::Ready if waits => true,
            Phase::Ready => {
                let back = v.lost_since.take().is_some() && v.was_ready;
                v.was_ready = true;
                v.asked = false;
                if back {
                    self.toast = Some(crate::toast::Toast {
                        done: true,
                        ..crate::toast::Toast::plain(format!("{name} につながりました"))
                    });
                    return true;
                }
                false
            }
            // The mark turns; asked for on the card, the veil turns into the card.
            Phase::Connecting => true,
            _ => {
                if v.lost_since.is_none() {
                    v.lost_since = Some(now);
                    v.menu = false;
                    v.focus = 0;
                    return true;
                }
                // The seconds count on the card.
                phase == Phase::Again
            }
        }
    }

    /// The host side: 「〈名前〉を登録しました」 and 「取り消す」.
    fn remote_registered(&mut self, peer: PeerRow) {
        let text = format!("{} を登録しました", peer.name);
        if let Some(ui) = self.settings.as_mut() {
            ui.tell(text, Some(crate::settings::Undo::Revoke(peer.id)));
            return;
        }
        self.offer(text, "取り消す", crate::toast::Answer::Revoke(peer.id));
    }
}
