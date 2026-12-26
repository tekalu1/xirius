//! The answers to the engine's questions about a plugin's parameters, for a list of its knobs
//! (PLG-080). They are read where every other call into the plugin is made: on this host's
//! main thread, the plugin's UI thread. The audio thread is never waited on.

use xirius_engine::wire::{MAX_ASKS, MAX_TEXT, ParamAnswer, ParamAsk, ParamShape};

use crate::formats::Loaded;

/// `ParameterInfo::kIsReadOnly`.
const VST3_READ_ONLY: i32 = 1 << 1;
/// `ParameterInfo::kIsHidden`.
const VST3_HIDDEN: i32 = 1 << 4;

impl Loaded {
    /// Answers each question in order. More than [`MAX_ASKS`] are refused unread.
    pub fn answer(&self, asks: &[ParamAsk]) -> Result<Vec<ParamAnswer>, String> {
        if asks.len() > MAX_ASKS {
            return Err(format!("{} questions at once", asks.len()));
        }
        Ok(asks.iter().map(|a| self.answer_one(a)).collect())
    }

    fn answer_one(&self, ask: &ParamAsk) -> ParamAnswer {
        match ask {
            ParamAsk::Shape => ParamAnswer::Shape(self.shapes()),
            ParamAsk::Now(id) => {
                let value = self.value(*id).filter(|v| v.is_finite());
                ParamAnswer::Now {
                    id: *id,
                    value,
                    text: value.and_then(|v| self.text(*id, v)),
                }
            }
            ParamAsk::Text(id, value) => {
                let value = if value.is_finite() {
                    value.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ParamAnswer::Text {
                    id: *id,
                    value,
                    text: self.text(*id, value),
                }
            }
            ParamAsk::Parse(id, text) => {
                let mut end = text.len().min(MAX_TEXT);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let value = match self {
                    Loaded::Vst3(p) => p.param_from_text(*id, &text[..end]),
                    Loaded::Clap(p) => p.param_from_text(*id, &text[..end]),
                };
                ParamAnswer::Parse {
                    id: *id,
                    value: value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)),
                }
            }
        }
    }

    fn shapes(&self) -> Vec<ParamShape> {
        match self {
            Loaded::Vst3(p) => p
                .params()
                .into_iter()
                .map(|p| ParamShape {
                    id: p.id,
                    list: p.is_list(),
                    hidden: p.flags & VST3_HIDDEN != 0,
                    read_only: p.flags & VST3_READ_ONLY != 0,
                    steps: p.step_count.max(0) as u32,
                    default: finite_01(p.default),
                    title: p.title,
                    unit: p.units.trim().to_string(),
                })
                .collect(),
            Loaded::Clap(p) => p
                .params()
                .iter()
                .map(|p| ParamShape {
                    id: p.id,
                    title: p.title.clone(),
                    unit: String::new(),
                    steps: p.step_count().max(0) as u32,
                    list: p.is_enum(),
                    hidden: p.is_hidden(),
                    read_only: p.is_read_only(),
                    default: finite_01(p.default_normalized()),
                })
                .collect(),
        }
    }

    fn value(&self, id: u32) -> Option<f64> {
        match self {
            Loaded::Vst3(p) => p.param(id),
            Loaded::Clap(p) => p.param(id),
        }
    }

    fn text(&self, id: u32, value: f64) -> Option<String> {
        let text = match self {
            Loaded::Vst3(p) => p.param_text(id, value),
            Loaded::Clap(p) => p.param_text(id, value),
        }?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

fn finite_01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
