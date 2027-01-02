//! The AI on the screen (AI-003, AI-022, AI-025..AI-028, AI-030, AI-033,
//! AI-034, AI-036, AI-037): what it may do, how to reach it, and how its work
//! shows.
//!
//! The app holds no model (AI-019). An AI is an MCP client that reaches the
//! song over the loopback server the screen starts ([`Connection`]); each of
//! its runs comes to the screen's thread as a [`xirius_mcp::Job`] and is
//! answered there by [`Studio::ai_job`], so the song has one owner.
//!
//! * The top bar's stars open a pop-over with the four permission levels
//!   (`ai.permission.set`), where to connect, and what the AI did last.
//! * What the AI changed keeps a thin purple edge until a person touches it
//!   (the notes' `ai` flag and the session's marks).
//! * While the AI works, its notes flicker, a band runs over them and the
//!   stars twinkle; moved notes glide to their new place; its newest history
//!   row glows once. Each motion is about a second, and only fill, opacity,
//!   position and size change. With the OS's reduced motion, nothing moves
//!   and the edges stay.

mod endpoint;
mod paint;
pub mod serve;
pub mod shots;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use serde_json::json;
use xirius_core::AiPermission;
use xirius_core::id::{ClipId, NoteId};
use xirius_core::session::RunResult;
use xirius_core::{CmdError, ErrorCode, Risk};
use xirius_design::{AI_LOOP_MS, Easing, Layout, Motion};

use crate::popup::{Action, Cell, Look};
use crate::roll::NoteView;
use crate::song::AI_ROW;
use crate::studio::{Rect, Studio};

pub(crate) type Before = Option<(ClipId, HashMap<NoteId, NoteView>)>;

pub(crate) use paint::clip_marked;
pub use paint::{overlay, paint_bar_button, paint_cell, paint_fresh};

/// The pop-over's width.
pub const W: f32 = 300.0;
/// How long a note the AI moved takes to reach its place.
pub const GLIDE_MS: u64 = 600;
const PAD: f32 = Layout::POPUP_PAD;
const SEG: f32 = 36.0;
const SEG_H: f32 = 28.0;
const INSET: f32 = 2.0;

/// One permission level: its icon, its name and what it lets the AI do.
pub struct Level {
    pub permission: AiPermission,
    pub icon: &'static str,
    pub name: &'static str,
    pub about: &'static str,
}

/// The four levels, from none to all (AI-012, AI-022).
pub const LEVELS: [Level; 4] = [
    Level {
        permission: AiPermission::Off,
        icon: "power",
        name: "オフ",
        about: "AI からの操作をすべて拒否します",
    },
    Level {
        permission: AiPermission::Read,
        icon: "eye",
        name: "読み取りのみ",
        about: "変更は実行せず、ドライランの結果を返します",
    },
    Level {
        permission: AiPermission::Edit,
        icon: "pencil",
        name: "編集",
        about: "曲の編集・書き出しとプリセットの保存ができます",
    },
    Level {
        permission: AiPermission::Save,
        icon: "unlock",
        name: "編集と保存",
        about: "曲の保存やファイルの整理もできます",
    },
];

pub fn level(p: AiPermission) -> &'static Level {
    LEVELS
        .iter()
        .find(|l| l.permission == p)
        .unwrap_or(&LEVELS[2])
}

/// A press in the pop-over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Level(AiPermission),
    /// Puts how to connect on the clipboard.
    Copy,
    AskRenew,
    CancelRenew,
    Renew,
}

/// How each part of the pop-over is painted.
#[derive(Clone, Debug, PartialEq)]
pub enum AiLook {
    /// The stars and the title.
    Head,
    Busy,
    Confirm,
    /// The well the levels sit in.
    Tray,
    /// One level: its icon, lit when on.
    Seg,
    /// The level's name (`text`) and what it lets the AI do (`hint`).
    About,
    /// Where to connect, or why it cannot be reached.
    Url {
        down: bool,
    },
    /// What the AI did last (`text`) and what came of it (`hint`).
    Last {
        refused: bool,
    },
}

/// Where an MCP client reaches the song.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    pub url: String,
    pub token: String,
}

impl Connection {
    /// What an MCP client's settings want: the server, with its token.
    pub fn settings(&self) -> String {
        let v = json!({"mcpServers": {"xirius": {
            "type": "http",
            "url": self.url,
            "headers": {"Authorization": format!("Bearer {}", self.token)},
        }}});
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }
}

