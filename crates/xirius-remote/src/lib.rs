//! The link between two Xirius devices: one operates the other from afar (remote-host design,
//! work W3; LIC-044, ARC-061).
//!
//! - [`store`]: this device's key, made the first time the remote link is used, and the lists
//!   of registered devices (allowed to operate this one; hosts this one operates).
//! - [`code`]: the one-time pairing code, `xirius-pair:1:…`.
//! - [`host::Host`]: accepts registered devices only. Unknown and revoked keys are closed
//!   right after the handshake, before any stream; a second device is told the host is busy;
//!   revoking closes open links.
//! - [`guest::Guest`]: pairs with a host and links to it, reconnecting; its state is one of
//!   six ([`state::LinkState`]).
//! - [`session`] and [`frame`]: the four kinds of flow and length-prefixed frames, limited to
//!   4 KiB until the other device is confirmed and 64 MiB after. What the frames hold is left
//!   to the next work.
//! - [`hello`]: the versions exchanged first.
//!
//! With `remote.preview` off ([`net::Settings::enabled`]), [`host::Host::start`] and
//! [`guest::Guest::start`] return before making a key, a folder or a socket.

pub mod code;
pub mod frame;
pub mod guest;
pub mod hello;
pub mod host;
pub mod net;
pub mod session;
pub mod state;
pub mod store;

pub use code::{CodeError, PairCode};
pub use guest::{Guest, LinkHandle, PairError};
pub use hello::{Hello, HelloReply, PROTOCOL_VERSION};
pub use host::{GateCounts, Host, HostEvent};
pub use net::{CloseCode, LinkError, Network, Options, RelayChoice, Settings, SettingsError};
pub use session::{Closed, Inbound, LatestReceiver, LatestSender, Link, Session};
pub use state::{LinkState, OfflineReason};
pub use store::{Peer, PeerList, Standing, Store};

/// Re-exported so the next work names keys without depending on iroh itself.
pub use iroh::{PublicKey, RelayUrl};
