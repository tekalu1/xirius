//! The menus of the track column (S06 a track, S07 several rows, S08 a folder, S09 the
//! room under the last row).
//!
//! A right press on a row first makes it the selection, unless it is one of the rows
//! already selected; the menu acts on the selection, so what the rows do is what the
//! highlight shows. With several rows, the rows that fit tracks and folders alike.

use serde_json::{Value, json};
use xirius_core::auto::AutoTarget;
use xirius_core::id::{FolderId, Node, TrackId};
use xirius_core::model::{Parent, Project, TrackKind};

use super::{Act, Item};
use crate::arrange::{lane_name, targets_of};
use crate::export::Group;
use crate::studio::{Geometry, Hit, Studio};
use crate::tree::RowKind;

/// The rows a menu acts on, as the ids the commands take.
struct Picked {
    /// Every row, tracks and folders (the commands that take either).
    nodes: Vec<String>,
    /// The tracks among them.
    tracks: Vec<TrackId>,
}

impl Picked {
    fn of(rows: &[RowKind]) -> Picked {
        let mut got = Picked {
            nodes: Vec::new(),
            tracks: Vec::new(),
        };
        for r in rows {
            match r {
                RowKind::Track(t) => {
                    got.nodes.push(t.to_string());
                    got.tracks.push(*t);
                }
                RowKind::Folder(f) => got.nodes.push(f.to_string()),
            }
        }
        got
    }

    fn track_ids(&self) -> Vec<String> {
        self.tracks.iter().map(ToString::to_string).collect()
    }
}

/// Where a new row goes to sit right under `node`: its folder (or `root`) and its place.
fn below(p: &Project, node: Node) -> (String, i64) {
    match p.find_node(node) {
        Some((Parent::Folder(f), i)) => (f.to_string(), i as i64 + 1),
        Some((Parent::Root, i)) => ("root".to_string(), i as i64 + 1),
        None => ("root".to_string(), -1),
    }
}

impl Studio {
    /// The right press on a row of the column.
    pub(super) fn row_context(&mut self, g: &Geometry, kind: RowKind, x: f32, y: f32) -> bool {
        let rows = if self.arrange.tracks.len() > 1 && self.arrange.tracks.contains(&kind) {
            self.arrange.tracks.clone()
        } else {
            vec![kind]
        };
        self.arrange.tracks = rows.clone();
        self.select_row(Some(kind));
        self.arrange.touched();
        let items = match (rows.as_slice(), kind) {
            // The fader of the head has the mixer fader's menu: the value, 0 dB, its lane
            // (UI-324).
            (_, RowKind::Track(_)) if matches!(self.hit(g, x, y), Hit::HeadFader(_)) => {
                let Hit::HeadFader(t) = self.hit(g, x, y) else {
                    return false;
                };
                self.fader_items(t)
            }
            ([_], RowKind::Track(t)) => self.track_items(t),
            ([_], RowKind::Folder(f)) => self.folder_items(f),
            _ => self.rows_items(&rows),
        };
        let target = if matches!(self.hit(g, x, y), Hit::HeadFader(_)) {
            "other-51"
        } else {
            match (rows.len(), kind) {
                (1, RowKind::Track(_)) => "track",
                (1, RowKind::Folder(_)) => "other-19",
                _ => "other-18",
            }
        };
        let heading = (target == "other-18").then(|| format!("{} 項目を選択中", rows.len()));
        self.open_context_with_heading(super::placement::classified(target, items), heading, x, y);
        true
    }

    /// The right press under the last row, in the column or in the lanes.
    pub(super) fn column_context(&mut self, g: &Geometry, x: f32, y: f32) -> bool {
        if !g.column.contains(x, y) && !g.lanes.contains(x, y) {
            return false;
        }
        if self.tree().row_at(y - g.column.y + self.scroll.1).is_some() {
            return false;
        }
        let add = self.add_rows(json!({}));
        let board = matches!(
            self.song.session().state.clipboard,
            Some(xirius_core::clipboard::Clipboard::Tracks { .. })
        );
        let mut paste = self
            .ctx_as("貼り付け", "edit.paste", json!({}))
            .enabled(board);
        paste.key = self.menu_key("edit.paste");
        let folders = vec![
            Item::act("すべて開く", "", Act::Folders(true)),
            Item::act("すべて畳む", "", Act::Folders(false)),
        ];
        let has_folders = !self.project().folders.is_empty();
        let items = vec![
            Item::sub("トラックを追加", add),
            paste,
            Item::sub("フォルダー", folders).enabled(has_folders),
        ];
        self.open_classified("other-20", items, x, y);
        true
    }