/// The pop-over's line for a change the level turned into a proposal.
const READ_ONLY: &str = "「読み取りのみ」のため、ドライランの結果を返しました";
const READ_ONLY_PLAN: &str = "ドライラン: ";

/// What the AI did last, as the pop-over says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    /// "AI · 操作名".
    pub label: String,
    pub text: String,
    /// Not run: the permission, or a person's answer, stopped it.
    pub refused: bool,
}

/// What one picture of the pop-over shows.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub level: AiPermission,
    pub connection: Option<Result<String, String>>,
    pub copied: bool,
    pub busy_port: Option<u16>,
    pub confirm_renew: bool,
    pub renewing: bool,
    pub last: Option<Last>,
}

/// What the top bar's stars look like now (AI-036): each star's size and
/// strength.
#[derive(Clone, Debug, PartialEq)]
pub struct BarAi {
    pub level: AiPermission,
    pub star: (f32, f32),
    pub spark: (f32, f32),
    /// The AI is at work.
    pub working: bool,
}

impl Default for BarAi {
    fn default() -> Self {
        BarAi {
            level: AiPermission::Edit,
            star: (1.0, 1.0),
            spark: (1.0, 1.0),
            working: false,
        }
    }
}

/// Notes the AI moved, where they were, and when.
#[derive(Clone, Debug)]
struct Glide {
    clip: ClipId,
    from: HashMap<NoteId, NoteView>,
    at_ms: u64,
}

/// The AI's part of the screen.
#[derive(Debug, Default)]
pub struct Ai {
    pub motion: Motion,
    /// A fixed time (tests and pictures); the wall clock when `None`.
    pub clock: Option<u64>,
    /// Where an MCP client reaches the song, or why it cannot.
    pub connection: Option<Result<Connection, String>>,
    pub last: Option<Last>,
    /// Text for the screen to put on the clipboard.
    pub copy: Option<String>,
    copied: bool,
    pub(crate) busy_port: Option<u16>,
    pub(crate) confirm_renew: bool,
    pub(crate) renew_requested: bool,
    pub(crate) renewing: bool,
    /// The AI's newest history step, and when it was written.
    fresh: Option<(u64, u64)>,
    glide: Option<Glide>,
}

impl Ai {
    pub fn now(&self) -> u64 {
        self.clock.unwrap_or_else(xirius_core::store::now_ms)
    }

    /// How far (0..1) into a loop of `ms` the time is, `delay` ms late.
    fn phase(&self, ms: u32, delay: u64) -> f32 {
        let ms = u64::from(ms.max(1));
        ((self.now() + ms - delay % ms) % ms) as f32 / ms as f32
    }

    /// The fresh history step, and how far (0..1) its glow is; `None` when
    /// it has finished. Under reduced motion the glow stays lit.
    pub fn fresh(&self) -> Option<(u64, f32)> {
        let (n, at) = self.fresh?;
        if self.motion.reduced {
            return Some((n, 0.0));
        }
        let t = self.now().saturating_sub(at) as f32 / AI_LOOP_MS as f32;
        (t < 1.0).then_some((n, t))
    }

    /// Where a note the AI moved is drawn now: from where it was toward
    /// `to`, or `to` itself once there.
    pub fn glide(&self, clip: ClipId, id: NoteId, to: NoteView) -> GlideAt {
        let Some(g) = self.glide.as_ref().filter(|g| g.clip == clip) else {
            return GlideAt::Still;
        };
        let Some(from) = g.from.get(&id).filter(|f| **f != to) else {
            return GlideAt::Still;
        };
        let t = self.now().saturating_sub(g.at_ms) as f32 / GLIDE_MS as f32;
        if self.motion.reduced || t >= 1.0 {
            return GlideAt::Still;
        }
        GlideAt::Moving(*from, ease(Easing::OUT, t))
    }

    fn gliding(&self) -> bool {
        self.glide
            .as_ref()
            .is_some_and(|g| !self.motion.reduced && self.now().saturating_sub(g.at_ms) < GLIDE_MS)
    }

    /// One star's size and strength as it twinkles (`delay` ms late).
    fn twinkle(&self, delay: u64) -> (f32, f32) {
        let k = ease(Easing::ORGANIC, peak(self.phase(AI_LOOP_MS, delay), 0.5));
        (1.0 + 0.25 * k, 1.0 - 0.6 * k)
    }

