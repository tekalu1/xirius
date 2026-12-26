//! The start screen (UI-350): what the window shows when it opens. A song from the last time
//! does not open by itself; the song a crash interrupted does (PRJ-012).
//!
//! Under the bar with only the logo: 「新規」「開く…」「DAWproject を開く…」 at the left, and
//! 「最近の曲」 at the right, a [`PickList`] with its search, newest first, the sample last with
//! its 「サンプル」 tag. Its top row is chosen at first; Enter or a press opens it. The
//! first time there is only the sample: no search, and 新規 has the keys. A window whose content
//! is narrower than [`NARROW`] stacks it all in one column.
//!
//! Cancelling a song's opening comes back here with its row still chosen: the screen stays
//! until a song is open (`song_replaced_with` ends it).

use std::path::PathBuf;

use xirius_design::{FontSize, Layout as L, Radius, Space, Weight};
use xirius_session::recent::RecentSong;

use crate::draw::{Align, Pen};
use crate::pick_list::{PickKey, PickList, PickRow};
use crate::popup::{Action, Cell, Look};
use crate::remote::view::home::{Part as RemotePart, Shown};
use crate::remote::{DeviceId, SongRow};
use crate::studio::{FileRequest, Geometry, Hit, Rect, Studio};
use crate::tools::Mods;

pub(crate) mod delete;

/// A window narrower than this: one column, the buttons in a row without their keys.
pub const NARROW: f32 = 520.0;
/// The room over the content, under the bar.
const TOP: f32 = 40.0;
/// The widest the two columns get.
const CONTENT_MAX: f32 = 680.0;
/// The left column (the buttons).
const LEFT_W: f32 = 184.0;
const BUTTON_H: f32 = 32.0;
/// A button's sides.
const BUTTON_PAD: f32 = 10.0;
/// The heading over the list, with the search at its right.
const HEAD_H: f32 = 28.0;
const SEARCH_W: f32 = 180.0;
const SEARCH_H: f32 = crate::search_box::HEIGHT;
/// The buttons over the list in a narrow window.
const NARROW_GAP: f32 = 20.0;
/// The key map's commands that work on the window and the app, not on a song, so the start
/// screen takes them: a new song, opening one, the settings, the palette, the full screen and
/// quitting (UI-350). Every other command works on the song under the screen and does
/// nothing while it shows. A command is in this list by name, so a command added later is a
/// song's until it is put here.
pub const KEYS: [&str; 6] = [
    "project.new",
    "project.open",
    "view.settings",
    "view.palette",
    "view.fullscreen",
    "app.quit",
];

/// Whether a binding (a command with its arguments) is one of [`KEYS`].
pub fn is_window_command(binding: &str) -> bool {
    KEYS.contains(&binding.split_whitespace().next().unwrap_or(""))
}

pub const SAMPLE_TAG: &str = "サンプル";
/// What a draft's name ends in; a long name is cut before it, never through it (UI-351).
pub const DRAFT_MARK: &str = "（保存前）";
pub const RECENT: &str = "最近の曲";
/// What the empty search says.
pub const SEARCH: &str = "検索";
/// What a screen reader calls the search (the mock's label).
pub const SEARCH_NAME: &str = "最近の曲を検索";

/// What a row opens, as a number a [`Spot`] can carry.
pub type RowKey = u64;

/// The key of a row with this action: the same for the same song or the sample, whatever
/// place the row has in the list.
pub fn row_key(act: Option<&Action>) -> RowKey {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match act {
        Some(Action::Pick(dir)) => (1u8, dir).hash(&mut h),
        Some(Action::OpenSample) => 2u8.hash(&mut h),
        _ => 0u8.hash(&mut h),
    }
    h.finish()
}

/// A button of the left column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    New,
    Open,
    Dawproject,
    Settings,
}

impl Button {
    pub const ALL: [Button; 4] = [
        Button::New,
        Button::Open,
        Button::Dawproject,
        Button::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Button::New => "新規",
            Button::Open => "開く…",
            Button::Dawproject => "DAWproject を開く…",
            Button::Settings => "設定",
        }
    }

    pub fn keys(self) -> &'static str {
        match self {
            Button::New => "Ctrl+N",
            Button::Open => "Ctrl+O",
            Button::Dawproject => "",
            Button::Settings => "",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Button::New => "plus",
            Button::Open => "folder-open",
            Button::Dawproject => "open",
            Button::Settings => "gear",
        }
    }
}

/// What has the keys on the start screen, in the order Tab walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Button(Button),
    Search,
    List,
    /// A part remote control adds (UI-391).
    Remote(RemotePart),
}

/// A part of the start screen under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Button(Button),
    /// 「オーディオデバイスなし」: its menu.
    Device,
    Search,
    /// The ✖ in the search (only while it has text).
    SearchClear,
    /// A row of the list: its place among the rows the search lets through, and its key
    /// (what it opens). A press finds its row again by the key, so a list built again
    /// between the pointer's read and the press does not move it to another song.
    Row(usize, RowKey),
    /// A part remote control adds: the PCs, 「ほかの PC を追加…」, the card (UI-391).
    Remote(RemotePart),
}

