//! What a save, or leaving the song, does about the plug-ins that do not say their state
//! (PRJ-035, PRJ-033). A song is saved whatever they answer: the ones that fail, or have not
//! answered when the wait ends, keep the state the song has for them, and the person is told
//! which. An answer that comes after that goes in the song when it comes, which is unsaved
//! again if it holds an edit.
//!
//! The wait is over the frames, never in one. It is [`SAVE_WAIT`], and only [`PULL_WAIT`] when
//! every plug-in still awaited ran the last one out, so one that never answers does not hold
//! each save up again.

use std::time::Duration;

use xirius_core::CmdResult;
use xirius_session::host::{PULL_WAIT, SAVE_WAIT, collect_pulled_in_place};
use xirius_session::plugins::{LeftOut, LeftReason, StatePull};

use crate::studio::Studio;

/// The plug-ins a save, or leaving the song, goes on without the last state of.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Left {
    plugins: Vec<LeftOut>,
    /// An ARA plug-in's archive has not come (PLG-036): the ones that came are saved.
    pub ara: bool,
}

/// How often a slow plug-in's out-of-date answer is asked for again once [`PULL_WAIT`] is over.
const STALE_AGAIN: u32 = 3;

/// How many plug-ins a notice names before it counts the rest.
const NAMED: usize = 2;

fn names(plugins: &[LeftOut], named: usize) -> String {
    let mut text: String = plugins
        .iter()
        .take(named)
        .map(|p| format!("「{}」", p.name))
        .collect();
    if plugins.len() > named {
        text += &format!("ほか {} 個", plugins.len() - named);
    }
    text
}

impl Left {
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty() && !self.ara
    }

    /// Whether what was left out may be an edit: a plug-in nothing touched since the song took
    /// its state holds none, whatever it would have answered (PRJ-035).
    pub fn may_hold_edits(&self) -> bool {
        self.ara || self.plugins.iter().any(|p| p.touched)
    }

    /// Whose edits those are, as a notice names them.
    pub fn held_by(&self) -> String {
        let held = self.plugins.iter().filter(|p| p.touched);
        let held: Vec<LeftOut> = held.cloned().collect();
        if held.is_empty() {
            return "プラグイン".into();
        }
        names(&held, NAMED)
    }

    /// Once the answers were to go in the song: one that went out of date just before is left
    /// out too, and all of them when they did not go in. The song is as it was then, and is
    /// saved; a disk that cannot be written says so itself.
    pub fn taken<T>(&mut self, pull: &StatePull, taken: &CmdResult<T>, waited: Duration) {
        self.plugins = match taken {
            Ok(_) => pull.left_out(),
            Err(error) => {
                xirius_engine::crash::note(&format!(
                    "plugin states not taken into the song: code={:?} waited_ms={}",
                    error.code,
                    waited.as_millis()
                ));
                pull.all_left_out("not taken into the song")
            }
        };
    }

    /// Whether all of it may still come.
    fn late(&self) -> bool {
        self.plugins
            .iter()
            .all(|p| p.reason == LeftReason::NoAnswer)
    }

    /// What is said once a save is done, in the words of [`crate::saving::ARA_LATE`]. `saved`:
    /// it was the song that was saved, not a mix written or a version kept.
    pub fn told(&self, saved: bool) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        if self.plugins.is_empty() {
            return Some(crate::saving::ARA_LATE.into());
        }
        let names = names(&self.plugins, NAMED);
        let done = if saved {
            "前の設定で保存しました"
        } else {
            "前の設定を使いました"
        };
        Some(if self.late() {
            let back = if saved {
                "。届くと未保存に戻ります"
            } else {
                ""
            };
            format!("{names}の最新の設定がまだ届いていないため、{done}{back}")
        } else {
            format!("{names}の最新の設定を取れないため、{done}")
        })
    }

    /// The lines the question before leaving adds (PRJ-033). `fit` cuts a plug-in's name to
    /// what the line has room for beside the text given to it.
    pub fn lines(&self, mut fit: impl FnMut(&str, &str) -> String) -> Vec<String> {
        const TAIL: &str = "の最新の設定を取れません。";
        if let Some(first) = self.plugins.first() {
            let more = match self.plugins.len() {
                1 => String::new(),
                n => format!("ほか {} 個", n - 1),
            };
            let name = fit(&first.name, &format!("「」{more}{TAIL}"));
            return vec![
                format!("「{name}」{more}{TAIL}"),
                "前の設定で保存します".into(),
            ];
        }
        if self.ara {
            return vec![
                "プラグインの編集がまだ届いていません。".into(),
                "届いた分で保存します".into(),
            ];
        }
        Vec::new()
    }

    /// For the AI's and the CLI's answer: which plug-ins, and why, with what the person is told.
    pub fn event(&self, saved: bool) -> Option<serde_json::Value> {
        self.told(saved).map(|told| {
            let plugins: Vec<_> = self
                .plugins
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "id": p.id.to_string(), "name": p.name, "reason": reason(&p.reason),
                    })
                })
                .collect();
            serde_json::json!({
                "event": EVENT, "plugins": plugins, "ara": self.ara, "message": told,
            })
        })
    }
}

