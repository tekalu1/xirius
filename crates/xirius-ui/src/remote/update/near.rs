//! This PC's side of an update asked of the host (ARC-066): 「相手の PC を更新」 asks, the card
//! follows the host's steps, the host's question about a song not saved is asked here, and
//! once the host is back in the new version this PC links again and opens the same song. The
//! song of a host that went down and started again opens again the same way.

use std::time::{Duration, Instant};

use xirius_remote::LinkState;
use xirius_remote::proto::Answer;
use xirius_remote::update::{Ask, Offer, Step, UpdateState};

use super::{Asking, FarUpdate};
use crate::remote::{DeviceId, Opening, Question, Remote, RemoteError};
use crate::studio::Studio;

/// How long this PC waits for the host to come back from its update.
pub(crate) const BACK_WAIT: Duration = Duration::from_secs(180);
/// How often it tries the host meanwhile.
const TRY_EVERY: Duration = Duration::from_secs(3);
/// How often a cut link is followed again before the card says so.
const WATCHES: u8 = 3;
/// How long the host's list may take to bring the song to open again.
const OPEN_WAIT: Duration = Duration::from_secs(30);

pub const LATEST: &str = "相手の PC が受け取る配布元に、新しいバージョンがまだありません";
pub const STOPPED: &str = "相手の PC の更新が途中で止まりました";
pub const CUT: &str = "相手の PC との接続が切れました";
pub const NOT_TAKEN: &str = "更新できず、相手の PC は前のバージョンのまま開き直しました";
/// The host did not come back; its name comes before.
pub const GONE: &str = " が戻ってきません";
pub const GONE_WHY: &str = "Xirius が起動していないか、更新に時間がかかっています";

/// A song to open again on a host that started again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// The one it had open as it closed for its update, by its name.
    Named(String),
    /// The one still shown here, which the host said it does not have open (it went down):
    /// by where the host keeps it. `asked`, the host was asked to open it.
    Shown { asked: bool },
}

/// An update asked of the host, followed.
pub(crate) struct Following {
    pub(crate) host: DeviceId,
    handle: Option<Box<dyn Asking>>,
    /// (this PC's version, the host's), as the card showed them when it was asked.
    pub(crate) versions: (String, String),
    pub(crate) state: FarUpdate,
    /// The song open on the host as it closed, opened again once it is back.
    song: Option<String>,
    /// The host went to start again: since when, and when it is tried next.
    back: Option<(Instant, Instant)>,
    watches: u8,
    /// The host's question about its song not saved, until it is answered.
    pub(crate) question: Option<Question>,
}

impl Following {
    pub(crate) fn new(
        host: DeviceId,
        versions: (String, String),
        handle: Box<dyn Asking>,
    ) -> Following {
        Following {
            host,
            handle: Some(handle),
            versions,
            state: FarUpdate::Checking,
            song: None,
            back: None,
            watches: 0,
            question: None,
        }
    }

    /// A step the host told.
    fn told(&mut self, step: Step) {
        self.state = match step {
            Step::Checking | Step::Verifying => FarUpdate::Checking,
            Step::Downloading { got, total } => FarUpdate::Downloading(percent(got, total)),
            Step::Unsaved { name, new_song } => {
                self.question = Some(Question::Unsaved { name, new_song });
                return;
            }
            Step::Closing { song } | Step::Restarting { song } => {
                if song.is_some() {
                    self.song = song;
                }
                FarUpdate::Restarting
            }
            Step::Latest => FarUpdate::Failed(LATEST.into()),
            Step::Idle => FarUpdate::Failed(STOPPED.into()),
            Step::Failed { why } => FarUpdate::Failed(why),
        };
        self.question = None;
    }
}

fn percent(got: u64, total: Option<u64>) -> u8 {
    match total {
        Some(t) if t > 0 => (got.saturating_mul(100) / t).min(100) as u8,
        _ => 0,
    }
}

impl Remote {
    /// The update asked of the host, while it is followed: the host, the two versions, and
    /// where it is.
    pub fn far_update(&self) -> Option<(DeviceId, (String, String), FarUpdate)> {
        self.following
            .as_ref()
            .map(|f| (f.host, f.versions.clone(), f.state.clone()))
    }

    /// What `host` said of updating it from here when it last said its version differs.
    pub fn update_offer(&self, host: DeviceId) -> Option<Offer> {
        self.device().ok()?.guest().update_offer(&host.0)
    }

