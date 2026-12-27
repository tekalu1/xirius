//! The start screen with other PCs (UI-391): 「この PC | スタジオの PC」 over the columns, the
//! chosen PC's recent songs and 新規, 「ほかの PC を追加…」 under 「DAWproject を開く…」, and the
//! card that takes a pairing code.
//!
//! While the chosen PC is being reached its rows stand where its songs will (the same rows, the
//! same height); one that cannot be reached says why in the list's place, with what can be done,
//! once one attempt has failed. The link goes on trying behind it, and the songs take its place
//! when it is made.

use xirius_design::{FontSize, Layout as L, Radius, Weight};
use xirius_remote::{CodeError, PairError};

use super::{Phase, THIS_PC};
use crate::draw::{Align, Pen};
use crate::home::{Focus, Spot};
use crate::popup::{Cell, Look};
use crate::remote::{DeviceId, PeerRow, RemoteError, SongRow};
use crate::settings::field::{Field, Look as FieldLook};
use crate::settings::scene::{self, B};
use crate::settings::{Do, FieldId};
use crate::studio::{Geometry, Hit, Rect, Studio};

pub const ADD: &str = "ほかの PC を追加…";
pub const ADD_TITLE: &str = "ほかの PC を追加";
pub const CODE: &str = "接続コード";
pub const WHERE: &str = "相手の PC の 設定 › 一般 › ほかの PC";
pub const CANCEL: &str = "やめる";
pub const SUBMIT: &str = "追加";
pub const CHECKING: &str = "確かめています";
pub const WRONG: &str = "接続コードが違います";
pub const OLD: &str = "接続コードの期限が切れています";
pub const USED: &str = "接続コードは使用済みか、閉じられています";
pub const NOT_SAVED: &str = "相手の PC でこの PC を登録できませんでした";
pub const FAR: &str = "相手の PC につながりません";
pub const ONLY_HERE: &str = "この PC の曲だけ開けます";
pub const UNREACHABLE_WHY: &str = "電源かインターネットが切れているか、Xirius が起動していません";
/// The host's own screen took its song back.
pub const TAKEN_BACK_WHY: &str = "相手の PC の画面で操作が始まったため、つながりを切りました";
/// The host is linked to another PC: operated from it, or operating it.
pub const BUSY_WHY: &str = "相手の PC は、ほかの PC とつながっています";
pub const RETRY: &str = "もう一度";
pub const DROP: &str = "一覧から外す";
pub const RE_ADD: &str = "接続コードを入力…";
pub const NEEDS_UPDATE: &str = "更新が必要です";
/// The host could not be asked to update; its name comes before and the reason after.
pub const CANNOT_UPDATE: &str = " に更新を頼めません。";

/// The room the switch takes over the columns: its height and the gap under it.
pub const SWITCH_H: f32 = 28.0;
pub const SWITCH_GAP: f32 = 16.0;
/// The widest a PC's name is in the switch.
const NAME_MAX: f32 = 160.0;
/// The placeholder rows while a PC is reached: their name's and their time's widths.
const NAME_W: [f32; 5] = [88.0, 72.0, 96.0, 64.0, 58.0];
const TIME_W: [f32; 5] = [34.0, 24.0, 30.0, 30.0, 42.0];
/// The card: its size, and its field's.
const CARD_W: f32 = 420.0;
const CARD_H: f32 = 192.0;
const BUTTON_H: f32 = 30.0;
const SUBMIT_W: f32 = 128.0;
/// The first characters of a pasted code that are shown in full before 「…」.
const ROW_PREFIX: &str = "remote:";

/// A part of the start screen that remote control adds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// A PC of the switch: `None` is this one.
    Pc(Option<DeviceId>),
    Add,
    Retry,
    Drop,
    ReAdd,
    Field,
    Cancel,
    Submit,
    /// 「相手の PC を更新」, while the host's version is the older (ARC-066).
    Update,
    /// 「この PC を更新…」, while this PC's is: the update in 「Xirius について」.
    UpdateHere,
}

/// What the start screen shows of the chosen PC.
#[derive(Clone, Debug, PartialEq)]
pub enum Chosen {
    /// This PC: the screen as it was.
    Here,
    /// Another PC and how its link stands (`None`: not asked yet).
    Host {
        id: DeviceId,
        name: String,
        phase: Phase,
        /// (this PC's version, the host's) when they differ.
        versions: Option<(String, String)>,
        /// Updating the older of the two, while they differ (ARC-066).
        update: UpdateCard,
    },
}

/// What the card of versions that differ offers (ARC-066).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateCard {
    /// The update's button: what it says, and whether it waits (a turning mark, no press).
    /// `None`: 「もう一度」 in its place.
    pub button: Option<(String, bool)>,
    /// Said under the versions: why the host cannot be updated now, or why it was not.
    pub note: Option<String>,
}

impl UpdateCard {
    fn of(src: &dyn super::Source, id: DeviceId, name: &str, phase: Phase) -> UpdateCard {
        use crate::remote::update::{FarUpdate, UPDATE_HERE, UPDATE_THERE, near};
        let idle = |note: Option<String>| UpdateCard {
            button: Some((UPDATE_THERE.into(), false)),
            note,
        };
        match phase {
            Phase::OlderHere => UpdateCard {
                button: Some((UPDATE_HERE.into(), false)),
                note: None,
            },
            Phase::OlderThere => match src.far_update().filter(|(h, _, _)| *h == id) {
                Some((_, _, state)) => match state {
                    FarUpdate::Failed(why) => idle(Some(why)),
                    FarUpdate::Gone => UpdateCard {
                        button: None,
                        note: Some(format!("{name}{}。{}", near::GONE, near::GONE_WHY)),
                    },
                    busy => UpdateCard {
                        button: busy.label().map(|l| (l, true)),
                        note: None,
                    },
                },
                None => match src.update_offer(id) {
                    Some(offer) => match offer.cannot {
                        Some(why) => UpdateCard {
                            button: None,
                            note: Some(why),
                        },
                        None => idle(offer.failed),
                    },
                    // A host without this work: 「もう一度」, as before.
                    None => UpdateCard::default(),
                },
            },
            _ => UpdateCard::default(),
        }
    }
}

/// What remote control adds to the start screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub hosts: Vec<(DeviceId, String)>,
    pub chosen: Chosen,
}