/// The start screen's state.
#[derive(Clone, Debug, PartialEq)]
pub struct Home {
    pub pick: PickList,
    pub focus: Focus,
    /// The songs the rows were built from (the list the keeper read last).
    songs: Vec<RecentSong>,
    /// Built at least once.
    built: bool,
    /// The person moved the keys: the first choice (the top row, or 新規) is theirs now.
    touched: bool,
    /// A draft that was deleted (UI-351): its folder and the place its row had. The row that
    /// moves up to that place is chosen once the list drops the draft.
    after: Option<(PathBuf, usize)>,
    /// The other PC whose songs show (UI-391); `None`, this PC's, always at first.
    pub host: Option<DeviceId>,
    /// What the other PC's rows were built from: why they cannot be listed, and its songs.
    remote_rows: Option<(Option<crate::remote::view::Phase>, Vec<SongRow>)>,
}

impl Default for Home {
    fn default() -> Home {
        Home {
            pick: PickList::of(Vec::new()),
            focus: Focus::Button(Button::New),
            songs: Vec::new(),
            built: false,
            touched: false,
            after: None,
            host: None,
            remote_rows: None,
        }
    }
}

impl Home {
    /// Any song to list besides the sample? Without one there is no search. Another PC's
    /// list keeps its search where it stands, while it is reached or cannot be (UI-391).
    pub fn has_songs(&self) -> bool {
        match (&self.host, &self.remote_rows) {
            (None, _) => !self.songs.is_empty(),
            (Some(_), Some((None, songs))) => !songs.is_empty(),
            (Some(_), _) => true,
        }
    }

    /// The list can be searched and chosen in now: not while another PC's songs are on their
    /// way or cannot come.
    pub fn searchable(&self) -> bool {
        self.host.is_none() || matches!(self.remote_rows, Some((None, _)))
    }

    /// The rows stand for another PC's songs while it is reached: nothing to type or open.
    pub fn placeholder(&self) -> bool {
        use crate::remote::view::Phase;
        self.host.is_some()
            && matches!(
                self.remote_rows,
                Some((Some(Phase::Connecting | Phase::Again), _)) | None
            )
    }

    /// Shows another PC's songs (`None`: this PC's), from the top.
    pub fn choose(&mut self, host: Option<DeviceId>) {
        self.host = host;
        self.remote_rows = None;
        self.built = false;
        self.pick = if host.is_some() {
            PickList::of(crate::remote::view::home::placeholder_rows())
        } else {
            PickList::of(Vec::new())
        };
    }

    /// The other PC's rows from what it sent; true when they changed.
    pub fn follow_remote(
        &mut self,
        dead: Option<crate::remote::view::Phase>,
        songs: &[SongRow],
    ) -> bool {
        use crate::remote::view::Phase;
        let now = (dead, songs.to_vec());
        if self.built && self.remote_rows.as_ref() == Some(&now) {
            return false;
        }
        let rows = match dead {
            Some(Phase::Connecting | Phase::Again) => crate::remote::view::home::placeholder_rows(),
            Some(_) => Vec::new(),
            None => crate::remote::view::home::rows(songs),
        };
        let mut list = PickList::of(rows);
        if dead.is_none() {
            list.field = self.pick.field.clone();
        }
        self.pick = list;
        self.remote_rows = Some(now);
        self.built = true;
        true
    }

    /// The rows from `songs`: the songs newest first, then the sample. The cursor stays on
    /// the row it was on.
    fn build(&mut self, songs: &[RecentSong], now: u64) {
        let kept = self
            .pick
            .nav()
            .get(self.pick.selected)
            .map(|r| r.act.clone());
        let mut rows: Vec<PickRow> = songs
            .iter()
            .map(|s| {
                let name = if s.draft {
                    format!("{}{DRAFT_MARK}", s.name)
                } else {
                    s.name.clone()
                };
                PickRow::new(name)
                    .hint(crate::popup::ago(now, s.at_ms))
                    .icon("file")
                    .act(Action::Pick(s.dir.to_string_lossy().into_owned()))
            })
            .collect();
        rows.push(
            PickRow::new(crate::song::SAMPLE_NAME)
                .icon("file")
                .act(Action::OpenSample),
        );
        self.songs = songs.to_vec();
        let mut list = PickList::of(rows);
        list.field = self.pick.field.clone();
        list.offset = self.pick.offset;
        let kept_at = kept
            .flatten()
            .and_then(|act| list.nav().iter().position(|r| r.act.as_ref() == Some(&act)));
        // A deleted draft's row is gone: the row that moved up to its place is chosen, the one
        // above when it was the last.
        let after = self
            .after
            .take_if(|(dir, _)| !songs.iter().any(|s| &s.dir == dir));
        list.selected = kept_at
            .or_else(|| after.map(|(_, at)| at.min(list.nav().len().saturating_sub(1))))
            .unwrap_or(0);
        self.pick = list;
        if !self.has_songs() {
            self.pick.field.clear();
        }
        if !self.touched {
            self.focus = if self.has_songs() {
                Focus::List
            } else {
                Focus::Button(Button::New)
            };
            self.pick.selected = 0;
        }
        self.built = true;
    }

    /// The places Tab walks, in order (no search the first time).
    fn order(&self) -> Vec<Focus> {
        let mut out: Vec<Focus> = Button::ALL.into_iter().map(Focus::Button).collect();
        if self.has_songs() {
            out.push(Focus::Search);
        }
        out.push(Focus::List);
        out
    }

