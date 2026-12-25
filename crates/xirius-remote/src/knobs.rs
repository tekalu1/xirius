//! A list of a host plugin's knobs, shown on the near side in place of the plugin's own
//! window (PLG-080). The near names a plugin of the song by its id and a knob by its number;
//! the host reads the plugin and answers. The values themselves are changed as any other edit
//! (`plugin.param.set`), so they are in the song and undone the same way.
//!
//! They go inside [`crate::more::Ask::Knobs`] and [`crate::more::Told::Knobs`].

use serde::{Deserialize, Serialize};

/// The knobs one [`Told::List`] carries at most; a plugin of more is sent in parts.
pub const LIST_PART: usize = 256;
/// The knobs one [`Ask::Watch`] names at most (the rows on screen, and some).
pub const WATCH_MAX: usize = 128;
/// The most choices a stepped knob shows as a menu; one of more moves in steps instead.
pub const CHOICES_MAX: u32 = 128;
/// The longest text [`Ask::Parse`] carries, in characters.
pub const TEXT_MAX: usize = 64;
/// The most knobs one list holds; the rest of a plugin of more are not shown.
pub const KNOBS_MAX: usize = 16_384;

/// Near to host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum Ask {
    /// The plugin's knobs: [`Told::List`] in parts, or [`Told::Loading`] / [`Told::Cannot`].
    List { plugin: String },
    /// The values of these knobs, sent now and whenever they change after. Replaces the last
    /// watch.
    Watch { plugin: String, ids: Vec<u32> },
    /// The list is shut: nothing more is wanted of it.
    Close,
    /// The names of a stepped knob's choices: [`Told::Choices`].
    Choices { plugin: String, id: u32 },
    /// The value the plugin reads in a text typed for a knob: [`Told::Parsed`].
    Parse {
        plugin: String,
        id: u32,
        text: String,
    },
}

/// Host to near.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum Told {
    /// The plugin is still being loaded on the host; the list follows when it is.
    Loading { plugin: String },
    /// The list cannot be shown: why, in words for the person.
    Cannot { plugin: String, why: String },
    /// Part `part` of `parts` of the plugin's knobs, in the plugin's order.
    List {
        plugin: String,
        part: u32,
        parts: u32,
        knobs: Vec<Knob>,
    },
    /// Watched knobs' values that changed.
    Values { plugin: String, values: Vec<Value> },
    /// The names of a knob's choices, the first for 0 and the last for 1.
    Choices {
        plugin: String,
        id: u32,
        names: Vec<String>,
    },
    /// What the plugin read in `text`; `None` when it could not.
    Parsed {
        plugin: String,
        id: u32,
        text: String,
        value: Option<f64>,
    },
}

/// One knob of a plugin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Knob {
    /// The plugin's number for it.
    pub id: u32,
    pub name: String,
    /// The unit the plugin gives it (may be empty).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    /// The steps between its ends: 0 glides, 1 is on / off.
    #[serde(default)]
    pub steps: u32,
    /// Its steps are named choices.
    #[serde(default)]
    pub list: bool,
    /// Normalised 0..1.
    pub default: f64,
    /// The plugin shows it but does not take it.
    #[serde(default)]
    pub read_only: bool,
}

/// A knob's value now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Value {
    pub id: u32,
    /// Normalised 0..1.
    pub value: f64,
    /// The plugin's own text for it (`-6.0 dB`); `None` when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Ask {
    /// The plugin the ask names, `None` for [`Ask::Close`].
    pub fn plugin(&self) -> Option<&str> {
        match self {
            Ask::List { plugin }
            | Ask::Watch { plugin, .. }
            | Ask::Choices { plugin, .. }
            | Ask::Parse { plugin, .. } => Some(plugin),
            Ask::Close => None,
        }
    }
}

impl Told {
    pub fn plugin(&self) -> &str {
        match self {
            Told::Loading { plugin }
            | Told::Cannot { plugin, .. }
            | Told::List { plugin, .. }
            | Told::Values { plugin, .. }
            | Told::Choices { plugin, .. }
            | Told::Parsed { plugin, .. } => plugin,
        }
    }
}