    /// The four kinds of row a menu can add, each with where it goes (`at`: `into` and
    /// `index`, none for the end of the column).
    pub(super) fn add_rows(&mut self, at: Value) -> Vec<Item> {
        let by =
            |label: &str, name: &'static str, me: &mut Studio| me.ctx_as(label, name, at.clone());
        let mut rows = vec![
            by("オーディオ", "track.add.audio", self),
            by("インストゥルメント", "track.add.instrument", self),
            by("フォルダー", "folder.add", self),
            by("バス", "track.add.bus", self),
        ];
        rows.extend(self.preset_add_rows(&at));
        rows
    }

    pub(super) fn label_of(&self, name: &str) -> String {
        self.song.registry().label(name).unwrap_or(name).to_string()
    }

    /// The row that asks for a name before it renames.
    pub(super) fn rename_item(&self, name: &'static str, id: String, current: &str) -> Item {
        Item::ask(
            &self.label_of(name),
            name,
            json!({ "id": id }),
            "name",
            current,
        )
    }

    /// Row "ステムを書き出す…", with the key the palette shows.
    pub(super) fn stems_item(&self, tracks: Vec<TrackId>) -> Item {
        let key = self.menu_key("export.stems");
        let enabled = !tracks.is_empty();
        Item::act("ステムを書き出す…", &key, Act::Stems(tracks)).enabled(enabled)
    }

    /// Row "ステムを書き出す" of a folder: the folder as one file, which the bus it is connected
    /// to makes possible, or the tracks inside one by one (CTX-018).
    fn folder_stems_item(&self, f: FolderId, inner: Vec<TrackId>) -> Item {
        let key = self.menu_key("export.stems");
        let bus = crate::export::folder_bus(&self.project(), f);
        let each = Item::act("中のトラックごと…", "", Act::Stems(inner)).enabled(true);
        let one =
            Item::act("このフォルダーを 1 本に…", "", Act::FolderStem(f)).enabled(bus.is_some());
        let mut row = Item::sub("ステムを書き出す", vec![one, each]);
        row.key = key;
        row
    }

    pub(super) fn duplicate_item(&mut self, ids: Vec<String>) -> Item {
        let rows = vec![
            self.ctx_as("中身ごと", "track.duplicate", json!({ "ids": ids })),
            self.ctx_as(
                "設定だけ",
                "track.duplicate",
                json!({ "ids": ids, "mode": "settings" }),
            ),
        ];
        Item::sub("複製", rows)
    }

    /// S06: one track.
    fn track_items(&mut self, t: TrackId) -> Vec<Item> {
        let p = self.project();
        let Some(track) = p.tracks.get(&t) else {
            return Vec::new();
        };
        let id = t.to_string();
        let ids = vec![id.clone()];
        let (into, index) = below(&p, Node::Track(t));
        let rename = self
            .rename_item("track.rename", id.clone(), &track.name)
            .labelled("名前を変更…");
        let color = Item::colors("既定", "track.color.set", json!({ "ids": ids }), true)
            .current(crate::draw::track_color(track));
        let duplicate = self.duplicate_item(ids.clone());
        let add = self.add_rows(json!({ "into": into, "index": index }));
        let lanes = self.channel_lane_rows(&p, t);
        let pack = self.ctx_cmd("folder.pack", json!({ "ids": ids }));
        let bounce = self.ctx_session(
            "新しいトラックにバウンス",
            "track.bounce",
            "clip.bounce --new-track",
            json!({ "ids": ids }),
            true,
            "",
        );
        let freeze = self.track_freeze_item(t);
        let delete = self
            .ctx_cmd("track.delete", json!({ "ids": ids }))
            .labelled("削除");
        let copy = self
            .ctx_as("コピー", "edit.copy", json!({"tracks": [id]}))
            .enabled(true);
        let mut tracks = vec![Item::sub("下にトラックを追加", add)];
        tracks.extend(
            self.preset_items(t)
                .into_iter()
                .filter(|i| !matches!(i.run, super::Run::Gap)),
        );
        tracks.push(pack);
        let export = Item::sub(
            "書き出し",
            vec![
                bounce,
                Item::act(
                    "ステム…",
                    &self.menu_key("export.stems"),
                    Act::Stems(vec![t]),
                ),
                Item::act(
                    "MIDI ファイル…",
                    &self.menu_key("export.midi"),
                    Act::MidiExport(vec![t], None),
                )
                .enabled(track.kind == TrackKind::Instrument),
            ],
        );
        vec![
            rename,
            duplicate,
            color,
            freeze,
            Self::channel_editor_item(t),
            copy,
            Item::sub("オートメーションを表示", lanes),
            Item::gap(),
            Item::sub("トラック", tracks),
            Item::sub("機器", self.device_menu_items(t)),
            export,
            Item::gap(),
            delete,
        ]
    }

