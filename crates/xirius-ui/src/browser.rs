//! The left browser: a rail of three icons (instruments, effects, files) and a
//! rounded panel next to it, in the shape of mock v4.
//!
//! Like [`crate::studio`], this file has no window in it. [`Browser`] is the
//! state (which tab, which view, what was typed in the search box, which
//! favourites), [`Browser::layout`] says where everything sits for a panel
//! rectangle, and [`Browser::hit`] says what is under a point. `paint` only
//! draws those numbers.
//!
//! The instruments and effects are the built-in ones and what the plugin scan
//! found ([`Browser::set_plugins`]). Until a window hands it a scan, the list is
//! the built-in list ([`LIB`]). The files are the disk's ([`crate::browser_files`]).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use xirius_core::model::PluginKind;
use xirius_plugins::{Catalog, FailureKind};

use xirius_design::{FontSize, Layout, Radius, Space, Weight};

use crate::draw::{Align, Pen};
use crate::settings::FieldId;
use crate::settings::field::Field;
use crate::studio::Rect;

// ------------------------------------------------------------------ the rail

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailTab {
    Instruments,
    Effects,
    Files,
    /// The files the song uses and its recordings (BRW-004).
    SongFiles,
    /// The chosen track's and clip's details (UI-312).
    Inspector,
}

impl RailTab {
    pub const ALL: [RailTab; 4] = [
        RailTab::Instruments,
        RailTab::Files,
        RailTab::SongFiles,
        RailTab::Inspector,
    ];

    pub fn icon(self) -> &'static str {
        match self {
            RailTab::Instruments => "arrange",
            RailTab::Effects => "effects",
            RailTab::Files => "file",
            RailTab::SongFiles => "pool",
            RailTab::Inspector => "inspector",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RailTab::Instruments => "トラックブラウザー",
            RailTab::Effects => "エフェクト",
            RailTab::Files => "ファイル",
            RailTab::SongFiles => "プール",
            RailTab::Inspector => "インスペクター",
        }
    }

    /// The name the commands give it (`view.browser --tab`, `browser.tab --tab`).
    pub fn name(self) -> &'static str {
        match self {
            RailTab::Instruments => "instruments",
            RailTab::Effects => "effects",
            RailTab::Files => "files",
            RailTab::SongFiles => "song_files",
            RailTab::Inspector => "inspector",
        }
    }

    /// The tab a command names (`view.browser --tab`, `browser.tab`).
    pub fn from_name(name: &str) -> Option<RailTab> {
        match name {
            "instruments" => Some(RailTab::Instruments),
            "effects" => Some(RailTab::Effects),
            "files" => Some(RailTab::Files),
            "song_files" => Some(RailTab::SongFiles),
            "inspector" => Some(RailTab::Inspector),
            _ => None,
        }
    }
}

/// The icon buttons of the rail, from the top of `rail`; the settings' gear sits at
/// the bottom ([`rail_io_button`]).
pub fn rail_button(rail: Rect, tab: RailTab) -> Rect {
    let i = RailTab::ALL.iter().position(|t| *t == tab).unwrap_or(0) as f32;
    let size = Layout::ICON_BUTTON;
    Rect::new(
        rail.x + (rail.w - size) / 2.0,
        rail.y + Space::X2.px() + i * (size + Space::X1.px()),
        size,
        size,
    )
}

/// The gear at the bottom of the rail: it opens the settings on 一般 (SET-001).
pub fn rail_io_button(rail: Rect) -> Rect {
    let size = Layout::ICON_BUTTON;
    Rect::new(
        rail.x + (rail.w - size) / 2.0,
        rail.bottom() - Space::X2.px() - size,
        size,
        size,
    )
}

// ---------------------------------------------------------------- the library

/// One instrument or effect in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LibItem {
    pub effect: bool,
    pub name: &'static str,
    pub icon: &'static str,
    pub vendor: &'static str,
    pub format: &'static str,
    pub kind: &'static str,
}

pub const OWN: &str = "Xirius";
const BUILT_IN: &str = "内蔵";

const fn inst(
    name: &'static str,
    icon: &'static str,
    vendor: &'static str,
    format: &'static str,
    kind: &'static str,
) -> LibItem {
    LibItem {
        effect: false,
        name,
        icon,
        vendor,
        format,
        kind,
    }
}

const fn fx(
    name: &'static str,
    vendor: &'static str,
    format: &'static str,
    kind: &'static str,
) -> LibItem {
    LibItem {
        effect: true,
        name,
        icon: "effects",
        vendor,
        format,
        kind,
    }
}

pub const LIB: [LibItem; 7] = [
    inst("Sampler", "keys", OWN, BUILT_IN, "サンプラー"),
    inst("Drum Kit", "drum", OWN, BUILT_IN, "ドラム"),
    fx("EQ", OWN, BUILT_IN, "EQ"),
    fx("Compressor", OWN, BUILT_IN, "ダイナミクス"),
    fx("Limiter", OWN, BUILT_IN, "ダイナミクス"),
    fx("Reverb", OWN, BUILT_IN, "空間"),
    fx("Delay", OWN, BUILT_IN, "空間"),
];

/// The approved kind buttons; the track waveform differs from the rail's arrangement.
pub(crate) const TRACK_BROWSER_ICONS: [&str; 3] = ["keys", "effects", "audio"];

impl Browser {
    /// Devices and their presets share the existing library icon, including favourites.
    pub(crate) fn entry_icon(&self, entry: &xirius_core::track_browser::Entry) -> &'static str {
        use xirius_core::track_browser::Category;
        match entry.category {
            Category::MultiInstrument => "layers",
            Category::FxChain => "cable",
            Category::Track => "audio",
            Category::Instrument | Category::Fx => {
                let name = xirius_params::find(&entry.device)
                    .map_or(entry.device_name.as_str(), |def| def.name);
                self.items
                    .as_deref()
                    .unwrap_or(&LIB)
                    .iter()
                    .find(|item| {
                        item.name == name && item.effect == (entry.category == Category::Fx)
                    })
                    .map_or(
                        if entry.category == Category::Fx {
                            "effects"
                        } else {
                            "keys"
                        },
                        |item| item.icon,
                    )
            }
        }
    }
}

/// A scanned name as `&'static str`, like the built-in ones. Each distinct name
/// is kept once, so scanning again does not grow it.
pub(crate) fn intern(text: &str) -> &'static str {
    static NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    // design-lint: allow(ui-blocking-io) PRJ-030/031: memory-only snapshot/queue; producers release this mutex before I/O.
    let mut names = NAMES.get_or_init(Mutex::default).lock().unwrap();
    if let Some(&t) = names.get(text) {
        return t;
    }
    let t: &'static str = Box::leak(text.to_string().into_boxed_str());
    names.insert(t);
    t
}

/// The group of the kind view, from the VST3 sub-categories (`Fx|Dynamics`).
fn kind_of(category: &str, effect: bool) -> &'static str {
    const KINDS: [(&str, &str); 12] = [
        ("Drum", "ドラム"),
        ("Sampler", "サンプラー"),
        ("Synth", "シンセ"),
        ("Piano", "ピアノ"),
        ("EQ", "EQ"),
        ("Dynamics", "ダイナミクス"),
        ("Reverb", "空間"),
        ("Delay", "空間"),
        ("Spatial", "空間"),
        ("Distortion", "歪み"),
        ("Modulation", "モジュレーション"),
        ("Filter", "フィルター"),
    ];
    let parts: Vec<&str> = category.split('|').collect();
    KINDS
        .iter()
        .find(|(k, _)| parts.iter().any(|p| p.eq_ignore_ascii_case(k)))
        .map_or(
            if effect {
                "その他"
            } else {
                "インストゥルメント"
            },
            |(_, v)| v,
        )
}

/// One row per plugin the scan found.
fn scanned(catalog: &Catalog) -> Vec<LibItem> {
    catalog
        .entries
        .iter()
        .map(|e| {
            let effect = e.kind == PluginKind::Effect;
            LibItem {
                effect,
                name: intern(&e.name),
                icon: if effect { "effects" } else { "keys" },
                vendor: intern(&e.vendor),
                format: intern(&e.format.to_uppercase()),
                kind: kind_of(&e.category, effect),
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Kind,
    Vendor,
    Format,
    Name,
    Favourites,
}

impl View {
    pub const ALL: [View; 5] = [
        View::Kind,
        View::Vendor,
        View::Format,
        View::Name,
        View::Favourites,
    ];
    /// The orders of the song-files tab: by kind under headings, or by name.
    pub const POOL: [View; 2] = [View::Kind, View::Name];

    /// The views a tab offers.
    pub fn of(tab: RailTab) -> &'static [View] {
        match tab {
            RailTab::SongFiles => &View::POOL,
            RailTab::Files | RailTab::Inspector => &[],
            _ => &View::ALL,
        }
    }

    /// The name the commands give it (`view.browser.sort --order`).
    pub fn name(self) -> &'static str {
        match self {
            View::Kind => "kind",
            View::Vendor => "vendor",
            View::Format => "format",
            View::Name => "name",
            View::Favourites => "favourites",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            View::Kind => "種類別",
            View::Vendor => "ベンダー別",
            View::Format => "形式別",
            View::Name => "名前順",
            View::Favourites => "お気に入り",
        }
    }

    pub fn icon(self) -> Option<&'static str> {
        (self == View::Favourites).then_some("star")
    }

    /// Does this view put the items in named groups?
    pub(crate) fn grouped(self) -> bool {
        !matches!(self, View::Name | View::Favourites)
    }
}

fn group_name(item: &LibItem, view: View) -> &'static str {
    match view {
        View::Kind => item.kind,
        View::Vendor => item.vendor,
        View::Format => {
            if item.format == BUILT_IN {
                OWN
            } else {
                item.format
            }
        }
        View::Name | View::Favourites => "",
    }
}

// ------------------------------------------------------------------- the state