    /// [`Home::order`] in a layout: remote control's parts
    /// come in their places (UI-391): the PCs first, 「ほかの PC を追加…」 before 設定, and what
    /// can be done about a PC that cannot be reached in the list's.
    fn order_in(&self, l: &HomeLayout) -> Vec<Focus> {
        if l.remote.is_none() {
            return self.order();
        }
        let mut out: Vec<Focus> = Vec::new();
        if let Some(p) = &l.remote {
            out.extend(
                p.pcs
                    .iter()
                    .filter(|(id, _)| *id == self.host)
                    .map(|(id, _)| Focus::Remote(RemotePart::Pc(*id))),
            );
        }
        for b in Button::ALL {
            if b == Button::Settings && l.remote.as_ref().is_some_and(|p| p.add.w > 0.0) {
                out.push(Focus::Remote(RemotePart::Add));
            }
            if l.off(b).is_none() {
                out.push(Focus::Button(b));
            }
        }
        if let Some(p) = l.remote.as_ref().filter(|p| !p.message.is_empty()) {
            out.extend(p.message.iter().map(|(part, _)| Focus::Remote(*part)));
            return out;
        }
        if self.has_songs() && self.searchable() {
            out.push(Focus::Search);
        }
        if self.searchable() {
            out.push(Focus::List);
        }
        out
    }

    /// What the cursor's row opens.
    fn chosen(&self) -> Option<Action> {
        self.pick
            .nav()
            .get(self.pick.selected)
            .and_then(|r| r.act.clone())
    }
}

/// Where the start screen's parts are.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeLayout {
    pub buttons: [Rect; 4],
    /// The buttons say their keys (not in a narrow window).
    pub keys: bool,
    pub no_device: Option<Rect>,
    pub heading: Rect,
    /// The list's cells: the rows that show (or what says nothing matches).
    pub cells: Vec<Cell>,
    /// Why a button cannot be pressed now (another PC is chosen, UI-391), by [`Button::ALL`].
    pub offs: [Option<String>; 4],
    /// What remote control adds, while it is on (UI-391).
    pub shown: Option<Shown>,
    pub remote: Option<crate::remote::view::home::Parts>,
    /// The search box at the heading's right (with songs to search).
    pub search: Option<Rect>,
    /// The ✖'s box in the search, while it has text.
    pub clear: Option<Rect>,
    /// Each row that shows, by its place among the rows the search lets through.
    pub rows: Vec<(usize, Rect)>,
    /// The key of each of `rows`, in the same order.
    pub row_keys: Vec<RowKey>,
    /// The window size the list is measured at (its scroll keeps to it).
    pub list_size: (f32, f32),
}

/// The column the start screen's parts sit in: at the top under the bar, as the approved mock
/// has it, and at most [`CONTENT_MAX`] wide in the middle (UI-350).
pub fn column(g: &Geometry) -> Rect {
    let (top, side, bottom) = if g.size.0 < NARROW {
        (Space::X4.px(), Space::X3.px(), Space::X4.px())
    } else {
        (TOP, Space::X5.px(), Space::X5.px())
    };
    let room = (g.size.0 - 2.0 * side).max(0.0);
    let w = room.min(CONTENT_MAX);
    Rect::new(
        side + (room - w) / 2.0,
        top,
        w,
        (g.size.1 - top - bottom).max(0.0),
    )
}

impl HomeLayout {
    pub fn of(home: &Home, g: &Geometry, no_device: bool) -> HomeLayout {
        HomeLayout::with_remote(home, g, no_device, None)
    }