    pub(super) fn channel_lane_rows(&self, p: &Project, t: TrackId) -> Vec<Item> {
        fn flatten(rows: Vec<Item>, out: &mut Vec<Item>) {
            for row in rows {
                if let super::Run::Sub(children) = row.run {
                    flatten(children, out);
                } else {
                    out.push(row);
                }
            }
        }
        let mut rows = Vec::new();
        flatten(self.lane_rows(p, t), &mut rows);
        if let Some(track) = p.tracks.get(&t) {
            for row in &mut rows {
                if let super::Run::Do(Act::Lane(_, target)) = &row.run
                    && let Ok(target @ AutoTarget::Param(..)) = target.parse()
                {
                    row.label = lane_name(p, track, &target);
                }
            }
        }
        rows
    }

    /// The lanes a track can show: its own, its sends, and the parameters of its plugins.
    pub(super) fn lane_rows(&self, p: &Project, t: TrackId) -> Vec<Item> {
        let Some(track) = p.tracks.get(&t) else {
            return Vec::new();
        };
        let shown = |target: &AutoTarget| {
            self.arrange.open.contains(&t)
                && track
                    .automation
                    .iter()
                    .any(|l| !l.hidden && l.target == *target)
        };
        let mut rows = Vec::new();
        let mut params: Vec<Item> = Vec::new();
        // the macro controls, the splitters' branches and the layers (AUT-018)
        let (mut controls, mut branches, mut layers) = (Vec::new(), Vec::new(), Vec::new());
        for target in targets_of(track) {
            let row = Item::act(
                &lane_name(p, track, &target),
                "",
                Act::Lane(t, target.to_string()),
            )
            .on(shown(&target));
            match &target {
                AutoTarget::Param(..) => params.push(row),
                AutoTarget::Control(c) => controls.push(row.labelled(&track.control_label(*c))),
                AutoTarget::Branch(n, _) => {
                    let row = row.labelled(&xirius_core::controls::target_name(track, &target));
                    let label = track.rack.as_ref().and_then(|r| r.node_label(*n));
                    if label.is_some_and(|(layer, _)| layer) {
                        layers.push(row);
                    } else {
                        branches.push(row);
                    }
                }
                _ => rows.push(row),
            }
        }
        let mut lists: Vec<Item> = [
            ("マクロコントロール", controls),
            ("スプリッター", branches),
            ("マルチインストゥルメント", layers),
        ]
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(name, list)| Item::sub(name, list))
        .collect();
        if !params.is_empty() {
            // One list per plugin, the plugin's name leaving the rows.
            let mut by_plugin: Vec<(String, Vec<Item>)> = Vec::new();
            for plugin in &track.inserts {
                let prefix = format!("{} · ", plugin.name);
                let mine: Vec<Item> = params
                    .iter()
                    .filter(|r| r.label.starts_with(&prefix))
                    .map(|r| r.clone().labelled(&r.label[prefix.len()..]))
                    .collect();
                if !mine.is_empty() {
                    by_plugin.push((plugin.name.clone(), mine));
                }
            }
            let subs = by_plugin
                .into_iter()
                .map(|(name, rows)| Item::sub(&name, rows))
                .collect();
            lists.push(Item::sub("パラメーターを選ぶ", subs));
        }
        if !lists.is_empty() {
            rows.push(Item::gap());
            rows.extend(lists);
        }
        rows
    }

    /// S07: several rows.
    fn rows_items(&mut self, rows: &[RowKind]) -> Vec<Item> {
        let picked = Picked::of(rows);
        let p = self.project();
        let tracks = picked.track_ids();
        let any_track = !tracks.is_empty();
        let bus = self
            .ctx_cmd("track.add.bus", json!({ "sources": tracks }))
            .labelled("新しいバスへまとめる");
        let mut out = vec![self.ctx_as(
            "マスター",
            "track.output.set",
            json!({ "ids": tracks, "to": "master" }),
        )];
        for b in p.tracks.values().filter(|t| t.kind == TrackKind::Bus) {
            out.push(self.ctx_as(
                &b.name,
                "track.output.set",
                json!({ "ids": tracks, "to": b.id.to_string() }),
            ));
        }
        let output = Item::sub("出力先を設定", out).enabled(any_track);
        let pack = self.ctx_cmd("folder.pack", json!({ "ids": picked.nodes }));
        let color = Item::colors(
            "既定",
            "track.color.set",
            json!({ "ids": picked.nodes }),
            true,
        );
        let duplicate = self.duplicate_item(tracks.clone()).enabled(any_track);
        let stems = self.stems_item(picked.tracks.clone());
        let delete = self
            .ctx_cmd("track.delete", json!({ "ids": tracks }))
            .labelled("削除")
            .enabled(any_track);
        vec![
            duplicate,
            color,
            bus,
            pack,
            output,
            Item::gap(),
            stems,
            Item::gap(),
            delete,
        ]
    }

    /// S08: one folder.
    fn folder_items(&mut self, f: FolderId) -> Vec<Item> {
        let p = self.project();
        let Some(folder) = p.folders.get(&f) else {
            return Vec::new();
        };
        let id = f.to_string();
        let inner = p.tracks_in(f);
        let rename = self
            .rename_item("folder.rename", id.clone(), &folder.name)
            .labelled("名前を変更…");
        let mut color = Item::colors("既定", "track.color.set", json!({ "ids": [id] }), true);
        if let Some(index) = folder.color.as_deref().and_then(crate::song::palette_color) {
            color = color.current(index.index());
        }
        let mut all = vec![id.clone()];
        all.extend(inner.iter().map(ToString::to_string));
        let all_color = Item::sub(
            "中のトラックにも塗る",
            Item::color_rows("既定", "track.color.set", json!({ "ids": all })),
        );
        let select =
            Item::act("中のトラックを選択", "", Act::SelectIn(f)).enabled(!inner.is_empty());
        let duplicate = self
            .ctx_cmd("folder.duplicate", json!({ "id": id }))
            .labelled("複製");
        let stems = self.folder_stems_item(f, inner);
        let unpack = self.ctx_cmd("folder.unpack", json!({ "id": id }));
        let delete = vec![
            self.ctx_as("フォルダーだけ", "folder.delete", json!({ "id": id })),
            self.ctx_as(
                "中のトラックごと",
                "folder.delete",
                json!({ "id": id, "with-tracks": true }),
            ),
        ];
        vec![
            rename,
            duplicate,
            color,
            all_color,
            select,
            unpack,
            stems,
            Item::gap(),
            Item::sub("削除", delete),
        ]
    }

    // ---------------------------------------------------------- what the rows do

    /// Shows a track's lane of `target`, making the lane when the track has none.
    pub(super) fn show_lane(&mut self, g: &Geometry, t: TrackId, target: &str) -> bool {
        let there = self.project().tracks.get(&t).is_some_and(|track| {
            track
                .automation
                .iter()
                .any(|l| !l.hidden && l.target.to_string() == target)
        });
        if !there
            && self
                // design-lint: allow(ui-blocking-io) PRJ-031 review: guarded UI dispatcher; Session I/O is deferred and macros await the actual owner before continuing.
                .arrange_run(
                    "auto.lane.add",
                    json!({ "track": t.to_string(), "target": target }),
                )
                .is_none()
        {
            return false;
        }
        self.arrange.open.insert(t);
        self.arrange.touched();
        self.rebuild(g);
        true
    }

    /// The tracks inside the folder become the selection.
    pub(super) fn select_in(&mut self, f: FolderId) -> bool {
        let p = self.project();
        let rows: Vec<_> = p.tracks_in(f).into_iter().map(RowKind::Track).collect();
        if rows.is_empty() {
            return false;
        }
        self.select_row(rows.first().copied());
        self.arrange.tracks = rows;
        self.arrange.touched();
        true
    }

    /// Opens the export panel with the folder's bus as one stem named after the folder.
    pub(super) fn open_folder_stem(&mut self, g: &Geometry, f: FolderId) -> bool {
        let Some(bus) = crate::export::folder_bus(&self.project(), f) else {
            return false;
        };
        self.open_stems(g, vec![bus]);
        self.export.folders = vec![f];
        true
    }

    /// Opens the export panel with these tracks as the stems.
    pub(super) fn open_stems(&mut self, g: &Geometry, tracks: Vec<TrackId>) -> bool {
        if tracks.is_empty() {
            return false;
        }
        self.export.set_stems(true);
        self.export.group = Group::Selected;
        self.export.picked = tracks;
        self.export.folders.clear();
        let anchor = self.export_anchor(g);
        self.open_export(anchor);
        true
    }
}
