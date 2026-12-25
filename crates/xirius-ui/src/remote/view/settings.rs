//! 設定 › 一般 › ほかの PC (UI-391): whether other PCs may operate this one, the pairing code,
//! the PCs allowed and 「PC の起動時に Xirius を起動」. Built with the settings' own parts, between
//! 「AI」 and 「更新」, only while remote control is on ([`Studio::remote_shown`]).

use std::time::Instant;

use xirius_design::{FontSize, Radius, Weight};

use crate::draw::Align;
use crate::popup::{Cell, Look};
use crate::remote::{DeviceId, PeerRow};
use crate::settings::parts::{self, ROW_H};
use crate::settings::scene::{self, B, Op};
use crate::settings::{Do, Undo};
use crate::studio::{Rect, Studio};
use xirius_session::background::Job;

pub const HEADING: &str = "ほかの PC";
pub const ALLOW: &str = "ほかの PC からの操作を許可";
pub const LOGIN: &str = "PC の起動時に Xirius を起動";
pub const CODE: &str = "接続コード";
pub const MAKE: &str = "作成";
pub const COPY: &str = "コピー";
pub const EXPIRED: &str = "期限切れ";
pub const USED: &str = "使用済み";
pub const ALLOWED: &str = "許可した PC";
pub const NONE: &str = "なし";
pub const LIVE: &str = "接続中";
pub const REVOKE_TIP: &str = "許可を取り消す";
pub const ASK_TAIL: &str = "の許可を取り消しますか";
pub const ASK_BODY: &str = "次につなぐには、新しい接続コードが必要です";
pub const KEEP: &str = "やめる";
pub const REVOKE: &str = "取り消す";

/// The width the code's start is shown in, and the buttons'.
const CODE_W: f32 = 200.0;
const BUTTON_W: f32 = 84.0;
const BUTTON_H: f32 = 28.0;
/// A row of the PCs allowed: its height and the gap under it.
const PEER_H: f32 = 32.0;
const PEER_GAP: f32 = 4.0;
/// The confirmation's card.
const ASK_W: f32 = 330.0;
const ASK_H: f32 = 148.0;
/// How long the sign-in switch trusts what it last read of the system.
const LOGIN_FRESH: std::time::Duration = std::time::Duration::from_secs(2);

/// What a press on the section does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Allow(bool),
    Login(bool),
    MakeCode,
    CopyCode,
    /// The bin of a PC allowed: asks first.
    AskRevoke(DeviceId),
    /// 「やめる」 on the question.
    Keep,
    /// 「取り消す」 on the question.
    Revoke,
}

/// A PC allowed, as its row shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: DeviceId,
    pub name: String,
    /// It operates this PC now.
    pub live: bool,
    /// When it last connected, as the row says it.
    pub when: String,
}

/// What the section shows, read from remote control as the screen is built.
#[derive(Clone, PartialEq)]
pub struct Section {
    pub accepting: bool,
    /// Whether Xirius starts when this person signs in to the PC (`None`: the system has no
    /// such place).
    pub login: Option<bool>,
    /// The start of the open code (cut to its box) and the time left, `m:ss`.
    pub code: Option<(String, String)>,
    /// Why the last code is gone.
    pub ended: Option<super::CodeEnd>,
    pub copied: bool,
    pub peers: Vec<Peer>,
}

/// The code's start is shown and copied; it never goes in a `Debug`.
impl std::fmt::Debug for Section {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Section")
            .field("accepting", &self.accepting)
            .field("login", &self.login)
            .field("code", &self.code.as_ref().map(|(_, left)| left))
            .field("ended", &self.ended)
            .field("copied", &self.copied)
            .field("peers", &self.peers)
            .finish()
    }
}

/// The question 「〈名前〉の許可を取り消しますか」.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub id: DeviceId,
    pub name: String,
    /// The button the keys are on: 0 「やめる」, 1 「取り消す」.
    pub focus: usize,
}