    /// [`HomeLayout::of`] with what remote control adds (UI-391): the PCs over the columns,
    /// 「ほかの PC を追加…」 before 設定, and the card.
    pub fn with_remote(
        home: &Home,
        g: &Geometry,
        no_device: bool,
        remote: Option<(&Studio, Shown)>,
    ) -> HomeLayout {
        let narrow = g.size.0 < NARROW;
        let mut z = column(g);
        let shift = remote.as_ref().map_or(0.0, |(_, s)| s.shift());
        let switch_top = z.y;
        z.y += shift;
        z.h = (z.h - shift).max(0.0);
        let add_w = if remote.is_some() {
            crate::remote::view::home::add_width()
        } else {
            0.0
        };
        let mut add = Rect::default();
        let (x0, w) = (z.x, z.w);
        let gap = Space::X1.px();
        let line = |x: f32, y: f32| {
            let lw = crate::start::no_device::width();
            Rect::new(x, y, lw, crate::start::no_device::HEIGHT)
        };

        // The buttons, and the line under them.
        let mut buttons = [Rect::default(); 4];
        let (list_x, list_w, list_y0, device_y);
        if narrow {
            let (mut x, mut y) = (x0, z.y);
            for (i, b) in Button::ALL.into_iter().enumerate() {
                let mut place = |bw: f32| {
                    if x > x0 && x + bw > x0 + w {
                        x = x0;
                        y += BUTTON_H + gap;
                    }
                    let r = Rect::new(x, y, bw.min(w), BUTTON_H);
                    x += bw + gap;
                    r
                };
                // 「ほかの PC を追加…」 before 設定 (UI-391).
                if b == Button::Settings && add_w > 0.0 {
                    add = place(add_w);
                }
                buttons[i] = place(button_width(b, false));
            }
            let mut h = y + BUTTON_H;
            device_y = h + gap;
            if no_device {
                h = device_y + crate::start::no_device::HEIGHT;
            }
            list_x = x0;
            list_w = w;
            list_y0 = h + NARROW_GAP;
        } else {
            let mut y = z.y;
            for (i, r) in buttons.iter_mut().enumerate() {
                // 「ほかの PC を追加…」 joins the three, 設定 stays apart (UI-391).
                if i == 3 && add_w > 0.0 {
                    add = Rect::new(x0, y - Space::X2.px(), LEFT_W, BUTTON_H);
                    y = add.bottom() + gap + Space::X2.px();
                }
                *r = Rect::new(x0, y, LEFT_W, BUTTON_H);
                // 新規 stands apart from the other two.
                y += BUTTON_H
                    + if i == 0 || i == 2 {
                        gap + Space::X2.px()
                    } else {
                        gap
                    };
            }
            device_y = buttons[3].bottom() + Space::X3.px();
            list_x = x0 + LEFT_W + Space::X6.px();
            list_w = (x0 + w - list_x).max(0.0);
            list_y0 = z.y;
        }
        let no_device = no_device.then(|| line(x0, device_y));

        // The heading with the search at its right, and the list under them: as tall as
        // the room left, at most the list's own most.
        let heading = Rect::new(list_x, list_y0, list_w, HEAD_H);
        let search = home.has_songs().then(|| {
            let sx = if narrow {
                list_x + crate::browser::text_width(RECENT, FontSize::Caption) + Space::X3.px()
            } else {
                heading.right() - SEARCH_W
            };
            let sx = sx.max(list_x);
            Rect::new(
                sx,
                heading.y + (HEAD_H - SEARCH_H) / 2.0,
                (heading.right() - sx).max(0.0),
                SEARCH_H,
            )
        });
        let pad = L::POPUP_PAD;
        let row_h = L::MENU_ROW_H;
        let list_top = heading.bottom() + gap;
        let room = (z.bottom() - list_top).max(row_h);
        // `cells` puts its search box over the rows, pads its box and keeps `MAX_H` and the
        // window's edge: the size it is measured at gives the rows the room asked for.
        let list_size = (list_w + 2.0 * pad, room + 12.0 + 2.0 * pad + row_h);
        let cells: Vec<Cell> = crate::pick_list::cells(&home.pick, list_w + 2.0 * pad, list_size)
            .into_iter()
            .filter(|c| !matches!(c.look, Look::Input))
            .map(|mut c| {
                c.rect.x += list_x - pad;
                c.rect.y += list_top - pad - row_h;
                if c.look == Look::Row {
                    if c.text.ends_with(DRAFT_MARK) {
                        c.tail = DRAFT_MARK.to_string();
                    }
                    if c.action == Some(Action::OpenSample) {
                        c.tag = SAMPLE_TAG;
                    }
                }
                c
            })
            .collect();
        let first = home.pick.offset_at(list_size);
        let rows = cells
            .iter()
            .filter(|c| matches!(c.look, Look::Row))
            .enumerate()
            .map(|(k, c)| (first + k, c.rect))
            .collect::<Vec<(usize, Rect)>>();
        let shown = home.pick.visible();
        let row_keys = rows
            .iter()
            .map(|(i, _)| row_key(shown.get(*i).and_then(|r| r.act.as_ref())))
            .collect();
        let clear = search
            .filter(|_| !home.pick.field.is_empty())
            .map(|r| crate::search_box::clear_rect(r, Space::X2.px()));
        let mut offs: [Option<String>; 4] = Default::default();
        let mut parts = None;
        let mut shown = None;
        if let Some((s, sh)) = remote {
            if let Some((_, name)) = sh.far_pc() {
                let only = crate::remote::view::home::ONLY_HERE.to_string();
                offs[1] = Some(only.clone());
                offs[2] = Some(only);
                offs[0] = sh.dead().map(|phase| match phase {
                    crate::remote::view::Phase::Connecting | crate::remote::view::Phase::Again => {
                        format!("{name} につないでいます")
                    }
                    _ => format!("{name} につながりません"),
                });
            }
            let list = Rect::new(list_x, list_top, list_w, (z.bottom() - list_top).max(0.0));
            parts = Some(crate::remote::view::home::parts(
                s, &sh, g, x0, switch_top, add, list,
            ));
            shown = Some(sh);
        }
        HomeLayout {
            buttons,
            keys: !narrow,
            no_device,
            heading,
            cells,
            offs,
            shown,
            remote: parts,
            search,
            clear,
            rows,
            row_keys,
            list_size,
        }
    }

    /// The list's rows (and what shows when nothing matches): where the wheel scrolls it and
    /// what a screen reader calls the list.
    pub fn list(&self) -> Rect {
        let top = self.heading.bottom();
        let bottom = self
            .cells
            .iter()
            .map(|c| c.rect.bottom())
            .fold(top, f32::max);
        Rect::new(self.heading.x, top, self.heading.w, bottom - top)
    }

    pub fn button(&self, b: Button) -> Rect {
        self.buttons[Button::ALL.iter().position(|x| *x == b).unwrap_or(0)]
    }