    /// 「相手の PC を更新」: asks `host`, whose Xirius is the older, to update itself. A second
    /// press while it goes on asks nothing more.
    pub fn update_host(&mut self, host: DeviceId) -> Result<(), RemoteError> {
        if self
            .following
            .as_ref()
            .is_some_and(|f| f.host == host && f.state.busy())
        {
            return Ok(());
        }
        let versions = self
            .view
            .as_ref()
            .filter(|v| v.host == host)
            .and_then(|v| crate::remote::view::versions(&v.state))
            .ok_or(RemoteError::Unknown)?;
        let net = self.net.as_ref().ok_or(RemoteError::Off)?;
        let handle = net.update(host.0, Ask::Start).ok_or(RemoteError::Off)?;
        self.following = Some(Following::new(host, versions, Box::new(handle)));
        Ok(())
    }

    /// The card stops showing an update that ended (「もう一度」 links as before).
    pub fn forget_update(&mut self) {
        if self.following.as_ref().is_some_and(|f| !f.state.busy()) {
            self.following = None;
        }
    }

    /// Answers the host's question about its song, asked during its update. False when no
    /// such question waits.
    pub(crate) fn answer_update(&mut self, choice: crate::unsaved::Choice) -> bool {
        let Some(f) = self.following.as_mut() else {
            return false;
        };
        if f.question.take().is_none() {
            return false;
        }
        if let Some(h) = &f.handle {
            h.answer(match choice {
                crate::unsaved::Choice::Cancel => Answer::Cancel,
                crate::unsaved::Choice::Discard => Answer::Discard,
                crate::unsaved::Choice::Save => Answer::Save,
            });
        }
        true
    }
}

impl Studio {
    /// The PC chosen on the start screen runs a newer beta than this one: this PC's own
    /// update finds it only among the betas.
    pub(crate) fn host_has_newer_beta(&self) -> bool {
        use xirius_session::update::{is_newer, is_prerelease};
        matches!(
            self.remote_src().link().map(|l| l.state),
            Some(LinkState::Version { host, local })
                if is_newer(&host.app, &local.app) && is_prerelease(&host.app)
        )
    }

    /// Once a step, drawn or not: the update asked of the host, and the song it opens again
    /// once it is back. True when the card changes, and while it waits (its mark turns).
    pub(crate) fn update_follow(&mut self, now: Instant) -> bool {
        let reopened = self.update_reopen(now);
        let Some(mut f) = self.remote.following.take() else {
            return reopened;
        };
        let before = (f.state.clone(), f.question.clone());
        let keep = self.follow_step(&mut f, now);
        let changed = !keep || (f.state.clone(), f.question.clone()) != before || f.state.busy();
        if keep {
            self.remote.following = Some(f);
        }
        changed | reopened
    }

    /// False when the update is no longer followed.
    fn follow_step(&mut self, f: &mut Following, now: Instant) -> bool {
        // Another PC chosen, or this one: nothing is followed.
        if self.remote.view.as_ref().is_none_or(|v| v.host != f.host) {
            return false;
        }
        if let Some(state) = f.handle.as_ref().map(|h| h.state()) {
            match state {
                UpdateState::Connecting | UpdateState::Taken(_) => {}
                UpdateState::Step(step) => f.told(step),
                // Not this work there, after all: the card offers 「もう一度」 only.
                UpdateState::NotOffered { .. } => return false,
                // The versions match: linked as usual.
                UpdateState::Current { .. } => {
                    f.handle = None;
                    self.follow_back(f, now);
                }
                // This PC is not allowed there any more: the card says so.
                UpdateState::Refused => {
                    let _ = self.remote.connect(f.host);
                    return false;
                }
                UpdateState::Ended { last } => {
                    f.handle = None;
                    // Only the newest state is kept for this PC, which looks once a frame: a
                    // last word told just before the close is first read here.
                    if let Some(step) =
                        last.filter(|s| s.is_last() || matches!(s, Step::Closing { .. }))
                    {
                        f.told(step);
                    }
                    let restarting = matches!(f.state, FarUpdate::Restarting);
                    // Cut on the way: the update goes on there; it is followed again, a few
                    // times, while this PC can still ask.
                    let again = (!restarting && f.state.busy() && f.watches < WATCHES)
                        .then_some(self.remote.net.as_ref())
                        .flatten()
                        .and_then(|n| n.update(f.host.0, Ask::Watch));
                    if restarting {
                        self.follow_back(f, now);
                    } else if let Some(handle) = again {
                        f.watches += 1;
                        f.handle = Some(Box::new(handle));
                    } else if f.state.busy() {
                        f.state = FarUpdate::Failed(CUT.into());
                        f.question = None;
                    }
                }
            }
        }
        if let Some((since, next)) = f.back {
            match self.remote.view.as_ref().map(|v| &v.state) {
                Some(LinkState::Ready) => {
                    // Back in the new version: its song opens again.
                    if let Some(song) = f.song.take() {
                        self.remote.reopen = Some((Wanted::Named(song), now));
                    }
                    return false;
                }
                Some(LinkState::Version { .. }) => {
                    // Linked again since it went: still closing, or back as it was.
                    let offer = self.remote.update_offer(f.host);
                    if !offer.as_ref().is_some_and(|o| o.running) {
                        // Back in the version it had: the update did not take.
                        f.state = FarUpdate::Failed(
                            offer
                                .and_then(|o| o.failed)
                                .unwrap_or_else(|| NOT_TAKEN.into()),
                        );
                        f.back = None;
                        return true;
                    }
                }
                Some(LinkState::Refused) => return false,
                _ => {}
            }
            if now.saturating_duration_since(since) >= BACK_WAIT {
                f.state = FarUpdate::Gone;
                f.back = None;
            } else if now >= next {
                f.back = Some((since, now + TRY_EVERY));
                let tried = self
                    .remote
                    .view
                    .as_ref()
                    .is_some_and(|v| !v.state.is_final() && v.state != LinkState::Ready);
                if !tried {
                    let _ = self.remote.connect(f.host);
                }
            }
        }
        true
    }