impl Shown {
    pub fn of(s: &Studio) -> Shown {
        let src = s.remote_src();
        let hosts: Vec<(DeviceId, String)> =
            src.hosts().into_iter().map(|h| (h.id, h.name)).collect();
        let host = s.home.as_ref().and_then(|h| h.host);
        let chosen = match host.and_then(|id| hosts.iter().find(|(h, _)| *h == id)) {
            None => Chosen::Here,
            Some((id, name)) => {
                let link = src.link().filter(|l| l.host == *id);
                let mut phase = link
                    .as_ref()
                    .map_or(Phase::Connecting, |l| Phase::on_start_screen(&l.state));
                let mut versions = link.as_ref().and_then(|l| super::versions(&l.state));
                // While the host updates, the card stays as it was asked from, whatever the
                // link does meanwhile (the host closes and starts again).
                if let Some((_, v, _)) = src.far_update().filter(|(h, _, _)| h == id) {
                    phase = Phase::OlderThere;
                    versions = Some(v);
                }
                Chosen::Host {
                    id: *id,
                    name: name.clone(),
                    phase,
                    versions,
                    update: UpdateCard::of(src, *id, name, phase),
                }
            }
        };
        Shown { hosts, chosen }
    }

    /// The room the switch takes (none while there is no other PC).
    pub fn shift(&self) -> f32 {
        if self.hosts.is_empty() {
            0.0
        } else {
            SWITCH_H + SWITCH_GAP
        }
    }

    /// Another PC is chosen and its songs cannot be listed now.
    pub fn dead(&self) -> Option<Phase> {
        match &self.chosen {
            Chosen::Host { phase, .. } if *phase != Phase::Ready => Some(*phase),
            _ => None,
        }
    }

    /// Why the start screen's button `b` cannot be pressed with this PC chosen, if it cannot.
    pub fn off(&self, b: crate::home::Button) -> Option<String> {
        use crate::home::Button;
        let (_, name) = self.far_pc()?;
        match b {
            Button::New => self.dead().map(|phase| match phase {
                Phase::Connecting | Phase::Again => format!("{name} につないでいます"),
                _ => format!("{name} につながりません"),
            }),
            Button::Open | Button::Dawproject => Some(ONLY_HERE.into()),
            Button::Settings => None,
        }
    }

    pub fn far_pc(&self) -> Option<(DeviceId, &str)> {
        match &self.chosen {
            Chosen::Host { id, name, .. } => Some((*id, name)),
            Chosen::Here => None,
        }
    }
}

/// Where remote control's parts of the start screen are.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Parts {
    /// The switch's tray, and each PC's place in it.
    pub tray: Rect,
    pub pcs: Vec<(Option<DeviceId>, Rect)>,
    pub add: Rect,
    /// What says why the chosen PC's songs are not there, and its buttons.
    pub message: Vec<(Part, Rect)>,
    /// The card, while it is open.
    pub card: Option<CardParts>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardParts {
    pub card: Rect,
    pub field: Rect,
    pub cancel: Rect,
    pub submit: Rect,
}

impl Parts {
    pub fn rect(&self, part: Part) -> Option<Rect> {
        match part {
            Part::Pc(id) => self.pcs.iter().find(|(p, _)| *p == id).map(|(_, r)| *r),
            Part::Add => Some(self.add).filter(|r| r.w > 0.0),
            Part::Retry | Part::Drop | Part::ReAdd | Part::Update | Part::UpdateHere => self
                .message
                .iter()
                .find(|(p, _)| *p == part)
                .map(|(_, r)| *r),
            Part::Field => self.card.as_ref().map(|c| c.field),
            Part::Cancel => self.card.as_ref().map(|c| c.cancel),
            Part::Submit => self.card.as_ref().map(|c| c.submit),
        }
    }

    /// The part at a point: the card's first, which covers the rest.
    pub fn at(&self, x: f32, y: f32) -> Option<Part> {
        if let Some(c) = &self.card {
            let parts = [
                (Part::Field, c.field),
                (Part::Cancel, c.cancel),
                (Part::Submit, c.submit),
            ];
            return parts
                .into_iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|(p, _)| p);
        }
        self.pcs
            .iter()
            .map(|(id, r)| (Part::Pc(*id), *r))
            .chain(std::iter::once((Part::Add, self.add)))
            .chain(self.message.iter().copied())
            .find(|(_, r)| r.w > 0.0 && r.contains(x, y))
            .map(|(p, _)| p)
    }
}

/// The switch's segments, built with the settings' segmented control (`pointer` lights one).
fn switch_scene<'a>(
    c: &'a crate::paint::Colors,
    shown: &Shown,
    x: f32,
    y: f32,
    pointer: Option<(f32, f32)>,
    screen: Rect,
) -> B<'a> {
    let mut b = B::new(c, screen, pointer);
    let chosen = shown.far_pc().map(|(id, _)| id);
    // As the chosen one is drawn, the wider: a button keeps its width as it is chosen.
    let wide = |t: &str| crate::fonts::measure(t, FontSize::Caption, Weight::Medium).ceil();
    let names: Vec<String> = shown
        .hosts
        .iter()
        .map(|(_, n)| crate::draw::fit_text(n, NAME_MAX, wide))
        .collect();
    let mut segs = vec![crate::settings::parts::Seg {
        label: THIS_PC,
        icon: None,
        act: Do::Nothing,
        on: chosen.is_none(),
        tip: None,
    }];
    for ((id, _), name) in shown.hosts.iter().zip(&names) {
        let phase = (chosen == Some(*id)).then(|| shown.dead()).flatten();
        segs.push(crate::settings::parts::Seg {
            label: name,
            icon: Some(pc_icon(phase)),
            act: Do::Nothing,
            on: chosen == Some(*id),
            tip: None,
        });
    }
    crate::settings::parts::seg_faced(&mut b, x, y, &segs, 24.0, 2.0, 30.0, 8.0, c.seg_on, wide);
    b
}

/// 「ほかの PC を追加…」's width in a narrow window, where the buttons flow in a row.
pub fn add_width() -> f32 {
    crate::home::left_button_width(ADD)
}

