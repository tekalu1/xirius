//! What the near side shows of the host beyond the song (UI-391): the clips' peaks, the
//! meters, the answers only the host has (its presets, its versions, its history) and the
//! plugins it has. They go inside [`crate::proto::ToHost::More`] and
//! [`crate::proto::ToNear::More`]; the peaks themselves on a bulk stream
//! ([`crate::proto::Bulk::Peaks`]), the meters as datagrams ([`Meters`]).
//!
//! Nothing here names a path of the host: a clip by its id, a plugin by its id, a preset by its
//! name.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use xirius_core::error::CmdError;
use xirius_core::time::Tick;

/// The clips one [`Ask::Peaks`] names at most; the host takes no more of one.
pub const PEAKS_AT_ONCE: usize = 32;

/// The commands [`Ask::Query`] may name: lists only the host can answer, which change nothing.
pub const QUERIES: &[&str] = &["preset.list", "version.list", "history.list"];

/// Near to host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "m", rename_all = "snake_case")]
pub enum Ask {
    /// The peaks of these clips, by their ids: each comes on a bulk stream once the host has
    /// it, or [`Told::NoPeaks`].
    Peaks { clips: Vec<String> },
    /// A list only the host has, answered with [`Told::Answer`] of the same `id`.
    Query {
        id: u64,
        name: String,
        args: Map<String, Value>,
    },
    /// The plugins the host has, answered with [`Told::Plugins`].
    Plugins,
    /// A list of a plugin's knobs (PLG-080).
    Knobs(crate::knobs::Ask),
}

/// Host to near.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "m", rename_all = "snake_case")]
pub enum Told {
    /// The clip has no peaks to send: no such clip, not a sound, or its file cannot be read.
    NoPeaks { clip: String },
    /// The answer to [`Ask::Query`] `id`, its paths taken out.
    Answer {
        id: u64,
        result: Result<Value, CmdError>,
    },
    /// The plugins the host has.
    Plugins { plugins: Vec<Plugin> },
    /// A list of a plugin's knobs (PLG-080).
    Knobs(crate::knobs::Told),
}

/// A plugin of the host: what the list shows and the id it is added by, never where it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plugin {
    pub name: String,
    pub vendor: String,
    /// `instrument` or `effect`.
    pub kind: String,
    /// `format:uid` (`vst3:…`, `clap:…`).
    pub id: String,
}

impl Plugin {
    /// The plugin's format and uid, from its id.
    pub fn format_uid(&self) -> Option<(&str, &str)> {
        let (format, uid) = self.id.split_once(':')?;
        (!format.is_empty() && !uid.is_empty()).then_some((format, uid))
    }
}

/// The largest meters datagram, with room for a relay's own bytes.
pub const METERS_MAX: usize = 1_100;
/// The meters' header after the datagram's kind: flags, the position, the part and the parts.
const HEAD: usize = 1 + 8 + 1 + 1;
/// One strip: its id and four levels.
const ENTRY: usize = 4 + 4;
/// The strip id of the master.
pub const MASTER: u32 = u32::MAX;
/// A level over full scale (the clip light).
pub const OVER: u8 = 255;

/// The levels of the strips at one moment, as the meters' datagrams carry them: each level is
/// a point of the meters' scale (0 silent, 254 the top, [`OVER`] over full scale).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meters {
    /// Where the song was when they were measured.
    pub at: Tick,
    pub playing: bool,
    /// Strip id (a track's number, [`MASTER`]), then peak left, peak right, rms left, rms right.
    pub strips: Vec<(u32, [u8; 4])>,
}