    /// A note's flicker while the AI works on it: its strength and its
    /// height, `delay` ms late.
    pub fn flicker(&self, delay: u64) -> (f32, f32) {
        if self.motion.reduced {
            return (1.0, 1.0);
        }
        let k = ease(Easing::ORGANIC, peak(self.phase(AI_LOOP_MS, delay), 0.4));
        (1.0 - 0.6 * k, 1.0 + 0.35 * k)
    }

    /// Where the band that runs over the AI's work is: its left edge, from
    /// -1 (out to the left) to `1 / width` (out to the right), as a part of
    /// the width it runs over.
    pub fn scan(&self, width: f32) -> f32 {
        let p = ease(Easing::ORGANIC, self.phase(AI_LOOP_MS, 0));
        -width + p * (1.0 + width)
    }
}

/// Where a note is drawn while the AI moves it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlideAt {
    Still,
    /// From here, this far (0..1) along.
    Moving(NoteView, f32),
}

/// 0 → 1 at `top` → 0 over one loop.
fn peak(p: f32, top: f32) -> f32 {
    if p < top {
        p / top
    } else {
        (1.0 - p) / (1.0 - top)
    }
}

/// A CSS `cubic-bezier` at `x` (0..1).
pub fn ease(e: Easing, x: f32) -> f32 {
    let [x1, y1, x2, y2] = e.0;
    let x = x.clamp(0.0, 1.0);
    let bez = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(x1, x2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez(y1, y2, (lo + hi) / 2.0)
}

// ------------------------------------------------------------------- the view

fn ai(rect: Rect, look: AiLook) -> Cell {
    Cell::new(rect, Look::Ai(look))
}

/// The pop-over's cells from (0, 0) = its top-left corner.
pub fn cells(v: &View) -> Vec<Cell> {
    let cw = W - PAD * 2.0;
    let mut cells = vec![ai(Rect::new(PAD, PAD, cw, 20.0), AiLook::Head).text("AI の権限")];
    let mut y = PAD + 20.0 + 10.0;

    let tray_w = SEG * LEVELS.len() as f32 + INSET * 2.0;
    cells.push(ai(
        Rect::new(PAD, y, tray_w, SEG_H + INSET * 2.0),
        AiLook::Tray,
    ));
    for (i, l) in LEVELS.iter().enumerate() {
        cells.push(
            ai(
                Rect::new(PAD + INSET + SEG * i as f32, y + INSET, SEG, SEG_H),
                AiLook::Seg,
            )
            .icon(l.icon)
            .text(l.name)
            .tip(l.about)
            .on(l.permission == v.level)
            .act(Action::Ai(Act::Level(l.permission))),
        );
    }
    y += SEG_H + INSET * 2.0 + 10.0;
    cells.push(Cell::new(Rect::new(PAD, y, cw, 16.0), Look::Label).text("接続先"));
    y += 16.0 + 4.0;
    let (url, down) = match &v.connection {
        Some(Ok(url)) => (url.clone(), false),
        Some(Err(why)) => (why.clone(), true),
        None => ("未接続".to_string(), true),
    };
    cells.push(ai(Rect::new(PAD, y, cw, 20.0), AiLook::Url { down }).text(url));
    y += 20.0 + 8.0;
    if let Some(port) = v.busy_port {
        cells.push(
            ai(Rect::new(PAD, y, cw, 40.0), AiLook::Busy)
                .text(format!("ポート {port} は使用中です"))
                .hint("今回だけ別のポートで待ち受けています"),
        );
        y += 48.0;
    }
    if v.confirm_renew && !down {
        cells.push(
            ai(Rect::new(PAD, y, cw, 20.0), AiLook::Confirm)
                .text("登録済みの AI のアプリは接続できなくなります"),
        );
        y += 28.0;
        let half = (cw - 4.0) / 2.0;
        cells.push(
            Cell::new(Rect::new(PAD, y, half, 28.0), Look::Button)
                .text("キャンセル")
                .act(Action::Ai(Act::CancelRenew)),
        );
        cells.push(
            Cell::new(Rect::new(PAD + half + 4.0, y, half, 28.0), Look::Primary)
                .text("作り直す")
                .act(Action::Ai(Act::Renew)),
        );
    } else {
        let copy = Cell::new(Rect::new(PAD, y, cw - 80.0, 28.0), Look::Button).text(if v.copied {
            "コピーしました"
        } else {
            "接続情報をコピー"
        });
        let renew =
            Cell::new(Rect::new(PAD + cw - 76.0, y, 76.0, 28.0), Look::Button).text("作り直す");
        let disabled = down || v.renewing;
        cells.push(if disabled {
            copy.off()
        } else {
            copy.act(Action::Ai(Act::Copy))
        });
        cells.push(if disabled {
            renew.off()
        } else {
            renew.act(Action::Ai(Act::AskRenew))
        });
    }
    y += 28.0;

    if let Some(last) = &v.last {
        y += 14.0;
        cells.push(Cell::new(Rect::new(PAD, y, cw, 16.0), Look::Label).text("最後の操作"));
        y += 16.0 + 4.0;
        cells.push(
            ai(
                Rect::new(PAD, y, cw, 40.0),
                AiLook::Last {
                    refused: last.refused,
                },
            )
            .text(&last.label)
            .tip(&last.text),
        );
    }
    cells
}

// ------------------------------------------------------------------- the studio

impl Studio {
    pub(crate) fn ai_view(&self) -> View {
        View {
            level: self.song.session().ai_permission(),
            connection: self.ai.connection.as_ref().map(|c| match c {
                Ok(c) => Ok(c.url.clone()),
                Err(e) => Err(e.clone()),
            }),
            copied: self.ai.copied,
            busy_port: self.ai.busy_port,
            confirm_renew: self.ai.confirm_renew,
            renewing: self.ai.renewing,
            last: self.ai.last.clone(),
        }
    }

    /// What the top bar's stars look like now.
    pub(crate) fn ai_bar(&self) -> BarAi {
        let level = self.song.session().ai_permission();
        let working = self.ai_working();
        let (star, spark) = if working && !self.ai.motion.reduced {
            (self.ai.twinkle(0), self.ai.twinkle(400))
        } else {
            ((1.0, 1.0), (1.0, 1.0))
        };
        BarAi {
            level,
            star,
            spark,
            working,
        }
    }

    /// The AI's latest edits are still running (their glow is on).
    pub(crate) fn ai_working(&self) -> bool {
        self.song.session().ai_activity().is_live(self.ai.now())
    }

    /// Is the AI marked on this id: changed by it and not touched since?
    pub(crate) fn ai_marked(&self, id: &str) -> bool {
        let a = self.song.session().ai_activity();
        a.marks.iter().any(|t| t.id == id)
    }

    /// Is the AI at work on this id now?
    pub(crate) fn ai_editing(&self, id: &str) -> bool {
        self.ai_working()
            && self
                .song
                .session()
                .ai_activity()
                .editing
                .iter()
                .any(|t| t.id == id)
    }

    /// Something of the AI's moves: the screen wants the next frame.
    pub(crate) fn ai_moving(&self) -> bool {
        !self.ai.motion.reduced
            && (self.ai_working() || self.ai.gliding() || self.ai.fresh().is_some())
    }

    /// A press in the pop-over. Returns whether the screen changed.
    pub(crate) fn ai_act(&mut self, act: Act) -> bool {
        match act {
            Act::Level(p) => {
                if let Err(e) = self
                    .song
                    // design-lint: allow(ui-blocking-io) PRJ-031 review: Song::ensure_inline refuses unreviewed Session handlers; model edits enqueue history, and reviewed status/list calls use window caches.
                    .run("ai.permission.set", json!({"level": p.as_str()}))
                {
                    self.error = Some(e);
                }
                self.ai.copied = false;
            }
            Act::AskRenew => {
                if matches!(self.ai.connection, Some(Ok(_))) && !self.ai.renewing {
                    self.ai.confirm_renew = true;
                }
            }
            Act::CancelRenew => self.ai.confirm_renew = false,
            Act::Renew => {
                if self.ai.confirm_renew
                    && matches!(self.ai.connection, Some(Ok(_)))
                    && !self.ai.renewing
                {
                    self.ai.confirm_renew = false;
                    self.ai.copied = false;
                    self.ai.renewing = true;
                    self.ai.renew_requested = true;
                }
            }
            Act::Copy => {
                if let Some(Ok(c)) = &self.ai.connection {
                    self.ai.copy = Some(c.settings());
                    self.ai.copied = true;
                }
            }
        }
        self.refresh_popup();
        true
    }

    /// What the question on the screen asks, as an AI that waits for the answer is told.
    fn asked(&self) -> Option<String> {
        self.unsaved.as_ref()?;
        let elsewhere = self.elsewhere_question().map(|ask| ask.told());
        Some(elsewhere.unwrap_or_else(|| ASKING_SAVE.into()))
    }

    /// Runs one of the AI's commands on the song and answers it (AI-023):
    /// the session checks the permission and says why it refuses; the
    /// screen keeps what came of it and starts the motion.
    pub fn ai_job(&mut self, job: xirius_mcp::Job) {
        self.dispatch_ai(job, false);
    }

    /// Called at the same boundary as worker completion, including when minimized.
    /// A look may pass a held edit, but edits always leave from the front.
    pub(crate) fn poll_waiting_ai(&mut self) -> bool {
        // Even a look borrows the session. Give both windows their replay
        // frame first, then looks can pass an ongoing drag as usual.
        if self.song.waiting_ai.is_empty() || self.saving.is_some() || self.input_pending() {
            return false;
        }
        let index = if self.gesture_active() && !self.input_blocked() && self.recovery.is_none() {
            let Some(i) = self
                .song
                .waiting_ai
                .iter()
                .position(|j| looks_only(&j.command))
            else {
                return false;
            };
            i
        } else {
            0
        };
        let job = self.song.waiting_ai.remove(index).unwrap();
        self.dispatch_ai(job, true);
        true
    }

    fn dispatch_ai(&mut self, job: xirius_mcp::Job, resumed: bool) {
        let look = looks_only(&job.command);
        if !look && self.recovery.is_some() {
            job.answer(Err(CmdError::conflict(
                "曲を復元するかどうかを聞いています",
            )));
            return;
        }
        if !look && let Some(question) = self.asked() {
            job.answer(Err(CmdError::conflict(question)));
            return;
        }
        // A host's song: the AI's edits would change the copy here only.
        // A look at it is answered from the copy here, whatever else holds the screen.
        if self.song.shadow().is_some() {
            if looks_only(&job.command) {
                self.read_far_copy(job);
            } else {
                job.answer(Err(CmdError::conflict(FAR_EDIT)));
            }
            return;
        }
        // Another PC operates this one, and nothing of its own holds the song (ARC-063): a look
        // is answered as beside a person; an edit is the other PC's to make meanwhile.
        if self.remote.operated() && !self.work_holds_input() && self.macro_run.is_none() {
            if looks_only(&job.command) {
                self.read_beside_person(job);
            } else {
                job.answer(Err(CmdError::conflict(OPERATED_EDIT)));
            }
            return;
        }
        // Another MCP edit or background read has borrowed the session. An
        // explicit save, open, or a question still refuses new edits.
        if self.saving.as_ref().is_some_and(|s| s.borrows_session()) {
            self.song.waiting_ai.push_back(job);
            return;
        }
        if self.input_blocked() || self.macro_run.is_some() {
            job.answer(Err(CmdError::conflict(if self.opening.is_some() {
                crate::opening::BUSY.into()
            } else if self.remote_opening_holds() {
                // The host's song is on its way here (UI-391).
                crate::opening::TITLE.into()
            } else if self.sound_preparing() {
                crate::prepare_card::TITLE.into()
            } else {
                self.asked().unwrap_or_else(|| "保存中です".into())
            })));
            return;
        }
        if self.input_pending()
            || (!look && (self.gesture_active() || (!resumed && !self.song.waiting_ai.is_empty())))
        {
            self.song.waiting_ai.push_back(job);
            return;
        }
        if look && (self.human_interaction_active() || !self.song.waiting_ai.is_empty()) {
            self.read_beside_person(job);
            return;
        }
        // A device's knob still turning is its own step before what comes from outside: an
        // undo takes it back, not the step before it (L2-par-1).
        self.device_sweep_end();
        if matches!(
            job.command.as_str(),
            "project.open" | "version.open" | "project.new"
        ) || (job.command == "ai.decide" && self.song.session().is_open_decision(&job.raw))
        {
            self.open_mcp(job);
            return;
        }
        if self.transport.is_windowed()
            && !job.opts.dry_run
            && self
                .song
                .session()
                .save_request(&job.command, &job.raw)
                .is_some()
        {
            self.save_for_mcp(job, None);
            return;
        }
        let deferred = self.transport.is_windowed();
        // Every connected Session command, including unknown future extensions,
        // executes on its owner. Open/save protocols above retain their guards.
        if deferred {
            self.io_command_for_mcp(job);
            return;
        }
        // design-lint: allow(ui-blocking-io) PRJ-031 review: synchronous offline adapter; ai_run refuses window mode and connected jobs use the Session worker.
        let r = self.ai_run(&job.command, &job.raw, &job.opts);
        job.answer(r);
    }

    /// Answers a look from outside while the person works (MCP-009). A look in
    /// [`LOOKS_ONLY`] changes neither the song nor the selection, the view or the sound, so it
    /// is answered without ending what the person holds: no knob's step is closed, no menu,
    /// palette or roll is shut, no key is let go, and the reply is not told on the screen. In
    /// a window the session visits its owner for a moment as for the screen's own rescan;
    /// the person's input meanwhile waits and is not lost.
    fn read_beside_person(&mut self, job: xirius_mcp::Job) {
        if self.transport.is_windowed() {
            self.read_on_worker(job);
            return;
        }
        // design-lint: allow(ui-blocking-io) PRJ-031 review: synchronous offline adapter for a look; window mode reads on the Session worker above.
        let r = xirius_mcp::persist::run_and_persist(
            self.song.session_mut(),
            &job.command,
            &job.raw,
            &job.opts,
        );
        job.answer(r);
    }

    /// Answers a look at another PC's song from the copy here (UI-391). Only a look the song
    /// itself answers (`Handler::Read`) is: one the session runs asks this PC's player, files,
    /// settings or history, which have nothing of the song shown, and is refused saying so. Nothing goes
    /// to the worker: the copy stays where the host's changes land.
    fn read_far_copy(&mut self, job: xirius_mcp::Job) {
        let on_song = {
            let registry = self.song.registry();
            let name = registry.canonical(&job.command);
            registry
                .get(name)
                .is_some_and(|d| matches!(d.handler, xirius_core::command::Handler::Read(_)))
        };
        if !on_song {
            job.answer(Err(CmdError::conflict(FAR_LOOK)));
            return;
        }
        let session = self.song.session_mut();
        // design-lint: allow(ui-blocking-io) UI-391: a look at the copy of another PC's song in memory; it neither changes nor reads a file.
        let r = session.run(&job.command, &job.raw, &job.opts);
        job.answer(r);
    }

    pub(crate) fn ai_run(
        &mut self,
        command: &str,
        raw: &serde_json::Map<String, serde_json::Value>,
        opts: &xirius_core::session::RunOptions,
    ) -> Result<RunResult, CmdError> {
        if self.transport.is_windowed() {
            return Err(CmdError::conflict("窓のコマンドは所有者の処理が必要です"));
        }
        if self.sound_preparing() {
            return Err(CmdError::conflict(crate::prepare_card::TITLE));
        }
        let before = self.ai_before();
        let r =
            // design-lint: allow(ui-blocking-io) PRJ-031 review: synchronous offline adapter; ai_run refuses window mode and connected jobs use the Session worker.
            xirius_mcp::persist::run_and_persist(self.song.session_mut(), command, raw, opts);
        self.ai_complete(command, &r, before);
        r
    }

    pub(crate) fn ai_before(&self) -> Before {
        self.roll_target().map(|t| {
            let from = t.notes.iter().map(|n| (n.id, NoteView::from(n))).collect();
            (t.clip.id, from)
        })
    }

    // after_edit already follows the mixer, channel, devices and rack fields.
    // Retire only input whose owning object disappeared, before rebuilding rows.
    fn prune_ai_targets(&mut self) {
        let p = self.project();
        if self
            .input_map
            .name
            .as_ref()
            .is_some_and(|n| !p.tracks.contains_key(&n.track))
        {
            self.input_map.name = None;
        }
        if self
            .head_fader
            .entry
            .as_ref()
            .is_some_and(|e| !p.tracks.contains_key(&e.track))
        {
            self.head_fader.entry = None;
        }
        if self
            .selected_clip
            .is_some_and(|(_, c)| p.find_clip(c).is_none())
        {
            self.selected_clip = None;
        }
        let gone = |row| match row {
            crate::tree::RowKind::Track(t) => !p.tracks.contains_key(&t),
            crate::tree::RowKind::Folder(f) => !p.folders.contains_key(&f),
        };
        self.arrange.clips.retain(|(t, c)| {
            p.tracks
                .get(t)
                .is_some_and(|track| track.clips.iter().any(|clip| clip.id == *c))
        });
        let count = self.arrange.tracks.len();
        self.arrange.tracks.retain(|row| !gone(*row));
        if count != self.arrange.tracks.len() {
            self.arrange.touched();
        }
        if self.arrange.anchor.is_some_and(gone) {
            self.arrange.anchor = None;
        }
        if self.selected_row.is_some_and(gone) {
            self.selected_row = self.arrange.tracks.first().copied();
        }
        if self
            .inspector
            .target
            .as_ref()
            .is_some_and(|t| t.ids.iter().any(|id| missing_id(&p, id)))
        {
            self.inspector.target = None;
            self.inspector.field = None;
        }
        if self
            .palette
            .as_ref()
            .and_then(|a| a.form.as_ref())
            .is_some_and(|form| missing_args(&p, &form.seed))
        {
            self.palette = None;
        }
        if self.mixer.preset_panel.is_some_and(|panel| {
            !xirius_core::session::exists(&p, &xirius_core::id::AnyId::Plugin(panel.id))
        }) {
            self.mixer.preset_panel = None;
        }
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| self.popup_target_gone(popup.kind))
        {
            self.popup = None;
            self.ctx = None;
        }
    }

    pub(crate) fn popup_target_gone(&self, kind: crate::popup::PopupKind) -> bool {
        use crate::{context::Run, instrument::menu::Menu, popup::PopupKind::*};
        use xirius_core::{id::AnyId, session::exists};
        let p = self.project();
        match kind {
            Color(t)
            | Output(t)
            | Input(t)
            | Insert(t)
            | Send(t)
            | Instrument(t)
            | Layer(t)
            | MacroAxis(t, _)
            | MacroTargets(t, _)
            | AutomationTargets(t, _)
            | InstMenu(Menu::Chain(t)) => !p.tracks.contains_key(&t),
            FolderColor(f) | FolderBus(f) => !p.folders.contains_key(&f),
            SplitMode(t, n) => !p.tracks.contains_key(&t) || !exists(&p, &AnyId::RackNode(n)),
            KeySources(id) | PadOutput(id) => !exists(&p, &AnyId::Plugin(id)),
            Plugin(t, id)
            | CrashedPlugin(t, id)
            | InstMenu(Menu::Preset(t, id) | Menu::Row(t, id) | Menu::Params(t, id)) => !p
                .tracks
                .get(&t)
                .is_some_and(|track| track.inserts.iter().any(|x| x.id == id)),
            AutoValue(at) => self.point_view(at).is_none(),
            Context => self.ctx.as_ref().is_some_and(|c| {
                let gone = |v: &serde_json::Value| {
                    v.as_object().is_some_and(|args| missing_args(&p, args))
                };
                c.ask.as_ref().is_some_and(|a| gone(&a.args))
                    || c.trail
                        .first()
                        .unwrap_or(&c.items)
                        .iter()
                        .any(|item| match &item.run {
                            Run::Field(_, v, _)
                            | Run::Ask(_, v, _, _)
                            | Run::AskNumber(_, v, _, _)
                            | Run::Cmd(_, v) => gone(v),
                            Run::Do(
                                crate::context::Act::OpenPlugin(_, id)
                                | crate::context::Act::RestartPlugin(id),
                            ) => !exists(&p, &AnyId::Plugin(*id)),
                            _ => false,
                        })
            }),
            _ => false,
        }
    }

    pub(crate) fn ai_complete(
        &mut self,
        command: &str,
        r: &Result<RunResult, CmdError>,
        before: Before,
    ) {
        if run_changed(r) || r.as_ref().is_ok_and(|run| run.step.is_some()) {
            self.prune_ai_targets();
        }
        let label = format!("{AI_ROW}{}", self.song.friendly(command));
        match r {
            Ok(run) if run.step.is_some() => {
                let now = self.ai.now();
                self.ai.fresh = run.step.map(|n| (n, now));
                if let Some((clip, from)) = before {
                    self.ai.glide = Some(Glide {
                        clip,
                        from,
                        at_ms: now,
                    });
                }
                self.ai.last = Some(Last {
                    label,
                    text: run.message.clone(),
                    refused: false,
                });
                self.after_edit();
            }
            Ok(run) if run.dry_run || run.decision.is_some() => {
                // The core's reason is long for one line; say it as the
                // pop-over names the level, with what would change (AI-027).
                let text = if run.forced_dry_run && !run.changes.is_empty() {
                    format!("{READ_ONLY_PLAN}{}が変更されます", run.changes.summary())
                } else if run.forced_dry_run {
                    READ_ONLY.into()
                } else {
                    run.message.clone()
                };
                self.ai.last = Some(Last {
                    label,
                    text,
                    refused: run.forced_dry_run || run.decision.is_some(),
                });
                self.refresh_popup();
            }
            Ok(run) => {
                // A look is not worth telling; a save, an undo or a redo is
                // (they have no step of their own).
                let looks = self
                    .song
                    .session()
                    .registry()
                    .get(command)
                    .is_some_and(|d| d.risk == Risk::Read);
                if !looks {
                    self.ai.last = Some(Last {
                        label,
                        text: run.message.clone(),
                        refused: false,
                    });
                    self.refresh_popup();
                }
                if run_changed(r) {
                    self.after_edit();
                }
            }
            Err(e) => {
                self.ai.last = Some(Last {
                    label,
                    text: e.message.clone(),
                    refused: e.code == ErrorCode::Denied,
                });
                self.refresh_popup();
            }
        }
    }
}