/// The icon of a PC as its link stands.
pub fn pc_icon(phase: Option<Phase>) -> &'static str {
    match phase {
        None | Some(Phase::Ready) => "cable",
        Some(Phase::Connecting | Phase::Again) => "spinner",
        Some(Phase::OlderHere | Phase::OlderThere) => "alert",
        Some(Phase::Unreachable | Phase::Taken | Phase::Refused) => "unlink",
    }
}

/// Lays remote control's parts out: the switch at `top`, 「ほかの PC を追加…」 at `add`, the
/// message under the list's heading, and the card over the body of `g`.
pub fn parts(
    s: &Studio,
    shown: &Shown,
    g: &Geometry,
    x: f32,
    top: f32,
    add: Rect,
    list: Rect,
) -> Parts {
    let mut p = Parts {
        add,
        ..Parts::default()
    };
    if !shown.hosts.is_empty() {
        let c = crate::paint::Colors::new(crate::theme::THEME);
        let b = switch_scene(
            &c,
            shown,
            x,
            top,
            None,
            Rect::new(0.0, 0.0, g.size.0, g.size.1),
        );
        let ids = std::iter::once(None).chain(shown.hosts.iter().map(|(id, _)| Some(*id)));
        p.pcs = ids.zip(b.scene.items.iter().map(|i| i.r)).collect();
        p.tray = p
            .pcs
            .iter()
            .fold(Rect::new(x, top, 0.0, SWITCH_H), |t, (_, r)| {
                Rect::new(t.x, t.y, (r.right() + 2.0 - t.x).max(t.w), t.h)
            });
    }
    if let Some(phase) = shown.dead() {
        p.message = message_buttons(phase, shown, list);
    }
    if s.remote_view.add.is_some() {
        p.card = Some(card_parts(g));
    }
    p
}

/// The update's button: as wide as its longest word, so it keeps its place as it changes.
pub const UPDATE_W: f32 = 168.0;

/// The update's card, while the versions of the chosen PC differ.
fn update_card(shown: &Shown) -> Option<&UpdateCard> {
    match &shown.chosen {
        Chosen::Host {
            phase: Phase::OlderHere | Phase::OlderThere,
            update,
            ..
        } => Some(update),
        _ => None,
    }
}

/// The buttons under what says why, by the phase.
fn message_buttons(phase: Phase, shown: &Shown, list: Rect) -> Vec<(Part, Rect)> {
    let y = list.y + message_buttons_y(phase, shown);
    if let Some(UpdateCard {
        button: Some(_), ..
    }) = update_card(shown)
    {
        let part = if phase == Phase::OlderHere {
            Part::UpdateHere
        } else {
            Part::Update
        };
        return vec![(part, Rect::new(list.x, y, UPDATE_W, 28.0))];
    }
    let place = |parts: &[(Part, &str, bool)]| {
        let mut x = list.x;
        parts
            .iter()
            .map(|(part, text, icon)| {
                let w = scene::width(text, FontSize::Small)
                    + 24.0
                    + if *icon { 14.0 + 6.0 } else { 0.0 };
                let r = Rect::new(x, y, w, 28.0);
                x += w + 8.0;
                (*part, r)
            })
            .collect()
    };
    match phase {
        Phase::Unreachable | Phase::Taken => {
            place(&[(Part::Retry, RETRY, true), (Part::Drop, DROP, false)])
        }
        Phase::Refused => place(&[(Part::ReAdd, RE_ADD, false), (Part::Drop, DROP, false)]),
        Phase::OlderHere => Vec::new(),
        Phase::OlderThere => place(&[(Part::Retry, RETRY, true)]),
        Phase::Connecting | Phase::Again | Phase::Ready => Vec::new(),
    }
}

/// The note under the versions: its top, under the list's top.
const NOTE_Y: f32 = 6.0 + 16.0 + 12.0 + 15.0 + 8.0 + 15.0 + 12.0;
const NOTE_H: f32 = 19.0;

/// How far under the list's top the buttons of a message stand.
fn message_buttons_y(phase: Phase, shown: &Shown) -> f32 {
    match phase {
        Phase::Refused => 6.0 + 16.0 + 12.0 + 4.0,
        Phase::OlderHere | Phase::OlderThere => {
            let note = update_card(shown).is_some_and(|u| u.note.is_some());
            NOTE_Y + if note { NOTE_H + 8.0 } else { 0.0 } + 4.0
        }
        _ => 6.0 + 16.0 + 12.0 + 19.0 + 12.0 + 4.0,
    }
}

/// The card's parts, in the middle of the body.
pub fn card_parts(g: &Geometry) -> CardParts {
    let w = CARD_W.min((g.size.0 - 24.0).max(0.0));
    let card = Rect::new(
        ((g.size.0 - w) / 2.0).round(),
        ((g.size.1 - CARD_H) / 2.0).round(),
        w,
        CARD_H,
    );
    let field = Rect::new(card.x + 20.0, card.y + 80.0, card.w - 40.0, 28.0);
    let y = card.bottom() - 20.0 - BUTTON_H;
    let submit = Rect::new(card.right() - 20.0 - SUBMIT_W, y, SUBMIT_W, BUTTON_H);
    let cw = scene::width(CANCEL, FontSize::Small) + 24.0;
    let cancel = Rect::new(submit.x - 8.0 - cw, y, cw, BUTTON_H);
    CardParts {
        card,
        field,
        cancel,
        submit,
    }
}

/// 「ほかの PC を追加」 while it is open.
#[derive(Clone, PartialEq)]
pub struct AddCard {
    pub field: Field,
    /// What went wrong with the code tried last; `bad` marks the field too.
    pub error: Option<(&'static str, bool)>,
    /// What has the keys: 0 the field, 1 「やめる」, 2 「追加」.
    pub focus: usize,
}

impl AddCard {
    pub fn new() -> AddCard {
        AddCard {
            field: Field::new(FieldId::PairCode, String::new()),
            error: None,
            focus: 0,
        }
    }

    /// The code as it will be sent: what was typed, without spaces or line breaks.
    pub fn code(&self) -> String {
        self.field
            .text()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }
}

/// What was pasted is a pairing code: it never goes in a `Debug`.
impl std::fmt::Debug for AddCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddCard")
            .field(
                "code",
                &format_args!("<{} characters>", self.field.text().chars().count()),
            )
            .field("error", &self.error)
            .field("focus", &self.focus)
            .finish()
    }
}

