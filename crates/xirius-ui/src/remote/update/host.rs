//! The host's side of an update another device asked for (ARC-066): this PC's own update
//! (UI-282), told step by step to the devices that follow it.
//!
//! It goes as 「更新を確認」, 「ダウンロード」 and 「更新して再起動」 go in the 「Xirius について」
//! panel: the feed this PC is set to, the key this build checks with, the folder it is
//! installed in. Whatever the device sent, nothing else is asked or installed.

use std::time::{Duration, Instant};

use xirius_remote::proto::Answer;
use xirius_remote::update::{Ask, Offer, Step};
use xirius_session::update;

use super::Asked;
use crate::about::CheckState;
use crate::studio::Studio;
use crate::unsaved::{After, Choice};

/// How long the question about a song not saved waits for an answer from the device. Then a
/// saved song's changes stay in its draft and the update goes on; a song never saved stops
/// it, as nothing of it would be kept.
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(120);

pub const CANNOT_INSTALL: &str = "この入れ方の Xirius は、ほかの PC から更新できません";
pub const CANNOT_RECORDING: &str = "録音中のため、いまは更新できません";
pub const CANNOT_EXPORTING: &str = "書き出し中のため、いまは更新できません";
pub const CANNOT_OPERATED: &str = "ほかの PC から操作されているため、いまは更新できません";
pub const CANNOT_OPERATING: &str = "ほかの PC を操作しているため、いまは更新できません";
pub const CANNOT_SAVING: &str = "曲を保存しているため、いまは更新できません";
pub const CANNOT_OPENING: &str = "曲を開いているため、いまは更新できません";
pub const CANNOT_ASKING: &str = "相手の PC に確認が出ているため、いまは更新できません";
pub const STOPPED: &str = "ダウンロードが途中で止まりました";
pub const NOT_READY: &str = "更新の準備ができませんでした";
pub const CALLED_OFF: &str = "更新を取りやめました";
pub const PLUGIN_STATE: &str = "プラグインの状態を保存できないため、更新を取りやめました";
/// Read on the device that asked, as near.rs says it.
pub const NOT_TAKEN: &str = super::near::NOT_TAKEN;

/// The updates asked of this PC.
#[derive(Default)]
pub(crate) struct Serving {
    /// Asks that came in, not looked at yet.
    pub(crate) incoming: Vec<Box<dyn Asked>>,
    /// The devices following the update going on.
    watchers: Vec<Box<dyn Asked>>,
    run: Option<Run>,
    /// What the host side tells a device whose version differs, as last given to it.
    offered: Option<Offer>,
    /// Why the last update did not go ahead, or did not take.
    pub(crate) failed: Option<String>,
}

/// The update going on.
struct Run {
    stage: Stage,
    /// The step told last; told again to a device that comes to follow.
    last: Step,
    /// Since when the question about a song not saved waits for the device.
    asked: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Asking the feed this PC is set to.
    Checking,
    /// The installer is downloaded and checked.
    Downloading,
    /// The checked installer is checked again before the window closes.
    Arming,
    /// The window closes as 「更新して再起動」 closes it.
    Closing,
}

impl Serving {
    fn quiet(&self) -> bool {
        self.incoming.is_empty() && self.run.is_none()
    }

    /// An update asked from another device is going on.
    pub(crate) fn running(&self) -> bool {
        self.run.is_some()
    }

    /// The window is closing for it.
    pub(crate) fn closing(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.stage == Stage::Closing)
    }
}

impl Studio {
    /// Once a step, drawn or not: the asks that came in, and the update going on.
    pub(crate) fn update_serve(&mut self, now: Instant) -> bool {
        if self.remote.net.is_none() && self.remote.serving.quiet() {
            return false;
        }
        self.offer_update();
        let asks = std::mem::take(&mut self.remote.serving.incoming);
        let changed = !asks.is_empty();
        for link in asks {
            self.update_asked(link);
        }
        self.remote.serving.watchers.retain(|w| !w.is_closed());
        if self.remote.serving.run.is_some() {
            self.update_advance(now);
        }
        changed
    }