/// The parts of a list of knobs, each at most [`LIST_PART`].
pub fn parts(plugin: &str, knobs: &[Knob]) -> Vec<Told> {
    let chunks: Vec<&[Knob]> = if knobs.is_empty() {
        vec![&[]]
    } else {
        knobs.chunks(LIST_PART).collect()
    };
    let parts = chunks.len() as u32;
    chunks
        .into_iter()
        .zip(0u32..)
        .map(|(knobs, part)| Told::List {
            plugin: plugin.to_string(),
            part,
            parts,
            knobs: knobs.to_vec(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::more;

    fn knob(id: u32) -> Knob {
        Knob {
            id,
            name: format!("Knob {id}"),
            unit: "dB".into(),
            steps: 0,
            list: false,
            default: 0.5,
            read_only: false,
        }
    }

    #[test]
    fn knob_asks_and_answers_come_back_as_they_went() {
        let asks = [
            Ask::List {
                plugin: "p1".into(),
            },
            Ask::Watch {
                plugin: "p1".into(),
                ids: vec![1, 2],
            },
            Ask::Close,
            Ask::Choices {
                plugin: "p1".into(),
                id: 3,
            },
            Ask::Parse {
                plugin: "p1".into(),
                id: 3,
                text: "-6 dB".into(),
            },
        ];
        for a in asks {
            let wrapped = more::Ask::Knobs(a.clone());
            let back: more::Ask =
                serde_json::from_slice(&serde_json::to_vec(&wrapped).unwrap()).unwrap();
            assert_eq!(back, wrapped);
        }
        let told = [
            Told::Loading {
                plugin: "p1".into(),
            },
            Told::Cannot {
                plugin: "p1".into(),
                why: "止まっている".into(),
            },
            Told::Values {
                plugin: "p1".into(),
                values: vec![
                    Value {
                        id: 1,
                        value: 0.25,
                        text: Some("-6.0 dB".into()),
                    },
                    Value {
                        id: 2,
                        value: 1.0,
                        text: None,
                    },
                ],
            },
            Told::Choices {
                plugin: "p1".into(),
                id: 3,
                names: vec!["Low Pass".into(), "High Pass".into()],
            },
            Told::Parsed {
                plugin: "p1".into(),
                id: 3,
                text: "x".into(),
                value: None,
            },
        ];
        for t in told.into_iter().chain(parts("p1", &[knob(1)])) {
            let wrapped = more::Told::Knobs(t.clone());
            let back: more::Told =
                serde_json::from_slice(&serde_json::to_vec(&wrapped).unwrap()).unwrap();
            assert_eq!(back, wrapped);
        }
    }

    #[test]
    fn a_long_list_goes_in_parts() {
        let knobs: Vec<Knob> = (0..LIST_PART as u32 * 2 + 3).map(knob).collect();
        let parts = parts("p1", &knobs);
        assert_eq!(parts.len(), 3);
        let mut back = Vec::new();
        for (i, p) in parts.into_iter().enumerate() {
            let Told::List {
                part, parts, knobs, ..
            } = p
            else {
                unreachable!()
            };
            assert_eq!((part, parts), (i as u32, 3));
            assert!(knobs.len() <= LIST_PART);
            back.extend(knobs);
        }
        assert_eq!(back, knobs);
        // A plugin without knobs is one empty part.
        assert_eq!(super::parts("p1", &[]).len(), 1);
    }

    /// What is not a number, or not the right shape, is not read.
    #[test]
    fn broken_knob_asks_are_refused() {
        for bad in [
            r#"{"m":"knobs","k":"watch","plugin":"p1","ids":[-1]}"#,
            r#"{"m":"knobs","k":"watch","plugin":"p1","ids":["a"]}"#,
            r#"{"m":"knobs","k":"choices","plugin":"p1","id":1.5}"#,
            r#"{"m":"knobs","k":"list"}"#,
            r#"{"m":"knobs","k":"nothing"}"#,
            r#"{"m":"knobs","k":"parse","plugin":"p1","id":4294967296,"text":""}"#,
        ] {
            assert!(serde_json::from_str::<more::Ask>(bad).is_err(), "{bad}");
        }
    }
}