#[derive(Clone, Debug, PartialEq)]
pub struct Browser {
    pub track_library: Option<Vec<xirius_core::track_browser::Entry>>,
    /// Is the song the far PC's (UI-391)? Its plugins are the host's and this PC's files
    /// cannot go there.
    pub(crate) far: bool,
    pub track_kind: bool,
    /// Is the panel next to the rail shown?
    pub open: bool,
    pub tab: RailTab,
    pub instrument_view: View,
    pub effect_view: View,
    /// How the song-files tab orders its files: by kind under headings, or by name (BRW-004).
    pub pool_view: View,
    pub search: Field,
    /// Is the search box taking key presses?
    pub typing: bool,
    pub favourites: BTreeSet<String>,
    /// Items left out of the list; a search still finds them (CTX-048).
    pub hidden: BTreeSet<String>,
    /// The list shows the hidden items too (BRW-012).
    pub show_hidden: bool,
    /// An instrument being dragged out of the list (CTX-048).
    pub drag: Option<crate::browser_inst::LibDrag>,
    /// A file row being dragged out of the list (UI-046).
    pub file_drag: Option<crate::browser_pick::FileDrag>,
    /// The drop's plan a row's drag lit on an independent window (UI-353): only a row's
    /// light is put out by `unlight_window_drag` — files from the OS's file window lit
    /// theirs the same way and it is not a row's to take.
    pub lit_window: bool,
    /// Where the peaks of files outside the song go instead of the user's store (a script's).
    pub peak_store: Option<PathBuf>,
    closed_groups: HashSet<String>,
    /// The places the user added; the song's folder is the tab before them.
    pub places: Vec<xirius_session::places::Place>,
    /// The song's folder, once it is saved.
    pub song_dir: Option<PathBuf>,
    pub loc: usize,
    pub(crate) location_scroll: Option<f32>,
    /// The folder the file list shows, from the location's folder.
    pub path: Vec<String>,
    /// Open folders of the tree, by their paths.
    pub(crate) open_dirs: HashSet<String>,
    pub selected_item: Option<&'static str>,
    /// The row the press chose, by its key and its entry's id: the same device or preset on
    /// two places of the list is selected on that one only.
    pub(crate) selected_row: Option<(String, String)>,
    /// The favourite devices the user opened (they start folded), by their row's key.
    pub(crate) opened_groups: HashSet<String>,
    /// The preset files of the built-in devices, by the device's uid (BRW-017).
    pub presets: BTreeMap<&'static str, Vec<String>>,
    /// The built-in devices whose presets the list shows under them, by name.
    pub(crate) open_devices: HashSet<&'static str>,
    /// The preset row the keys are on: its device's uid and its name.
    pub selected_preset: Option<(&'static str, String)>,
    /// The selected row is brought into the list's view at the next look (「ブラウザーに表示」).
    pub(crate) reveal: bool,
    /// The row (an index into the layout's rows) the keys moved to: it shows a focus ring until
    /// the mouse or the field takes over again.
    pub(crate) key_row: Option<usize>,
    pub selected_file: Option<String>,
    pub playing: Option<String>,
    pub scroll: f32,
    /// The built-in items and what the scan found; `None` shows the built-in [`LIB`].
    items: Option<Vec<LibItem>>,
    pub(crate) device_ids: BTreeMap<String, String>,
    /// A plugin scan is running: the list says so on top.
    pub scanning: bool,
    /// The scan was asked to stop and is ending.
    pub scan_stopping: bool,
    /// How many bundles the running scan has opened, of how many (0 of 0 until it knows).
    pub scan_done: u64,
    pub scan_total: u64,
    /// The bundles the last scan could not use, for the group at the end of the list.
    pub bad: Vec<BadPlugin>,
    /// The bundle being tried again, while its scan runs.
    pub retrying: Option<PathBuf>,
    /// The item of the list whose plugin is being loaded; it shows the spinner.
    pub loading: Option<crate::loading::Loading>,
    /// How far round (0..1) the spinner is.
    pub spin: f32,
    /// Where what the browser keeps is written; `None` keeps it only here.
    pub(crate) prefs_file: Option<PathBuf>,
    pub(crate) prefs_io: crate::ui_io::UiIo<crate::browser_prefs_io::PrefsIo>,
    /// The file could not be read or written.
    pub prefs_error: Option<String>,
    pub(crate) prefs_notice: Option<String>,
    /// The files of the song's pool, as the pool tab (「プール」) lists them (BRW-004).
    pub pool: Vec<xirius_session::file_ops::Entry>,
    /// The song the pool was read for and when, so it is read again only when the song
    /// changed or a second went by.
    pub(crate) pool_read: Option<(usize, std::time::Instant)>,
    pub(crate) pool_worker: crate::ui_io::UiIo<crate::browser_pool::PoolRead>,
    /// The heading of the pool the keys stand on, instead of a file row.
    pub pool_heading: Option<String>,
    /// The clip the pool last followed, so pressing another selects its file's row.
    pub(crate) pool_clip: Option<(xirius_core::id::TrackId, xirius_core::id::ClipId)>,
}

impl Default for Browser {
    fn default() -> Self {
        Browser::new()
    }
}

/// What the browser reports a press as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserHit {
    Search,
    /// The ✖ at the search box's right end (only while it has text).
    SearchClear,
    /// The button that opens the view choice.
    ViewButton,
    /// Index into [`BrowserLayout::rows`].
    Group(usize),
    Item(usize),
    Fav(usize),
    /// The arrow before a built-in device that has presets: it shows or hides them (BRW-017).
    Disclose(usize),
    /// A preset under its built-in device.
    Preset(usize),
    Dir(usize),
    File(usize),
    /// The play / stop button of the audition row.
    Audition,
    Loc(usize),
    /// The cross on the selected place's tab: it takes the tab away.
    LocRemove(usize),
    /// The button that adds a place (it asks for a folder).
    LocAdd,
    /// Index into [`BrowserLayout::crumbs`].
    Crumb(usize),
    /// The button that stops the plugin scan, on its row (PLG-021).
    StopScan,
    /// The button that tries an unusable plugin again; index into [`BrowserLayout::rows`].
    Retry(usize),
    /// A file of the song's pool; index into [`BrowserLayout::rows`] (BRW-004).
    Pool(usize),
    /// The count of the clips at the right end of a pool row.
    PoolCount(usize),
    /// The 「…」 beside the search box of the pool.
    PoolMenu,
}

/// A row of the list, as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub enum BRow {
    Group {
        key: String,
        name: &'static str,
        count: usize,
        open: bool,
    },
    Item {
        item: LibItem,
        track_key: Option<String>,
        vendor_text: bool,
        fav: bool,
        selected: bool,
        /// A built-in device's presets: `None` when it has none, else whether they show.
        presets: Option<bool>,
    },
    /// A preset file under its built-in device (BRW-017).
    Preset {
        /// The device's uid.
        device: &'static str,
        track_key: Option<String>,
        name: String,
        effect: bool,
        fav: bool,
        selected: bool,
    },
    Dir {
        key: String,
        name: String,
        depth: usize,
        open: bool,
    },
    File {
        key: String,
        name: String,
        /// `0:24`, `8 小節`; empty until it is read.
        len: String,
        depth: usize,
        selected: bool,
    },
    /// Under the selected file: play / stop and the waveform.
    Audition {
        key: String,
        playing: bool,
        depth: usize,
    },
    Note(&'static str),
    /// The plugin scan is running: what it says, how far it is, and a button that stops it.
    Scanning,
    /// A plugin the scan could not use: its name, why, and the button that tries it again.
    Bad {
        path: PathBuf,
        name: String,
        why: &'static str,
        retrying: bool,
    },
    /// A file of the song's pool (BRW-004).
    Pool {
        /// Its path on the disk.
        key: String,
        /// As the song names it (`file.list`'s `file`).
        file: String,
        name: String,
        /// The clips that use it; `None` for a file only a frozen track uses.
        clips: Option<usize>,
        missing: bool,
        external: bool,
        selected: bool,
        /// Its icon: the kind's in the name order, or the alert when it is missing.
        icon: &'static str,
    },
}

/// A bundle the scan could not use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadPlugin {
    pub path: PathBuf,
    pub name: String,
    /// Why, in a few words.
    pub why: &'static str,
}

/// The key of the group of unusable plugins.
const BAD_GROUP: &str = "unusable";
/// What the group of unusable plugins is called.
pub const BAD_TITLE: &str = "使えないプラグイン";
/// The scanning row: the line with the count and the stop button, and the progress line under it.
const SCAN_H: f32 = Layout::BROWSER_ROW_H + 12.0;
const SCAN_BAR_H: f32 = 3.0;
/// An unusable plugin's row: the name over the reason.
const BAD_H: f32 = 40.0;

/// Does a search find an item by its own words?
fn item_hit(x: &LibItem, q: &str) -> bool {
    format!("{} {} {}", x.name, x.vendor, x.kind)
        .to_lowercase()
        .contains(q)
}

/// What the favourites keep a built-in device's preset as (BRW-017).
pub fn preset_key(device: &str, name: &str) -> String {
    format!("preset:{device}/{name}")
}

/// Why a bundle could not be used, in a few words.
pub(crate) fn failure_why(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::Timeout => "応答がありません",
        FailureKind::Crashed => "スキャン中に終了しました",
        FailureKind::Failed => "読み込めませんでした",
    }
}