fn missing_id(p: &xirius_core::Project, id: &str) -> bool {
    id.parse()
        .is_ok_and(|id| !xirius_core::session::exists(p, &id))
}

fn missing_args(
    p: &xirius_core::Project,
    args: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    ["ids", "id", "track", "clip", "plugin", "folder"]
        .iter()
        .filter_map(|k| args.get(*k))
        .any(|v| {
            let gone = |v: &serde_json::Value| v.as_str().is_some_and(|id| missing_id(p, id));
            gone(v) || v.as_array().is_some_and(|ids| ids.iter().any(gone))
        })
}

/// Why the AI's edit is refused while this PC shows another PC's song (UI-391): it would change
/// the copy here only.
pub(crate) const FAR_EDIT: &str = "ほかの PC の曲を操作している間は、AI からの編集は受けられません";
/// Why a look is refused then: only one at the song's contents is answered from the copy here;
/// the rest asks this PC's player, files, settings or history.
pub(crate) const FAR_LOOK: &str =
    "ほかの PC の曲を操作している間は、曲の中身を見る問い合わせにだけ答えます";

/// Why the AI's edit is refused on a PC another one operates (ARC-063): the song is the other
/// PC's to change meanwhile. Its looks are answered.
pub(crate) const OPERATED_EDIT: &str =
    "ほかの PC から操作されている間は、AI からの編集は受けられません";
