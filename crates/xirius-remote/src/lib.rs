//! The link between two Xirius devices: one operates the other from afar (LIC-044, ARC-061).
//!
//! - [`store`]: this device's key, made the first time the remote link is used, and the lists
//!   of registered devices (allowed to operate this one; hosts this one operates).
//! - [`device::Device`]: the one endpoint per computer, holding the key and the folder; its
//!   host and guest sides share it.
//! - [`code`]: the one-time pairing code, `xirius-pair:2:…`.
//! - [`host::Host`]: accepting is off until turned on (or on from the start when it was saved
//!   on), and turning it off closes every incoming link. Registered devices only: unknown and
//!   revoked keys are closed right after the handshake, before any stream; a second device is
//!   told the host is busy; revoking closes open links, and a revoked device is registered
//!   again only by a new code.
//! - [`guest::Guest`]: pairs with a host and links to it, reconnecting; its state is one of
//!   six ([`state::LinkState`]).
//! - [`session`] and [`frame`]: the four kinds of flow and length-prefixed frames, limited to
//!   4 KiB until the other device is confirmed and 64 MiB after. What the frames hold is left
//!   to the next work.
//! - [`hello`]: the versions exchanged first.
//! - [`update`]: while the versions differ, the device may ask the host to update itself from
//!   its own release feed; nothing else passes until they match.
//! - [`close`]: a device about to open a song the host has open asks the host to close it, and
//!   takes the song as it was there.
//!
//! Nothing is made (no key, no folder, no socket) before [`device::Device::start`]. Xirius calls
//! it as it starts only where the remote link is used ([`store::Store::kept`]: devices may
//! connect, or a host is registered), and otherwise once the person lets devices connect or
//! adds a host.

pub mod close;
pub mod code;
pub mod device;
pub mod frame;
pub mod guest;
pub mod hello;
pub mod host;
pub mod knobs;
pub mod more;
pub mod net;
pub mod proto;
pub mod session;
pub mod state;
pub mod store;
pub mod update;

pub use close::{CloseHandle, CloseLink, CloseState, Handed, Without};
pub use code::{CodeError, PairCode};
pub use device::Device;
pub use guest::{Guest, LinkHandle, PairError, UpdateHandle};
pub use hello::{Hello, HelloReply, PROTOCOL_VERSION};
pub use host::{GateCounts, Host, HostEvent};
pub use net::{CloseCode, LinkError, Network, Options, RelayChoice, Settings, SettingsError};
pub use session::{BulkReceiver, Closed, Inbound, LatestReceiver, LatestSender, Link, Session};
pub use state::{LinkState, OfflineReason};
pub use store::{Kept, Peer, PeerList, Resume, Standing, Store};

/// Re-exported so the next work names keys without depending on iroh itself.
pub use iroh::{PublicKey, RelayUrl};