impl Section {
    /// The section as remote control stands now; `None` while it is off.
    pub fn of(s: &Studio, now: Instant) -> Option<Section> {
        let src = s.remote_src();
        if !src.available() {
            return None;
        }
        let operator = src.operator();
        let peers = src
            .devices()
            .into_iter()
            .map(|p: PeerRow| {
                let live = operator.as_ref().is_some_and(|o| o.is(&p));
                Peer {
                    id: p.id,
                    when: if live {
                        LIVE.to_string()
                    } else {
                        p.last_seen
                            .or(Some(p.added))
                            .map(super::ago)
                            .unwrap_or_default()
                    },
                    name: p.name,
                    live,
                }
            })
            .collect();
        Some(Section {
            accepting: src.accepting(),
            login: s.remote_login_state(),
            code: src.code(now).map(|(text, left)| {
                (
                    crate::settings::fit_back(text, FontSize::Small, CODE_W),
                    super::mmss(left),
                )
            }),
            ended: s.remote_view.code_end,
            copied: s.remote_view.copied_until.is_some_and(|t| t > now),
            peers,
        })
    }
}

/// The heading over the PCs allowed: as a group's, closer to the row above.
fn sub_heading(b: &mut B, text: &str, x: f32, y: f32) -> f32 {
    let r = Rect::new(x, y + 6.0, 400.0, 16.0);
    b.text(
        text,
        FontSize::Caption,
        Weight::Semibold,
        b.c.ink,
        r,
        Align::Left,
    );
    r.bottom() + 4.0
}

/// A button of the settings' kind: a face, a word, centred (the 一般 page's 「更新を確認」).
fn button(b: &mut B, r: Rect, icon: Option<&'static str>, text: &str, act: Do) {
    let hot = b.hot(r);
    let mut cell = Cell::new(r, Look::Button).text(text);
    cell.icon = icon;
    b.scene.texts.push(text.to_string());
    b.ops.push(Op::UpdateCell(Box::new(cell), hot));
    b.item(r, act, None);
}