fn bad_plugins(catalog: &Catalog) -> Vec<BadPlugin> {
    let mut bad: Vec<BadPlugin> = catalog
        .failures
        .iter()
        .map(|f| BadPlugin {
            path: f.path.clone(),
            name: f
                .path
                .file_stem()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            why: failure_why(f.kind),
        })
        .collect();
    bad.sort_by_key(|b| b.name.to_lowercase());
    bad
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub row: BRow,
    /// Top, from the top of the list (before scrolling).
    pub y: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserLayout {
    pub panel: Rect,
    pub search: Rect,
    pub view: Option<Rect>,
    /// The 「…」 of the pool, where the view button sits on the other tabs.
    pub more: Option<Rect>,
    pub tabs: Vec<Rect>,
    pub tab_clip: Option<Rect>,
    pub tab_offset: f32,
    pub tab_max_scroll: f32,
    /// The cross on the selected tab (not on the song's).
    pub remove: Option<Rect>,
    pub add: Option<Rect>,
    pub crumbs: Vec<(String, Rect)>,
    pub list: Rect,
    pub rows: Vec<Placed>,
    pub content_h: f32,
}

/// How wide a text of this size is, close enough for placing buttons.
pub fn text_width(s: &str, size: FontSize) -> f32 {
    let px = size.px();
    s.chars()
        .map(|c| if c.is_ascii() { px * 0.58 } else { px })
        .sum()
}

pub const AUDITION_H: f32 = 32.0;

impl Browser {
    pub fn is_track_browser(&self) -> bool {
        matches!(self.tab, RailTab::Instruments | RailTab::Effects)
    }

    pub fn track_rows(&self) -> Vec<xirius_core::track_browser::Row> {
        let entries: Vec<_> = self
            .track_library
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|e| self.show_hidden || !self.hidden.contains(e.device_name.as_str()))
            .cloned()
            .collect();
        xirius_core::track_browser::tree(
            &entries,
            if self.track_kind {
                "tracks"
            } else {
                self.tab.name()
            },
            &self.search.value,
            &self.closed_groups.iter().cloned().collect(),
            &self.opened_groups.iter().cloned().collect(),
            &self.favourites,
        )
    }

    pub fn track_row(&self, index: usize) -> Option<xirius_core::track_browser::Row> {
        let index = index.checked_sub(usize::from(self.scanning))?;
        self.track_rows().into_iter().nth(index)
    }

    pub fn new() -> Browser {
        Browser {
            track_library: None,
            far: false,
            track_kind: false,
            open: true,
            tab: RailTab::Instruments,
            instrument_view: View::Kind,
            effect_view: View::Kind,
            pool_view: View::Kind,
            search: Field::new(FieldId::Search, String::new()),
            typing: false,
            // design-lint: allow(ui-blocking-io) PRJ-031 review: first_run(None) constructs memory defaults without inspecting any home directory.
            favourites: xirius_session::places::Prefs::first_run(None).favourites,
            hidden: BTreeSet::new(),
            show_hidden: false,
            drag: None,
            file_drag: None,
            lit_window: false,
            peak_store: None,
            closed_groups: HashSet::new(),
            places: Vec::new(),
            song_dir: None,
            loc: 0,
            location_scroll: None,
            path: Vec::new(),
            open_dirs: HashSet::new(),
            selected_item: None,
            selected_row: None,
            opened_groups: HashSet::new(),
            presets: BTreeMap::new(),
            open_devices: HashSet::new(),
            selected_preset: None,
            reveal: false,
            key_row: None,
            selected_file: None,
            playing: None,
            scroll: 0.0,
            items: None,
            device_ids: xirius_session::places::device_names(&Catalog::default()),
            scanning: false,
            scan_stopping: false,
            scan_done: 0,
            scan_total: 0,
            bad: Vec::new(),
            retrying: None,
            loading: None,
            spin: 0.0,
            prefs_file: None,
            prefs_io: Default::default(),
            prefs_error: None,
            prefs_notice: None,
            pool: Vec::new(),
            pool_read: None,
            pool_worker: Default::default(),
            pool_heading: None,
            pool_clip: None,
        }
    }

    /// The list is the built-in items and these plugins from now on.
    pub fn set_plugins(&mut self, catalog: &Catalog) {
        self.device_ids = xirius_session::places::device_names(catalog);
        let mut items: Vec<LibItem> = LIB
            .iter()
            .filter(|x| x.format == BUILT_IN)
            .copied()
            .collect();
        items.extend(scanned(catalog));
        self.items = Some(items);
        self.bad = bad_plugins(catalog);
    }

    pub fn view(&self) -> View {
        match self.tab {
            RailTab::Effects => self.effect_view,
            RailTab::SongFiles => self.pool_view,
            _ => self.instrument_view,
        }
    }

    pub fn set_view(&mut self, view: View) {
        match self.tab {
            RailTab::Effects => self.effect_view = view,
            RailTab::SongFiles => self.pool_view = view,
            _ => self.instrument_view = view,
        }
        self.scroll = 0.0;
    }

    /// A press on a rail button: a second press on the open tab shuts the panel.
    pub fn press_rail(&mut self, tab: RailTab) {
        let tab = if tab == RailTab::Instruments && self.is_track_browser() {
            self.tab
        } else {
            tab
        };
        self.prefs_selection_changed();
        if self.tab != tab {
            self.pool_heading = None;
        }
        if self.open && self.tab == tab {
            self.open = false;
            self.typing = false;
        } else {
            // Switching between the open tabs keeps what was typed in the search; a
            // browser that was shut starts empty.
            if !self.open {
                self.search.clear();
            }
            self.open = true;
            self.tab = tab;
            self.typing = false;
            self.scroll = 0.0;
        }
    }

    pub(crate) fn query(&self) -> String {
        self.search.value.trim().to_lowercase()
    }

    /// The instruments or effects the list shows now.
    pub fn library(&self) -> Vec<LibItem> {
        let q = self.query();
        let effects = self.tab == RailTab::Effects;
        let mut items: Vec<LibItem> = self
            .items
            .as_deref()
            .unwrap_or(&LIB)
            .iter()
            .filter(|x| x.effect == effects)
            .filter(|x| !q.is_empty() || self.show_hidden || !self.hidden.contains(x.name))
            .filter(|x| q.is_empty() || item_hit(x, &q) || !self.preset_hits(x, &q).is_empty())
            .copied()
            .collect();
        if self.view() == View::Favourites {
            items.retain(|x| self.is_favourite(x.name) || self.has_favourite_preset(x));
        }
        items.sort_by_key(|x| x.name);
        items
    }

    /// The built-in device an item is, and its preset files (BRW-017).
    pub(crate) fn presets_of(&self, item: &LibItem) -> Option<(&'static str, &[String])> {
        if item.format != BUILT_IN {
            return None;
        }
        let def = xirius_params::find(item.name)?;
        Some((
            def.uid,
            self.presets.get(def.uid).map_or(&[][..], Vec::as_slice),
        ))
    }

    /// The presets of an item a search finds by their names (the rule of the list menus).
    fn preset_hits(&self, item: &LibItem, q: &str) -> Vec<String> {
        self.presets_of(item).map_or_else(Vec::new, |(_, all)| {
            all.iter()
                .filter(|n| n.to_lowercase().contains(q))
                .cloned()
                .collect()
        })
    }

    fn has_favourite_preset(&self, item: &LibItem) -> bool {
        self.presets_of(item)
            .is_some_and(|(uid, all)| all.iter().any(|n| self.is_favourite(&preset_key(uid, n))))
    }

    /// The presets an item has under it, and whether they show: the user opened it, or a
    /// search finds some of them (then only those).
    fn shown_presets(&self, item: &LibItem, q: &str) -> Option<(&'static str, Vec<String>, bool)> {
        let (uid, all) = self.presets_of(item)?;
        if all.is_empty() {
            return None;
        }
        let hits = if q.is_empty() {
            Vec::new()
        } else {
            self.preset_hits(item, q)
        };
        let open = self.open_devices.contains(item.name) || !hits.is_empty();
        let shown = if hits.is_empty() { all.to_vec() } else { hits };
        Some((uid, shown, open))
    }

    /// Shows or hides the presets under a built-in device.
    pub fn toggle_device(&mut self, name: &'static str) {
        if let Some(e) = self
            .track_library
            .as_ref()
            .and_then(|es| es.iter().find(|e| e.file.is_none() && e.name == name))
        {
            let key = format!("device/{}", e.device);
            self.toggle_group(&key);
            return;
        }
        if !self.open_devices.remove(name) {
            self.open_devices.insert(name);
        }
    }

    /// Opens the list on `tab` at the device `name`: its group and its presets open, the
    /// preset `preset` chosen (else the device's row), brought into view by the next frame
    /// (the device window's ブラウザーに表示).
    pub fn show_device(
        &mut self,
        tab: RailTab,
        name: &'static str,
        preset: Option<(&'static str, String)>,
    ) {
        self.prefs_selection_changed();
        if self.tab != tab {
            self.pool_heading = None;
        }
        self.open = true;
        self.tab = tab;
        self.track_kind = false;
        if self.track_library.is_some() {
            self.closed_groups.clear();
        }
        self.search.clear();
        self.typing = false;
        if self.view() == View::Favourites {
            self.set_view(View::Kind);
        }
        let view = self.view();
        let item = self
            .items
            .as_deref()
            .unwrap_or(&LIB)
            .iter()
            .find(|x| x.name == name)
            .copied();
        if let Some(item) = item.filter(|_| view.grouped()) {
            let key = format!("{:?}/{:?}/{}", self.tab, view, group_name(&item, view));
            self.closed_groups.remove(&key);
        }
        match preset {
            Some(p) => {
                self.open_devices.insert(name);
                self.selected_item = None;
                self.selected_preset = Some(p);
            }
            None => {
                self.selected_item = Some(name);
                self.selected_preset = None;
            }
        }
        self.selected_row = None;
        self.reveal = true;
    }

    /// Scrolls the chosen row into view (once, after [`Browser::show_device`]).
    pub(crate) fn reveal_selected(&mut self, l: &BrowserLayout) {
        self.reveal = false;
        let Some(p) = l.rows.iter().find(|p| {
            matches!(
                p.row,
                BRow::Item { selected: true, .. }
                    | BRow::Preset { selected: true, .. }
                    | BRow::File { selected: true, .. }
            )
        }) else {
            return;
        };
        if p.y < self.scroll {
            self.scroll = p.y;
        } else if p.y + p.h > self.scroll + l.list.h {
            self.scroll = p.y + p.h - l.list.h;
        }
        self.clamp_scroll(l);
    }

    // ------------------------------------------------------------------ rows

    /// The rows of the list, with no positions yet.
    pub fn rows(&self) -> Vec<BRow> {
        if self.is_track_browser() && self.track_library.is_some() {
            let mut rows: Vec<_> = self
                .track_rows()
                .into_iter()
                .map(|r| match r.entry {
                    Some(ref e) if e.file.is_none() => BRow::Item {
                        item: LibItem {
                            name: intern(&e.name),
                            effect: e.category.tab() == "effects",
                            icon: self.entry_icon(e),
                            vendor: intern(&e.vendor),
                            format: if xirius_params::find(&e.device).is_some() {
                                BUILT_IN
                            } else {
                                "plugin"
                            },
                            kind: e.category.label(),
                        },
                        vendor_text: true,
                        fav: r.favourite,
                        selected: self.selected_item == Some(e.name.as_str())
                            && self.is_selected_row(&r),
                        presets: r.branch.then_some(r.open),
                        track_key: Some(r.key),
                    },
                    Some(ref e) => BRow::Preset {
                        device: intern(&e.id),
                        name: e.name.clone(),
                        effect: e.category.tab() == "effects",
                        fav: r.favourite,
                        selected: self
                            .selected_preset
                            .as_ref()
                            .is_some_and(|(d, _)| *d == e.id)
                            && self.is_selected_row(&r),
                        track_key: Some(r.key),
                    },
                    None => BRow::Group {
                        key: r.key,
                        name: intern(&r.label),
                        count: 0,
                        open: r.open,
                    },
                })
                .collect();
            if rows.is_empty() {
                rows.push(BRow::Note(if self.query().is_empty() {
                    "まだありません"
                } else {
                    "見つかりません"
                }));
            }
            if self.scanning {
                rows.insert(0, BRow::Scanning);
            }
            rows.extend(self.bad_rows());
            return rows;
        }
        match self.tab {
            RailTab::Files => self.file_rows(),
            RailTab::SongFiles => self.pool_rows(),
            // The inspector is not a list (UI-312).
            RailTab::Inspector => Vec::new(),
            _ => {
                let mut rows = Vec::new();
                if self.scanning {
                    rows.push(BRow::Scanning);
                }
                rows.extend(self.library_rows());
                rows.extend(self.bad_rows());
                rows
            }
        }
    }

    /// The group of unusable plugins at the end of the list: none while a full scan runs (the
    /// list is being made again), while searching, or when the scan found nothing wrong.
    fn bad_rows(&self) -> Vec<BRow> {
        if self.bad.is_empty()
            || !self.query().is_empty()
            || (self.scanning && self.retrying.is_none())
        {
            return Vec::new();
        }
        let open = !self.closed_groups.contains(BAD_GROUP);
        let mut rows = vec![BRow::Group {
            key: BAD_GROUP.to_string(),
            name: BAD_TITLE,
            count: self.bad.len(),
            open,
        }];
        if open {
            rows.extend(self.bad.iter().map(|b| BRow::Bad {
                path: b.path.clone(),
                name: b.name.clone(),
                why: b.why,
                retrying: self.retrying.as_ref() == Some(&b.path),
            }));
        }
        rows
    }

    fn library_rows(&self) -> Vec<BRow> {
        let view = self.view();
        let items = self.library();
        let q = self.query();
        let item_rows = |item: LibItem| {
            let shown = self.shown_presets(&item, &q);
            let mut rows = vec![BRow::Item {
                item,
                track_key: None,
                vendor_text: view != View::Vendor,
                fav: self.is_favourite(item.name),
                selected: self.selected_item == Some(item.name),
                presets: shown.as_ref().map(|s| s.2),
            }];
            if let Some((uid, names, true)) = shown {
                rows.extend(names.into_iter().map(|name| {
                    BRow::Preset {
                        device: uid,
                        track_key: None,
                        fav: self.is_favourite(&preset_key(uid, &name)),
                        selected: self
                            .selected_preset
                            .as_ref()
                            .is_some_and(|(d, n)| *d == uid && *n == name),
                        effect: item.effect,
                        name,
                    }
                }));
            }
            rows
        };
        if items.is_empty() {
            return vec![BRow::Note(if q.is_empty() {
                "まだありません"
            } else {
                "見つかりません"
            })];
        }
        if !view.grouped() {
            return items.into_iter().flat_map(item_rows).collect();
        }
        let mut groups: BTreeMap<&'static str, Vec<LibItem>> = BTreeMap::new();
        for item in items {
            groups
                .entry(group_name(&item, view))
                .or_default()
                .push(item);
        }
        let mut rows = Vec::new();
        for (name, items) in groups {
            let key = format!("{:?}/{:?}/{name}", self.tab, view);
            // A search opens every group that has a hit.
            let open = !q.is_empty() || !self.closed_groups.contains(&key);
            rows.push(BRow::Group {
                key,
                name,
                count: items.len(),
                open,
            });
            if open {
                rows.extend(items.into_iter().flat_map(&item_rows));
            }
        }
        rows
    }

    /// Whether a row is the one a press chose, among the rows of the same entry.
    fn is_selected_row(&self, row: &xirius_core::track_browser::Row) -> bool {
        match (&self.selected_row, &row.entry) {
            (Some((key, id)), Some(e)) if *id == e.id => *key == row.key,
            _ => true,
        }
    }

    /// Folds or unfolds the row with this key. A favourite device starts folded and is kept
    /// open in its own set, so the same device in the list below does not follow it.
    fn toggle_row(&mut self, key: &str) {
        if key.starts_with("favourites/device/") {
            if !self.opened_groups.remove(key) {
                self.opened_groups.insert(key.to_string());
            }
        } else {
            self.toggle_group(key);
        }
    }

    /// Whether a group of the list is folded.
    pub(crate) fn is_folded(&self, key: &str) -> bool {
        self.closed_groups.contains(key)
    }

    /// Toggles a group of the grouped list.
    pub fn toggle_group(&mut self, key: &str) {
        if !self.closed_groups.remove(key) {
            self.closed_groups.insert(key.to_string());
        }
    }

    /// The groups the list has now (none in a flat view or on the file tab).
    pub fn groups(&self) -> Vec<String> {
        let view = self.view();
        if self.tab == RailTab::Files || !view.grouped() {
            return Vec::new();
        }
        let names: BTreeSet<&'static str> =
            self.library().iter().map(|x| group_name(x, view)).collect();
        names
            .into_iter()
            .map(|n| format!("{:?}/{:?}/{n}", self.tab, view))
            .collect()
    }

    /// Opens (`true`) or folds every group of the list.
    pub fn fold_groups(&mut self, open: bool) {
        if self.is_track_browser() && self.track_library.is_some() {
            if open {
                self.closed_groups.clear();
                let favourite_devices: Vec<_> = self
                    .track_rows()
                    .into_iter()
                    .filter(|r| r.branch && r.key.starts_with("favourites/device/"))
                    .map(|r| r.key)
                    .collect();
                self.opened_groups.extend(favourite_devices);
            } else {
                self.opened_groups.clear();
                self.closed_groups.extend(
                    self.track_rows()
                        .into_iter()
                        .filter(|r| r.branch)
                        .map(|r| r.key),
                );
            }
            return;
        }
        for key in self.groups() {
            if open {
                self.closed_groups.remove(&key);
            } else {
                self.closed_groups.insert(key);
            }
        }
    }

    // ---------------------------------------------------------------- layout

    pub fn layout(&self, panel: Rect) -> BrowserLayout {
        let pad = Space::X2.px();
        let files = self.tab == RailTab::Files;
        let pool = self.tab == RailTab::SongFiles;
        let button = Layout::ICON_BUTTON;
        let mut y = panel.y + pad;
        let corner = Rect::new(panel.right() - pad - button, y, button, button);
        // The song-files tab has its 「…」 in the corner and the order's button before it.
        let beside = Rect::new(corner.x - Space::X1.px() - button, y, button, button);
        let view =
            (!files && !self.is_track_browser()).then_some(if pool { beside } else { corner });
        let more = pool.then_some(corner);
        let buttons = if files || self.is_track_browser() {
            0.0
        } else if pool {
            2.0
        } else {
            1.0
        };
        let search_w = panel.w - pad * 2.0 - buttons * (button + Space::X1.px());
        let search = Rect::new(panel.x + pad, y, search_w.max(0.0), button);
        y += button + Space::X1.px();

        let mut tabs = Vec::new();
        let mut tab_clip = None;
        let mut tab_offset = 0.0;
        let mut tab_max_scroll = 0.0;
        let mut add = None;
        let mut remove = None;
        let mut crumbs = Vec::new();
        if self.is_track_browser() {
            let w = Layout::BROWSER_ROW_H;
            for i in 0..3 {
                tabs.push(Rect::new(
                    panel.x + pad + (w + Space::X2.px()) * i as f32,
                    y,
                    w,
                    Layout::BROWSER_ROW_H,
                ));
            }
            y += Layout::BROWSER_ROW_H + Space::X1.px();
        }
        if files {
            // Preserve readable prefixes; overflowing tabs scroll before the fixed plus.
            let locs = self.locations();
            let room = (panel.w - pad * 2.0 - 24.0).max(0.0);
            let close_room = if locs.get(self.loc).is_some_and(|l| !l.song) {
                TAB_CROSS + 4.0
            } else {
                0.0
            };
            let gap = Space::X1
                .px()
                .min((room - close_room).max(0.0) / locs.len() as f32);
            let fair = (room - close_room - gap * locs.len() as f32).max(0.0) / locs.len() as f32;
            let mut x = panel.x + pad;
            for (i, l) in locs.iter().enumerate() {
                let cross = if i == self.loc && !l.song {
                    TAB_CROSS
                } else {
                    0.0
                };
                let reserve = if cross > 0.0 { close_room } else { 0.0 };
                let w = (text_width(&l.name, FontSize::Caption) + pad + cross)
                    .min(fair.max(Layout::BROWSER_ROW_H * 2.0) + reserve);
                let r = Rect::new(x, y, w, Layout::BROWSER_ROW_H);
                if cross > 0.0 {
                    remove = Some(Rect::new(
                        r.right() - cross - 2.0,
                        y + (r.h - cross) / 2.0,
                        cross,
                        cross,
                    ));
                }
                tabs.push(r);
                x += w + gap;
            }
            let clip = Rect::new(panel.x + pad, y, room, Layout::BROWSER_ROW_H);
            tab_max_scroll = (x - clip.right()).max(0.0);
            let automatic = tabs
                .get(self.loc)
                .map_or(0.0, |r| (r.right() - clip.right()).max(0.0));
            tab_offset = self
                .location_scroll
                .unwrap_or(automatic)
                .clamp(0.0, tab_max_scroll);
            for r in &mut tabs {
                r.x -= tab_offset;
            }
            if let Some(r) = &mut remove {
                r.x -= tab_offset;
            }
            tab_clip = Some(clip);
            add = Some(Rect::new(
                x.min(clip.right()),
                y,
                24.0,
                Layout::BROWSER_ROW_H,
            ));
            y += Layout::BROWSER_ROW_H + Space::X1.px();
            if !self.path.is_empty() {
                let mut x = panel.x + pad;
                let names = std::iter::once(self.location().name).chain(self.path.clone());
                for (i, n) in names.enumerate() {
                    let w = text_width(&n, FontSize::Caption) + Space::X2.px();
                    if i > 0 {
                        x += Layout::ICON_SIZE - 4.0;
                    }
                    crumbs.push((n, Rect::new(x, y, w, 24.0)));
                    x += w;
                }
                y += 24.0 + Space::X1.px();
            }
        }
        let list = Rect::new(panel.x, y, panel.w, (panel.bottom() - y).max(0.0));

        let mut rows = Vec::new();
        let mut at = 0.0;
        for row in self.rows() {
            let h = match &row {
                BRow::Group { .. } if self.is_track_browser() && self.track_library.is_some() => {
                    Layout::BROWSER_ROW_H
                }
                BRow::Group { .. } => Layout::BROWSER_GROUP_H,
                BRow::Audition { .. } => AUDITION_H,
                BRow::Scanning => SCAN_H,
                BRow::Bad { .. } => BAD_H,
                _ => Layout::BROWSER_ROW_H,
            };
            rows.push(Placed { row, y: at, h });
            at += h;
        }
        BrowserLayout {
            panel,
            search,
            view,
            more,
            tabs,
            tab_clip,
            tab_offset,
            tab_max_scroll,
            remove,
            add,
            crumbs,
            list,
            rows,
            content_h: at,
        }
    }

    pub(crate) fn scroll_locations(&mut self, l: &BrowserLayout, delta: f32) {
        self.location_scroll = Some((l.tab_offset - delta).clamp(0.0, l.tab_max_scroll));
    }

    pub fn max_scroll(&self, l: &BrowserLayout) -> f32 {
        (l.content_h - l.list.h).max(0.0)
    }

    pub fn clamp_scroll(&mut self, l: &BrowserLayout) {
        self.scroll = self.scroll.clamp(0.0, self.max_scroll(l));
    }

    /// Where a row sits on screen.
    pub fn row_rect(&self, l: &BrowserLayout, p: &Placed) -> Rect {
        Rect::new(l.list.x, l.list.y + p.y - self.scroll, l.list.w, p.h)
    }

    // -------------------------------------------------------------- hit test

    pub fn hit(&self, l: &BrowserLayout, x: f32, y: f32) -> Option<BrowserHit> {
        if !l.panel.contains(x, y) {
            return None;
        }
        if l.search.contains(x, y) {
            if crate::search_box::clear_hit(l.search, Space::X2.px(), &self.search, x, y) {
                return Some(BrowserHit::SearchClear);
            }
            return Some(BrowserHit::Search);
        }
        if l.view.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowserHit::ViewButton);
        }
        if l.more.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowserHit::PoolMenu);
        }
        let in_tabs = l.tab_clip.is_none_or(|r| r.contains(x, y));
        if in_tabs && l.remove.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowserHit::LocRemove(self.loc));
        }
        if in_tabs && let Some(i) = l.tabs.iter().position(|r| r.contains(x, y)) {
            return Some(BrowserHit::Loc(i));
        }
        if l.add.is_some_and(|r| r.contains(x, y)) {
            return Some(BrowserHit::LocAdd);
        }
        if let Some(i) = l.crumbs.iter().position(|(_, r)| r.contains(x, y)) {
            return Some(BrowserHit::Crumb(i));
        }
        if !l.list.contains(x, y) {
            return None;
        }
        for (i, p) in l.rows.iter().enumerate() {
            let r = self.row_rect(l, p);
            if !r.contains(x, y) {
                continue;
            }
            return match &p.row {
                BRow::Group { .. } => Some(BrowserHit::Group(i)),
                BRow::Item { presets, .. } => {
                    if self.fav_rect(r).contains(x, y) {
                        Some(BrowserHit::Fav(i))
                    } else if presets.is_some() && {
                        let arrow = if self.is_track_browser() && self.track_library.is_some() {
                            let depth = self.track_row(i).map_or(0, |r| r.depth);
                            Rect::new(r.x + Space::X2.px() + depth as f32 * 10.0, r.y, 16.0, r.h)
                        } else {
                            self.disclose_rect(r)
                        };
                        arrow.contains(x, y)
                    } {
                        Some(BrowserHit::Disclose(i))
                    } else {
                        Some(BrowserHit::Item(i))
                    }
                }
                BRow::Preset { .. } => {
                    if self.fav_rect(r).contains(x, y) {
                        Some(BrowserHit::Fav(i))
                    } else {
                        Some(BrowserHit::Preset(i))
                    }
                }
                BRow::Dir { .. } => Some(BrowserHit::Dir(i)),
                BRow::File { .. } => Some(BrowserHit::File(i)),
                BRow::Audition { depth, .. } => {
                    let (play, _) = self.audition_parts(r, *depth);
                    play.contains(x, y).then_some(BrowserHit::Audition)
                }
                BRow::Note(_) => None,
                BRow::Scanning => self
                    .stop_rect(r)
                    .contains(x, y)
                    .then_some(BrowserHit::StopScan),
                BRow::Bad { retrying, .. } => {
                    (!retrying && self.retry_rect(r).contains(x, y)).then_some(BrowserHit::Retry(i))
                }
                BRow::Pool { .. } => Some(
                    if self
                        .pool_count_rect(r, &p.row)
                        .is_some_and(|c| c.contains(x, y))
                    {
                        BrowserHit::PoolCount(i)
                    } else {
                        BrowserHit::Pool(i)
                    },
                ),
            };
        }
        None
    }

    /// The stop button at the right end of the scanning row's top line; nothing once it is
    /// stopping.
    pub fn stop_rect(&self, row: Rect) -> Rect {
        if self.scan_stopping {
            return Rect::new(row.right(), row.y, 0.0, 0.0);
        }
        let w = text_width(SCAN_STOP, FontSize::Caption) + Space::X2.px() * 2.0;
        let h = Layout::BROWSER_ROW_H - Space::X1.px();
        Rect::new(
            row.right() - Space::X1.px() - w,
            row.y + (Layout::BROWSER_ROW_H - h) / 2.0,
            w,
            h,
        )
    }

    /// What the scanning row says.
    pub fn scanning_text(&self) -> &'static str {
        if self.scan_stopping {
            "中止しています…"
        } else if self.scan_total == 0 {
            "検索中"
        } else {
            "スキャン中"
        }
    }

    /// `12 / 48` once the scan knows how many bundles it has to open.
    pub fn scan_count(&self) -> Option<String> {
        (self.scan_total > 0 && !self.scan_stopping).then(|| {
            format!(
                "{} / {}",
                self.scan_done.min(self.scan_total),
                self.scan_total
            )
        })
    }

    /// The line of the scanning row that shows how far the scan is, under its text.
    pub fn scan_bar(&self, row: Rect) -> Rect {
        Rect::new(
            row.x + Space::X2.px(),
            row.bottom() - Space::X1.px() - SCAN_BAR_H,
            (row.w - Space::X2.px() * 2.0).max(0.0),
            SCAN_BAR_H,
        )
    }

    /// The button at the right end of an unusable plugin's row.
    pub fn retry_rect(&self, row: Rect) -> Rect {
        let s = 28.0;
        Rect::new(
            row.right() - Space::X2.px() - s,
            row.y + (row.h - s) / 2.0,
            s,
            s,
        )
    }

    /// The star at the right end of an item row.
    pub fn fav_rect(&self, row: Rect) -> Rect {
        let s = Layout::ICON_SIZE + Space::X1.px();
        Rect::new(
            row.right() - Space::X2.px() - s,
            row.y + (row.h - s) / 2.0,
            s,
            s,
        )
    }

    /// The arrow before a built-in device's icon that shows its presets (BRW-017).
    pub fn disclose_rect(&self, row: Rect) -> Rect {
        Rect::new(row.x + Space::X1.px(), row.y, 14.0 + Space::X2.px(), row.h)
    }

    /// The play button and the waveform of an audition row.
    pub fn audition_parts(&self, row: Rect, depth: usize) -> (Rect, Rect) {
        let x = row.x + Self::indent(depth) + Layout::ICON_SIZE + Space::X2.px();
        let play = Rect::new(x, row.y + 4.0, 24.0, row.h - 8.0);
        let wave = Rect::new(
            play.right() + Space::X2.px(),
            row.y + 6.0,
            (row.right() - Space::X2.px() - play.right() - Space::X2.px()).max(0.0),
            row.h - 12.0,
        );
        (play, wave)
    }

    pub fn indent(depth: usize) -> f32 {
        Space::X2.px() + depth as f32 * 14.0
    }

    /// The centre of a part, for aimed input.
    pub fn center_of(&self, l: &BrowserLayout, hit: BrowserHit) -> Option<(f32, f32)> {
        let mid = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let row = |i: usize| l.rows.get(i).map(|p| self.row_rect(l, p));
        let tab_mid = |r: Rect| {
            let Some(clip) = l.tab_clip else {
                return Some(mid(r));
            };
            let left = r.x.max(clip.x);
            let right = r.right().min(clip.right());
            (left < right).then_some(((left + right) / 2.0, r.y + r.h / 2.0))
        };
        let at = match hit {
            BrowserHit::Search => Some(mid(l.search)),
            BrowserHit::SearchClear => {
                Some(mid(crate::search_box::clear_rect(l.search, Space::X2.px())))
            }
            BrowserHit::ViewButton => l.view.map(mid),
            BrowserHit::PoolMenu => l.more.map(mid),
            BrowserHit::Pool(i) => row(i).map(|r| (r.x + r.w / 3.0, r.y + r.h / 2.0)),
            BrowserHit::PoolCount(i) => l
                .rows
                .get(i)
                .and_then(|p| self.pool_count_rect(self.row_rect(l, p), &p.row))
                .map(mid),
            BrowserHit::Loc(i) => l.tabs.get(i).copied().and_then(tab_mid),
            BrowserHit::LocRemove(i) => l.remove.filter(|_| i == self.loc).and_then(tab_mid),
            BrowserHit::LocAdd => l.add.map(mid),
            BrowserHit::Crumb(i) => l.crumbs.get(i).map(|(_, r)| mid(*r)),
            BrowserHit::Group(i) | BrowserHit::Dir(i) | BrowserHit::File(i) => row(i).map(mid),
            BrowserHit::Item(i) | BrowserHit::Preset(i) => {
                row(i).map(|r| (r.x + r.w / 3.0, r.y + r.h / 2.0))
            }
            BrowserHit::Disclose(i) => row(i).map(|r| {
                if self.is_track_browser() && self.track_library.is_some() {
                    let depth = self.track_row(i).map_or(0, |r| r.depth);
                    mid(Rect::new(
                        r.x + Space::X2.px() + depth as f32 * 10.0,
                        r.y,
                        16.0,
                        r.h,
                    ))
                } else {
                    mid(self.disclose_rect(r))
                }
            }),
            BrowserHit::Fav(i) => row(i).map(|r| mid(self.fav_rect(r))),
            BrowserHit::Audition => l.rows.iter().find_map(|p| match p.row {
                BRow::Audition { depth, .. } => {
                    Some(mid(self.audition_parts(self.row_rect(l, p), depth).0))
                }
                _ => None,
            }),
            BrowserHit::Retry(i) => row(i).map(|r| mid(self.retry_rect(r))),
            BrowserHit::StopScan => l
                .rows
                .iter()
                .find(|p| p.row == BRow::Scanning)
                .map(|p| self.stop_rect(self.row_rect(l, p)))
                .filter(|r| r.w > 0.0)
                .map(mid),
        }?;
        // On screen and not scrolled out of the list.
        let inside = l.list.contains(at.0, at.1)
            || matches!(
                hit,
                BrowserHit::Search
                    | BrowserHit::SearchClear
                    | BrowserHit::ViewButton
                    | BrowserHit::PoolMenu
                    | BrowserHit::Loc(_)
                    | BrowserHit::LocRemove(_)
                    | BrowserHit::LocAdd
                    | BrowserHit::Crumb(_)
            );
        inside.then_some(at)
    }

    // ----------------------------------------------------------------- press

    /// Applies a press. Returns what the screen has to do besides redrawing.
    pub fn press(&mut self, l: &BrowserLayout, hit: BrowserHit) -> BrowserEffect {
        self.typing = matches!(hit, BrowserHit::Search | BrowserHit::SearchClear);
        self.key_row = None;
        let row = |i: usize| l.rows.get(i).map(|p| p.row.clone());
        match hit {
            BrowserHit::Search => {}
            // Emptied, and the field keeps the keys.
            BrowserHit::SearchClear => {
                self.search.clear();
                self.scroll = 0.0;
            }
            BrowserHit::ViewButton => return BrowserEffect::ChooseView,
            BrowserHit::Group(i) => {
                if let Some(BRow::Group { key, .. }) = row(i) {
                    self.toggle_group(&key);
                }
            }
            BrowserHit::Item(i) => {
                if let Some(BRow::Item { item, .. }) = row(i) {
                    self.selected_item = Some(item.name);
                    self.selected_preset = None;
                    self.selected_row = self.track_row(i).and_then(|r| Some((r.key, r.entry?.id)));
                }
            }
            BrowserHit::Fav(i) => match row(i) {
                Some(BRow::Item { item, .. }) => self.toggle_favourite(item.name),
                Some(BRow::Preset { device, name, .. }) => {
                    self.toggle_favourite(&preset_key(device, &name))
                }
                _ => {}
            },
            BrowserHit::Disclose(i) => {
                if let Some(BRow::Item { item, .. }) = row(i) {
                    match self.track_row(i).filter(|_| self.track_library.is_some()) {
                        Some(r) => self.toggle_row(&r.key),
                        None => self.toggle_device(item.name),
                    }
                }
            }
            BrowserHit::Preset(i) => {
                if let Some(BRow::Preset { device, name, .. }) = row(i) {
                    self.selected_preset = Some((device, name));
                    self.selected_item = None;
                    self.selected_row = self.track_row(i).and_then(|r| Some((r.key, r.entry?.id)));
                }
            }
            BrowserHit::Dir(i) => {
                if let Some(BRow::Dir { key, .. }) = row(i) {
                    self.toggle_dir(&key);
                }
            }
            BrowserHit::File(i) => {
                if let Some(BRow::File { key, .. }) = row(i) {
                    self.select_file(&key);
                }
            }
            BrowserHit::Audition => self.toggle_audition(),
            BrowserHit::PoolMenu => return BrowserEffect::PoolMenu,
            BrowserHit::Pool(i) | BrowserHit::PoolCount(i) => {
                if let Some(BRow::Pool { key, missing, .. }) = row(i) {
                    self.select_pool(&key, missing);
                }
            }
            BrowserHit::Loc(i) if self.is_track_browser() => {
                self.track_kind = i == 2;
                self.tab = if i == 1 {
                    RailTab::Effects
                } else {
                    RailTab::Instruments
                };
                self.scroll = 0.0;
            }
            BrowserHit::Loc(i) => self.set_location(i),
            BrowserHit::LocRemove(i) => {
                if let Err(e) = self.remove_place(i) {
                    self.prefs_error = Some(e);
                }
            }
            BrowserHit::LocAdd => return BrowserEffect::AddPlace,
            BrowserHit::Crumb(i) => self.go_up_to(i),
            BrowserHit::StopScan => return BrowserEffect::StopScan,
            BrowserHit::Retry(i) => {
                if let Some(BRow::Bad { path, .. }) = row(i)
                    && let Some(at) = self.bad.iter().position(|b| b.path == path)
                {
                    return BrowserEffect::Retry(at);
                }
            }
        }
        BrowserEffect::None
    }

    /// A typed character or key in the search box. Returns true when it was used.
    pub fn typed(&mut self, key: &str, ch: Option<&str>) -> bool {
        if key == "escape" && self.open && self.is_track_browser() && !self.search.is_empty() {
            self.search.clear();
            self.scroll = 0.0;
            return true;
        }
        if !self.typing {
            return false;
        }
        self.key_row = None;
        match key {
            "escape" => {
                if !self.search.clear() {
                    self.typing = false;
                }
            }
            "enter" => self.typing = false,
            "left" | "right" | "home" | "end" | "backspace" | "delete" => {
                self.search.key(key, false, false);
            }
            _ => match ch {
                Some(c) if !c.is_empty() && !c.chars().any(char::is_control) => {
                    self.search.insert(c);
                }
                _ => return false,
            },
        }
        self.scroll = 0.0;
        true
    }
}

