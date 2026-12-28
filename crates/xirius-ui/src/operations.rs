//! UI-004: the same operation is not on the screen in two places. This is the inventory: every
//! thing the pointer can press (a `Hit`, a cell of a pop-over) is named by the operation it does,
//! and the test reads the whole screen (a scan of what is under the pointer, in each state of the
//! drawer and the browser, and every pop-over that opens) to find an operation that is reached
//! from two places. The few the approved mocks draw twice are listed below with their ground; any
//! other one fails. `docs/operations.md` is the list as the scan found it.
//!
//! Both mappings match every variant, so a new button cannot be added without being named here.

use crate::browser::BrowserHit;
use crate::home::{Button, Spot};
use crate::mixer::MixerHit;
use crate::popup::{Action, PopupKind};
use crate::rec_panel::RecPart;
use crate::start::{Entry, Part};
use crate::studio::Hit;
use crate::topbar::BarButton;

/// Where an operation is pressed, and what it does. `None` for a press that does nothing by itself
/// (the empty part of a pop-over, a row that only selects is still an operation).
pub fn of_hit(hit: Hit) -> Option<(&'static str, &'static str)> {
    let m = match hit {
        Hit::None | Hit::PopupBody | Hit::SearchClear | Hit::Item(_) => return None,
        // The toast takes its presses before the rest of the window.
        Hit::Toast(_) => return None,
        // The alert icon of a track whose plugin went down.
        Hit::TrackIcon(_) => return None,
        // The mark says its values on hover; a press is the row's.
        Hit::TrackMark(_) => return None,
        Hit::MidiCancel => ("midi.learn", "midimap.learn"),
        Hit::Chevron(_) => ("fold", "folder.fold"),
        Hit::Mute(_) => ("head.mute", "track.mute"),
        Hit::Solo(_) => ("head.solo", "track.solo"),
        Hit::AllOff(flag, restore) => match flag {
            crate::head_foot::Flag::Mute => ("foot.mute", flag.command(restore)),
            crate::head_foot::Flag::Solo => ("foot.solo", flag.command(restore)),
        },
        Hit::Row(_) => ("row", "row.select"),
        Hit::Clip(..) => ("clip", "clip.select"),
        Hit::Ara(..) => ("clip.ara", "clip.ara.attach"),
        Hit::Ruler(_) => ("ruler", "transport.seek"),
        Hit::Tab(_) => ("drawer.tab", "drawer.tab"),
        Hit::RollView(_) => ("drawer.roll.view", "roll.view"),
        Hit::RollMap => ("drawer.roll.map", "roll.view"),
        Hit::RollLength(_) => ("drawer.roll.length", "prefs.set"),
        Hit::Arm(_) => ("head.arm", "track.arm"),
        Hit::Monitor(_) => ("head.monitor", "track.monitor"),
        Hit::Keys(_) => ("head.keys", "instrument.open"),
        Hit::TrackColor(_) | Hit::FolderColor(_) => ("head.color", "track.color.menu"),
        Hit::Widen(_) => ("head.widen", "track.widen"),
        Hit::Freeze(_) => ("head.freeze", "track.freeze"),
        Hit::HeadFader(_) => ("head.fader", "track.volume"),
        Hit::Output(_) => ("head.output", "track.output.menu"),
        Hit::FolderBus(_) => ("head.bus", "folder.bus.menu"),
        Hit::Rec(part) => match part {
            RecPart::Punch => ("rec.punch", "record.punch"),
            RecPart::PreRoll => ("rec.preroll", "record.preroll"),
            RecPart::PreRollBars => ("rec.preroll_bars", "record.preroll.bars"),
            RecPart::PostRoll => ("rec.postroll", "record.postroll"),
            RecPart::PostRollBars => ("rec.postroll_bars", "record.postroll.bars"),
            RecPart::Count => ("rec.count", "record.count-in"),
            RecPart::CountBars => ("rec.count_bars", "record.count-in.bars"),
            RecPart::Quantize => ("rec.quantize", "record.input-quantize"),
            RecPart::QuantizeValue => ("rec.quantize_value", "record.input-quantize.menu"),
        },
        Hit::ToggleArrange => ("head.arrange", "view.arrange.toggle"),
        Hit::ToggleTempo => ("head.tempo", "view.tempo.toggle"),
        Hit::AddTrack => ("head.add", "track.add.menu"),
        Hit::ZoomOut => ("head.zoom_out", "view.zoom.out"),
        Hit::ZoomIn => ("head.zoom_in", "view.zoom.in"),
        Hit::WaveZoom => ("head.wave_zoom", "view.zoom.wave"),
        Hit::Follow => ("head.follow", "view.follow"),
        Hit::Fold => ("head.fold", "view.tracklist.collapse"),
        // The strip is one place, opened by a press anywhere on it.
        Hit::Folded(_) => ("tracklist.strip", "tracklist.strip.open"),
        Hit::Rail(_) => ("rail.tab", "browser.tab"),
        Hit::RailSettings => ("rail.settings", "settings.open"),
        Hit::Inspector(crate::inspector::Part::Field(_)) => ("inspector.field", "inspector.value"),
        Hit::Browser(h) => match h {
            BrowserHit::Search | BrowserHit::SearchClear => ("browser.search", "browser.search"),
            BrowserHit::ViewButton => ("browser.view", "browser.view.menu"),
            BrowserHit::Group(_) => ("browser.group", "browser.group.fold"),
            BrowserHit::Item(_) => ("browser.item", "browser.item.pick"),
            BrowserHit::Fav(_) => ("browser.fav", "browser.fav.toggle"),
            BrowserHit::Disclose(_) => ("browser.disclose", "browser.device.fold"),
            BrowserHit::Preset(_) => ("browser.preset", "browser.preset.pick"),
            BrowserHit::Dir(_) => ("browser.dir", "browser.dir.open"),
            BrowserHit::File(_) => ("browser.file", "browser.file.pick"),
            // The count is a part of its row, whose press it does.
            BrowserHit::Pool(_) | BrowserHit::PoolCount(_) => ("browser.pool", "browser.pool.pick"),
            BrowserHit::PoolMenu => ("browser.pool_menu", "browser.pool.menu"),
            BrowserHit::Audition => ("browser.audition", "browser.audition"),
            BrowserHit::Loc(_) => ("browser.loc", "browser.loc.pick"),
            BrowserHit::LocRemove(_) => ("browser.loc_remove", "browser.loc.remove"),
            BrowserHit::LocAdd => ("browser.loc_add", "browser.loc.add"),
            BrowserHit::Crumb(_) => ("browser.crumb", "browser.crumb"),
            BrowserHit::StopScan => ("browser.stop_scan", "plugin.scan.stop"),
            BrowserHit::Retry(_) => ("browser.retry", "plugin.scan.retry"),
        },
        Hit::Bar(b) => match b {
            BarButton::Logo => ("bar.logo", "about.open"),
            BarButton::SongName => ("bar.song", "song.menu"),
            BarButton::Saved => ("bar.saved", "version.list"),
            BarButton::Grid => ("bar.grid", "grid.menu"),
            BarButton::Snap => ("bar.snap", "view.snap"),
            BarButton::History => ("bar.history", "history.menu"),
            BarButton::Palette => ("bar.palette", "palette.open"),
            BarButton::Ai => ("bar.ai", "ai.menu"),
            BarButton::Export => ("bar.export", "export.open"),
            BarButton::Tool(_) => ("bar.tool", "tool.pick"),
            BarButton::AltTool => ("bar.alt_tool", "tool.alt.menu"),
            BarButton::Shape => ("bar.shape", "tool.draw.shape.menu"),
            BarButton::DrawLength => ("bar.draw_length", "prefs.set"),
            BarButton::ToStart => ("bar.to_start", "transport.to_start"),
            BarButton::Play => ("bar.play", "transport.play"),
            BarButton::Stop => ("bar.stop", "transport.stop"),
            BarButton::Record => ("bar.record", "transport.record"),
            BarButton::Loop => ("bar.loop", "transport.loop"),
            BarButton::PreRoll => ("bar.preroll", "record.preroll"),
            BarButton::RecPanel => ("bar.rec_panel", "view.record-panel"),
            BarButton::Cpu => ("bar.cpu", "cpu.list"),
            BarButton::Metronome => ("bar.metronome", "transport.metronome"),
            BarButton::Tempo => ("bar.tempo", "tempo.set"),
            BarButton::Meter => ("bar.meter", "meter.menu"),
            BarButton::Ripple => ("bar.ripple", "edit.ripple"),
        },
        Hit::Mixer(m) => match m {
            MixerHit::Strip(_) => ("mixer.strip", "track.select"),
            MixerHit::Fader(_) => ("mixer.fader", "track.volume"),
            MixerHit::Pan(_) => ("mixer.pan", "track.pan"),
            MixerHit::Mute(_) => ("mixer.mute", "track.mute"),
            MixerHit::Solo(_) => ("mixer.solo", "track.solo"),
            MixerHit::Arm(_) => ("mixer.arm", "track.arm"),
            MixerHit::Bypass(..) => ("mixer.bypass", "insert.bypass"),
            MixerHit::Open(..) => ("mixer.open", "insert.open"),
            MixerHit::AddInsert(_) => ("mixer.add_insert", "insert.add"),
            MixerHit::AddInstrument(_) => ("mixer.add_instrument", "instrument.add"),
            MixerHit::AddLayer(_) => ("mixer.add_layer", "layer.add"),
            MixerHit::Fold(..) => ("mixer.fold", "split.fold"),
            MixerHit::Heading(..) => ("mixer.heading", "insert.heading"),
            MixerHit::SendLevel(..) => ("mixer.send_level", "send.level"),
            MixerHit::SendPre(..) => ("mixer.send_pre", "send.prepost"),
            MixerHit::AddSend(_) => ("mixer.add_send", "send.add"),
            MixerHit::Output(_) => ("mixer.output", "track.output.menu"),
            MixerHit::Input(_) => ("mixer.input", "track.input.menu"),
            MixerHit::Control(..) => ("mixer.control", "control.set"),
            MixerHit::RowMute(..) => ("mixer.row_mute", "branch.mute"),
            MixerHit::Level(..) => ("mixer.level", "branch.level"),
            MixerHit::BranchPan(..) => ("mixer.branch_pan", "branch.pan"),
            MixerHit::AddBranch(..) => ("mixer.add_branch", "branch.add"),
            MixerHit::Branch(..) => ("mixer.branch", "branch.row"),
            MixerHit::Seam(..) => ("mixer.seam", "insert.seam"),
            MixerHit::Widen(_) => ("mixer.widen", "strip.widen"),
            MixerHit::Color(_) => ("mixer.color", "track.color.menu"),
            MixerHit::Editor(_) => ("mixer.editor", "channel.editor"),
            MixerHit::KeySend(..) => ("mixer.key_send", "sidechain.open"),
            MixerHit::KeyLevel(..) => ("mixer.key_level", "sidechain.level"),
        },
        Hit::Start(e) => match e {
            Entry::Audio => ("start.audio", "start.audio"),
            Entry::Midi => ("start.midi", "start.midi"),
            Entry::Drop => ("start.drop", "start.drop"),
        },
        Hit::Entrance(part) => match part {
            Part::NoDevice => ("start.no_device", "audio.no_device.menu"),
        },
        Hit::Remote(spot) => {
            use crate::remote::view::bar::{Button as B, Spot as R};
            match spot {
                R::Tag => ("bar.remote", "remote.menu"),
                R::MenuCut => ("bar.remote.cut", "remote.disconnect"),
                R::Menu | R::MenuLatency | R::Away | R::Knobs(_) => return None,
                R::Button(B::Cut) => ("remote.card.cut", "remote.disconnect"),
                R::Button(B::Again) => ("remote.card.again", "remote.connect"),
                R::Button(B::Take) => ("remote.card.take", "remote.take"),
                R::Button(B::TakeBack) => ("remote.card.take_back", "remote.take_back"),
            }
        }
        Hit::Home(spot) => match spot {
            Spot::Button(Button::New) => ("home.new", "song.new"),
            Spot::Button(Button::Open) => ("home.open", "song.open"),
            Spot::Button(Button::Dawproject) => ("home.dawproject", "song.open_dawproject"),
            Spot::Button(Button::Settings) => ("home.settings", "settings.open"),
            Spot::Device => ("home.no_device", "audio.no_device.menu"),
            // Typing there only filters the list.
            Spot::Search | Spot::SearchClear => return None,
            Spot::Row(..) => ("home.recent", "song.open_recent"),
            Spot::Remote(part) => {
                use crate::remote::view::home::Part as R;
                match part {
                    R::Pc(_) => ("home.remote.pc", "remote.choose"),
                    R::Add => ("home.remote.add", "remote.pair"),
                    R::Retry => ("home.remote.retry", "remote.connect"),
                    R::Drop => ("home.remote.drop", "remote.forget"),
                    // Pairs the same PC again: its key changes, the row stays.
                    R::ReAdd => ("home.remote.re_add", "remote.pair_again"),
                    R::Field => return None,
                    R::Cancel => ("home.remote.cancel", "remote.pair_cancel"),
                    R::Submit => ("home.remote.submit", "remote.pair_submit"),
                    R::Update => ("home.remote.update", "remote.update_host"),
                    R::UpdateHere => ("home.remote.update_here", "app.update.check"),
                }
            }
        },
    };
    Some(m)
}