    /// Why `b` cannot be pressed now, if it cannot.
    pub fn off(&self, b: Button) -> Option<&str> {
        self.offs[Button::ALL.iter().position(|x| *x == b).unwrap_or(0)].as_deref()
    }

    /// The top of the list, under its heading: where what says why another PC's songs are
    /// not there stands.
    pub fn list_top(&self) -> Rect {
        let top = self.heading.bottom() + Space::X1.px();
        Rect::new(self.heading.x, top, self.heading.w, 0.0)
    }

    pub fn rect(&self, spot: Spot) -> Option<Rect> {
        match spot {
            Spot::Button(b) => Some(self.button(b)),
            Spot::Device => self.no_device,
            Spot::Search => self.search,
            Spot::SearchClear => self.clear,
            Spot::Row(i, _) => self.rows.iter().find(|(k, _)| *k == i).map(|(_, r)| *r),
            Spot::Remote(part) => self.remote.as_ref()?.rect(part),
        }
    }

    pub fn at(&self, x: f32, y: f32) -> Option<Spot> {
        // The card covers the screen; remote control's other parts come before the columns.
        if let Some(p) = &self.remote {
            if p.card.is_some() {
                return p.at(x, y).map(Spot::Remote);
            }
            if let Some(part) = p.at(x, y) {
                return Some(Spot::Remote(part));
            }
        }
        Button::ALL
            .into_iter()
            .map(Spot::Button)
            .chain(self.no_device.map(|_| Spot::Device))
            .chain(self.clear.map(|_| Spot::SearchClear))
            .chain(self.search.map(|_| Spot::Search))
            .chain(
                self.rows
                    .iter()
                    .zip(&self.row_keys)
                    .map(|((i, _), key)| Spot::Row(*i, *key)),
            )
            .find(|s| self.rect(*s).is_some_and(|r| r.contains(x, y)))
    }
}

/// A button's width in a narrow window: its icon and its name, padded.
fn button_width(b: Button, keys: bool) -> f32 {
    let pad = BUTTON_PAD;
    let mut w = pad
        + L::ICON_SIZE
        + Space::X2.px()
        + crate::browser::text_width(b.label(), FontSize::Small)
        + pad;
    if keys && !b.keys().is_empty() {
        w += Space::X3.px() + crate::browser::text_width(b.keys(), FontSize::Caption);
    }
    w
}

/// A button's width in a narrow window by its name alone (a button remote control adds, UI-391).
pub(crate) fn left_button_width(label: &str) -> f32 {
    BUTTON_PAD
        + L::ICON_SIZE
        + Space::X2.px()
        + crate::browser::text_width(label, FontSize::Small)
        + BUTTON_PAD
}

impl Studio {
    /// 「閉じる」 (Ctrl+W, UI-350): the song leaves the way it does for a new one — kept,
    /// saved, and asked about when its plugin state could not be kept — and the start screen
    /// shows once the empty song is in. Nothing to close while the start screen shows.
    pub(crate) fn close_to_home(&mut self) -> bool {
        if self.home_shown() {
            return false;
        }
        self.popup = None;
        // Another PC's song (UI-391): closing it here ends the link, as 「切断」 does. The song
        // stays open on its PC, and this PC's start screen comes back.
        if self.song.shadow().is_some() {
            self.remote_cut();
            return true;
        }
        if self.request_open(crate::opening::Request::New) {
            // The start screen has no sound: it starts with the song opened from it.
            if let Some(open) = self.opening.as_mut() {
                open.to_home = true;
            }
            self.after_open(|s| {
                s.home = Some(Home::default());
                s.poll_io();
            });
        }
        true
    }

    /// The start screen shows: the window has not opened a song yet (UI-350).
    pub fn home_shown(&self) -> bool {
        self.home.is_some() && self.start_shown()
    }

    /// The start screen has the keys: nothing drawn over it (a menu, the settings, the palette)
    /// takes them, and no window of a device does. What the song under it would do with a key
    /// is not done then.
    pub(crate) fn home_covers_keys(&self) -> bool {
        self.home_shown()
            && self.popup.is_none()
            && self.settings.is_none()
            && self.palette.is_none()
            && !self.instruments.own_surface()
    }

    /// The mixer, its grip and its docked faces paint: the start screen covers them all, so
    /// under it they are not painted (review 3 低8).
    pub fn mixer_painted(&self) -> bool {
        self.mixer_shown() && !self.home_shown()
    }

    pub fn home_layout(&self, g: &Geometry) -> Option<HomeLayout> {
        let home = self.home.as_ref().filter(|_| self.start_shown())?;
        let remote = Shown::of(self).map(|shown| (self, shown));
        Some(HomeLayout::with_remote(
            home,
            g,
            !self.has_audio_device(),
            remote,
        ))
    }

    pub fn home_at(&self, g: &Geometry, x: f32, y: f32) -> Option<Spot> {
        self.home_layout(g)?.at(x, y)
    }

    pub fn home_rect(&self, g: &Geometry, spot: Spot) -> Option<Rect> {
        self.home_layout(g)?.rect(spot)
    }