/// What a press asks of the screen besides a redraw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserEffect {
    None,
    /// Open the view choice under the view button.
    ChooseView,
    /// Stop the plugin scan.
    StopScan,
    /// Scan this unusable plugin (an index into [`Browser::bad`]) again.
    Retry(usize),
    /// Ask for a folder to add as a place.
    AddPlace,
    /// Open the menu of the pool's 「…」.
    PoolMenu,
}

/// The width of the cross on the selected place's tab.
pub const TAB_CROSS: f32 = 16.0;

/// The label of the scanning row's stop button.
const SCAN_STOP: &str = "中止";

// -------------------------------------------------------------------- painting

/// The rail and the panel, drawn into the rectangles the geometry settled.
pub fn paint(
    pen: &mut Pen,
    browser: &Browser,
    hover: Option<BrowserHit>,
    rail: Rect,
    panel: Rect,
    motion: xirius_design::Motion,
) {
    let c = pen.c;
    pen.round(rail, c.surface_2, Radius::M);
    for tab in RailTab::ALL {
        let r = rail_button(rail, tab);
        let active = browser.open
            && (browser.tab == tab || (tab == RailTab::Instruments && browser.is_track_browser()));
        if active {
            pen.round(r, c.sel, Radius::S);
        }
        let ink = if active { c.ink_strong } else { c.ink };
        pen.icon(tab.icon(), icon_box(r), ink);
        if tab == RailTab::SongFiles && browser.pool_missing() > 0 {
            // A file the song uses is not found: a dot in the warning colour on the corner.
            let ring = if active { c.sel } else { c.surface_2 };
            let dot = Rect::new(r.right() - 10.0, r.y + 3.0, 7.0, 7.0);
            pen.round(
                Rect::new(dot.x - 2.0, dot.y - 2.0, dot.w + 4.0, dot.h + 4.0),
                ring,
                Radius::Pill,
            );
            pen.round(dot, c.ink_alert, Radius::Pill);
        }
    }
    pen.icon("gear", icon_box(rail_io_button(rail)), c.ink);
    if !browser.open || panel.w <= 0.0 {
        return;
    }
    // The inspector draws the panel itself (UI-312).
    if browser.tab == RailTab::Inspector {
        return;
    }
    pen.round(panel, c.surface_2, Radius::M);
    let l = browser.layout(panel);
    pen.mask(panel, |pen| paint_panel(pen, browser, hover, &l, motion));
}