    /// The host goes to start again: this PC links again at once, and keeps trying until it
    /// is back.
    fn follow_back(&mut self, f: &mut Following, now: Instant) {
        f.state = FarUpdate::Restarting;
        f.question = None;
        f.back = Some((now, now + TRY_EVERY));
        let _ = self.remote.connect(f.host);
    }

    /// The song the host had open as it closed for its update opens again, once its list has
    /// come; so does the one shown here, on a host that went down.
    fn update_reopen(&mut self, now: Instant) -> bool {
        let (name, since) = match self.remote.reopen.clone() {
            None => return false,
            Some((Wanted::Shown { asked }, _)) => return self.reopen_shown(asked, now),
            Some((Wanted::Named(name), since)) => (name, since),
        };
        let ready = self
            .remote
            .view
            .as_ref()
            .is_some_and(|v| v.state == LinkState::Ready);
        let number = self
            .remote
            .songs()
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.number);
        match number {
            Some(n) if ready => {
                self.remote.reopen = None;
                self.remote_open_number(n);
                true
            }
            _ if now.saturating_duration_since(since) >= OPEN_WAIT => {
                self.remote.reopen = None;
                false
            }
            _ => false,
        }
    }

    /// The song shown here opens again on the host, which has none open. One that cannot (gone
    /// from the host's list, or it does not open there) is let go of: the host's songs are on
    /// the start screen, and why is said.
    fn reopen_shown(&mut self, asked: bool, now: Instant) -> bool {
        let (Some(near), Some(shadow)) = (&self.remote.near, self.song.shadow()) else {
            self.remote.reopen = None;
            return false;
        };
        if !shadow.is_offline() {
            // A song of the host's is here.
            self.remote.reopen = None;
            return false;
        }
        if asked {
            let failed = near.opening == Some(Opening::Failed);
            if failed {
                self.not_reopened();
            }
            return failed;
        }
        // The list comes before the host says it has no song open.
        let head = shadow.head();
        let listed = head
            .place
            .and_then(|place| near.songs.iter().find(|s| s.place == place));
        // A new song nobody edited is kept nowhere: another is the same.
        let new = head.place.is_none()
            && !head.unsaved
            && shadow.waiting() == 0
            && self.project().tracks.len() <= 1;
        let (number, name) = match listed {
            Some(song) => (Some(song.number), song.name.clone()),
            None if new => (None, crate::remote::view::far_open::NEW_SONG.into()),
            None => {
                self.not_reopened();
                return true;
            }
        };
        self.remote.reopen = Some((Wanted::Shown { asked: true }, now));
        if self.remote.reopen_song(number).is_ok() {
            self.remote_asked_open(name);
        }
        true
    }

    /// The song shown here did not open again on the host: the start screen with the host's
    /// songs, and what is known of why, and of the edits it never answered.
    fn not_reopened(&mut self) {
        self.remote.reopen = None;
        let waiting = self.song.shadow().map_or(0, |s| s.waiting());
        let Some(near) = self.remote.near.as_mut() else {
            return;
        };
        let host = near.host;
        // Said by the host if it tried.
        let why = (near.opening == Some(Opening::Failed))
            .then(|| self.error.take())
            .flatten();
        near.let_go(waiting);
        self.let_song_go(host);
        let mut said = why.unwrap_or_else(|| crate::remote::host::NOT_OPENED.into());
        if waiting > 0 {
            said = format!("{said}。{}", crate::remote::view::bar::unsent_text(waiting));
        }
        self.error = Some(said);
    }
}