/// What a cell of a pop-over does. A press inside a panel with its own screen (export, plugin,
/// AI, quantize, about) is named by the panel: its parts are that panel's and appear nowhere else.
pub fn of_action(action: &Action) -> &'static str {
    match action {
        Action::CtxAncestor(_, action) => of_action(action),
        Action::OpenNoteEdit(_) => "noteedit.open",
        Action::EditValue(..) => "noteedit.value",
        Action::Link => "view.link",
        Action::Undo => "history.undo",
        Action::Redo => "history.redo",
        Action::Jump(_) => "history.jump",
        Action::StepInfo(_) => "history.detail",
        Action::Snap(_) => "view.snap",
        Action::GridValue(_) => "view.grid",
        Action::Triplet => "view.triplet",
        Action::Mode(_) => "view.snap_mode",
        Action::AutoQuantize => "view.auto_quantize",
        Action::AddTrack(_) => "track.add",
        Action::FromFile => "import.file",
        Action::OpenSong => "song.open",
        Action::OpenDawproject => "song.open_dawproject",
        Action::ExportDawproject => "export.dawproject",
        Action::NewSong => "song.new",
        Action::CloseSong => "song.close",
        Action::Rescan => "audio.rescan",
        Action::AudioSettings => "settings.open",
        Action::OpenRecent(_) => "song.open_recent",
        Action::OpenSample => "song.open_sample",
        Action::Recovery(_) => "recovery.choose",
        Action::Save => "song.save",
        Action::SaveAs => "song.save_as",
        Action::ShowVersions => "version.list",
        Action::SongSettings => "project.settings",
        Action::Export => "export.open",
        Action::NameVersion => "version.name",
        Action::ConfirmVersionName => "project.version.save",
        Action::SelectVersion(_) => "version.select",
        Action::Restore => "version.restore",
        Action::OpenAsSong => "version.open_as_song",
        Action::Color(_) => "track.color.set",
        Action::Output(_) => "track.output.set",
        Action::PadOutput(_) => "plugin.pad_output.set",
        Action::Input(_) => "track.input.set",
        Action::View(_) => "browser.view.set",
        Action::Pick(_) => "pick.choose",
        Action::Xp(_) => "export.panel",
        Action::Plugin(_) => "plugin.panel",
        Action::Ai(_) => "ai.panel",
        Action::Quant(_) => "quantize.panel",
        Action::FolderBus(_) => "folder.bus.set",
        Action::RecQuantize(_) => "record.input-quantize.set",
        Action::Device(_) => "audio.set",
        Action::AutomationTarget(..) => "auto.target.set",
        Action::About(_) => "about.panel",
        Action::Ctx(_) => "context.row",
        Action::CtxSearch => "context.search",
        Action::CtxName => "context.rename",
        Action::ConfirmContextName => "context.rename.confirm",
        Action::Meter(_) => "timesig.set",
        Action::Report(_) => "preset.report",
        Action::Cleanup(crate::cleanup_dialog::Act::Trash) => "project.cleanup",
        Action::Cleanup(crate::cleanup_dialog::Act::Cancel) => "cleanup.cancel",
        Action::Cpu(_) => "cpu.row",
        Action::KeySource(..) => "sidechain.source",
        Action::MacroAxis(..) => "control.xy.assign",
        Action::MacroTarget(..) => "control.assign",
        Action::SplitMode(..) => "rack.split.mode",
        Action::Field(..) => "context.field",
    }
}

