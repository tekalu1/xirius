//! What the screen shows about a link.

use crate::hello::Hello;

/// A link's state, watched by the screen. [`LinkState::name`] gives the six names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// The first attempt is under way.
    Connecting,
    /// Connected; a session was handed over.
    Ready,
    /// The link was lost or not made; trying again, waiting longer each time (1 to 3 s).
    /// `attempt`: how many attempts have failed since the link was up, or was asked for (0:
    /// lost, and the first attempt after it is not over).
    Reconnecting { attempt: u32 },
    /// Not trying.
    Offline(OfflineReason),
    /// The host does not accept this device: never registered, or revoked.
    Refused,
    /// The versions differ; both are shown.
    Version { host: Hello, local: Hello },
}

/// Why a link is not trying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfflineReason {
    /// Stopped on this device.
    Stopped,
    /// Another device is operating the host.
    Busy,
    /// This device connected to the host again from another link.
    Replaced,
    /// The host stopped accepting remote links.
    NotAccepting,
    /// The host took its song back (「ここで操作する」).
    TakenBack,
}

impl LinkState {
    /// `connecting`, `ready`, `reconnecting`, `offline`, `refused` or `version`.
    pub fn name(&self) -> &'static str {
        match self {
            LinkState::Connecting => "connecting",
            LinkState::Ready => "ready",
            LinkState::Reconnecting { .. } => "reconnecting",
            LinkState::Offline(_) => "offline",
            LinkState::Refused => "refused",
            LinkState::Version { .. } => "version",
        }
    }

    /// Whether the link stopped trying for good.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            LinkState::Offline(_) | LinkState::Refused | LinkState::Version { .. }
        )
    }
}