/// The section, from `y`: gives the y under it.
pub fn section(b: &mut B, sec: &Section, x: f32, y: f32, w: f32) -> f32 {
    let c = b.c;
    let mut y = parts::gh(b, HEADING, x, y);
    // Whether other PCs may operate this one.
    let r = Rect::new(x, y, w, ROW_H);
    parts::label(b, r, Some("cable"), ALLOW, None);
    parts::toggle(
        b,
        r.right(),
        r,
        sec.accepting,
        Do::Remote(Act::Allow(!sec.accepting)),
        None,
    );
    y = r.bottom();
    // Started at sign-in, so a PC away from it can be reached.
    if let Some(on) = sec.login {
        let r = Rect::new(x, y, w, ROW_H);
        parts::label(b, r, Some("power"), LOGIN, None);
        parts::toggle(b, r.right(), r, on, Do::Remote(Act::Login(!on)), None);
        y = r.bottom();
    }
    if !sec.accepting {
        return y;
    }
    // The pairing code: made on a press, shown cut, copied whole.
    let r = Rect::new(x, y, w, ROW_H);
    parts::label(b, r, Some("lock"), CODE, None);
    let by = r.y + (ROW_H - BUTTON_H) / 2.0;
    let mut right = r.right() - BUTTON_W;
    match &sec.code {
        Some((head, left)) => {
            let copy = Rect::new(right, by, BUTTON_W, BUTTON_H);
            button(
                b,
                copy,
                sec.copied.then_some("check"),
                COPY,
                Do::Remote(Act::CopyCode),
            );
            let left = format!("残り {left}");
            let lw = scene::width(&left, FontSize::Caption);
            right -= 12.0 + lw;
            b.digits(
                &left,
                FontSize::Caption,
                Weight::Regular,
                c.ink,
                Rect::new(right, r.y, lw + 2.0, r.h),
                Align::Left,
            );
            right -= 12.0 + CODE_W;
            b.text(
                head,
                FontSize::Small,
                Weight::Regular,
                c.ink_strong,
                Rect::new(right, r.y, CODE_W, r.h),
                Align::Left,
            );
        }
        None => {
            button(
                b,
                Rect::new(right, by, BUTTON_W, BUTTON_H),
                None,
                MAKE,
                Do::Remote(Act::MakeCode),
            );
            if let Some(end) = sec.ended {
                let word = match end {
                    super::CodeEnd::Expired => EXPIRED,
                    super::CodeEnd::Used => USED,
                };
                let ew = scene::width(word, FontSize::Caption);
                right -= 12.0 + ew;
                b.text(
                    word,
                    FontSize::Caption,
                    Weight::Regular,
                    c.ink,
                    Rect::new(right, r.y, ew + 2.0, r.h),
                    Align::Left,
                );
            }
        }
    }
    y = r.bottom();
    // The PCs allowed, as the plugin page lists its folders.
    y = sub_heading(b, ALLOWED, x, y);
    if sec.peers.is_empty() {
        b.text(
            NONE,
            FontSize::Small,
            Weight::Regular,
            c.ink,
            Rect::new(x, y, w, PEER_H),
            Align::Left,
        );
        return y + PEER_H;
    }
    let well = crate::settings::faces(c).well;
    for p in &sec.peers {
        let r = Rect::new(x, y, w, PEER_H);
        b.round(r, well, Radius::S);
        b.icon("cable", parts::small_icon_at(r.x + 10.0, r), c.ink);
        // The bin at the end, the time left of it, the name in what is left.
        let bin = Rect::new(r.right() - 6.0 - 24.0, r.y + 4.0, 24.0, 24.0);
        let tw = scene::width(&p.when, FontSize::Caption);
        let mut tx = bin.x - 8.0 - tw;
        b.text(
            &p.when,
            FontSize::Caption,
            Weight::Regular,
            c.ink,
            Rect::new(tx, r.y, tw + 2.0, r.h),
            Align::Left,
        );
        if p.live {
            tx -= 6.0 + 6.0;
            // design-lint: allow(exception-family) 接続中の点（いまつながっている PC の印、承認済みのモックの緑）
            b.round(
                Rect::new(tx, r.y + (r.h - 6.0) / 2.0, 6.0, 6.0),
                c.ok,
                Radius::Pill,
            );
        }
        let nx = r.x + 10.0 + 14.0 + 8.0;
        let name = crate::settings::fit_back(&p.name, FontSize::Small, (tx - 12.0 - nx).max(0.0));
        b.text(
            &name,
            FontSize::Small,
            Weight::Regular,
            c.ink_strong,
            Rect::new(nx, r.y, (tx - nx).max(0.0), r.h),
            Align::Left,
        );
        parts::icon_button(
            b,
            bin,
            "trash",
            Do::Remote(Act::AskRevoke(p.id)),
            Some(REVOKE_TIP),
        );
        y = r.bottom() + PEER_GAP;
    }
    y - PEER_GAP
}

/// Where the question's card and its two buttons are, in a window of `size`.
pub fn ask_rects(size: (f32, f32)) -> (Rect, Rect, Rect) {
    let w = ASK_W.min((size.0 - 24.0).max(0.0));
    let card = Rect::new(
        ((size.0 - w) / 2.0).round(),
        ((size.1 - ASK_H) / 2.0).round(),
        w,
        ASK_H,
    );
    let bw = |t: &str| scene::width(t, FontSize::Small) + 24.0;
    let y = card.bottom() - 16.0 - BUTTON_H;
    let revoke = Rect::new(card.right() - 16.0 - bw(REVOKE), y, bw(REVOKE), BUTTON_H);
    let keep = Rect::new(revoke.x - 8.0 - bw(KEEP), y, bw(KEEP), BUTTON_H);
    (card, keep, revoke)
}