    /// A wheel turn on the start screen: over the list it scrolls the rows a row a notch.
    pub(crate) fn home_wheel(&mut self, g: &Geometry, x: f32, y: f32, notch: f32) -> bool {
        let Some(l) = self.home_layout(g) else {
            return false;
        };
        if notch == 0.0 || !l.list().contains(x, y) {
            return false;
        }
        let Some(home) = self.home.as_mut() else {
            return false;
        };
        // A list that showed its chosen row scrolls on from there.
        home.pick.settle(l.list_size);
        let max = home.pick.max_offset(l.list_size);
        let offset = &mut home.pick.offset;
        *offset = if notch < 0.0 {
            (*offset + 1).min(max)
        } else {
            offset.saturating_sub(1)
        };
        true
    }

    /// Once a frame: the rows follow the keeper's list of recent songs.
    pub(crate) fn home_tick(&mut self) -> bool {
        let removed = self.poll_draft_removal();
        self.home_rows_tick() || removed
    }

    fn home_rows_tick(&mut self) -> bool {
        // The start screen lies over an empty song. Once that song gains
        // anything (a drop, an outside edit), the song shows and the start
        // screen is over: undoing back to empty must not bring it back.
        if self.home.is_some() && !self.start_shown() {
            self.home = None;
            return true;
        }
        if !self.home_shown() {
            return false;
        }
        let listed = self.keep.listed().to_vec();
        let Some(home) = self.home.as_mut() else {
            return false;
        };
        // Another PC's songs follow what it sent (UI-391).
        if home.host.is_some() {
            return self.remote_home_rows();
        }
        if home.built && home.songs == listed {
            return false;
        }
        home.build(&listed, xirius_core::store::now_ms());
        true
    }

    /// A press on the start screen.
    pub fn home_press(&mut self, g: &Geometry, spot: Spot) -> bool {
        self.home_tick();
        // What remote control has: the card first, then the rest (UI-391).
        if let Spot::Remote(part) = spot {
            if let Some(home) = self.home.as_mut() {
                home.touched = true;
            }
            self.remote_update_here(g, part);
            self.remote_home_press(part);
            return true;
        }
        if self.remote_view.add.is_some() {
            return true;
        }
        match spot {
            Spot::Button(b) => {
                if self.home_layout(g).is_some_and(|l| l.off(b).is_some()) {
                    return true;
                }
                if let Some(home) = self.home.as_mut() {
                    home.focus = Focus::Button(b);
                    home.touched = true;
                }
                self.home_button(b);
            }
            Spot::Device => {
                if let Some(r) = self.home_rect(g, spot) {
                    self.open_popup(crate::popup::PopupKind::NoDevice, r);
                }
            }
            Spot::Search => {
                if let Some(home) = self.home.as_mut().filter(|h| h.searchable()) {
                    home.focus = Focus::Search;
                    home.touched = true;
                }
            }
            // Emptied, and the search keeps the keys.
            Spot::SearchClear => {
                if let Some(home) = self.home.as_mut() {
                    home.pick.field.clear();
                    home.pick.selected = 0;
                    home.pick.offset = 0;
                    home.focus = Focus::Search;
                    home.touched = true;
                }
            }
            Spot::Row(_, key) => {
                let Some(home) = self.home.as_mut() else {
                    return false;
                };
                // The row pressed is found again by its key: the list may have been built
                // again since the pointer was read, and its places moved.
                let Some(i) = home
                    .pick
                    .nav()
                    .iter()
                    .position(|r| row_key(r.act.as_ref()) == key)
                else {
                    return true;
                };
                home.pick.selected = i;
                home.focus = Focus::List;
                home.touched = true;
                self.home_open_chosen();
            }
            Spot::Remote(_) => {}
        }
        true
    }

    fn home_button(&mut self, b: Button) {
        // What the strip says goes with the next press, as a click's does in `Studio::press`.
        self.clear_error();
        match b {
            // 新規 on another PC is a new song there (UI-391).
            Button::New if self.remote_new_song() => {}
            Button::New => self.start_leaving(crate::saving::Leave::New),
            Button::Open => self.file_request = Some(FileRequest::Open),
            Button::Dawproject => self.file_request = Some(FileRequest::OpenDawproject),
            Button::Settings => self.open_settings(crate::settings::Section::General),
        }
    }

    /// Opens the cursor's row: its song, or the sample.
    fn home_open_chosen(&mut self) {
        self.clear_error();
        let Some(act) = self.home.as_ref().and_then(Home::chosen) else {
            return;
        };
        if self.remote_open_row(&act) {
            return;
        }
        match act {
            Action::Pick(dir) => self.start_file_request(FileRequest::Open, &PathBuf::from(dir)),
            Action::OpenSample => self.start_leaving(crate::saving::Leave::Sample),
            _ => {}
        }
    }