const EVENT: &str = "plugin.state.left-out";
/// The field of a command's answer by which a host tells the PC that operates it (UI-391).
pub(crate) const FAR: &str = "plugin_state_left_out";

/// What a command's answer says of the plug-ins it went on without.
pub(crate) fn told_in(events: &[serde_json::Value]) -> Option<String> {
    let left = events.iter().find(|e| e["event"] == EVENT)?;
    left["message"].as_str().map(str::to_string)
}

fn reason(reason: &LeftReason) -> &'static str {
    match reason {
        LeftReason::NoAnswer => "no answer",
        LeftReason::Failed(e) if e == xirius_engine::plugin_updates::STALE_UPDATE => "changing",
        LeftReason::Failed(_) => "failed",
    }
}

impl Studio {
    /// Whether a save or an opening goes on waiting for the plug-ins it asked, `waited` so far.
    /// An answer that was out of date when it came is asked for again.
    pub(crate) fn states_awaited(&mut self, pull: &mut StatePull, waited: Duration) -> bool {
        // Counted before the out-of-date ones are looked for: an answer that comes between the two
        // is looked at in the next frame, and not taken for a good one.
        let awaited = pull.unanswered();
        // Bounded: a plug-in that changes all the time would be asked again until the wait ends.
        if (waited < PULL_WAIT || pull.asked_again() < STALE_AGAIN)
            && waited < SAVE_WAIT
            && self
                .transport
                .host()
                .is_some_and(|host| host.ask_stale_again(pull))
        {
            return true;
        }
        let limit = if awaited.iter().all(|id| self.keep.slow_plugins.contains(id)) {
            PULL_WAIT
        } else {
            SAVE_WAIT
        };
        !awaited.is_empty() && waited < limit
    }

    /// Ends the wait: the plug-ins that did not say their state are left out of `pull`, noted in
    /// the start-up log with no name of the song's, and returned. The requests not answered
    /// yet stay, for [`Studio::late_states_ready`].
    pub(crate) fn settle_states(&mut self, pull: &StatePull, waited: Duration) -> Left {
        let late = pull.settle_keeping_late();
        let plugins = pull.left_out();
        for id in pull.asked_ids() {
            match plugins.iter().find(|p| p.id == id).map(|p| &p.reason) {
                Some(LeftReason::NoAnswer) => self.keep.slow_plugins.insert(id),
                Some(LeftReason::Failed(_)) => false,
                None => self.keep.slow_plugins.remove(&id),
            };
        }
        for p in &plugins {
            let why = match &p.reason {
                LeftReason::Failed(e) => format!("{}: {e}", reason(&p.reason)),
                LeftReason::NoAnswer => reason(&p.reason).into(),
            };
            xirius_engine::crash::note(&format!(
                "plugin state left out of a save: plugin={:?} reason={why:?} waited_ms={}",
                p.name,
                waited.as_millis()
            ));
        }
        self.late_pull = late;
        Left {
            plugins,
            ara: false,
        }
    }

    /// Every beat: the plug-ins a save went on without have answered now. What they hold goes in
    /// the song at the cursor, as a draft's collection does; an edit makes it unsaved again.
    pub(crate) fn late_states_ready(&mut self) {
        if self.saving.is_some() || self.opening.is_some() || self.unsaved.is_some() {
            return;
        }
        let Some(pull) = self.late_pull.as_ref() else {
            return;
        };
        pull.reconcile(&self.song.project());
        if !pull.ready() || self.knob_held() || self.transport.recording {
            return;
        }
        let pull = self.late_pull.take().expect("looked at above");
        if pull.waited() < SAVE_WAIT {
            for id in pull.asked_ids() {
                self.keep.slow_plugins.remove(&id);
            }
        }
        pull.settle();
        if let Some(host) = self.transport.host_mut()
            && collect_pulled_in_place(self.song.session_mut(), host, &pull)
                .is_ok_and(|collected| collected.changed)
        {
            self.after_edit();
        }
    }
}
