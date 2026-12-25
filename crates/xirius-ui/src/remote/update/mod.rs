//! Updating the host from the device that operates it, while their versions differ (ARC-066).
//!
//! The device only asks ([`near`]); the host does the rest with its own update (UI-282): it
//! asks its own release feed (stable or beta, as it is set) for the latest version, downloads
//! and checks the signed installer, closes the way 「更新して再起動」 does and starts again
//! ([`host`]). Nothing the device sends names an installer, a URL or a version. Until the
//! versions match, the link carries the update and its progress only.
//!
//! A song with changes not saved is asked about on the device, never only on the host's
//! screen: unanswered, a saved song's changes stay in its draft and the update goes on, and a
//! song never saved keeps the update from going ahead.

pub(crate) mod host;
pub(crate) mod near;
#[cfg(test)]
mod tests;

use xirius_remote::proto::Answer;
use xirius_remote::update::{Ask, Step, UpdateLink, UpdateState};

/// An update's stream on the host: what the device asked, and the way to tell it the steps.
pub(crate) trait Asked {
    fn ask(&self) -> Ask;
    fn tell(&self, step: Step);
    /// The device's answer to [`Step::Unsaved`], once it came.
    fn answer(&mut self) -> Option<Answer>;
    /// The device left, was revoked, or broke the stream.
    fn is_closed(&self) -> bool;
}

impl Asked for UpdateLink {
    fn ask(&self) -> Ask {
        UpdateLink::ask(self)
    }
    fn tell(&self, step: Step) {
        UpdateLink::tell(self, step)
    }
    fn answer(&mut self) -> Option<Answer> {
        UpdateLink::answer(self)
    }
    fn is_closed(&self) -> bool {
        UpdateLink::is_closed(self)
    }
}

/// An update asked of the host, as the device follows it.
pub(crate) trait Asking {
    fn state(&self) -> UpdateState;
    /// Answers [`Step::Unsaved`]; `false` when it could not go.
    fn answer(&self, choice: Answer) -> bool;
}

impl Asking for xirius_remote::UpdateHandle {
    fn state(&self) -> UpdateState {
        xirius_remote::UpdateHandle::state(self)
    }
    fn answer(&self, choice: Answer) -> bool {
        xirius_remote::UpdateHandle::answer(self, choice)
    }
}

/// What the start screen's card shows of an update asked of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FarUpdate {
    /// The host asks its feed, or checks the installer: 「確かめています」.
    Checking,
    /// The installer comes: 「ダウンロード N%」.
    Downloading(u8),
    /// The host closes, installs and starts again, and this PC waits for it:
    /// 「再起動しています」.
    Restarting,
    /// It did not go ahead: why, said on the card.
    Failed(String),
    /// The host did not come back in [`near::BACK_WAIT`].
    Gone,
}

impl FarUpdate {
    /// Whether the button waits (it takes no press).
    pub fn busy(&self) -> bool {
        matches!(
            self,
            FarUpdate::Checking | FarUpdate::Downloading(_) | FarUpdate::Restarting
        )
    }

    /// What the button says while it waits.
    pub fn label(&self) -> Option<String> {
        match self {
            FarUpdate::Checking => Some(CHECKING.into()),
            FarUpdate::Downloading(n) => Some(format!("ダウンロード {n}%")),
            FarUpdate::Restarting => Some(RESTARTING.into()),
            FarUpdate::Failed(_) | FarUpdate::Gone => None,
        }
    }
}

/// The card's button that asks the host to update itself.
pub const UPDATE_THERE: &str = "相手の PC を更新";
/// The card's button that opens this PC's own update, when this PC is the older.
pub const UPDATE_HERE: &str = "この PC を更新…";
pub const CHECKING: &str = "確かめています";
pub const RESTARTING: &str = "再起動しています";