fn icon_box(r: Rect) -> Rect {
    Rect::new(
        r.x + (r.w - Layout::ICON_SIZE) / 2.0,
        r.y + (r.h - Layout::ICON_SIZE) / 2.0,
        Layout::ICON_SIZE,
        Layout::ICON_SIZE,
    )
}

/// Where the search box's text goes: after the magnifier, short of the ✖'s place.
pub fn search_text_rect(search: Rect) -> Rect {
    crate::search_box::text_rect(search, Space::X2.px())
}

fn paint_panel(
    pen: &mut Pen,
    browser: &Browser,
    hover: Option<BrowserHit>,
    l: &BrowserLayout,
    motion: xirius_design::Motion,
) {
    let c = pen.c;
    // The shared search field: well, ring, magnifier, text and the ✖.
    crate::search_box::paint(
        pen,
        l.search,
        &browser.search,
        &crate::search_box::Spec::new(browser.typing),
    );
    if let Some(v) = l.view {
        if hover == Some(BrowserHit::ViewButton) {
            pen.round(v, c.hover, Radius::S);
        }
        pen.icon("view", icon_box(v), c.ink_strong);
    }
    if let Some(m) = l.more {
        if hover == Some(BrowserHit::PoolMenu) {
            pen.round(m, c.hover, Radius::S);
        }
        pen.icon("more", icon_box(m), c.ink_strong);
    }

    if browser.is_track_browser() {
        let selected = if browser.track_kind {
            2
        } else if browser.tab == RailTab::Effects {
            1
        } else {
            0
        };
        for (i, r) in l.tabs.iter().enumerate() {
            if i == selected {
                pen.round(*r, c.sel, Radius::S);
            }
            pen.icon(TRACK_BROWSER_ICONS[i], icon_box(*r), c.ink_strong);
        }
    }
    if browser.tab == RailTab::Files {
        let locs = browser.locations();
        pen.mask(l.tab_clip.expect("file tabs"), |pen| {
            for (i, r) in l.tabs.iter().enumerate() {
                let on = browser.loc == i;
                let hot = hover == Some(BrowserHit::Loc(i));
                if on {
                    pen.round(*r, c.sel, Radius::S);
                } else if hot {
                    pen.round(*r, c.hover, Radius::S);
                }
                let text_r = match l.remove.filter(|_| on) {
                    Some(x) => Rect::new(r.x, r.y, x.x - r.x, r.h),
                    None => *r,
                };
                let text_r = Rect::new(
                    text_r.x + Space::X1.px(),
                    text_r.y,
                    (text_r.w - Space::X1.px() * 2.0).max(0.0),
                    text_r.h,
                );
                pen.mask(text_r, |pen| {
                    let label = pen.fit(&locs[i].name, FontSize::Caption, Weight::Medium, text_r.w);
                    pen.text(
                        &label,
                        FontSize::Caption,
                        Weight::Medium,
                        if on || hot {
                            pen.c.ink_strong
                        } else {
                            pen.c.ink
                        },
                        text_r,
                        Align::Left,
                    );
                });
            }
            if let Some(x) = l.remove {
                let hot = hover == Some(BrowserHit::LocRemove(browser.loc));
                if hot {
                    pen.round(x, c.hover, Radius::Xs);
                }
                pen.icon(
                    "close",
                    Rect::new(x.x + 2.0, x.y + 2.0, x.w - 4.0, x.h - 4.0),
                    if hot { c.ink_strong } else { c.ink },
                );
            }
        });
        if let Some(a) = l.add {
            if hover == Some(BrowserHit::LocAdd) {
                pen.round(a, c.hover, Radius::S);
            }
            pen.icon("plus", icon_box(a), c.ink_strong);
        }
        for (i, (name, r)) in l.crumbs.iter().enumerate() {
            if i > 0 {
                let chev = Rect::new(r.x - Layout::ICON_SIZE + 2.0, r.y + 4.0, 16.0, 16.0);
                pen.icon("chevron-right", chev, c.ink_on_toggle);
            }
            let last = i + 1 == l.crumbs.len();
            let hot = hover == Some(BrowserHit::Crumb(i));
            pen.text(
                name,
                FontSize::Caption,
                Weight::Medium,
                if last || hot { c.ink_strong } else { c.ink },
                *r,
                Align::Center,
            );
        }
    }

    let on_screen = |p: &&Placed| {
        let r = browser.row_rect(l, p);
        r.bottom() >= l.list.y && r.y <= l.list.bottom()
    };
    // The lengths of the file rows on screen are read even in a slow place (BRW-022).
    crate::browser_files::seen(
        l.rows
            .iter()
            .filter(on_screen)
            .filter_map(|p| match &p.row {
                BRow::File { key, .. } => Some(Path::new(key.as_str())),
                _ => None,
            }),
    );
    let indexed = if browser.is_track_browser() {
        browser.track_rows()
    } else {
        Vec::new()
    };
    pen.mask(l.list, |pen| {
        // One 60px selection face, including when its file row is scrolled out.
        for i in 0..l.rows.len() {
            if let Some(face) = preview_face(browser, l, i) {
                pen.round(face, c.sel, Radius::S);
            }
        }
        for (i, p) in l.rows.iter().enumerate().filter(|(_, p)| on_screen(p)) {
            let r = browser.row_rect(l, p);
            paint_row(
                pen,
                browser,
                hover,
                i,
                p,
                r,
                preview_face(browser, l, i).is_some(),
                motion,
                i.checked_sub(usize::from(browser.scanning))
                    .and_then(|i| indexed.get(i)),
            );
            if browser.key_row == Some(i) {
                pen.outline(r, c.ring, Radius::S, crate::search_box::RING);
            }
        }
    });
}