impl Default for AddCard {
    fn default() -> AddCard {
        AddCard::new()
    }
}

/// What a code that was not taken says, and whether the field is wrong.
pub fn why(e: &RemoteError) -> (&'static str, bool) {
    match e {
        RemoteError::Code(CodeError::Malformed) => (WRONG, true),
        RemoteError::Code(CodeError::NewerVersion) => {
            ("新しいバージョンの Xirius で作られた接続コードです", true)
        }
        RemoteError::Pair(PairError::Wrong) => (WRONG, true),
        RemoteError::Pair(PairError::Expired) => (OLD, true),
        RemoteError::Pair(PairError::Used) => (USED, true),
        RemoteError::Pair(PairError::NotSaved) => (NOT_SAVED, false),
        _ => (FAR, false),
    }
}

/// The start screen's own drawing is done; remote control's parts go over it.
pub fn paint(pen: &mut Pen, s: &Studio, g: &Geometry, l: &crate::home::HomeLayout) {
    let (shown, p) = (&l.shown, &l.remote);
    let c = pen.c;
    let hover = match s.hover {
        Hit::Home(Spot::Remote(part)) => Some(part),
        _ => None,
    };
    // The switch, lit where the pointer is.
    if !p.pcs.is_empty() {
        let pointer = hover
            .and_then(|h| p.rect(h).filter(|_| matches!(h, Part::Pc(_))))
            .map(|r| (r.x + r.w / 2.0, r.y + r.h / 2.0));
        let screen = Rect::new(0.0, 0.0, g.size.0, g.size.1);
        let b = switch_scene(c, shown, p.tray.x, p.tray.y, pointer, screen);
        let turn = s.spin();
        let ops: Vec<scene::Op> = b
            .ops
            .into_iter()
            .map(|op| match op {
                scene::Op::Icon("spinner", r, col) => {
                    scene::Op::IconTurned("spinner", r, col, turn)
                }
                op => op,
            })
            .collect();
        scene::paint(pen, &ops);
        let home = s.home.as_ref();
        if let Some(Focus::Remote(Part::Pc(id))) = home.map(|h| h.focus)
            && let Some(r) = p.rect(Part::Pc(id))
        {
            pen.outline(r, c.ring, Radius::S, 2.0);
        }
    }
    // 「ほかの PC を追加…」 as the column's other buttons.
    if p.add.w > 0.0 {
        crate::home::paint_left_button(
            pen,
            "cable",
            ADD,
            "",
            p.add,
            false,
            hover == Some(Part::Add),
            true,
        );
        if s.home.as_ref().map(|h| h.focus) == Some(Focus::Remote(Part::Add)) {
            pen.outline(p.add, c.ring, Radius::S, 2.0);
        }
    }
    // The chosen PC being reached, or why it is not.
    if let Some(phase) = shown.dead() {
        match phase {
            Phase::Connecting | Phase::Again => paint_placeholder(pen, l),
            _ => paint_message(pen, s, shown, phase, l.list_top(), p, hover),
        }
    }
    if let (Some(card), Some(parts)) = (s.remote_view.add.as_ref(), p.card.as_ref()) {
        paint_card(pen, s, card, parts, hover, g);
    }
}

/// The rows of the chosen PC while it is reached: where its songs will stand.
fn paint_placeholder(pen: &mut Pen, l: &crate::home::HomeLayout) {
    let c = pen.c;
    for (k, (_, r)) in l.rows.iter().enumerate() {
        let k = k % NAME_W.len();
        let icon = Rect::new(
            r.x + 8.0,
            r.y + (r.h - L::ICON_SIZE) / 2.0,
            L::ICON_SIZE,
            L::ICON_SIZE,
        );
        pen.icon("file", icon, c.thumb);
        let bar = |x: f32, w: f32| Rect::new(x, r.y + (r.h - 8.0) / 2.0, w, 8.0);
        pen.round(bar(icon.right() + 8.0, NAME_W[k]), c.thumb, Radius::Xs);
        pen.round(
            bar(r.right() - 8.0 - TIME_W[k], TIME_W[k]),
            c.thumb,
            Radius::Xs,
        );
    }
}

/// What the start screen says under its head while the chosen PC cannot be used.
pub fn dead_why(s: &Studio, phase: Phase) -> Option<&'static str> {
    use xirius_remote::{LinkState, OfflineReason};
    match phase {
        Phase::Unreachable => Some(UNREACHABLE_WHY),
        // In use there: by the person at the host, who took it back, or by another PC.
        Phase::Taken => Some(match s.remote_src().link().map(|l| l.state.clone()) {
            Some(LinkState::Offline(OfflineReason::Busy)) => BUSY_WHY,
            _ => TAKEN_BACK_WHY,
        }),
        _ => None,
    }
}