/// What a cell does, in the pop-over of this kind: the pick lists of the insert, the send and the
/// instrument are three operations, not one.
pub fn of_cell(kind: &PopupKind, action: &Action) -> &'static str {
    match (kind, action) {
        (PopupKind::Insert(_), Action::Pick(_)) => "insert.pick",
        (PopupKind::Send(_), Action::Pick(_)) => "send.pick",
        (PopupKind::Instrument(_), Action::Pick(_)) => "instrument.pick",
        (PopupKind::AraPlugin, Action::Pick(_)) => "ara.pick",
        (PopupKind::Layer(_), Action::Pick(_)) => "layer.pick",
        _ => of_action(action),
    }
}

/// An operation the approved mocks put in two places, with where and why.
pub struct Approved {
    pub op: &'static str,
    pub places: &'static [&'static str],
    pub ground: &'static str,
}

pub const APPROVED: &[Approved] = &[
    Approved {
        op: "export.open",
        places: &["bar.export", "popup.song"],
        ground: "上の帯の書き出しボタンと曲のメニューの「書き出し」: モックの daw-main.html が両方を描く（rev2-spec §13）",
    },
    Approved {
        op: "version.list",
        places: &["bar.saved", "popup.song"],
        ground: "保存の札と曲のメニューの「バージョン一覧…」: モックが両方を描く（rev4-spec §5）",
    },
    Approved {
        op: "record.preroll",
        places: &["bar.preroll", "rec.preroll"],
        ground: "下の帯のプリロールのボタンと録音パネルのスイッチ: モックの recording.html の 04 が両方を描く（ボタンは UI-300 で下の帯へ移した）",
    },
    Approved {
        op: "view.snap",
        places: &["bar.snap", "popup.grid"],
        ground: "上の帯のスナップのスイッチとグリッドのメニューのオン・オフ: モックの ui-feedback.html の 04（B）が、スイッチを分け、値のボタンは今のグリッドのメニューを開く形にした（UI-302）",
    },
    Approved {
        op: "track.mute",
        places: &["head.mute", "mixer.mute"],
        ground: "トラックの頭とミキサーの帯の M: モックの daw-main.html が両方を描く（同じトラックの同じ状態を指す）",
    },
    Approved {
        op: "track.color.menu",
        places: &["head.color", "mixer.color"],
        ground: "トラックの頭とミキサーの帯の種類アイコン（トラックの色）: 2026-11-17 に承認したモックが両方を描く（同じトラックの同じ色の選びを開く）",
    },
    Approved {
        op: "track.solo",
        places: &["head.solo", "mixer.solo"],
        ground: "トラックの頭とミキサーの帯の S: 同上",
    },
    Approved {
        op: "track.arm",
        places: &["head.arm", "mixer.arm"],
        ground: "トラックの頭とミキサーの帯の R: 同上",
    },
    Approved {
        op: "track.output.menu",
        places: &["head.output", "mixer.output"],
        ground: "トラックの頭（広げたとき）とミキサーの帯の出力: 同上",
    },
    Approved {
        op: "track.volume",
        places: &["head.fader", "mixer.fader"],
        ground: "トラックの頭の音量のフェーダーとミキサーの帯のフェーダー: 2026-11-06 の利用者の決定（頭の列の幅）。同じトラックの同じ音量を動かす",
    },
    Approved {
        op: "song.new",
        places: &["home.new", "popup.song"],
        ground: "スタート画面の「新規」と曲のメニューの「新規」: 2026-11-03 の利用者の決定（UI-350）。スタート画面は曲を開く前の画面で、曲のメニューと同時には出ない",
    },
    Approved {
        op: "song.open",
        places: &["home.open", "popup.song"],
        ground: "スタート画面の「開く…」と曲のメニューの「開く…」: 同上",
    },
    Approved {
        op: "song.open_dawproject",
        places: &["home.dawproject", "popup.song"],
        ground: "スタート画面の「DAWproject を開く…」と曲のメニューの同じ項目: 同上",
    },
    Approved {
        op: "audio.no_device.menu",
        places: &["home.no_device", "start.no_device"],
        ground: "スタート画面と新しい曲の画面の「オーディオデバイスなし」: 2026-11-03 の利用者の決定（UI-350）。2 つの画面は同時には出ない",
    },
    Approved {
        op: "settings.open",
        places: &["home.settings", "popup.nodevice", "rail.settings"],
        ground: "設定の入口は左の帯とスタート画面にある: 2026-11-19 の持ち主の決定（UI-367）",
    },
];