/// 「〈名前〉の許可を取り消しますか」 over the whole screen: the name gives way, the end stays.
pub fn ask(b: &mut B, ask: &Ask, screen: Rect) {
    let c = b.c;
    b.fill(screen, c.veil);
    b.item(screen, Do::Nothing, None);
    let (card, keep, revoke) = ask_rects((screen.w, screen.h));
    b.shadow(card);
    b.round(card, c.paper, Radius::M);
    b.item(card, Do::Nothing, None);
    let tail = format!(" {ASK_TAIL}");
    let room = card.w - 32.0 - scene::width(&tail, FontSize::Lead);
    let name = crate::settings::fit_back(&ask.name, FontSize::Lead, room.max(0.0));
    b.text(
        &format!("{name}{tail}"),
        FontSize::Lead,
        Weight::Semibold,
        c.ink_strong,
        Rect::new(card.x + 16.0, card.y + 16.0, card.w - 32.0, 28.0),
        Align::Left,
    );
    b.text(
        ASK_BODY,
        FontSize::Caption,
        Weight::Regular,
        c.ink,
        Rect::new(card.x + 16.0, card.y + 52.0, card.w - 32.0, 18.0),
        Align::Left,
    );
    // The ring of the button the keys are on, round it, under its face.
    let focused = if ask.focus == 0 { keep } else { revoke };
    b.round(
        Rect::new(
            focused.x - 2.0,
            focused.y - 2.0,
            focused.w + 4.0,
            focused.h + 4.0,
        ),
        c.ring,
        Radius::S,
    );
    let hot = b.hot(keep);
    b.ops.push(Op::UpdateCell(
        Box::new(Cell::new(keep, Look::Button).text(KEEP)),
        hot,
    ));
    b.scene.texts.push(KEEP.to_string());
    b.item(keep, Do::Remote(Act::Keep), None);
    let hot = b.hot(revoke);
    b.ops.push(Op::UpdateCell(
        Box::new(Cell::new(revoke, Look::Danger).text(REVOKE)),
        hot,
    ));
    b.scene.texts.push(REVOKE.to_string());
    b.item(revoke, Do::Remote(Act::Revoke), None);
}

impl Studio {
    /// Whether Xirius starts at sign-in, as the system last said (read again every
    /// [`LOGIN_FRESH`] while the page shows; what was asked while it is written; a stand-in
    /// keeps its own). `None` where the system has no such list: no row.
    pub(crate) fn remote_login_state(&self) -> Option<bool> {
        let v = &self.remote_view;
        if v.stage.is_some() {
            return Some(v.login_stage);
        }
        if !super::login::supported() {
            return None;
        }
        if let Some((Some(asked), _)) = &v.login_job {
            return Some(*asked);
        }
        Some(v.login_seen.is_some_and(|(_, on)| on))
    }

    /// Once a frame: a registration whose Xirius is gone is written again (once), what
    /// the system said is taken, and the system is read again while 設定 › 一般 shows. True
    /// while it is being read or written, and when it changed.
    pub(crate) fn remote_login_tick(&mut self, now: Instant) -> bool {
        use super::login;
        if self.remote_view.stage.is_some() || !login::supported() {
            return false;
        }
        if !self.remote_view.repaired {
            self.remote_view.repaired = true;
            // Runs to its end even when its handle is dropped; nothing waits for it.
            let _ = Job::spawn("remote-login-repair", || Ok(login::repair(&login::System)));
        }
        if let Some((asked, job)) = &self.remote_view.login_job {
            let Some(result) = job.poll() else {
                return true;
            };
            let asked = *asked;
            self.remote_view.login_job = None;
            match result {
                Ok(on) => self.remote_view.login_seen = Some((now, on.unwrap_or(false))),
                Err(e) => {
                    self.remote_view.login_seen = None;
                    if asked.is_some() {
                        self.remote_settings_tell(e);
                    }
                }
            }
            return true;
        }
        let page = self
            .settings
            .as_ref()
            .is_some_and(|ui| ui.section == crate::settings::Section::General);
        let stale = self
            .remote_view
            .login_seen
            .is_none_or(|(at, _)| now.duration_since(at) >= LOGIN_FRESH);
        if page && stale {
            match Job::spawn("remote-login-read", || Ok(login::enabled(&login::System))) {
                Ok(job) => self.remote_view.login_job = Some((None, job)),
                Err(_) => self.remote_view.login_seen = Some((now, false)),
            }
        }
        false
    }