/// Why the chosen PC's songs are not there, in the list's place, and what can be done.
fn paint_message(
    pen: &mut Pen,
    s: &Studio,
    shown: &Shown,
    phase: Phase,
    top: Rect,
    p: &Parts,
    hover: Option<Part>,
) {
    let c = pen.c;
    let Some((_, name)) = shown.far_pc() else {
        return;
    };
    let head = match phase {
        Phase::Refused => format!("{name} で、この PC の許可が取り消されています"),
        Phase::OlderHere => format!("{THIS_PC} の Xirius が古いため、つながりません"),
        Phase::OlderThere => format!("{name} の Xirius が古いため、つながりません"),
        Phase::Taken => format!("{name} で操作しています"),
        _ => format!("{name} につながりません"),
    };
    let x = top.x;
    let mut y = top.y + 6.0;
    pen.icon(
        "alert",
        Rect::new(x, y, L::ICON_SIZE, L::ICON_SIZE),
        c.ink_alert,
    );
    pen.text(
        &head,
        FontSize::Small,
        Weight::Medium,
        c.ink_alert,
        Rect::new(x + L::ICON_SIZE + 8.0, y, top.w - L::ICON_SIZE - 8.0, 16.0),
        Align::Left,
    );
    y += 16.0 + 12.0;
    match phase {
        Phase::Unreachable | Phase::Taken => {
            pen.text(
                dead_why(s, phase).unwrap_or_default(),
                FontSize::Small,
                Weight::Regular,
                c.ink,
                Rect::new(x, y, top.w, 19.0),
                Align::Left,
            );
        }
        Phase::OlderHere | Phase::OlderThere => {
            if let Chosen::Host {
                versions: Some((here, there)),
                ..
            } = &shown.chosen
            {
                let rows = [
                    (
                        THIS_PC.to_string(),
                        here.as_str(),
                        phase == Phase::OlderHere,
                    ),
                    (name.to_string(), there.as_str(), phase == Phase::OlderThere),
                ];
                let w0 = rows
                    .iter()
                    .map(|(n, _, _)| scene::width(n, FontSize::Small))
                    .fold(0.0, f32::max);
                let w1 = rows
                    .iter()
                    .map(|(_, v, _)| scene::width(v, FontSize::Small))
                    .fold(0.0, f32::max);
                for (i, (n, v, old)) in rows.iter().enumerate() {
                    let ry = y + i as f32 * (15.0 + 8.0);
                    let row = |rx: f32, w: f32| Rect::new(rx, ry, w + 2.0, 15.0);
                    pen.text(
                        n,
                        FontSize::Small,
                        Weight::Regular,
                        c.ink,
                        row(x, w0),
                        Align::Left,
                    );
                    pen.digits(
                        v,
                        FontSize::Small,
                        Weight::Regular,
                        c.ink_strong,
                        row(x + w0 + 24.0, w1),
                        Align::Left,
                    );
                    if *old {
                        pen.text(
                            NEEDS_UPDATE,
                            FontSize::Small,
                            Weight::Medium,
                            c.ink_alert,
                            row(
                                x + w0 + 24.0 + w1 + 24.0,
                                scene::width(NEEDS_UPDATE, FontSize::Small),
                            ),
                            Align::Left,
                        );
                    }
                }
            }
            // Why the host cannot be updated now, or why it was not (ARC-066).
            if let Some(note) = update_card(shown).and_then(|u| u.note.as_ref()) {
                pen.text(
                    note,
                    FontSize::Small,
                    Weight::Regular,
                    c.ink,
                    Rect::new(x, top.y + NOTE_Y, top.w, NOTE_H),
                    Align::Left,
                );
            }
        }
        _ => {}
    }
    for (part, r) in &p.message {
        let hot = hover == Some(*part);
        match part {
            Part::Update | Part::UpdateHere => {
                if let Some((label, busy)) = update_card(shown).and_then(|u| u.button.as_ref()) {
                    paint_update_button(pen, s, *r, label, *busy, hot);
                }
            }
            Part::Drop => paint_bare(pen, *r, DROP, hot),
            Part::Retry => {
                let mut cell = Cell::new(*r, Look::Button).text(RETRY);
                cell.icon = Some("restore");
                crate::popup::paint_cell(pen, &cell, hot);
            }
            Part::ReAdd => {
                crate::popup::paint_cell(pen, &Cell::new(*r, Look::Button).text(RE_ADD), hot)
            }
            _ => {}
        }
        if s.home.as_ref().map(|h| h.focus) == Some(Focus::Remote(*part)) {
            pen.outline(*r, c.ring, Radius::S, 2.0);
        }
    }
}

/// The update's button: the primary one, or while it waits a quiet face with the turning mark
/// and where the update is, as 「追加」 says 「確かめています」.
fn paint_update_button(pen: &mut Pen, s: &Studio, r: Rect, label: &str, busy: bool, hot: bool) {
    let c = pen.c;
    if !busy {
        crate::popup::paint_cell(pen, &Cell::new(r, Look::Primary).text(label), hot);
        return;
    }
    pen.round(r, c.surface_3, Radius::S);
    let tw = pen.measure(label, FontSize::Small, Weight::Medium);
    let x = r.x + (r.w - 14.0 - 6.0 - tw) / 2.0;
    let mid = r.y + (r.h - 14.0) / 2.0;
    pen.icon_turned("spinner", Rect::new(x, mid, 14.0, 14.0), c.ink, s.spin());
    pen.text(
        label,
        FontSize::Small,
        Weight::Medium,
        c.ink,
        Rect::new(x + 20.0, r.y, tw + 2.0, r.h),
        Align::Left,
    );
}

/// A button of words only (「一覧から外す」): the face shows under the pointer.
fn paint_bare(pen: &mut Pen, r: Rect, text: &str, hot: bool) {
    let c = pen.c;
    if hot {
        pen.round(r, c.hover, Radius::S);
    }
    pen.text(
        text,
        FontSize::Small,
        Weight::Regular,
        c.ink,
        r,
        Align::Center,
    );
}