/// Reserve the complete duration before fitting the file name.
fn file_text_parts(r: Rect, depth: usize, len_w: f32) -> (Rect, Rect) {
    let length = Rect::new(r.right() - len_w - Space::X2.px(), r.y, len_w, r.h);
    let x = r.x + Browser::indent(depth) + 18.0 + 14.0 + Space::X2.px();
    let name = Rect::new(x, r.y, (length.x - x).max(0.0), r.h);
    (name, length)
}

/// Only the outside corners of the file and its preview are rounded.
fn preview_face(browser: &Browser, l: &BrowserLayout, i: usize) -> Option<Rect> {
    let file = l.rows.get(i)?;
    let BRow::File {
        key,
        selected: true,
        ..
    } = &file.row
    else {
        return None;
    };
    let preview = l.rows.get(i + 1)?;
    if !matches!(&preview.row, BRow::Audition { key: k, .. } if k == key) {
        return None;
    }
    let r = browser.row_rect(l, file);
    let end = browser.row_rect(l, preview);
    Some(Rect::new(
        r.x + Space::X1.px(),
        r.y,
        r.w - Space::X1.px() * 2.0,
        end.bottom() - r.y,
    ))
}

/// The favourite's star at the right end of a row.
fn paint_star(pen: &mut Pen, star: Rect, fav: bool, hot: bool) {
    let c = pen.c;
    pen.icon(
        if fav { "star-fill" } else { "star" },
        icon_box(star),
        if fav || hot { c.ink_strong } else { c.ink },
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    pen: &mut Pen,
    browser: &Browser,
    hover: Option<BrowserHit>,
    i: usize,
    p: &Placed,
    r: Rect,
    has_preview: bool,
    motion: xirius_design::Motion,
    indexed: Option<&xirius_core::track_browser::Row>,
) {
    if let Some(row) = indexed {
        let c = pen.c;
        let star = browser.fav_rect(r);
        let selected = row.entry.as_ref().is_some_and(|e| {
            (browser
                .selected_preset
                .as_ref()
                .is_some_and(|(id, _)| *id == e.id)
                || browser.selected_item == Some(e.name.as_str()))
                && browser.is_selected_row(row)
        });
        if selected {
            pen.round(r, c.sel, Radius::S);
        }
        let x = r.x + Space::X2.px() + row.depth as f32 * 10.0;
        if row.branch {
            pen.icon(
                if row.open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                Rect::new(x, r.y + 8.0, 12.0, 12.0),
                c.ink,
            );
        }
        let name_x = if let Some(e) = &row.entry {
            pen.icon(
                browser.entry_icon(e),
                Rect::new(x + 16.0, r.y + 8.0, 12.0, 12.0),
                c.ink,
            );
            x + 32.0
        } else {
            x + 16.0
        };
        let name_r = Rect::new(name_x, r.y, (star.x - name_x).max(0.0), r.h);
        let badge = row.entry.as_ref().is_some_and(|e| e.has_fx);
        let vendor = row
            .entry
            .as_ref()
            .filter(|e| e.file.is_none())
            .map(|e| e.vendor.as_str())
            .unwrap_or_default();
        let meta = if badge { "+FX" } else { vendor };
        let meta_w = if meta.is_empty() {
            0.0
        } else {
            text_width(meta, FontSize::Micro).min(64.0) + 8.0
        };
        pen.mask(
            Rect::new(name_r.x, name_r.y, (name_r.w - meta_w).max(0.0), name_r.h),
            |pen| {
                crate::search_box::paint_matched(
                    pen,
                    &row.label,
                    &browser.query(),
                    FontSize::Small,
                    Weight::Regular,
                    c.ink_strong,
                    name_r,
                );
            },
        );
        if !meta.is_empty() {
            if badge {
                pen.round(
                    Rect::new(star.x - meta_w, r.y + 5.0, meta_w, r.h - 10.0),
                    c.hover,
                    Radius::S,
                );
            }
            pen.mask(Rect::new(star.x - meta_w, r.y, meta_w, r.h), |pen| {
                pen.text(
                    meta,
                    FontSize::Micro,
                    Weight::Regular,
                    c.ink,
                    Rect::new(star.x - meta_w, r.y, meta_w, r.h),
                    Align::Right,
                );
            });
        }
        if row.entry.is_some() {
            paint_star(pen, star, row.favourite, hover == Some(BrowserHit::Fav(i)));
        }
        return;
    }
    let c = pen.c;
    let pad = Space::X2.px();
    let inner = Rect::new(r.x + Space::X1.px(), r.y, r.w - Space::X1.px() * 2.0, r.h);
    let row_hot = matches!(
        hover,
        Some(BrowserHit::Item(j) | BrowserHit::Group(j) | BrowserHit::Dir(j) | BrowserHit::File(j) | BrowserHit::Fav(j) | BrowserHit::Pool(j) | BrowserHit::PoolCount(j) | BrowserHit::Disclose(j) | BrowserHit::Preset(j))
            if j == i
    );
    let icon_at = |x: f32| Rect::new(x, r.y + (r.h - 14.0) / 2.0, 14.0, 14.0);
    match &p.row {
        BRow::Pool { .. } => crate::browser_pool::paint_row(pen, browser, &p.row, r, row_hot),
        BRow::Group {
            key,
            name,
            count,
            open,
        } => {
            if browser.pool_heading.as_deref() == Some(key.as_str()) {
                // The keys stand on this heading of the pool.
                pen.round(inner, c.sel, Radius::S);
            }
            let chev = if *open {
                "chevron-down"
            } else {
                "chevron-right"
            };
            pen.icon(chev, icon_at(r.x + pad), c.ink);
            let w = pen.text(
                name,
                FontSize::Caption,
                Weight::Semibold,
                if row_hot { c.ink_strong } else { c.ink },
                Rect::new(r.x + pad + 14.0 + Space::X2.px(), r.y, r.w, r.h),
                Align::Left,
            );
            // The count in a small chip after the name.
            if browser.is_track_browser() && browser.track_library.is_some() {
                return;
            }
            let chip = Rect::new(
                r.x + pad + 14.0 + Space::X2.px() + w + Space::X2.px(),
                r.y + (r.h - 16.0) / 2.0,
                18.0,
                16.0,
            );
            let on_sel = browser.pool_heading.as_deref() == Some(key.as_str());
            pen.round(
                chip,
                if on_sel { c.surface_1 } else { c.surface_3 },
                Radius::Clip,
            );
            pen.digits(
                &count.to_string(),
                FontSize::Micro,
                Weight::Semibold,
                c.ink_strong,
                chip,
                Align::Center,
            );
        }
        BRow::Item {
            item,
            vendor_text,
            fav,
            selected,
            presets,
            ..
        } => {
            if *selected {
                pen.round(inner, c.sel, Radius::S);
            } else if row_hot {
                pen.round(inner, c.hover, Radius::S);
            }
            if let Some(open) = presets {
                let d = browser.disclose_rect(r);
                let s = 12.0;
                pen.icon(
                    if *open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    Rect::new(d.x + (d.w - s) / 2.0, r.y + (r.h - s) / 2.0, s, s),
                    if hover == Some(BrowserHit::Disclose(i)) {
                        c.ink_strong
                    } else {
                        c.ink
                    },
                );
            }
            let x = r.x + pad + 14.0 + Space::X2.px();
            pen.icon(item.icon, icon_at(x), c.ink_strong);
            let name_x = x + 14.0 + Space::X2.px();
            let star = browser.fav_rect(r);
            let name_r = Rect::new(name_x, r.y, star.x - name_x, r.h);
            pen.mask(name_r, |pen| {
                let w = crate::search_box::paint_matched(
                    pen,
                    item.name,
                    &browser.query(),
                    FontSize::Small,
                    Weight::Medium,
                    pen.c.ink_strong,
                    name_r,
                );
                if *vendor_text {
                    pen.text(
                        item.vendor,
                        FontSize::Caption,
                        Weight::Regular,
                        pen.c.ink,
                        Rect::new(name_x + w + Space::X2.px(), r.y, name_r.w, r.h),
                        Align::Left,
                    );
                }
            });
            if browser
                .loading
                .as_ref()
                .is_some_and(|l| l.name == item.name)
            {
                // The plugin is being loaded: the spinner takes the star's place.
                pen.icon_turned("spinner", icon_box(star), c.ink_strong, browser.spin);
            } else {
                paint_star(pen, star, *fav, hover == Some(BrowserHit::Fav(i)));
            }
        }
        BRow::Preset {
            name,
            fav,
            selected,
            ..
        } => {
            if *selected {
                pen.round(inner, c.sel, Radius::S);
            } else if row_hot {
                pen.round(inner, c.hover, Radius::S);
            }
            // Under its device's name, with no icon of its own.
            let name_x = r.x + pad + (14.0 + Space::X2.px()) * 2.0;
            let star = browser.fav_rect(r);
            let name_r = Rect::new(name_x, r.y, star.x - name_x, r.h);
            pen.mask(name_r, |pen| {
                pen.text(
                    name,
                    FontSize::Small,
                    Weight::Regular,
                    pen.c.ink_strong,
                    name_r,
                    Align::Left,
                );
            });
            paint_star(pen, star, *fav, hover == Some(BrowserHit::Fav(i)));
        }
        BRow::Dir {
            name, depth, open, ..
        } => {
            if row_hot {
                pen.round(inner, c.hover, Radius::S);
            }
            let x = r.x + Browser::indent(*depth);
            pen.icon(
                if *open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                icon_at(x),
                c.ink,
            );
            pen.icon("folder", icon_at(x + 14.0 + Space::X1.px()), c.ink_strong);
            pen.text(
                name,
                FontSize::Small,
                Weight::Medium,
                c.ink_strong,
                Rect::new(x + 28.0 + Space::X2.px(), r.y, r.w, r.h),
                Align::Left,
            );
        }
        BRow::File {
            name,
            len,
            depth,
            selected,
            ..
        } => {
            if *selected && !has_preview {
                pen.round(inner, c.sel, Radius::S);
            } else if !*selected && row_hot {
                pen.round(inner, c.hover, Radius::S);
            }
            let x = r.x + Browser::indent(*depth) + 18.0;
            let midi = crate::browser_files::is_midi(std::path::Path::new(name));
            pen.icon(if midi { "keys" } else { "wave" }, icon_at(x), c.ink_strong);
            let len_w = text_width(len, FontSize::Caption) + pad;
            let (name_r, length_r) = file_text_parts(r, *depth, len_w);
            let shown = pen.fit(name, FontSize::Small, Weight::Regular, name_r.w);
            pen.mask(name_r, |pen| {
                pen.text(
                    &shown,
                    FontSize::Small,
                    Weight::Regular,
                    pen.c.ink_strong,
                    name_r,
                    Align::Left,
                );
            });
            pen.digits(
                len,
                FontSize::Caption,
                Weight::Regular,
                c.ink,
                length_r,
                Align::Right,
            );
        }
        BRow::Audition {
            playing,
            depth,
            key,
        } => {
            let (play, wave) = browser.audition_parts(r, *depth);
            let hot = hover == Some(BrowserHit::Audition);
            pen.round(play, if hot { c.fill_hover } else { c.fill }, Radius::Pill);
            crate::audition::paint_button(
                pen,
                key,
                *playing,
                Rect::new(play.x + 4.0, play.y + (play.h - 16.0) / 2.0, 16.0, 16.0),
                browser.spin,
            );
            crate::audition::paint_wave(pen, key, wave, *playing, motion);
        }
        BRow::Note(text) => {
            pen.text(
                text,
                FontSize::Small,
                Weight::Regular,
                c.ink,
                Rect::new(r.x + pad, r.y, r.w, r.h),
                Align::Left,
            );
        }
        BRow::Bad {
            name,
            why,
            retrying,
            ..
        } => {
            let retry = browser.retry_rect(r);
            let icon_r = Rect::new(r.x + pad, r.y + (r.h - 14.0) / 2.0, 14.0, 14.0);
            pen.icon("alert", icon_r, c.ink);
            let x = icon_r.right() + Space::X2.px();
            let text_r =
                |y: f32, h: f32| Rect::new(x, y, (retry.x - x - Space::X1.px()).max(0.0), h);
            pen.mask(text_r(r.y, r.h), |pen| {
                pen.text(
                    name,
                    FontSize::Small,
                    Weight::Medium,
                    pen.c.ink_strong,
                    text_r(r.y + 4.0, 16.0),
                    Align::Left,
                );
                pen.text(
                    why,
                    FontSize::Caption,
                    Weight::Regular,
                    pen.c.ink,
                    text_r(r.y + 20.0, 16.0),
                    Align::Left,
                );
            });
            let hot = hover == Some(BrowserHit::Retry(i));
            if hot && !*retrying {
                pen.round(retry, c.hover, Radius::S);
            }
            let glyph = Rect::new(
                retry.x + (retry.w - Layout::ICON_SIZE) / 2.0,
                retry.y + (retry.h - Layout::ICON_SIZE) / 2.0,
                Layout::ICON_SIZE,
                Layout::ICON_SIZE,
            );
            if *retrying {
                pen.icon_turned("spinner", glyph, c.ink_strong, browser.spin);
            } else {
                pen.icon("restore", glyph, if hot { c.ink_strong } else { c.ink });
            }
        }
        BRow::Scanning => {
            let stop = browser.stop_rect(r);
            let spin = Rect::new(
                r.x + pad,
                r.y + (Layout::BROWSER_ROW_H - 14.0) / 2.0,
                14.0,
                14.0,
            );
            pen.icon_turned("spinner", spin, c.ink_strong, browser.spin);
            let text_x = spin.right() + Space::X2.px();
            let w = pen.text(
                browser.scanning_text(),
                FontSize::Small,
                Weight::Regular,
                c.ink_strong,
                Rect::new(
                    text_x,
                    r.y,
                    (stop.x - text_x).max(0.0),
                    Layout::BROWSER_ROW_H,
                ),
                Align::Left,
            );
            if let Some(count) = browser.scan_count() {
                pen.digits(
                    &count,
                    FontSize::Caption,
                    Weight::Regular,
                    c.ink,
                    Rect::new(
                        text_x + w + Space::X2.px(),
                        r.y,
                        (stop.x - text_x - w - Space::X2.px()).max(0.0),
                        Layout::BROWSER_ROW_H,
                    ),
                    Align::Left,
                );
            }
            // How far it is: a thin line that fills with the bundles opened.
            let bar = browser.scan_bar(r);
            pen.round(bar, c.surface_3, Radius::Pill);
            if browser.scan_total > 0 {
                let done =
                    browser.scan_done.min(browser.scan_total) as f32 / browser.scan_total as f32;
                if done > 0.0 {
                    pen.round(
                        Rect::new(bar.x, bar.y, bar.w * done, bar.h),
                        c.fill,
                        Radius::Pill,
                    );
                }
            }
            if stop.w > 0.0 {
                let hot = hover == Some(BrowserHit::StopScan);
                pen.round(stop, if hot { c.hover } else { c.surface_3 }, Radius::S);
                pen.text(
                    SCAN_STOP,
                    FontSize::Caption,
                    Weight::Medium,
                    c.ink_strong,
                    stop,
                    Align::Center,
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "browser_test_library.rs"]
pub(crate) mod test_library;

#[cfg(test)]
mod tests {
    use super::test_library::example;
    use super::*;

    #[test]
    fn preview_is_one_face_with_no_internal_corners_at_all_widths_and_scrolls() {
        let mut b = Browser::new();
        for width in [220.0, 280.0] {
            for scroll in [0.0, 35.0] {
                b.scroll = scroll;
                for playing in [false, true] {
                    let mut l = b.layout(Rect::new(52.0, 6.0, width, 470.0));
                    l.rows = vec![
                        Placed {
                            row: BRow::File {
                                key: "sample.wav".into(),
                                name: "sample.wav".into(),
                                len: "0.4 秒".into(),
                                depth: 0,
                                selected: true,
                            },
                            y: 0.0,
                            h: 28.0,
                        },
                        Placed {
                            row: BRow::Audition {
                                key: "sample.wav".into(),
                                depth: 0,
                                playing,
                            },
                            y: 28.0,
                            h: 32.0,
                        },
                    ];
                    let file = b.row_rect(&l, &l.rows[0]);
                    let preview = b.row_rect(&l, &l.rows[1]);
                    let face = preview_face(&b, &l, 0).unwrap();
                    assert_eq!(file.bottom(), preview.y);
                    assert_eq!(face.y, file.y);
                    assert_eq!(face.bottom(), preview.bottom());
                    // Inset from the row by the same amount on both sides.
                    let (left, right) = (face.x - file.x, file.right() - face.right());
                    assert!(
                        left > 0.0 && (left - right).abs() < 0.01,
                        "{face:?} {file:?}"
                    );
                    // A single round rectangle has full width at this seam: both
                    // outside corner arcs end before it (radius 8, seam at 28).
                    assert!(preview.y - face.y > Radius::S.px());
                    assert!(face.bottom() - preview.y > Radius::S.px());
                    assert!(preview_face(&b, &l, 1).is_none());
                    l.rows[1].row = BRow::Note("other");
                    assert!(preview_face(&b, &l, 0).is_none());
                }
            }
        }
    }

    #[test]
    fn long_file_names_fit_with_ellipsis_and_leave_the_complete_duration() {
        let full = "長いファイル名_very_long_sample_name.wav";
        let len = "0.4 秒";
        for width in [220.0, 280.0] {
            for depth in [0, 2] {
                let r = Rect::new(52.0, 10.0, width, 28.0);
                let len_w = text_width(len, FontSize::Caption) + Space::X2.px();
                let (name, duration) = file_text_parts(r, depth, len_w);
                let measure = |s: &str| text_width(s, FontSize::Small);
                let shown = crate::draw::fit_text(full, name.w, measure);
                assert!(shown.ends_with('…'));
                assert!(measure(&shown) <= name.w);
                assert_eq!(duration.w, len_w);
                assert!(duration.w >= text_width(len, FontSize::Caption));
                assert!(duration.right() < r.right(), "{duration:?} {r:?}");
                assert!(name.right() <= duration.x);
                assert_eq!(crate::draw::fit_text("短い", name.w, measure), "短い");
            }
        }
    }

    fn panel() -> Rect {
        Rect::new(52.0, 6.0, Layout::BROWSER_W, 470.0)
    }

    fn layout(b: &Browser) -> BrowserLayout {
        b.layout(panel())
    }

    fn names(rows: &[BRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                BRow::Group { name, count, .. } => format!("[{name} {count}]"),
                BRow::Item { item, .. } => item.name.to_string(),
                BRow::Preset { name, .. } => format!("  {name}"),
                BRow::Dir { name, .. } => format!("{name}/"),
                BRow::File { name, .. } => name.clone(),
                BRow::Audition { .. } => "<audition>".to_string(),
                BRow::Note(n) => (*n).to_string(),
                BRow::Scanning => "<scanning>".to_string(),
                BRow::Bad { name, .. } => format!("!{name}"),
                BRow::Pool {
                    name,
                    clips,
                    missing,
                    external,
                    ..
                } => {
                    let mut s = name.clone();
                    if *missing {
                        s.push_str(" ?");
                    }
                    if *external {
                        s.push_str(" ext");
                    }
                    if let Some(n) = clips {
                        s.push_str(&format!(" {n}"));
                    }
                    s
                }
            })
            .collect()
    }

    fn a_bad_one(name: &str) -> BadPlugin {
        BadPlugin {
            path: PathBuf::from(format!("C:/VST3/{name}.vst3")),
            name: name.to_string(),
            why: "応答がありません",
        }
    }

    #[test]
    fn the_scanning_row_has_the_count_the_bar_and_the_stop_inside_it() {
        let mut b = example();
        b.press_rail(RailTab::Effects);
        b.scanning = true;
        assert_eq!(b.scanning_text(), "検索中");
        assert_eq!(b.scan_count(), None);
        (b.scan_done, b.scan_total) = (12, 48);
        assert_eq!(b.scanning_text(), "スキャン中");
        assert_eq!(b.scan_count().as_deref(), Some("12 / 48"));
        let l = layout(&b);
        let first = &l.rows[0];
        assert_eq!(first.row, BRow::Scanning);
        assert_eq!(first.h, SCAN_H);
        // The rows under it start where it ends.
        assert_eq!(l.rows[1].y, first.h);
        let row = Rect::new(l.list.x, l.list.y, l.list.w, first.h);
        let stop = b.stop_rect(row);
        let bar = b.scan_bar(row);
        assert!(stop.bottom() <= bar.y, "the stop is above the bar");
        assert!(bar.bottom() <= row.bottom());
        assert!(stop.right() <= row.right() && stop.x >= row.x);
        // Stopping: the button and the count are gone.
        b.scan_stopping = true;
        assert_eq!(b.scanning_text(), "中止しています…");
        assert_eq!(b.scan_count(), None);
        assert_eq!(b.stop_rect(row).w, 0.0);
    }

    #[test]
    fn unusable_plugins_form_a_group_at_the_end_that_a_scan_or_a_search_hides() {
        let mut b = example();
        b.press_rail(RailTab::Effects);
        let before = names(&b.rows());
        b.bad = vec![a_bad_one("Alpha"), a_bad_one("Beta")];
        let rows = names(&b.rows());
        assert_eq!(rows[..before.len()], before[..]);
        assert_eq!(
            rows[before.len()..],
            ["[使えないプラグイン 2]", "!Alpha", "!Beta"]
        );
        // The rows do not overlap and the last one ends the content.
        let l = layout(&b);
        for w in l.rows.windows(2) {
            assert!(w[0].y + w[0].h <= w[1].y + 0.001, "{w:?}");
        }
        let last = l.rows.last().unwrap();
        assert_eq!(
            last.row,
            BRow::Bad {
                path: PathBuf::from("C:/VST3/Beta.vst3"),
                name: "Beta".into(),
                why: "応答がありません",
                retrying: false,
            }
        );
        assert_eq!(last.h, BAD_H);
        let row = Rect::new(l.list.x, l.list.y, l.list.w, last.h);
        let retry = b.retry_rect(row);
        assert!(retry.x >= row.x && retry.right() <= row.right());
        assert!(retry.y >= row.y && retry.bottom() <= row.bottom());
        // Folded: only the header stays.
        b.closed_groups.insert(BAD_GROUP.to_string());
        assert_eq!(names(&b.rows())[before.len()..], ["[使えないプラグイン 2]"]);
        b.closed_groups.clear();
        // A full scan makes the list again: the group waits. Retrying one keeps it.
        b.scanning = true;
        assert!(b.rows().iter().all(|r| !matches!(r, BRow::Bad { .. })));
        b.retrying = Some(PathBuf::from("C:/VST3/Beta.vst3"));
        let rows = b.rows();
        assert!(
            rows.iter()
                .any(|r| matches!(r, BRow::Bad { retrying: true, .. }))
        );
        assert_eq!(
            rows.iter()
                .filter(|r| matches!(
                    r,
                    BRow::Bad {
                        retrying: false,
                        ..
                    }
                ))
                .count(),
            1
        );
        b.scanning = false;
        b.retrying = None;
        // A search leaves it out.
        b.search.set("a".to_string());
        assert!(b.rows().iter().all(|r| !matches!(
            r,
            BRow::Bad { .. }
                | BRow::Group {
                    name: BAD_TITLE,
                    ..
                }
        )));
    }

    #[test]
    fn instruments_are_grouped_by_kind_with_counts() {
        let b = example();
        assert_eq!(
            names(&b.rows()),
            [
                "[サンプラー 1]",
                "Sampler",
                "[シンセ 3]",
                "Dexed",
                "Surge XT",
                "Vital",
                "[ドラム 1]",
                "Drum Kit"
            ]
        );
    }

    #[test]
    fn the_effect_tab_lists_only_effects_and_keeps_its_own_view() {
        let mut b = example();
        b.press_rail(RailTab::Effects);
        b.set_view(View::Vendor);
        assert!(names(&b.rows()).contains(&"[Valhalla DSP 1]".to_string()));
        b.tab = RailTab::Instruments;
        assert_eq!(b.view(), View::Kind, "instruments keep their own view");
        assert!(!names(&b.rows()).contains(&"EQ".to_string()));
    }

    #[test]
    fn every_view_lists_every_item_once() {
        let mut b = example();
        for view in [View::Kind, View::Vendor, View::Format, View::Name] {
            b.set_view(view);
            let items = b
                .rows()
                .iter()
                .filter(|r| matches!(r, BRow::Item { .. }))
                .count();
            assert_eq!(items, 5, "{view:?}");
        }
    }

    #[test]
    fn the_name_and_favourite_views_are_flat() {
        let mut b = example();
        b.set_view(View::Name);
        assert_eq!(
            names(&b.rows()),
            ["Dexed", "Drum Kit", "Sampler", "Surge XT", "Vital"]
        );
        b.set_view(View::Favourites);
        assert_eq!(names(&b.rows()), ["Sampler", "Vital"]);
    }

    #[test]
    fn the_vendor_text_is_left_out_when_the_list_is_grouped_by_vendor() {
        let mut b = example();
        b.set_view(View::Vendor);
        assert!(b.rows().iter().all(|r| match r {
            BRow::Item { vendor_text, .. } => !vendor_text,
            _ => true,
        }));
        b.set_view(View::Kind);
        assert!(b.rows().iter().any(|r| matches!(
            r,
            BRow::Item {
                vendor_text: true,
                ..
            }
        )));
    }

    #[test]
    fn a_star_press_toggles_a_favourite_and_the_favourite_view_follows() {
        let mut b = example();
        let l = layout(&b);
        let i = l
            .rows
            .iter()
            .position(|p| matches!(&p.row, BRow::Item { item, .. } if item.name == "Dexed"))
            .unwrap();
        assert!(!b.favourites.contains("Dexed"));
        b.press(&l, BrowserHit::Fav(i));
        assert!(b.favourites.contains("Dexed"));
        b.set_view(View::Favourites);
        assert_eq!(names(&b.rows()), ["Dexed", "Sampler", "Vital"]);
        b.toggle_favourite("Dexed");
        assert!(!b.favourites.contains("Dexed"));
    }

    #[test]
    fn a_group_header_folds_its_items() {
        let mut b = example();
        let l = layout(&b);
        b.press(&l, BrowserHit::Group(2));
        assert!(!names(&b.rows()).contains(&"Dexed".to_string()));
        let l = layout(&b);
        b.press(&l, BrowserHit::Group(2));
        assert!(names(&b.rows()).contains(&"Dexed".to_string()));
    }

    #[test]
    fn typing_in_the_search_box_filters_and_opens_every_group() {
        let mut b = example();
        let l = layout(&b);
        b.press(&l, BrowserHit::Group(2));
        let l = layout(&b);
        assert_eq!(
            b.hit(&l, l.search.x + 4.0, l.search.y + 4.0),
            Some(BrowserHit::Search)
        );
        b.press(&l, BrowserHit::Search);
        assert!(b.typing);
        // The letters go through the IME's door (UI-338): the field's own text call.
        for ch in ["s", "u", "r"] {
            b.search.replace_text(None, ch);
        }
        assert_eq!(names(&b.rows()), ["[シンセ 1]", "Surge XT"]);
        assert!(b.typed("backspace", None));
        assert_eq!(b.search.value, "su");
        // Esc's two steps: `search_field_tests`' `each_esc_in_the_browser_search_takes_one_step`.
        b.typing = false;
        assert!(
            !b.typed("a", Some("a")),
            "no key goes to a box that is not focused"
        );
    }

    #[test]
    fn a_search_with_no_hit_says_so() {
        let mut b = example();
        b.search.set("zzz".to_string());
        assert_eq!(names(&b.rows()), ["見つかりません"]);
    }

    #[test]
    fn the_search_matches_vendor_and_kind_too() {
        let mut b = example();
        b.search.set("digital".to_string());
        assert_eq!(names(&b.rows()), ["[シンセ 1]", "Dexed"]);
        b.search.set("ドラム".to_string());
        assert_eq!(names(&b.rows()), ["[ドラム 1]", "Drum Kit"]);
    }

    #[test]
    fn the_second_press_on_the_open_tab_shuts_the_panel() {
        let mut b = example();
        b.press_rail(RailTab::Instruments);
        assert!(!b.open);
        b.press_rail(RailTab::Files);
        assert!(b.open && b.tab == RailTab::Files);
        b.press_rail(RailTab::Instruments);
        assert!(b.open && b.tab == RailTab::Instruments);
    }

    #[test]
    fn rows_are_hit_by_position_and_scrolling_moves_them() {
        let mut b = example();
        let l = layout(&b);
        let first = &l.rows[0];
        let r = b.row_rect(&l, first);
        assert_eq!(b.hit(&l, r.x + 20.0, r.y + 4.0), Some(BrowserHit::Group(0)));
        let mut small = l.clone();
        small.list.h = 60.0;
        assert!(b.max_scroll(&small) > 0.0);
        b.scroll = 10_000.0;
        b.clamp_scroll(&small);
        assert_eq!(b.scroll, b.max_scroll(&small));
    }

    #[test]
    fn track_browser_has_kind_buttons_and_song_files_keep_the_view_button() {
        let mut b = example();
        assert!(layout(&b).view.is_none());
        assert_eq!(layout(&b).tabs.len(), 3);
        b.press_rail(RailTab::Files);
        let l = layout(&b);
        assert!(l.view.is_none());
        assert!(l.add.is_some());
        // The song files have it before their 「…」, clear of the search.
        b.press_rail(RailTab::SongFiles);
        let l = layout(&b);
        let (v, m) = (l.view.unwrap(), l.more.unwrap());
        assert!(
            v.right() < m.x && l.search.right() < v.x,
            "{:?} {v:?} {m:?}",
            l.search
        );
    }

    #[test]
    fn every_part_fits_inside_the_panel() {
        let mut b = example();
        for tab in RailTab::ALL {
            b.press_rail(tab);
            b.open = true;
            b.tab = tab;
            let l = layout(&b);
            let p = l.panel;
            for r in [Some(l.search), l.view, l.more, l.add]
                .into_iter()
                .flatten()
            {
                assert!(r.x >= p.x && r.right() <= p.right() + 0.5, "{tab:?} {r:?}");
            }
            for r in &l.tabs {
                assert!(r.right() <= p.right(), "{tab:?} tab {r:?}");
            }
            assert!(l.list.y > l.search.bottom());
        }
    }

    #[test]
    fn long_location_tabs_keep_close_and_add_inside_narrow_panels() {
        let mut b = example();
        b.press_rail(RailTab::Files);
        let mut add_w = None;
        for count in [2, 8, 24] {
            b.places = (0..count)
                .map(|i| xirius_session::places::Place {
                    name: format!("{i}-Very long folder name 日本語の長いフォルダー名"),
                    path: PathBuf::from(format!("fixtures/folder-{i}")),
                })
                .collect();
            b.loc = count;
            for width in [180.0, 240.0, 360.0, 640.0] {
                let l = b.layout(Rect::new(40.0, 0.0, width, 700.0));
                let add = l.add.unwrap();
                let close = l.remove.unwrap();
                assert!(add.right() <= l.panel.right(), "{count} {width} {add:?}");
                assert!(close.right() <= add.x);
                assert_eq!(close.w, TAB_CROSS);
                assert!(add.w > 0.0);
                assert_eq!(
                    *add_w.get_or_insert(add.w),
                    add.w,
                    "the plus keeps its width: {count} {width}"
                );
                assert!(l.tabs[count].w - TAB_CROSS >= Layout::BROWSER_ROW_H * 2.0);
                assert!(l.tabs[count].x >= l.tab_clip.unwrap().x);
                assert_eq!(
                    b.hit(&l, add.x + add.w / 2.0, add.y + add.h / 2.0),
                    Some(BrowserHit::LocAdd)
                );
                assert_eq!(
                    b.hit(&l, close.x + close.w / 2.0, close.y + close.h / 2.0),
                    Some(BrowserHit::LocRemove(count))
                );
                assert!(l.tabs.windows(2).all(|r| r[0].right() <= r[1].x));
                b.scroll_locations(&l, f32::MAX);
                let first = b.layout(l.panel);
                assert_eq!(first.tab_offset, 0.0);
                if first.tabs[count].x >= first.tab_clip.unwrap().right() {
                    assert_eq!(b.center_of(&first, BrowserHit::Loc(count)), None);
                    assert_eq!(b.center_of(&first, BrowserHit::LocRemove(count)), None);
                }
                let r = first.tabs[0];
                assert_eq!(
                    b.hit(&first, r.x + r.w / 2.0, r.y + r.h / 2.0),
                    Some(BrowserHit::Loc(0))
                );
                b.location_scroll = None;
            }
        }
    }

    #[test]
    fn the_rail_buttons_do_not_overlap_the_io_button() {
        let rail = Rect::new(6.0, 6.0, Layout::RAIL_W, 470.0);
        let last = rail_button(rail, RailTab::Files);
        assert!(last.bottom() < rail_io_button(rail).y);
        assert!(rail_button(rail, RailTab::Instruments).right() <= rail.right());
    }
}
