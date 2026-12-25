//! What the near side shows of the host beyond the song (UI-391), over
//! [`xirius_remote::more`]:
//!
//! - the audio clips' peaks: asked for by clip id as the clips are drawn, each once, and drawn
//!   as the near side's own peaks are once they arrive (hatching until then);
//! - the meters: the host's levels, a few strips to a datagram, 25 times a second while it
//!   plays, each stamped with where the song was, and shown here when that is heard;
//! - the lists only the host can answer (its presets, its versions, its history): asked for
//!   without waiting, the screen showing what it shows while it loads until they arrive;
//! - the plugins the host has, in the browser and the insert lists, in place of this PC's.
//!
//! [`host`] is the host's side, [`near`] the near side's. Neither runs while remote control is
//! off: their state is empty and nothing calls them.

pub(crate) mod host;
pub(crate) mod near;
#[cfg(test)]
mod tests;

use xirius_core::id::TrackId;
use xirius_engine::mixer::MeterReading;
use xirius_remote::more::{MASTER, OVER};
use xirius_session::host::Strip;

use crate::mixer::meters::{level_t, t_to_db};

/// The top of the level scale a byte carries.
const TOP: f32 = 254.0;

/// A linear level (1.0 full scale) as a byte: a point of the meters' scale, [`OVER`] over
/// full scale.
pub(crate) fn level_byte(linear: f32) -> u8 {
    if !linear.is_finite() || linear <= 0.0 {
        return 0;
    }
    if linear > 1.0 {
        return OVER;
    }
    (level_t(linear) * TOP).round().clamp(0.0, TOP) as u8
}

/// The linear level of [`level_byte`]'s byte: the same point of the scale.
pub(crate) fn byte_level(b: u8) -> f32 {
    match b {
        0 => 0.0,
        OVER => 1.0 + f32::EPSILON * 8.0,
        b => {
            let db = t_to_db(f32::from(b) / TOP);
            10f32.powf(db / 20.0).min(1.0)
        }
    }
}

/// A strip's id on the wire; `None` for a track whose number does not fit.
pub(crate) fn strip_id(strip: Strip) -> Option<u32> {
    match strip {
        Strip::Master => Some(MASTER),
        Strip::Track(t) => u32::try_from(t.0).ok().filter(|id| *id != MASTER),
    }
}

pub(crate) fn id_strip(id: u32) -> Strip {
    if id == MASTER {
        Strip::Master
    } else {
        Strip::Track(TrackId(u64::from(id)))
    }
}

/// A reading as its four bytes: peak left, peak right, rms left, rms right.
pub(crate) fn reading_bytes(r: &MeterReading) -> [u8; 4] {
    [
        level_byte(r.peak[0]),
        level_byte(r.peak[1]),
        level_byte(r.rms[0]),
        level_byte(r.rms[1]),
    ]
}

pub(crate) fn bytes_reading(b: [u8; 4]) -> MeterReading {
    MeterReading {
        peak: [byte_level(b[0]), byte_level(b[1])],
        rms: [byte_level(b[2]), byte_level(b[3])],
    }
}