/// 「ほかの PC を追加」 over the body.
fn paint_card(
    pen: &mut Pen,
    s: &Studio,
    card: &AddCard,
    p: &CardParts,
    hover: Option<Part>,
    g: &Geometry,
) {
    let c = pen.c;
    crate::cleanup_dialog::paint_veil(pen, g);
    pen.floating(p.card, c.paper, Radius::M);
    let r = p.card;
    pen.text(
        ADD_TITLE,
        FontSize::Lead,
        Weight::Semibold,
        c.ink_strong,
        Rect::new(r.x + 20.0, r.y + 20.0, r.w - 40.0, 28.0),
        Align::Left,
    );
    let line = Rect::new(r.x + 20.0, r.y + 60.0, r.w - 40.0, 14.0);
    pen.text(
        CODE,
        FontSize::Caption,
        Weight::Semibold,
        c.ink_strong,
        line,
        Align::Left,
    );
    pen.text(
        WHERE,
        FontSize::Caption,
        Weight::Regular,
        c.ink,
        line,
        Align::Right,
    );
    // The field: a long code shows its start, behind 「…」, on one line.
    let busy = s.remote_src().pairing();
    let f = p.field;
    pen.round(f, c.field, Radius::S);
    match card.error {
        Some((_, true)) => pen.outline(f, c.ink_alert, Radius::S, 2.0),
        _ if card.focus == 0 && !busy && card.error.is_none() => {
            pen.outline(f, c.ring, Radius::S, 2.0)
        }
        _ => {}
    }
    let inner = Rect::new(f.x + 10.0, f.y, f.w - 20.0, f.h);
    let text = card.field.text();
    let wide = pen.measure(&text, FontSize::Small, Weight::Regular) > inner.w;
    if wide && card.field.marked.is_empty() {
        let shown = pen.fit(&text, FontSize::Small, Weight::Regular, inner.w);
        pen.text(
            &shown,
            FontSize::Small,
            Weight::Regular,
            c.ink_strong,
            inner,
            Align::Left,
        );
    } else {
        card.field.paint(
            pen,
            inner,
            FieldLook {
                size: FontSize::Small,
                weight: Weight::Regular,
                ink: c.ink_strong,
                placeholder: "",
                placeholder_ink: c.ink_on_toggle,
                focused: card.focus == 0 && !busy,
            },
        );
    }
    // Why the code was not taken.
    if let Some((why, _)) = card.error {
        let y = r.y + 114.0;
        pen.icon(
            "alert",
            Rect::new(r.x + 20.0, y + 3.0, 14.0, 14.0),
            c.ink_alert,
        );
        pen.text(
            why,
            FontSize::Small,
            Weight::Regular,
            c.ink_alert,
            Rect::new(r.x + 20.0 + 14.0 + 6.0, y, r.w - 60.0, 20.0),
            Align::Left,
        );
    }
    crate::popup::paint_cell(
        pen,
        &Cell::new(p.cancel, Look::Button).text(CANCEL),
        hover == Some(Part::Cancel),
    );
    if busy {
        // Checking: the button keeps its width and says so, with the turning mark.
        pen.round(p.submit, c.surface_3, Radius::S);
        let tw = pen.measure(CHECKING, FontSize::Small, Weight::Medium);
        let x = p.submit.x + (p.submit.w - 14.0 - 6.0 - tw) / 2.0;
        let mid = p.submit.y + (p.submit.h - 14.0) / 2.0;
        pen.icon_turned("spinner", Rect::new(x, mid, 14.0, 14.0), c.ink, s.spin());
        pen.text(
            CHECKING,
            FontSize::Small,
            Weight::Medium,
            c.ink,
            Rect::new(x + 20.0, p.submit.y, tw + 2.0, p.submit.h),
            Align::Left,
        );
    } else {
        let mut cell = Cell::new(p.submit, Look::Primary).text(SUBMIT);
        cell.enabled = !card.code().is_empty();
        crate::popup::paint_cell(pen, &cell, hover == Some(Part::Submit) && cell.enabled);
    }
    let ring = match card.focus {
        1 => Some(p.cancel),
        2 => Some(p.submit),
        _ => None,
    };
    if let Some(b) = ring.filter(|_| !busy) {
        pen.outline(b, c.ring, Radius::S, 2.0);
    }
}

/// What a screen reader is told of remote control's parts of the start screen.
pub fn marks(s: &Studio, l: &crate::home::HomeLayout) -> Vec<crate::a11y::Mark> {
    use gpui::accesskit;
    let (shown, p) = (&l.shown, &l.remote);
    let mark = |key: String, role, label: String, r: Rect, part: Part| {
        let mut node = accesskit::Node::new(role);
        node.set_label(label);
        node.set_bounds(crate::a11y::bounds(r));
        crate::a11y::Mark {
            key,
            children: Vec::new(),
            node,
            fold: None,
            pick: None,
            press: Some(Hit::Home(Spot::Remote(part))),
            turn: None,
            edge: None,
        }
    };
    let mut out = Vec::new();
    if let Some(card) = (s.remote_view.add.as_ref()).zip(p.card.as_ref()) {
        let (card, parts) = card;
        let mut dialog = mark(
            "remote-add".into(),
            accesskit::Role::Dialog,
            ADD_TITLE.into(),
            parts.card,
            Part::Field,
        );
        dialog.press = None;
        let mut field = mark(
            "remote-add-code".into(),
            accesskit::Role::TextInput,
            CODE.into(),
            parts.field,
            Part::Field,
        );
        if let Some((why, _)) = card.error {
            field.node.set_description(why.to_string());
        }
        dialog.children.push(field);
        dialog.children.push(mark(
            "remote-add-cancel".into(),
            accesskit::Role::Button,
            CANCEL.into(),
            parts.cancel,
            Part::Cancel,
        ));
        let mut submit = mark(
            "remote-add-submit".into(),
            accesskit::Role::Button,
            if s.remote_src().pairing() {
                CHECKING
            } else {
                SUBMIT
            }
            .into(),
            parts.submit,
            Part::Submit,
        );
        if card.code().is_empty() || s.remote_src().pairing() {
            submit.node.set_disabled();
        }
        dialog.children.push(submit);
        out.push(dialog);
        return out;
    }
    if !p.pcs.is_empty() {
        let mut group = mark(
            "remote-pcs".into(),
            accesskit::Role::RadioGroup,
            "PC".into(),
            p.tray,
            Part::Pc(None),
        );
        group.press = None;
        let chosen = shown.far_pc().map(|(id, _)| id);
        for (i, (id, r)) in p.pcs.iter().enumerate() {
            let name = match id {
                None => THIS_PC.to_string(),
                Some(id) => shown
                    .hosts
                    .iter()
                    .find(|(h, _)| h == id)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default(),
            };
            let mut m = mark(
                format!("remote-pc-{i}"),
                accesskit::Role::RadioButton,
                name,
                *r,
                Part::Pc(*id),
            );
            m.node.set_toggled(if chosen == *id {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            });
            group.children.push(m);
        }
        out.push(group);
    }
    if p.add.w > 0.0 {
        out.push(mark(
            "remote-add-pc".into(),
            accesskit::Role::Button,
            ADD.into(),
            p.add,
            Part::Add,
        ));
    }
    let update = update_card(shown);
    for (part, r) in &p.message {
        let (label, busy) = match part {
            Part::Retry => (RETRY.to_string(), false),
            Part::Drop => (DROP.to_string(), false),
            Part::ReAdd => (RE_ADD.to_string(), false),
            Part::Update | Part::UpdateHere => match update.and_then(|u| u.button.clone()) {
                Some(b) => b,
                None => continue,
            },
            _ => continue,
        };
        let mut m = mark(
            format!("remote-{part:?}"),
            accesskit::Role::Button,
            label,
            *r,
            *part,
        );
        if busy {
            m.node.set_disabled();
        }
        if let Some(note) = update.and_then(|u| u.note.clone()) {
            m.node.set_description(note);
        }
        out.push(m);
    }
    out
}

