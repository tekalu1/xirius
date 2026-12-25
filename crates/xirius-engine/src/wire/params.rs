//! Reading a plugin's parameters for a list of its knobs (PLG-080): their shape (name, unit,
//! steps), their values now, and the plugin's own text for a value. The host answers on the
//! thread that owns the plugin, never on the audio thread.

use std::io;

use super::{In, Out, bad};

/// The most asks one [`super::ToHost::ReadParams`] carries; more are refused unread.
pub const MAX_ASKS: usize = 1024;
/// The longest text a [`ParamAsk::Parse`] carries, in bytes.
pub const MAX_TEXT: usize = 256;

/// One question about one plugin's parameters.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamAsk {
    /// Every parameter's shape.
    Shape,
    /// A parameter's value now (normalised), with the plugin's text for it.
    Now(u32),
    /// The plugin's text for a value the parameter could take (a choice's name).
    Text(u32, f64),
    /// The value the plugin reads in a text typed for the parameter.
    Parse(u32, String),
}

/// What one parameter is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParamShape {
    pub id: u32,
    pub title: String,
    pub unit: String,
    /// The steps between the ends: 0 glides, 1 is a switch.
    pub steps: u32,
    /// The steps are named choices.
    pub list: bool,
    pub hidden: bool,
    pub read_only: bool,
    /// Normalised.
    pub default: f64,
}

/// The answer to one [`ParamAsk`], in the same order.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamAnswer {
    Shape(Vec<ParamShape>),
    /// `value` is `None` for a parameter the plugin does not have.
    Now {
        id: u32,
        value: Option<f64>,
        text: Option<String>,
    },
    Text {
        id: u32,
        value: f64,
        text: Option<String>,
    },
    Parse {
        id: u32,
        value: Option<f64>,
    },
}

fn opt_str(o: &mut Out, v: &Option<String>) {
    match v {
        Some(s) => o.u8(1).str(s),
        None => o.u8(0),
    };
}

fn opt_f64(o: &mut Out, v: Option<f64>) {
    match v {
        Some(v) => o.u8(1).f64(v),
        None => o.u8(0),
    };
}

fn read_opt_str(i: &mut In) -> io::Result<Option<String>> {
    Ok(if i.u8()? == 0 { None } else { Some(i.str()?) })
}

fn read_opt_f64(i: &mut In) -> io::Result<Option<f64>> {
    Ok(if i.u8()? == 0 { None } else { Some(i.f64()?) })
}

pub(super) fn put_asks(o: &mut Out, asks: &[ParamAsk]) {
    o.u32(asks.len() as u32);
    for a in asks {
        match a {
            ParamAsk::Shape => {
                o.u8(0);
            }
            ParamAsk::Now(id) => {
                o.u8(1).u32(*id);
            }
            ParamAsk::Text(id, v) => {
                o.u8(2).u32(*id).f64(*v);
            }
            ParamAsk::Parse(id, text) => {
                o.u8(3).u32(*id).str(text);
            }
        }
    }
}

pub(super) fn read_asks(i: &mut In) -> io::Result<Vec<ParamAsk>> {
    let n = i.u32()? as usize;
    if n > MAX_ASKS {
        return Err(bad("number of parameter questions"));
    }
    (0..n)
        .map(|_| {
            Ok(match i.u8()? {
                0 => ParamAsk::Shape,
                1 => ParamAsk::Now(i.u32()?),
                2 => ParamAsk::Text(i.u32()?, i.f64()?),
                3 => ParamAsk::Parse(i.u32()?, i.str()?),
                _ => return Err(bad("parameter question")),
            })
        })
        .collect()
}

pub(super) fn put_answers(o: &mut Out, result: &Result<Vec<ParamAnswer>, String>) {
    let answers = match result {
        Ok(a) => a,
        Err(e) => {
            o.u8(0).str(e);
            return;
        }
    };
    o.u8(1).u32(answers.len() as u32);
    for a in answers {
        match a {
            ParamAnswer::Shape(shapes) => {
                o.u8(0).u32(shapes.len() as u32);
                for s in shapes {
                    let flags =
                        u8::from(s.list) | u8::from(s.hidden) << 1 | u8::from(s.read_only) << 2;
                    o.u32(s.id)
                        .str(&s.title)
                        .str(&s.unit)
                        .u32(s.steps)
                        .u8(flags)
                        .f64(s.default);
                }
            }
            ParamAnswer::Now { id, value, text } => {
                o.u8(1).u32(*id);
                opt_f64(o, *value);
                opt_str(o, text);
            }
            ParamAnswer::Text { id, value, text } => {
                o.u8(2).u32(*id).f64(*value);
                opt_str(o, text);
            }
            ParamAnswer::Parse { id, value } => {
                o.u8(3).u32(*id);
                opt_f64(o, *value);
            }
        }
    }
}