    /// The start screen's keys: Tab walks 新規 → 開く… → DAWproject を開く… → 検索 → 一覧,
    /// ↑↓ Home End walk the list, Enter opens or presses, Space presses a button, Esc clears
    /// the search. Letters reach the search through the IME (`pick_typing`). Ctrl's keys go
    /// on to the key map (Ctrl+N, Ctrl+O).
    pub(crate) fn home_key(&mut self, g: &Geometry, key: &str, mods: Mods) -> bool {
        // On a Mac the Mod key reaches here as Ctrl: Cmd+Backspace deletes, like Delete.
        let cmd_delete = cfg!(target_os = "macos") && mods.ctrl && key == "backspace";
        // The window's own asks (the recovery, the unsaved song, a file dialog) keep the keys
        // whatever order the screen hands them out in.
        if !self.home_shown()
            || self.popup.is_some()
            || self.settings.is_some()
            || self.palette.is_some()
            || self.recovery.is_some()
            || self.unsaved.is_some()
            || self.file_request.is_some()
            || self.input_blocked()
            || (mods.ctrl && !cmd_delete)
            || mods.alt
        {
            return false;
        }
        self.home_tick();
        // 「ほかの PC を追加」 has the keys while it is open (UI-391).
        if self.remote_card_key(key, mods.shift) {
            return true;
        }
        let Some(l) = self.home_layout(g) else {
            return false;
        };
        if let Some(Focus::Remote(part)) = self.home.as_ref().map(|h| h.focus) {
            match key {
                "enter" | "space" => {
                    self.remote_update_here(g, part);
                    self.remote_home_press(part);
                    return true;
                }
                "left" | "right" if matches!(part, RemotePart::Pc(_)) => {
                    let pcs: Vec<Option<DeviceId>> = l
                        .remote
                        .as_ref()
                        .map(|p| p.pcs.iter().map(|(id, _)| *id).collect())
                        .unwrap_or_default();
                    let at = pcs
                        .iter()
                        .position(|id| RemotePart::Pc(*id) == part)
                        .unwrap_or(0);
                    let next = if key == "left" {
                        at.saturating_sub(1)
                    } else {
                        (at + 1).min(pcs.len().saturating_sub(1))
                    };
                    if let Some(id) = pcs.get(next).copied() {
                        self.remote_home_press(RemotePart::Pc(id));
                        if let Some(home) = self.home.as_mut() {
                            home.focus = Focus::Remote(RemotePart::Pc(id));
                        }
                    }
                    return true;
                }
                "tab" => {}
                _ => return false,
            }
        }
        let Some(home) = self.home.as_mut() else {
            return false;
        };
        let size = l.list_size;
        // UI-351: on the list, Delete asks to delete the cursor's draft; any other row does
        // nothing, and the key stays the list's. In the search it is text editing as before.
        if home.focus == Focus::List
            && delete::is_delete(
                key,
                mods,
                home.pick.field.value.is_empty(),
                cfg!(target_os = "macos"),
            )
        {
            self.home_ask_delete();
            return true;
        }
        if home.focus == Focus::List && (key == "f10" && mods.shift || key == "menu" && !mods.shift)
        {
            return self.home_key_menu(g);
        }
        match key {
            "tab" => {
                let order = home.order_in(&l);
                let at = order.iter().position(|f| *f == home.focus).unwrap_or(0);
                let n = order.len();
                let next = if mods.shift { at + n - 1 } else { at + 1 } % n;
                home.focus = order[next];
                home.touched = true;
            }
            "enter" => match home.focus {
                Focus::Button(b) => {
                    home.touched = true;
                    if l.off(b).is_none() {
                        self.home_button(b);
                    }
                }
                Focus::Search | Focus::List => {
                    if let PickKey::Run(_) = home.pick.key("enter", None, size) {
                        self.home_open_chosen();
                    }
                }
                Focus::Remote(_) => {}
            },
            "space" => match home.focus {
                Focus::Button(b) if l.off(b).is_none() => self.home_button(b),
                _ => return false,
            },
            "up" | "down" => match home.focus {
                Focus::Button(b) => {
                    let i = Button::ALL.iter().position(|x| *x == b).unwrap_or(0);
                    let j = if key == "down" {
                        (i + 1).min(Button::ALL.len() - 1)
                    } else {
                        i.saturating_sub(1)
                    };
                    home.focus = Focus::Button(Button::ALL[j]);
                    home.touched = true;
                }
                // From the search, ↓ goes to the first row; ↑ on the first row returns to it.
                Focus::Search => {
                    if key == "down" {
                        home.pick.settle(size);
                        home.pick.selected = 0;
                        crate::pick_list::keep_on_screen(&mut home.pick, size);
                        home.focus = Focus::List;
                    }
                    home.touched = true;
                }
                Focus::List => {
                    if key == "up" && home.pick.selected == 0 {
                        home.focus = Focus::Search;
                    } else {
                        home.pick.key(key, None, size);
                    }
                    home.touched = true;
                }
                Focus::Remote(_) => return false,
            },
            "home" | "end" if matches!(home.focus, Focus::Search | Focus::List) => {
                let n = home.pick.nav().len();
                home.pick.settle(size);
                home.pick.selected = if key == "home" {
                    0
                } else {
                    n.saturating_sub(1)
                };
                crate::pick_list::keep_on_screen(&mut home.pick, size);
                home.focus = Focus::List;
                home.touched = true;
            }
            "backspace" if home.has_songs() && !home.pick.field.value.is_empty() => {
                home.pick.key("backspace", None, size);
                home.focus = Focus::Search;
            }
            "escape" if !home.pick.field.value.is_empty() => {
                home.pick.key("escape", None, size);
            }
            _ => return false,
        }
        true
    }

    /// The start screen's list takes what is typed (it has songs to search).
    pub(crate) fn home_typing(&self) -> Option<&PickList> {
        let home = self.home.as_ref().filter(|_| self.home_shown())?;
        (home.has_songs()
            && home.searchable()
            && self.remote_view.add.is_none()
            && self.popup.is_none()
            && self.settings.is_none()
            && self.palette.is_none()
            && self.unsaved.is_none())
        .then_some(&home.pick)
    }