/// The row of a song of another PC carries its number this way (`Action::Pick`).
pub fn row_action(number: u32) -> crate::popup::Action {
    crate::popup::Action::Pick(format!("{ROW_PREFIX}{number}"))
}

/// The number of another PC's song a row opens.
pub fn row_number(act: &crate::popup::Action) -> Option<u32> {
    match act {
        crate::popup::Action::Pick(v) => v.strip_prefix(ROW_PREFIX)?.parse().ok(),
        _ => None,
    }
}

/// The rows of another PC's songs, as the start screen lists this PC's.
pub fn rows(songs: &[SongRow]) -> Vec<crate::pick_list::PickRow> {
    songs
        .iter()
        .map(|s| {
            crate::pick_list::PickRow::new(s.name.clone())
                .hint(super::ago(s.saved))
                .icon("file")
                .act(row_action(s.number))
        })
        .collect()
}

/// The rows that stand while a PC is reached.
pub fn placeholder_rows() -> Vec<crate::pick_list::PickRow> {
    (0..NAME_W.len())
        .map(|_| crate::pick_list::PickRow::new(String::new()).icon("file"))
        .collect()
}

impl Studio {
    /// A press on remote control's part of the start screen.
    pub(crate) fn remote_home_press(&mut self, part: Part) {
        self.clear_error();
        // 「もう一度」 keeps the keys where it is; a card leaves them where they were, for when it
        // closes.
        if let (Part::Retry, Some(home)) = (part, self.home.as_mut()) {
            home.focus = Focus::Remote(part);
        }
        match part {
            Part::Pc(id) => {
                self.remote_choose(id);
                // As on the start screen's first look, the keys go to the list (the arrows
                // keep them on the switch: [`Studio::home_key`]).
                if let Some(home) = self.home.as_mut() {
                    home.focus = Focus::List;
                }
            }
            Part::Add | Part::ReAdd => {
                self.remote_view.add = Some(AddCard::new());
            }
            Part::Retry => {
                if let Some(id) = self.home.as_ref().and_then(|h| h.host) {
                    // An update that ended is not shown any more: the link says how it stands.
                    self.remote_src_mut().forget_update();
                    self.remote_connect(id);
                }
            }
            Part::Update => {
                if let Some(id) = self.home.as_ref().and_then(|h| h.host)
                    && let Err(e) = self.remote_src_mut().update_host(id)
                {
                    let name = self.remote_host_name(id).unwrap_or_default();
                    self.warn(format!("{name}{CANNOT_UPDATE}{e}"), None);
                }
            }
            // This PC's own update, asked for now; 「Xirius について」 shows it, opened by the
            // press itself where the window's size is known ([`Studio::remote_update_here`]).
            Part::UpdateHere => self.manual_update_check(),
            Part::Drop => {
                let Some(id) = self.home.as_ref().and_then(|h| h.host) else {
                    return;
                };
                let name = self.remote_host_name(id).unwrap_or_default();
                match self.remote_src_mut().forget_host(id) {
                    Ok(()) => {
                        self.remote_choose(None);
                        self.toast = Some(crate::toast::Toast::plain(format!(
                            "{name} を一覧から外しました"
                        )));
                    }
                    Err(e) => self.warn(e.to_string(), None),
                }
            }
            Part::Field => {
                if let Some(card) = self.remote_view.add.as_mut() {
                    card.focus = 0;
                }
            }
            Part::Cancel => self.remote_view.add = None,
            Part::Submit => self.remote_submit(),
        }
    }

    /// 「この PC を更新…」 opens 「Xirius について」, where this PC's update is (ARC-066).
    pub(crate) fn remote_update_here(&mut self, g: &Geometry, part: Part) {
        if part == Part::UpdateHere && self.popup.as_ref().is_none_or(|p| p.about.is_none()) {
            self.open_about(self.about_anchor(g));
        }
    }

    /// Shows another PC's songs (`None`: this PC's), reaching it first.
    pub(crate) fn remote_choose(&mut self, id: Option<DeviceId>) {
        let was = self.home.as_ref().and_then(|h| h.host);
        if was == id {
            return;
        }
        match id {
            Some(id) => self.remote_connect(id),
            None => self.remote_src_mut().disconnect(),
        }
        if let Some(home) = self.home.as_mut() {
            home.choose(id);
        }
    }

    /// 「追加」: the code goes to the PC it names.
    fn remote_submit(&mut self) {
        let Some(card) = self.remote_view.add.as_ref() else {
            return;
        };
        let code = card.code();
        if code.is_empty() || self.remote_src().pairing() {
            return;
        }
        let result = self.remote_src_mut().pair(&code);
        if let (Err(e), Some(card)) = (result, self.remote_view.add.as_mut()) {
            card.error = Some(why(&e));
        } else if let Some(card) = self.remote_view.add.as_mut() {
            card.error = None;
        }
    }

    /// The code was taken (the PC is added and shown) or refused (the card says why).
    pub(crate) fn remote_paired(&mut self, result: Result<PeerRow, RemoteError>) {
        match result {
            Ok(peer) => {
                self.remote_view.add = None;
                if let Some(home) = self.home.as_mut() {
                    home.focus = Focus::List;
                }
                self.remote_choose(Some(peer.id));
                self.toast = Some(crate::toast::Toast {
                    done: true,
                    ..crate::toast::Toast::plain(format!("{} を追加しました", peer.name))
                });
            }
            Err(e) => {
                if let Some(card) = self.remote_view.add.as_mut() {
                    card.error = Some(why(&e));
                }
            }
        }
    }

    /// The keys while 「ほかの PC を追加」 is open: Tab walks the field and the two buttons,
    /// Enter adds (or presses 「やめる」), Esc closes it. True when it had them.
    pub(crate) fn remote_card_key(&mut self, key: &str, shift: bool) -> bool {
        let busy = self.remote_src().pairing();
        let Some(card) = self.remote_view.add.as_mut() else {
            return false;
        };
        match key {
            "escape" => self.remote_view.add = None,
            "tab" => card.focus = (card.focus + if shift { 2 } else { 1 }) % 3,
            "enter" | "space" if card.focus == 1 => self.remote_view.add = None,
            "enter" if card.focus != 1 => self.remote_submit(),
            "space" if card.focus == 2 => self.remote_submit(),
            _ if card.focus == 0 && !busy && card.field.marked.is_empty() => {
                card.field.key(key, shift, false);
                card.error = None;
            }
            _ => {}
        }
        true
    }

