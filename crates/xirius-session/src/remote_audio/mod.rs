//! The remote host's heard audio, compressed, sent in packets and played back locally
//! (ENG-082). No transport here: the sender hands out bytes, and the receiver
//! takes whatever bytes arrive, in any order.
//!
//! - [`send::Sender`] reads the host engine's [`xirius_engine::tap::HeardTap`] off the
//!   audio thread, converts to 48 kHz, and makes one Opus packet per 20 ms, at 160 or
//!   96 kbps.
//! - [`receive::Receiver`] reorders, conceals, buffers from 40 ms up to a limit (300 ms on
//!   a direct path, 600 ms through a relay), absorbs clock drift within ±0.1 % and
//!   converts to the device rate.
//! - [`play::Player`] feeds that into a song-less engine's audition port and tells which
//!   song position the device is playing.
//!
//! The caller knows the path and sets both ends to it: [`send::Sender::set_bitrate`] and
//! [`receive::Receiver::set_max_ms`]. Either may change while playing.

pub mod packet;
pub mod play;
pub mod receive;
pub mod send;

pub use packet::{Packet, Stamp};
pub use play::Player;
pub use receive::{Heard, Receiver, Stats};
pub use send::{Bitrate, Sender};