/// One operation and the places it was found in, sorted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub op: &'static str,
    pub places: Vec<String>,
}

/// Operations reached from more than one place, that no [`APPROVED`] entry covers exactly.
pub fn unapproved(found: &[Found]) -> Vec<&Found> {
    found
        .iter()
        .filter(|f| f.places.len() > 1)
        .filter(|f| {
            !APPROVED
                .iter()
                .any(|a| a.op == f.op && a.places.iter().map(|p| p.to_string()).eq(sorted(f)))
        })
        .collect()
}

fn sorted(f: &Found) -> Vec<String> {
    let mut p = f.places.clone();
    p.sort();
    p
}

/// `docs/operations.md`, from what the scan found.
pub fn document(found: &[Found]) -> String {
    let mut out = String::new();
    out.push_str("# 画面の操作の一覧\n\n");
    out.push_str(
        "UI-004: 同じ操作を画面の 2 か所に置かない。この一覧は `crates/xirius-ui/src/operations.rs` の\n\
         試験が画面から読んだ結果で、手で直さない（`XIRIUS_WRITE_OPERATIONS=1 cargo test -p xirius-ui operations`\n\
         で書き直す）。2 か所以上にある操作は、承認したモックが両方を描くものだけで、下の「承認済みの重複」に根拠を書く。\n\n",
    );
    out.push_str("## 承認済みの重複\n\n| 操作 | 場所 | 根拠 |\n| --- | --- | --- |\n");
    for a in APPROVED {
        out.push_str(&format!(
            "| `{}` | {} | {} |\n",
            a.op,
            a.places
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", "),
            a.ground
        ));
    }
    out.push_str("\n## すべての操作\n\n| 操作 | 場所 |\n| --- | --- |\n");
    for f in found {
        out.push_str(&format!(
            "| `{}` | {} |\n",
            f.op,
            f.places
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out.push_str(&format!(
        "\n操作 {} 件、うち 2 か所にあるもの {} 件（すべて承認済み）。\n",
        found.len(),
        found.iter().filter(|f| f.places.len() > 1).count()
    ));
    out.push_str("\n保存（UI-288）: Ctrl+S と曲のメニューは同じ保存を開始する。場所が未定なら別名保存の窓を開く。書き込み中の印は少なくとも 450 ms 保ち、200 ms を超える待ちは幕に載せる。進捗の棒は別名保存の幕だけに置く。「中止 Esc」は、別名保存の幕と、プラグインの状態を待つ間の保存の幕に置く（PRJ-035）。保存の警告の札の「別名で保存…」は同じ窓を開き、「もう一度」は同じ保存を再試行する。札を閉じても、保存成功まで警告の印を保つ。\n");
    out.push_str("\nほかのアプリの変更（UI-289）: 札の「元に戻す」は Ctrl+Z（`history.undo`）と同じ操作で、「読み込む」は札だけにある。読み込みは履歴の 1 段「ほかのアプリの変更」として入り、元に戻す・やり直しで行き来する。\n");
    out.push_str(
        // design-lint: allow(guidance) docs/operations.md に書き出す文で、画面には出ない。
        "
## 押した部品のキー

押してキーを持った部品が受けるキー。ほかの所を押すと、キーは手放す。

| 部品 | キー | 働き |
| --- | --- | --- |
",
    );
    for (part, keys, what) in PART_KEYS {
        out.push_str(&format!(
            "| {part} | {keys} | {what} |
"
        ));
    }
    out
}

/// The keys a pressed part takes while it has them (L18 of the routing review): they have no
/// place on the screen, so the scan does not find them.
const PART_KEYS: &[(&str, &str, &str)] = &[
    (
        "マクロのパッド（MIX-039）",
        "← → ↓ ↑",
        "X・Y を 0.01 動かす（Shift で 0.1）",
    ),
    ("マクロのパッド（MIX-039）", "Esc", "キーを手放す"),
    (
        "キーの送りの棒（MIX-047）",
        "← →",
        "送る量を 1 dB 動かす（Shift で 0.2 dB）",
    ),
    ("キーの送りの棒（MIX-047）", "Esc", "キーを手放す"),
    (
        "キーの送り元の一覧（UI-336）",
        "↑ ↓・Enter",
        "行を選び、送り元に入れる・外す（量・pre・出力はキーからは変えない）",
    ),
    // review 3 低16: the mixer's picked row and its Alt+Insert
    ("ミキサーで選んだ行（MIX-045）", "↑ ↓", "上・下の行を選ぶ"),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Alt+↑ ↓",
        "行を同じ並びの中で上・下へ動かす",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Alt+← →",
        "行の音量を 1 dB 動かす",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Enter",
        "プラグインの画面を開く（スプリッターは畳む・開く）",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Space",
        "プラグインのバイパスを切り替える",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "M",
        "行のミュートを切り替える",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Insert・+",
        "行の後ろに足すプラグインの一覧を開く",
    ),
    (
        "ミキサーで選んだ行（MIX-042）",
        "Alt+Insert",
        "行の前に足すプラグインの一覧を開く（分岐やレイヤーの頭の行では、その先頭に足す）",
    ),
    (
        "ミキサーで選んだ行（MIX-045）",
        "Delete",
        "プラグインを外し、次の行を選ぶ（スプリッターはキーでは外さない）",
    ),
    ("ミキサーで選んだ行（MIX-045）", "Esc", "行の選びを外す"),
];

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::browser::RailTab;
    use crate::song::Song;
    use crate::studio::{Geometry, Studio};
    use crate::tree::RowKind;
    use xirius_design::Layout;

    type Seen = BTreeMap<&'static str, BTreeSet<String>>;

    fn note(seen: &mut Seen, op: &'static str, place: impl Into<String>) {
        seen.entry(op).or_default().insert(place.into());
    }

    /// Every press the pointer can make on the body and on the two bars, at a step of 4 px.
    fn scan(s: &Studio, g: &Geometry, seen: &mut Seen) {
        let mut y = -Layout::TOP_BAR_H + 1.0;
        while y < g.size.1 + Layout::BOTTOM_BAR_H {
            let mut x = 1.0;
            while x < g.size.0 {
                if let Some((place, op)) = of_hit(s.hit(g, x, y)) {
                    note(seen, op, place);
                }
                x += 4.0;
            }
            y += 4.0;
        }
    }

    fn popup_name(kind: &PopupKind) -> String {
        let d = format!("{kind:?}");
        let head = d.split(['(', ' ']).next().unwrap_or("").to_lowercase();
        // A folder's colour choice is the track's (one place).
        let head = if head == "foldercolor" {
            "color".into()
        } else {
            head
        };
        format!("popup.{head}")
    }

    /// The cells of the pop-over that is open.
    fn cells(s: &Studio, g: &Geometry, seen: &mut Seen) {
        let Some(p) = s.popup.as_ref() else { return };
        let place = popup_name(&p.kind);
        for c in &p.layout(g.size).cells {
            if let Some(a) = &c.action {
                note(seen, of_cell(&p.kind, a), place.clone());
            }
        }
    }

    /// The start screen with one song in its list and the sample.
    fn home_state() -> Studio {
        let mut s = Studio::new(Song::empty());
        s.home = Some(crate::home::Home::default());
        s.home_tick();
        s
    }

    /// The screens [`scan`] walks. Each is made on the thread that walks it.
    fn states(w: f32, h: f32) -> Vec<Box<dyn Fn() -> Studio + Send>> {
        let mut states: Vec<Box<dyn Fn() -> Studio + Send>> = Vec::new();
        // The roll, the mixer, and each tab of the browser.
        states.push(Box::new(Studio::sample));
        states.push(Box::new(move || {
            let mut mixer = Studio::sample();
            let g = mixer.geometry(w, h);
            mixer.press(&g, Hit::Tab(crate::studio::DrawerTab::Mixer));
            mixer
        }));
        for tab in RailTab::ALL {
            states.push(Box::new(move || {
                let mut s = Studio::sample();
                s.browser.open = true;
                s.browser.tab = tab;
                s
            }));
        }
        // Every track widened: its output shows in its head too.
        states.push(Box::new(move || {
            let mut wide = Studio::sample();
            let g = wide.geometry(w, h);
            let tracks: Vec<_> = wide
                .tree()
                .rows
                .iter()
                .filter_map(|r| match r.kind {
                    RowKind::Track(t) => Some(t),
                    RowKind::Folder(_) => None,
                })
                .collect();
            for t in tracks {
                wide.press(&g, Hit::Widen(t));
            }
            wide
        }));
        // The head column dragged wide: the volume fader shows on the second line.
        states.push(Box::new(|| {
            let mut column = Studio::sample();
            column.side_size.head = Some(340.0);
            column
        }));
        // The record panel, with auto-punch on so that the post-roll shows too.
        states.push(Box::new(|| {
            let mut rec = Studio::sample();
            rec.rec_panel.open = true;
            rec.rec_set("record.punch", serde_json::json!({ "on": true }));
            rec
        }));
        // The entrance of the empty song.
        states.push(Box::new(|| Studio::new(Song::empty())));
        // The start screen (UI-350), with a song in its list.
        states.push(Box::new(home_state));
        // The arrangement as the editor: its bar has the ▾ of the alternative tool and the
        // ripple switch (EDT-135).
        states.push(Box::new(|| {
            let mut arrange = Studio::sample();
            arrange.arrange.focus = true;
            arrange.choose_editor();
            arrange
        }));
        // Scrolled to the end with a solo and a mute on: the last row clears the column's foot,
        // whose M and S then turn them all off (UI-376).
        states.push(Box::new(move || {
            let mut foot = Studio::sample();
            let first = foot
                .project()
                .tracks
                .keys()
                .copied()
                .find(|t| !t.is_master())
                .expect("a track");
            for name in ["track.solo", "track.mute"] {
                foot.song
                    .run(name, serde_json::json!({ "ids": [first.to_string()] }))
                    .unwrap();
            }
            let g = foot.geometry(w, h);
            foot.scroll.1 = foot.max_scroll(&g).1;
            foot
        }));
        states
    }

    fn found() -> Vec<Found> {
        let mut seen = Seen::new();
        let (w, h) = (1600.0, 900.0);
        // The screens are walked side by side: the same grid on each, merged after.
        let walked: Vec<Seen> = std::thread::scope(|t| {
            let walks: Vec<_> = states(w, h)
                .into_iter()
                .map(|make| {
                    t.spawn(move || {
                        let mut s = make();
                        s.settle_pool();
                        let g = s.geometry(w, h);
                        let mut seen = Seen::new();
                        scan(&s, &g, &mut seen);
                        seen
                    })
                })
                .collect();
            walks
                .into_iter()
                .map(|walk| walk.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        });
        for part in walked {
            for (op, places) in part {
                seen.entry(op).or_default().extend(places);
            }
        }
        // Every pop-over a press opens.
        let sample = Studio::sample();
        let g = sample.geometry(w, h);
        let track = sample
            .tree()
            .rows
            .iter()
            .find_map(|r| match r.kind {
                RowKind::Track(t) => Some(t),
                RowKind::Folder(_) => None,
            })
            .expect("a track");
        let folder = sample
            .tree()
            .rows
            .iter()
            .find_map(|r| match r.kind {
                RowKind::Folder(f) => Some(f),
                RowKind::Track(_) => None,
            })
            .expect("a folder");
        let mut openers = vec![
            Hit::Bar(BarButton::Logo),
            Hit::Bar(BarButton::SongName),
            Hit::Bar(BarButton::Saved),
            Hit::Bar(BarButton::Grid),
            Hit::Bar(BarButton::Meter),
            Hit::Bar(BarButton::History),
            Hit::Bar(BarButton::Ai),
            Hit::Bar(BarButton::Export),
            Hit::AddTrack,
            Hit::TrackColor(track),
            Hit::FolderColor(folder),
            Hit::Output(track),
            Hit::FolderBus(folder),
            Hit::Browser(BrowserHit::ViewButton),
            Hit::Mixer(MixerHit::Output(track)),
            Hit::Mixer(MixerHit::Input(track)),
            Hit::Mixer(MixerHit::AddInsert(track)),
            Hit::Mixer(MixerHit::AddInstrument(track)),
            Hit::Mixer(MixerHit::AddLayer(track)),
            Hit::Mixer(MixerHit::AddSend(track)),
        ];
        openers.dedup();
        for hit in openers {
            let mut s = Studio::sample();
            s.browser.open = true;
            // a strip's ＋ rows are pressed where its flow shows them (MIX-044)
            if matches!(hit, Hit::Mixer(_)) {
                s.drawer_open = true;
                s.tab = crate::studio::DrawerTab::Mixer;
                s.drawer_size.mixer = Some(600.0);
            }
            let g = s.geometry(w, h);
            s.press(&g, hit);
            cells(&s, &g, &mut seen);
        }
        // The input quantize's values, from the record panel.
        let mut s = Studio::sample();
        s.rec_panel.open = true;
        let rg = s.geometry(w, h);
        s.press(&rg, Hit::Rec(crate::rec_panel::RecPart::QuantizeValue));
        cells(&s, &rg, &mut seen);
        // 「オーディオデバイスなし」's menu, from the start screen (UI-350).
        let mut s = home_state();
        let hg = s.geometry(w, h);
        s.press(&hg, Hit::Home(Spot::Device));
        cells(&s, &hg, &mut seen);
        // The versions list is opened from the song menu and from the saved chip.
        let mut s = Studio::sample();
        s.press(&g, Hit::Bar(BarButton::Saved));
        cells(&s, &g, &mut seen);
        seen.into_iter()
            .map(|(op, places)| Found {
                op,
                places: places.into_iter().collect(),
            })
            .collect()
    }

    fn doc_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/operations.md")
    }

    #[test]
    fn the_screen_scan_matches_approved_placements_and_documentation() {
        let found = found();
        no_operation_is_on_the_screen_in_two_places_but_the_approved_ones(&found);
        the_scan_sees_the_whole_screen_and_the_approved_list_has_no_dead_entry(&found);
        the_list_in_docs_is_what_the_scan_found(&found);
    }

    fn no_operation_is_on_the_screen_in_two_places_but_the_approved_ones(found: &[Found]) {
        let bad = unapproved(found);
        assert!(
            bad.is_empty(),
            "an operation in 2 places that no approved mock draws twice: {bad:#?}"
        );
    }

    fn the_scan_sees_the_whole_screen_and_the_approved_list_has_no_dead_entry(found: &[Found]) {
        let ops: BTreeSet<&str> = found.iter().map(|f| f.op).collect();
        for want in [
            "transport.play",
            "track.mute",
            "track.add.menu",
            "track.add",
            "song.save",
            "history.jump",
            "browser.item.pick",
            "mixer",
        ] {
            if want == "mixer" {
                assert!(ops.contains("track.volume"), "the mixer was not scanned");
            } else {
                assert!(ops.contains(want), "{want} not found: {ops:?}");
            }
        }
        // Each approved overlap really is on the screen, in the places it says.
        for a in APPROVED {
            let f = found
                .iter()
                .find(|f| f.op == a.op)
                .unwrap_or_else(|| panic!("{} not found", a.op));
            assert!(
                a.places.iter().all(|p| f.places.iter().any(|q| q == p)),
                "{}: approved in {:?}, found in {:?}",
                a.op,
                a.places,
                f.places
            );
        }
    }

    #[test]
    fn a_new_second_place_is_caught() {
        let mut found = vec![
            Found {
                op: "track.mute",
                places: vec!["head.mute".into(), "mixer.mute".into()],
            },
            Found {
                op: "song.save",
                places: vec!["popup.song".into(), "bar.save".into()],
            },
        ];
        let bad = unapproved(&found);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].op, "song.save");
        // An approved operation in a third place is caught too.
        found[0].places.push("popup.grid".into());
        assert_eq!(unapproved(&found).len(), 2);
    }

    fn the_list_in_docs_is_what_the_scan_found(found: &[Found]) {
        let text = document(found);
        let path = doc_path();
        if std::env::var_os("XIRIUS_WRITE_OPERATIONS").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert_eq!(
            on_disk, text,
            "docs/operations.md is out of date: XIRIUS_WRITE_OPERATIONS=1 cargo test -p xirius-ui operations"
        );
    }

    /// Review 3 低16: the shortcut guide lists the mixer's picked row and its Alt+Insert, which
    /// have no place on the screen for the scan to find.
    #[test]
    fn the_guide_has_the_mixers_row_keys_and_alt_insert() {
        let doc = document(&[]);
        for keys in [
            "Alt+Insert",
            "Insert・+",
            "Space",
            "Delete",
            "Alt+← →",
            "Alt+↑ ↓",
        ] {
            assert!(
                doc.contains("| ミキサーで選んだ行（MIX-04")
                    && doc.contains(&format!("| {keys} |")),
                "{keys}"
            );
        }
    }
}