    /// Ctrl+V on the card's field: the code takes the field's place whole, its line breaks and
    /// spaces gone. True when the card had it.
    pub(crate) fn remote_paste(&mut self, text: &str) -> bool {
        if self.remote_src().pairing() {
            return self.remote_view.add.is_some();
        }
        let Some(card) = self.remote_view.add.as_mut() else {
            return false;
        };
        let code: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        card.field.set(code);
        card.focus = 0;
        card.error = None;
        true
    }

    /// The card's field, while it takes the IME's text.
    pub(crate) fn remote_field(&self) -> Option<&Field> {
        // The search or a value typed in the list of a plugin's knobs (PLG-080).
        if let Some(f) = self.knobs_field() {
            return Some(f);
        }
        if !self.home_shown() || self.remote_src().pairing() {
            return None;
        }
        self.remote_view
            .add
            .as_ref()
            .filter(|c| c.focus == 0)
            .map(|c| &c.field)
    }

    pub(crate) fn remote_field_mut(&mut self) -> Option<&mut Field> {
        if self.knobs_field().is_some() {
            return self.knobs_field_mut();
        }
        self.remote_field()?;
        let card = self.remote_view.add.as_mut()?;
        card.error = None;
        Some(&mut card.field)
    }

    /// Where the card's text is drawn (the IME's window goes under it).
    pub(crate) fn remote_field_rect(&self, g: &Geometry) -> Option<Rect> {
        if self.knobs_field().is_some() {
            return self.knobs_field_rect(g);
        }
        self.remote_field()?;
        let f = card_parts(g).field;
        Some(Rect::new(f.x + 10.0, f.y, f.w - 20.0, f.h))
    }

    /// The song a row of another PC opens; true when the row was one.
    pub(crate) fn remote_open_row(&mut self, act: &crate::popup::Action) -> bool {
        let Some(n) = row_number(act) else {
            return false;
        };
        self.remote_open_number(n);
        true
    }

    /// This PC's song gives its place to the other PC's: 「変更を保存しますか」 first when it
    /// has changes not saved, and `then` once it is put away. True when `then` waits.
    fn remote_leave_first(&mut self, then: impl FnOnce(&mut Studio) + 'static) -> bool {
        if self.save_ask().is_none() {
            return false;
        }
        let host = self.home.as_ref().and_then(|h| h.host);
        if self.request_open(crate::opening::Request::New) {
            self.after_open(move |s| {
                // The start screen stands until the other PC's song shows.
                let mut home = crate::home::Home::default();
                home.choose(host);
                s.home = Some(home);
                then(s);
            });
        }
        true
    }

    pub(crate) fn remote_open_number(&mut self, n: u32) {
        if self.remote_leave_first(move |s| s.remote_open_number(n)) {
            return;
        }
        match self.remote_src_mut().open_song(n) {
            Ok(()) => {
                let name = self
                    .remote_src()
                    .songs()
                    .into_iter()
                    .find(|s| s.number == n)
                    .map(|s| s.name)
                    .unwrap_or_default();
                self.remote_asked_open(name);
            }
            Err(e) => self.warn(e.to_string(), None),
        }
    }

    /// 新規 on another PC: a new song there.
    pub(crate) fn remote_new_song(&mut self) -> bool {
        if self.home.as_ref().and_then(|h| h.host).is_none() {
            return false;
        }
        if self.remote_leave_first(|s| {
            s.remote_new_song();
        }) {
            return true;
        }
        match self.remote_src_mut().new_song() {
            Ok(()) => self.remote_asked_open(super::far_open::NEW_SONG.into()),
            Err(e) => self.warn(e.to_string(), None),
        }
        true
    }

    /// The start screen's list of another PC follows what that PC sent.
    pub(crate) fn remote_home_rows(&mut self) -> bool {
        if self.home.as_ref().and_then(|h| h.host).is_none() {
            return false;
        }
        let shown = Shown::of(self);
        let dead = shown.dead();
        let songs = if dead.is_none() {
            self.remote_src().songs()
        } else {
            Vec::new()
        };
        // The PC left the list (taken off here, or elsewhere): this PC's songs again.
        if shown.far_pc().is_none() {
            if let Some(home) = self.home.as_mut() {
                home.choose(None);
            }
            return true;
        }
        let Some(home) = self.home.as_mut() else {
            return false;
        };
        home.follow_remote(dead, &songs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::measure;
    use crate::remote::view::stage::sample_id;

    /// A PC's name stays inside its button as it is drawn, chosen or not (names of capitals
    /// and digits are wider than the settings' estimate).
    #[test]
    fn a_pcs_name_stays_inside_its_button() {
        let c = crate::paint::Colors::new(crate::theme::THEME);
        let screen = Rect::new(0.0, 0.0, 1280.0, 800.0);
        for (name, whole) in [
            ("STUDIO-MACHINE1", true),
            ("WWWWWWWWWWWWWWW", false),
            ("音楽室の大きなパソコン二", true),
            ("スタジオの PC", true),
        ] {
            for (on, phase) in [(false, Phase::Ready), (true, Phase::OlderThere)] {
                let hosts = vec![(sample_id(0), name.to_string())];
                let chosen = if on {
                    Chosen::Host {
                        id: sample_id(0),
                        name: name.into(),
                        phase,
                        versions: None,
                        update: UpdateCard::default(),
                    }
                } else {
                    Chosen::Here
                };
                let b = switch_scene(&c, &Shown { hosts, chosen }, 40.0, 20.0, None, screen);
                let button = b.scene.items[1].r;
                let text = b
                    .ops
                    .iter()
                    .filter_map(|op| match op {
                        scene::Op::Text(t) => Some(t),
                        _ => None,
                    })
                    .nth(1)
                    .unwrap();
                assert_eq!(text.s == name, whole, "{}", text.s);
                let right = text.r.x + measure(&text.s, text.size, text.weight);
                assert!(
                    right <= button.right() - 7.5,
                    "{name}: {right} in {button:?}"
                );
            }
        }
    }
}