impl Meters {
    /// The datagrams (each starting with `kind`), every one at most [`METERS_MAX`] bytes: a
    /// song with more strips than fit in one is split.
    pub fn encode(&self, kind: u8) -> Vec<Vec<u8>> {
        let per = (METERS_MAX - 1 - HEAD) / ENTRY;
        let chunks: Vec<&[(u32, [u8; 4])]> = if self.strips.is_empty() {
            vec![&[]]
        } else {
            self.strips.chunks(per).collect()
        };
        let parts = chunks.len().min(usize::from(u8::MAX)) as u8;
        chunks
            .into_iter()
            .take(usize::from(parts))
            .zip(0u8..)
            .map(|(strips, part)| {
                let mut b = Vec::with_capacity(1 + HEAD + strips.len() * ENTRY);
                b.push(kind);
                b.push(u8::from(self.playing));
                b.extend_from_slice(&self.at.to_le_bytes());
                b.push(part);
                b.push(parts);
                for (id, levels) in strips {
                    b.extend_from_slice(&id.to_le_bytes());
                    b.extend_from_slice(levels);
                }
                b
            })
            .collect()
    }

    /// One datagram's meters (without its kind byte); `None` for anything else.
    pub fn decode(body: &[u8]) -> Option<Meters> {
        if body.len() < HEAD
            || body.len() > METERS_MAX
            || !(body.len() - HEAD).is_multiple_of(ENTRY)
        {
            return None;
        }
        let playing = match body[0] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let at = Tick::from_le_bytes(body[1..9].try_into().ok()?);
        let (part, parts) = (body[9], body[10]);
        if parts == 0 || part >= parts {
            return None;
        }
        let strips = body[HEAD..]
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .map(|e| {
                let id = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
                (id, [e[4], e[5], e[6], e[7]])
            })
            .collect();
        Some(Meters {
            at,
            playing,
            strips,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_and_answers_come_back_as_they_went() {
        let asks = [
            Ask::Peaks {
                clips: vec!["clp1".into()],
            },
            Ask::Query {
                id: 4,
                name: "preset.list".into(),
                args: Map::new(),
            },
            Ask::Plugins,
        ];
        for a in asks {
            let back: Ask = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
            assert_eq!(back, a);
        }
        let told = Told::Plugins {
            plugins: vec![Plugin {
                name: "Comp".into(),
                vendor: "Acme".into(),
                kind: "effect".into(),
                id: "vst3:00FF".into(),
            }],
        };
        let back: Told = serde_json::from_slice(&serde_json::to_vec(&told).unwrap()).unwrap();
        assert_eq!(back, told);
        let Told::Plugins { plugins } = told else {
            unreachable!()
        };
        assert_eq!(plugins[0].format_uid(), Some(("vst3", "00FF")));
        for id in ["nocolon", ":00FF", "vst3:"] {
            let p = Plugin {
                id: id.into(),
                ..plugins[0].clone()
            };
            assert_eq!(p.format_uid(), None, "{id}");
        }
    }

    /// A song of many strips goes in several datagrams, none larger than a relay takes; each
    /// comes back as it went.
    #[test]
    fn the_meters_fit_a_datagram_and_come_back() {
        let m = Meters {
            at: 1_920,
            playing: true,
            strips: (0..300).map(|i| (i, [i as u8, 2, 3, OVER])).collect(),
        };
        let grams = m.encode(2);
        assert!(grams.len() >= 3);
        let mut back = Vec::new();
        for g in &grams {
            assert!(g.len() <= METERS_MAX, "{}", g.len());
            assert_eq!(g[0], 2);
            let one = Meters::decode(&g[1..]).unwrap();
            assert_eq!((one.at, one.playing), (1_920, true));
            back.extend(one.strips);
        }
        assert_eq!(back, m.strips);
        let empty = Meters::default().encode(2);
        assert_eq!(empty.len(), 1);
        assert_eq!(Meters::decode(&empty[0][1..]).unwrap(), Meters::default());
    }

    #[test]
    fn broken_meters_are_none_without_a_panic() {
        let good = Meters {
            at: 5,
            playing: false,
            strips: vec![(1, [1, 2, 3, 4])],
        }
        .encode(2)
        .remove(0);
        let body = &good[1..];
        for bad in [
            &b""[..],
            &body[..HEAD - 1],
            &body[..body.len() - 1],
            &[9u8; 64][..],
            &vec![0u8; METERS_MAX + 8][..],
        ] {
            assert_eq!(Meters::decode(bad), None);
        }
        let mut zero_parts = body.to_vec();
        zero_parts[10] = 0;
        assert_eq!(Meters::decode(&zero_parts), None);
    }
}