/// Why the AI waits while 「変更を保存しますか」 is asked.
pub(crate) const ASKING_SAVE: &str = "保存するかどうかを聞いています";

/// The reads answered while the person works (MCP-009): each only looks. A Read that selects,
/// moves the view, opens or folds something, plays or scans is not here, though its risk is
/// Read: done in the middle of a drag or IME composition it would change what the person holds.
/// `ops.list` and `ops.schema` are here so that an AI can find its way at any time.
pub(crate) const LOOKS_ONLY: &[&str] = &[
    "ai.activity",
    "ai.decision.get",
    "ai.pending",
    "ai.permission.get",
    "ai.request.status",
    "audio.devices",
    "audio.get",
    "browser.plugin.list",
    "browser.preset.list",
    "clip.list",
    "control.list",
    "engine.stats",
    "export.status",
    "file.list",
    "history.list",
    "job.list",
    "keymap.conflicts",
    "keymap.get",
    "keymap.which",
    "location.list",
    "macro.list",
    "midi.get",
    "midimap.list",
    "mousemap.conflicts",
    "mousemap.get",
    "note.list",
    "ops.get-result",
    "ops.hello",
    "ops.list",
    "ops.receipt",
    "ops.schema",
    "plugin.builtin.list",
    "plugin.note_source.list",
    "plugin.param.list",
    "plugin.scan.status",
    "plugin.sidechain.list",
    "plugin.stats",
    "plugin.status",
    "prefs.get",
    "preset.list",
    "project.get",
    "record.status",
    "select.get",
    "song.recent",
    "track.list",
    "track.preset.list",
    "transport.status",
    "version.list",
];

pub(crate) fn looks_only(command: &str) -> bool {
    LOOKS_ONLY.contains(&command)
}

fn run_changed(r: &Result<RunResult, CmdError>) -> bool {
    r.as_ref().is_ok_and(|r| !r.changes.items.is_empty())
}