pub(super) fn read_answers(i: &mut In) -> io::Result<Result<Vec<ParamAnswer>, String>> {
    if i.u8()? == 0 {
        return Ok(Err(i.str()?));
    }
    let answers = i.list(|i| {
        Ok(match i.u8()? {
            0 => ParamAnswer::Shape(i.list(|i| {
                let (id, title, unit, steps, flags, default) =
                    (i.u32()?, i.str()?, i.str()?, i.u32()?, i.u8()?, i.f64()?);
                Ok(ParamShape {
                    id,
                    title,
                    unit,
                    steps,
                    list: flags & 1 != 0,
                    hidden: flags & 2 != 0,
                    read_only: flags & 4 != 0,
                    default,
                })
            })?),
            1 => ParamAnswer::Now {
                id: i.u32()?,
                value: read_opt_f64(i)?,
                text: read_opt_str(i)?,
            },
            2 => ParamAnswer::Text {
                id: i.u32()?,
                value: i.f64()?,
                text: read_opt_str(i)?,
            },
            3 => ParamAnswer::Parse {
                id: i.u32()?,
                value: read_opt_f64(i)?,
            },
            _ => return Err(bad("parameter answer")),
        })
    })?;
    Ok(Ok(answers))
}

#[cfg(test)]
mod tests {
    use super::super::{FromHost, ToHost};
    use super::*;

    #[test]
    fn parameter_reads_survive_the_trip() {
        let ask = ToHost::ReadParams {
            slot: 3,
            request: 9,
            asks: vec![
                ParamAsk::Shape,
                ParamAsk::Now(7),
                ParamAsk::Text(7, 0.25),
                ParamAsk::Parse(7, "-6 dB".into()),
            ],
        };
        assert_eq!(ToHost::decode(&ask.encode()).unwrap(), ask);
        let answer = FromHost::ParamsRead {
            slot: 3,
            request: 9,
            result: Ok(vec![
                ParamAnswer::Shape(vec![ParamShape {
                    id: 7,
                    title: "Cutoff".into(),
                    unit: "Hz".into(),
                    steps: 0,
                    list: false,
                    hidden: true,
                    read_only: false,
                    default: 0.5,
                }]),
                ParamAnswer::Now {
                    id: 7,
                    value: Some(0.5),
                    text: Some("1.0 kHz".into()),
                },
                ParamAnswer::Now {
                    id: 8,
                    value: None,
                    text: None,
                },
                ParamAnswer::Text {
                    id: 7,
                    value: 0.25,
                    text: None,
                },
                ParamAnswer::Parse {
                    id: 7,
                    value: Some(0.4),
                },
            ]),
        };
        assert_eq!(FromHost::decode(&answer.encode()).unwrap(), answer);
        let failed = FromHost::ParamsRead {
            slot: 3,
            request: 10,
            result: Err("no such plugin".into()),
        };
        assert_eq!(FromHost::decode(&failed.encode()).unwrap(), failed);
    }

    #[test]
    fn too_many_or_broken_questions_are_refused() {
        let many = ToHost::ReadParams {
            slot: 1,
            request: 1,
            asks: vec![ParamAsk::Now(1); MAX_ASKS + 1],
        };
        assert!(ToHost::decode(&many.encode()).is_err());
        let ok = ToHost::ReadParams {
            slot: 1,
            request: 1,
            asks: vec![ParamAsk::Now(1); 4],
        }
        .encode();
        for cut in 1..ok.len() {
            assert!(ToHost::decode(&ok[..cut]).is_err(), "cut at {cut}");
        }
        let mut wrong = ok.clone();
        // The first question's kind.
        wrong[1 + 4 + 8 + 4] = 9;
        assert!(ToHost::decode(&wrong).is_err());
    }
}