    /// The start screen's search box, as the IME writes in it: typing moves the keys there.
    pub(crate) fn home_typing_mut(&mut self) -> Option<&mut PickList> {
        self.home_typing()?;
        let home = self.home.as_mut()?;
        home.focus = Focus::Search;
        home.touched = true;
        Some(&mut home.pick)
    }

    /// The start screen's search with nothing typed: it waits for keys, nobody is busy in it.
    pub(crate) fn home_typing_idle(&self) -> bool {
        self.home_typing().is_some_and(|p| p.field.is_empty())
    }
}

/// The start screen over the body.
pub fn paint(pen: &mut Pen, studio: &Studio, g: &Geometry) {
    let (Some(home), Some(l)) = (studio.home.as_ref(), studio.home_layout(g)) else {
        return;
    };
    let c = pen.c;
    pen.fill(Rect::new(0.0, 0.0, g.size.0, g.size.1), c.paper);
    let hover = match studio.hover {
        Hit::Home(spot) => Some(spot),
        _ => None,
    };
    for b in Button::ALL {
        let r = l.button(b);
        let on = l.off(b).is_none();
        let hot = on && hover == Some(Spot::Button(b));
        let keys = if l.keys { b.keys() } else { "" };
        paint_left_button(pen, b.icon(), b.label(), keys, r, b == Button::New, hot, on);
        if home.focus == Focus::Button(b) {
            pen.outline(r, c.ring, Radius::S, 2.0);
        }
    }
    if let Some(r) = l.no_device {
        crate::start::no_device::paint(pen, r, hover == Some(Spot::Device));
    }
    pen.text(
        RECENT,
        FontSize::Caption,
        Weight::Semibold,
        c.ink_strong,
        l.heading,
        Align::Left,
    );
    if let Some(r) = l.search {
        paint_search(pen, home, r);
    }
    // Another PC being reached, or that cannot be: remote control draws the list (UI-391).
    if home.host.is_some() && l.shown.as_ref().is_some_and(|s| s.dead().is_some()) {
        crate::remote::view::home::paint(pen, studio, g, &l);
        return;
    }
    for cell in &l.cells {
        let hot = match cell.look {
            Look::Row => l
                .rows
                .iter()
                .find(|(_, r)| *r == cell.rect)
                .is_some_and(|(i, _)| matches!(hover, Some(Spot::Row(h, _)) if h == *i)),
            _ => false,
        };
        crate::popup::paint_cell(pen, cell, hot);
    }
    if home.focus == Focus::List
        && let Some((_, r)) = l.rows.iter().find(|(i, _)| *i == home.pick.selected)
    {
        pen.outline(*r, c.ring, Radius::S, 2.0);
    }
    crate::remote::view::home::paint(pen, studio, g, &l);
}

/// The search at the heading's right: what is typed, or 「検索」, and the caret while it has
/// the keys.
fn paint_search(pen: &mut Pen, home: &Home, r: Rect) {
    let mut spec = crate::search_box::Spec::new(home.focus == Focus::Search);
    spec.placeholder = SEARCH;
    crate::search_box::paint(pen, r, &home.pick.field, &spec);
}

/// A button of the left column: 新規 filled, the others on the paper until the pointer is
/// over them. One that cannot be pressed now (another PC is chosen, UI-391) is faint, and 新規
/// loses its colour.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_left_button(
    pen: &mut Pen,
    icon: &str,
    label: &str,
    keys: &str,
    r: Rect,
    primary: bool,
    hot: bool,
    on: bool,
) {
    let c = pen.c;
    let (face, ink, soft) = match (primary, hot, on) {
        (true, _, false) => (Some(c.surface_3), c.ink_disabled, c.ink_disabled),
        (false, _, false) => (None, c.ink_disabled, c.ink_disabled),
        (true, false, true) => (Some(c.fill), c.on_fill, c.on_fill),
        (true, true, true) => (Some(c.fill_hover), c.on_fill, c.on_fill),
        (false, false, true) => (None, c.ink_strong, c.ink),
        (false, true, true) => (Some(c.hover), c.ink_strong, c.ink),
    };
    if let Some(face) = face {
        pen.round(r, face, Radius::S);
    }
    let pad = BUTTON_PAD;
    let icon_name = icon;
    let icon = Rect::new(
        r.x + pad,
        r.y + (r.h - L::ICON_SIZE) / 2.0,
        L::ICON_SIZE,
        L::ICON_SIZE,
    );
    pen.icon(icon_name, icon, ink);
    let x = icon.right() + Space::X2.px();
    pen.text(
        label,
        FontSize::Small,
        Weight::Medium,
        ink,
        Rect::new(x, r.y, (r.right() - x).max(0.0), r.h),
        Align::Left,
    );
    if !keys.is_empty() {
        pen.text(
            keys,
            FontSize::Caption,
            Weight::Regular,
            soft,
            Rect::new(r.x, r.y, r.w - pad, r.h),
            Align::Right,
        );
    }
}

#[cfg(test)]
mod delete_tests;
#[cfg(test)]
mod recent_file_tests;
#[cfg(test)]
mod repeat_press_tests;
#[cfg(test)]
mod row_tests;
#[cfg(test)]
mod tests;