    /// What a press on the section does.
    pub(crate) fn remote_settings_do(&mut self, act: Act) {
        let now = Instant::now();
        match act {
            Act::Allow(on) => {
                if let Err(e) = self.remote_src_mut().set_accepting(on) {
                    self.remote_settings_tell(e.to_string());
                }
                self.remote_view.code_end = None;
            }
            Act::Login(on) => {
                if self.remote_view.stage.is_some() {
                    self.remote_view.login_stage = on;
                } else if !self
                    .remote_view
                    .login_job
                    .as_ref()
                    .is_some_and(|(asked, _)| asked.is_some())
                {
                    // A read under way gives way (its answer would be from before).
                    use super::login::{System, enabled, set};
                    match Job::spawn("remote-login-set", move || {
                        set(&System, on)?;
                        Ok(enabled(&System))
                    }) {
                        Ok(job) => self.remote_view.login_job = Some((Some(on), job)),
                        Err(e) => self.remote_settings_tell(e),
                    }
                }
            }
            Act::MakeCode => {
                self.remote_view.code_end = None;
                self.remote_view.copied_until = None;
                if let Err(e) = self.remote_src_mut().open_code() {
                    self.remote_settings_tell(e.to_string());
                }
            }
            Act::CopyCode => {
                let text = self.remote_src().code(now).map(|(t, _)| t.to_string());
                if let Some(text) = text {
                    // The screen puts it on the clipboard on its next frame.
                    self.ai.copy = Some(text);
                    self.remote_view.copied_until = Some(now + super::COPIED);
                }
            }
            Act::AskRevoke(id) => {
                let name = self
                    .remote_src()
                    .devices()
                    .into_iter()
                    .find(|d| d.id == id)
                    .map(|d| d.name);
                if let (Some(name), Some(ui)) = (name, self.settings.as_mut()) {
                    ui.remote_ask = Some(Ask { id, name, focus: 0 });
                }
            }
            Act::Keep => {
                if let Some(ui) = self.settings.as_mut() {
                    ui.remote_ask = None;
                }
            }
            Act::Revoke => {
                let ask = self.settings.as_mut().and_then(|ui| ui.remote_ask.take());
                if let Some(ask) = ask {
                    self.remote_revoke(ask.id);
                }
            }
        }
    }

    /// Takes a PC off the list: it cannot operate this one again without a new code.
    pub(crate) fn remote_revoke(&mut self, id: DeviceId) {
        if let Err(e) = self.remote_src_mut().revoke(id) {
            self.remote_settings_tell(e.to_string());
        }
    }

    pub(super) fn remote_settings_tell(&mut self, text: String) {
        if let Some(ui) = self.settings.as_mut() {
            ui.tell(text, None);
        }
    }

    /// The keys while the question is asked: ← → Tab move between its buttons, Enter and Space
    /// press, Esc is 「やめる」. True when the question had them.
    pub(crate) fn remote_settings_key(&mut self, key: &str) -> bool {
        let Some(ask) = self.settings.as_mut().and_then(|ui| ui.remote_ask.as_mut()) else {
            return false;
        };
        match key {
            "tab" | "left" | "right" => ask.focus = 1 - ask.focus.min(1),
            "escape" => self.remote_settings_do(Act::Keep),
            "enter" | "space" => {
                let act = if ask.focus == 0 {
                    Act::Keep
                } else {
                    Act::Revoke
                };
                self.remote_settings_do(act);
            }
            _ => {}
        }
        true
    }

    /// 「取り消す」 on the toast that said a PC was registered.
    pub(crate) fn remote_undo(&mut self, undo: &Undo) -> bool {
        match undo {
            Undo::Revoke(id) => {
                self.remote_revoke(*id);
                true
            }
            _ => false,
        }
    }
}