    /// Why this PC cannot be updated from another device now.
    pub(crate) fn update_cannot(&self) -> Option<&'static str> {
        Some(if !self.can_download_update() {
            CANNOT_INSTALL
        } else if self.transport.take.is_some() {
            CANNOT_RECORDING
        } else if self.export.running() {
            CANNOT_EXPORTING
        } else if self.remote.operated() {
            CANNOT_OPERATED
        } else if self.remote.near.is_some() {
            CANNOT_OPERATING
        } else if self.saving.is_some() {
            CANNOT_SAVING
        } else if self.opening.is_some() {
            CANNOT_OPENING
        } else if self.unsaved.is_some() {
            // A question on this PC's screen is the person's: the update does not answer it.
            CANNOT_ASKING
        } else {
            return None;
        })
    }

    /// What a device whose version differs is told, given to the host side when it changes.
    fn offer_update(&mut self) {
        let running = self.remote.serving.running();
        let offer = Offer {
            cannot: if running {
                None
            } else {
                self.update_cannot().map(str::to_string)
            },
            failed: self.remote.serving.failed.clone(),
            running,
        };
        if self.remote.serving.offered.as_ref() == Some(&offer) {
            return;
        }
        // Until the device has started there is no one to tell: it is told on a later step.
        if self
            .remote
            .within(|d| d.host().set_update_offer(Some(offer.clone())))
            .is_ok()
        {
            self.remote.serving.offered = Some(offer);
        }
    }

    /// A device asked: to update (one going on is followed, not started again), or to follow
    /// the one going on.
    fn update_asked(&mut self, link: Box<dyn Asked>) {
        let serving = &mut self.remote.serving;
        if let Some(run) = &serving.run {
            link.tell(run.last.clone());
            serving.watchers.push(link);
            return;
        }
        match link.ask() {
            Ask::Start => match self.update_cannot() {
                Some(why) => link.tell(Step::Failed { why: why.into() }),
                None => {
                    self.remote.serving.watchers.push(link);
                    self.update_begin();
                }
            },
            _ => link.tell(match serving.failed.clone() {
                Some(why) => Step::Failed { why },
                None => Step::Idle,
            }),
        }
    }

    fn update_begin(&mut self) {
        self.remote.serving.failed = None;
        self.remote.serving.run = Some(Run {
            stage: Stage::Checking,
            last: Step::Idle,
            asked: None,
        });
        self.update_tell(Step::Checking);
        // The feed this PC is set to, asked now: not an answer kept from earlier.
        self.manual_update_check();
    }

    /// Tells the devices following, once for each change.
    fn update_tell(&mut self, step: Step) {
        let serving = &mut self.remote.serving;
        let Some(run) = serving.run.as_mut() else {
            return;
        };
        if run.last == step {
            return;
        }
        for w in &serving.watchers {
            w.tell(step.clone());
        }
        run.last = step;
    }

    fn update_stage(&mut self, stage: Stage) {
        if let Some(run) = self.remote.serving.run.as_mut() {
            run.stage = stage;
        }
    }

    fn update_advance(&mut self, now: Instant) {
        self.poll_update();
        let Some(stage) = self.remote.serving.run.as_ref().map(|r| r.stage) else {
            return;
        };
        match stage {
            Stage::Checking => {
                if self.update.asking() || self.update.check == CheckState::Checking {
                    return;
                }
                if let CheckState::Failed(why) = &self.update.check {
                    let why = why.clone();
                    return self.update_fail(why);
                }
                if self.update.newer.is_none() {
                    return self.update_end(Step::Latest);
                }
                if self.update.ready.is_some()
                    && self.update.progress().phase == update::Phase::Ready
                {
                    return self.update_arm();
                }
                match self.start_update_download() {
                    Ok(()) => self.update_stage(Stage::Downloading),
                    Err(why) => self.update_fail(why),
                }
            }
            Stage::Downloading => {
                let p = self.update.progress();
                match p.phase {
                    update::Phase::Downloading => self.update_tell(Step::Downloading {
                        got: p.got,
                        total: (p.total > 0).then_some(p.total),
                    }),
                    update::Phase::Verifying => self.update_tell(Step::Verifying),
                    update::Phase::Ready if !self.update.downloading() => self.update_arm(),
                    update::Phase::Failed(why) => self.update_fail(why),
                    update::Phase::Idle if !self.update.downloading() => {
                        self.update_fail(STOPPED.into())
                    }
                    _ => {}
                }
            }
            Stage::Arming => {
                if self.update.pending.is_some() {
                    self.update_closing();
                } else if !self.update.arming() {
                    let why = self.update.notice.clone();
                    self.update_fail(why.unwrap_or_else(|| NOT_READY.into()));
                }
            }
            Stage::Closing => self.update_closing_step(now),
        }
    }

    /// The installer is checked once more and waits for the close.
    fn update_arm(&mut self) {
        match self.arm_install() {
            Ok(()) => {
                self.update_stage(Stage::Arming);
                if self.update.pending.is_some() {
                    self.update_closing();
                }
            }
            Err(why) => self.update_fail(why),
        }
    }

    /// The song open now, opened again by the device once this PC is back: a song kept on
    /// disk, by its name.
    fn update_song(&self) -> Option<String> {
        (!self.song.is_draft() && self.song.record_dir().is_some())
            .then(|| self.project().name.clone())
    }

    fn update_closing(&mut self) {
        self.update_stage(Stage::Closing);
        let song = self.update_song();
        self.update_tell(Step::Closing { song });
        // As it starts again, this PC takes devices again: the one that asked links again.
        if let Some(net) = &self.remote.net {
            net.note_resume(Some(xirius_remote::Resume {
                from: update::CURRENT.into(),
                at: xirius_remote::store::now_secs(),
            }));
        }
    }

    /// While the window closes: the question about a song not saved goes to the devices, and
    /// their answer is the person's.
    fn update_closing_step(&mut self, now: Instant) {
        // Drawn or not, the save the close waits for moves on.
        self.poll_saving();
        let asked = self
            .save_question()
            .filter(|a| matches!(a.after, After::Close))
            .map(|a| (a.name.clone(), a.new_song));
        match asked {
            Some((name, new_song)) => {
                let since = {
                    let run = self.remote.serving.run.as_mut().unwrap();
                    *run.asked.get_or_insert(now)
                };
                self.update_tell(Step::Unsaved { name, new_song });
                let answer = self
                    .remote
                    .serving
                    .watchers
                    .iter_mut()
                    .find_map(|w| w.answer());
                let choice = match answer {
                    Some(Answer::Save) => Some(Choice::Save),
                    Some(Answer::Discard) => Some(Choice::Discard),
                    Some(Answer::Cancel) => Some(Choice::Cancel),
                    // Nobody answers: nothing is lost either way.
                    None if now.saturating_duration_since(since) >= ANSWER_WAIT => {
                        Some(if new_song {
                            Choice::Cancel
                        } else {
                            Choice::Discard
                        })
                    }
                    None => None,
                };
                if let Some(choice) = choice {
                    if let Some(run) = self.remote.serving.run.as_mut() {
                        run.asked = None;
                    }
                    self.answer_save(choice);
                    let song = self.update_song();
                    self.update_tell(Step::Closing { song });
                }
            }
            None => {
                // Answered here, by the person at this PC.
                if self
                    .remote
                    .serving
                    .run
                    .as_mut()
                    .is_some_and(|r| r.asked.take().is_some())
                {
                    let song = self.update_song();
                    self.update_tell(Step::Closing { song });
                }
                // The plug-ins' state could not be taken: going on would lose it, and only
                // the person at this PC could say so.
                if self.close_state_question() {
                    self.answer_unsaved(false);
                    return self.update_fail(PLUGIN_STATE.into());
                }
                // Another question the person at this PC was asked meanwhile (another song to
                // open, a draft to delete): it stays theirs, and the update stops.
                if self.unsaved.is_some() {
                    self.drop_update_install(CALLED_OFF.into());
                    return self.update_fail(CANNOT_ASKING.into());
                }
            }
        }
        if self.update.pending.is_none() && !self.update.launched() {
            let why = self.update.notice.clone();
            self.update_fail(why.unwrap_or_else(|| CALLED_OFF.into()));
        }
    }

    /// The installer was started and the window goes: the devices following are told.
    pub(crate) fn update_launched(&mut self) {
        if !self.remote.serving.closing() {
            return;
        }
        let song = self.update_song();
        self.update_tell(Step::Restarting { song });
    }

    /// An update from another device closes the window as 「更新して再起動」 does, drawn or
    /// not. True when the window goes now.
    pub(crate) fn remote_update_quit(&mut self) -> bool {
        use crate::context::key_more::WindowAsk;
        if !self.remote.serving.closing() || self.window_ask != Some(WindowAsk::Quit) {
            return false;
        }
        self.window_ask = None;
        self.close_now()
    }

    fn update_fail(&mut self, why: String) {
        self.update_end(Step::Failed { why: why.clone() });
        self.remote.serving.failed = Some(why);
    }

    /// The update ends here: the devices are told the last step.
    fn update_end(&mut self, step: Step) {
        let closing = self.remote.serving.closing();
        for w in self.remote.serving.watchers.drain(..) {
            w.tell(step.clone());
        }
        self.remote.serving.run = None;
        if closing && let Some(net) = &self.remote.net {
            net.note_resume(None);
        }
    }

    /// Xirius started again after an update another device asked for: says whether the
    /// update took. It takes devices again as it did before the update, by what was saved
    /// ([`xirius_remote::Device::start`]): one turned away meanwhile stays so.
    pub(crate) fn update_resumed(&mut self, note: xirius_remote::Resume) {
        if note.from == update::CURRENT {
            self.remote.serving.failed = Some(NOT_TAKEN.into());
        }
    }
}
