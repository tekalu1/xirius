//! Device presets (PLG-063) on the song's side. `preset.save`, `preset.load`,
//! `preset.list`, `preset.remove`, `preset.rename` and `preset.factory.restore` are
//! answered by the session, which owns the `presets/` folder; the one edit here,
//! `preset.put`, puts the device a preset file describes onto a track — apply it to the
//! device already there, add it as a new insert, or take the instrument's seat — as a
//! single step of the history.

use serde_json::{Value, json};

use super::*;
use crate::auto::AutoTarget;
use crate::chain_preset::{self, ChainPreset};
use crate::command::EditCtx;
use crate::id::{IdKind, PluginId, SendId, TrackId};
use crate::model::{Plugin, PluginKind, TrackKind};
use crate::track_preset::{Adjust, AdjustKind};
use crate::xpreset::{self, DevicePreset, PresetDevice};

/// The kinds a preset file is of: one device's, or a chain's (PLG-065).
const KINDS: &[&str] = &[
    "fx",
    "instrument",
    "fx-chain",
    "instrument-fx",
    "multi-instrument",
];

pub(super) fn defs() -> Vec<CommandDef> {
    let track = || ArgDef::id("track", IdKind::Track, "トラック").req();
    let preset = || {
        ArgDef::text(
            "preset",
            "プリセットの名前か、.xpreset / plugin.preset のファイル",
        )
        .req()
    };
    let of = || ArgDef::id("of", IdKind::Plugin, "プリセットを読み込むプラグイン");
    let at = || {
        ArgDef::text(
            "at",
            "エフェクトとチェーンを入れる場所（track・after:<機器>・branch:<分岐か層>[:<位置>]）",
        )
    };
    let replace = || ArgDef::flag("replace", "その場所の機器の列を置き換えます");
    let device = || {
        ArgDef::text(
            "device",
            "機器の uid か名前（その機器のプリセットだけに絞ります）",
        )
    };
    vec![
        session(
            "browser.preset.apply",
            "プリセットを指定の場所へ適用します（取り消し 1 回）",
            vec![
                ArgDef::text("entry", "一覧の entry id").req(),
                ArgDef::id("track", IdKind::Track, "適用先トラック"),
                ArgDef::choice(
                    "target",
                    &["track", "instrument", "insert", "effect", "new"],
                    "適用先",
                ),
                ArgDef::text(
                    "into",
                    "新規トラックのフォルダー（root または省略時は最上位）",
                ),
                ArgDef::int("index", "新規トラックの位置（0 が先頭。省略時は末尾）"),
                at(),
                of(),
            ],
            Risk::Write,
            false,
        ),
        session(
            "browser.preset.list",
            "トラックブラウザーの一覧と検索結果を返します",
            vec![
                ArgDef::choice("tab", &["instruments", "effects", "tracks"], "種類"),
                ArgDef::text(
                    "query",
                    "名前・機器・メーカー・出所・フォルダーを空白区切りの AND で検索",
                ),
            ],
            Risk::Read,
            false,
        ),
        session(
            "browser.preset.favourite",
            "機器かプリセットへのお気に入り参照を切り替えます",
            [
                vec![ArgDef::text("entry", "一覧の entry id").req()],
                on_off().to_vec(),
            ]
            .concat(),
            Risk::Guarded,
            false,
        ),
        session(
            "browser.preset.save",
            "トラックの部分木を User に保存します",
            vec![
                track(),
                ArgDef::choice(
                    "kind",
                    &[
                        "instrument",
                        "fx",
                        "instrument-fx",
                        "multi-instrument",
                        "fx-chain",
                        "track",
                    ],
                    "保存範囲",
                ),
                ArgDef::id("of", IdKind::RackNodeOrPlugin, "機器・分岐・レイヤー"),
                ArgDef::text("name", "名前").req(),
                ArgDef::flag("include_fx", "音源の後段 FX を含める"),
                ArgDef::text("folder", "User 内のフォルダー"),
                ArgDef::choice("source", &["User"], "保存先"),
                ArgDef::flag("overwrite", "同名を上書き保存"),
            ],
            Risk::Guarded,
            false,
        ),
        session(
            "browser.preset.copy",
            "元の範囲を保ち、プリセットを User にコピーします",
            vec![
                ArgDef::text("entry", "一覧の entry id").req(),
                ArgDef::text("name", "名前").req(),
                ArgDef::text("folder", "User 内のフォルダー"),
                ArgDef::choice("source", &["User"], "保存先"),
                ArgDef::flag("overwrite", "同名を上書き保存"),
            ],
            Risk::Guarded,
            false,
        ),
        session(
            "preset.save",
            "機器の今の設定か機器の列（チェーン）を .xpreset のプリセットに保存します（同じ名前があるときは --overwrite で上書きします）",
            vec![
                track(),
                ArgDef::choice("kind", KINDS, "プリセットの種類").req(),
                ArgDef::id(
                    "of",
                    IdKind::RackNodeOrPlugin,
                    "プリセットにするプラグイン（チェーンなら、スプリッター・分岐・層も）",
                ),
                ArgDef::text("name", "プリセットの名前").req(),
                ArgDef::flag(
                    "overwrite",
                    "この機器に同じ名前（大文字と小文字の違いは同じ）のプリセットがあれば上書きします",
                ),
            ],
            Risk::Guarded,
            false,
        ),
        session(
            "preset.load",
            "プリセットをトラックの機器に読み込みます（1 回の取り消しで戻せます）",
            vec![track(), preset().path(), of(), device(), at(), replace()],
            Risk::Write,
            false,
        ),
        session(
            "preset.list",
            "機器のプリセットを一覧します（機器ごとに Default が先頭、ほかは名前の順）",
            vec![
                ArgDef::choice(
                    "kind",
                    KINDS,
                    "プリセットの種類（チェーンは、その種類のときだけ一覧します）",
                ),
                device(),
                ArgDef::text("query", "名前で絞る文字列"),
                ArgDef::flag(
                    "values",
                    "各プリセットのつまみの値（params）、チェーンのプリセットは中身（chain）も返す",
                ),
            ],
            Risk::Read,
            false,
        ),
        session(
            "preset.remove",
            "プリセットを削除します（「Default」は消せません）",
            vec![preset(), device()],
            Risk::Guarded,
            false,
        ),
        session(
            "preset.rename",
            "プリセットの名前を変えます",
            vec![preset(), ArgDef::text("name", "新しい名前").req(), device()],
            Risk::Guarded,
            false,
        ),
        session(
            "preset.factory.restore",
            "一覧に無い内蔵のプリセットを足し直します（あるものは上書きしません）",
            vec![device()],
            Risk::Guarded,
            false,
        ),
        edit(
            "preset.put",
            "読み込んだプリセットの内容を、トラックの機器に反映します（preset.load から使います）",
            vec![
                track(),
                ArgDef::text("preset", "プリセットの内容（JSON）").req(),
                ArgDef::text("name", "プリセットの名前（プラグインに記録します）"),
                of(),
                ArgDef::text(
                    "missing",
                    "この PC に無いプラグインの uid（コンマ区切り。空のスロットとして残します）",
                ),
                ArgDef::text(
                    "lost",
                    "見つからないため外したサンプル（JSON の配列。[リストの位置, 名前] か名前。調整の行に出します）",
                ),
                at(),
                replace(),
            ],
            put,
        ),
    ]
}

fn put(p: &mut Project, _: &EditCtx<'_>, a: &Args) -> CmdResult<Output> {
    let tid: TrackId = a.id("track")?;
    let v: Value = serde_json::from_str(a.str("preset")?)
        .map_err(|e| CmdError::invalid(format!("プリセットを読み込めません: {e}")))?;
    let given = a.opt_str("name").map(str::trim).filter(|n| !n.is_empty());
    let missing: Vec<String> = a
        .opt_str("missing")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    // Each is `[place in the list, name]`, or a name alone: then every sample of the name.
    let lost: Vec<(Option<usize>, String)> = match a.opt_str("lost").map(str::trim) {
        Some(t) if !t.is_empty() => {
            let items: Vec<Value> = serde_json::from_str(t)
                .map_err(|e| CmdError::invalid(format!("lost を読み込めません: {e}")))?;
            items
                .iter()
                .map(|v| match v {
                    Value::String(s) => Ok((None, s.clone())),
                    Value::Array(a) => match (
                        a.first().and_then(Value::as_u64),
                        a.get(1).and_then(Value::as_str),
                    ) {
                        (Some(i), Some(s)) => Ok((Some(i as usize), s.to_string())),
                        _ => Err(CmdError::invalid("lost の項目は [位置, 名前] か名前です")),
                    },
                    _ => Err(CmdError::invalid("lost の項目は [位置, 名前] か名前です")),
                })
                .collect::<CmdResult<_>>()?
        }
        _ => Vec::new(),
    };
    let lost_rows = || {
        lost.iter().map(|(_, s)| {
            Adjust::new(
                AdjustKind::Rejected,
                s.as_str(),
                "サンプルが見つからないため外しました",
            )
        })
    };
    // A chain (PLG-065) goes in as a whole.
    if chain_preset::kind_of_value(&v).is_some() {
        if a.opt_str("of").is_some() {
            return Err(CmdError::invalid(
                "チェーンのプリセットは --of ではなく --at で場所を選びます",
            ));
        }
        let (mut preset, mut rows) = ChainPreset::parse(&v, None)?;
        if let Some(n) = given {
            preset.name = n.to_string();
        }
        rows.extend(lost_rows());
        return super::chain_preset::put(p, a, preset, rows, &missing);
    }
    let (preset, mut rows) = DevicePreset::parse(&v, None)?;
    let name = given.unwrap_or(&preset.name).to_string();
    let of: Option<PluginId> = a.opt_id("of")?;
    rows.extend(lost_rows());
    let dev = &preset.device;
    // An effect given a place goes in there as a chain of one.
    if super::chain_preset::placed(a) {
        if of.is_some() || preset.kind != PluginKind::Effect {
            return Err(CmdError::invalid(
                "--at・--replace は、エフェクトかチェーンのプリセットで使います",
            ));
        }
        let one = ChainPreset::of_effect(&name, plugin_of(dev, &name, PluginId(1)));
        return super::chain_preset::put(p, a, one, rows, &missing);
    }
    if missing.contains(&dev.uid) {
        rows.push(Adjust::new(
            AdjustKind::Rejected,
            dev.name.as_str(),
            "この PC に無いため、空のスロットにしました",
        ));
    }
    let (message, plugin) = match of {
        Some(id) => {
            let t = p.track(tid)?;
            let i = t.inserts.iter().position(|x| x.id == id).ok_or_else(|| {
                CmdError::not_found(format!("このトラックにプラグイン {id} がありません"))
            })?;
            let x = &t.inserts[i];
            if x.kind != preset.kind {
                return Err(CmdError::conflict(
                    "プリセットの種類とプラグインの種類が違います",
                ));
            }
            if !xpreset::same_device(&dev.format, &dev.uid, x) {
                return Err(CmdError::conflict("この機器のプリセットではありません"));
            }
            let x = &mut p.track_mut(tid)?.inserts[i];
            apply(x, dev, &name);
            (format!("プリセット「{name}」を読み込みました"), id)
        }
        None => match preset.kind {
            PluginKind::Effect => {
                let pos = p.track(tid)?.inserts.iter().position(|x| {
                    x.kind == PluginKind::Effect && xpreset::same_device(&dev.format, &dev.uid, x)
                });
                match pos {
                    Some(i) => {
                        let id = p.track(tid)?.inserts[i].id;
                        let x = &mut p.track_mut(tid)?.inserts[i];
                        apply(x, dev, &name);
                        (format!("プリセット「{name}」を読み込みました"), id)
                    }
                    None => {
                        let id = insert_fx(p, tid, dev, &name)?;
                        (
                            format!(
                                "「{}」を挿入し、プリセット「{name}」を読み込みました",
                                dev.name
                            ),
                            id,
                        )
                    }
                }
            }
            PluginKind::Instrument => {
                if p.track(tid)?.kind != TrackKind::Instrument {
                    return Err(CmdError::conflict(
                        "インストゥルメントはインストゥルメントトラックにのみ挿入できます",
                    ));
                }
                // The instrument of the preset's device takes it (a multi's layer too, PRJ-026);
                // with none, the first instrument's seat is replaced and the other layers stay.
                let same = p.track(tid)?.inserts.iter().position(|x| {
                    x.kind == PluginKind::Instrument
                        && xpreset::same_device(&dev.format, &dev.uid, x)
                });
                match same {
                    Some(i) => {
                        let x = &mut p.track_mut(tid)?.inserts[i];
                        let id = x.id;
                        apply(x, dev, &name);
                        (format!("プリセット「{name}」を読み込みました"), id)
                    }
                    None => {
                        let id = replace_instrument(p, tid, dev, &name)?;
                        (
                            format!(
                                "インストゥルメントを「{}」に替え、プリセット「{name}」を読み込みました",
                                dev.name
                            ),
                            id,
                        )
                    }
                }
            }
        },
    };
    // A sample not found is left out with its own values; the other files keep theirs
    // (N-smp-1).
    if !lost.is_empty()
        && let Some(x) = p
            .track_mut(tid)?
            .inserts
            .iter_mut()
            .find(|x| x.id == plugin)
        && let Some(def) = x.builtin()
    {
        let gone: Vec<bool> = x
            .samples
            .iter()
            .enumerate()
            .map(|(i, s)| {
                lost.iter()
                    .any(|(at, name)| at.map_or(name == s, |at| at == i))
            })
            .collect();
        super::samples::drop_files(def, x, &gone);
    }
    rows.extend(p.fix_track_rack(tid));
    Ok(Output::with(
        message,
        json!({ "plugin": plugin.to_string(), "preset": name, "adjusted": rows }),
    ))
}

/// The preset's settings on the plug-in: parameters and state are the preset's, but for the
/// knobs no preset holds ([`xpreset::holds`]), which stay as they are; samples only when the
/// file carried them. An old file that says nothing of samples leaves the files alone, and
/// with them their own values and the pads' (N-smp-2).
fn apply(x: &mut Plugin, dev: &PresetDevice, name: &str) {
    let laid_out = |x: &Plugin, k: &str| {
        x.builtin()
            .and_then(|d| d.resolve(k))
            .is_some_and(|r| r.scope != xirius_params::Scope::Device)
    };
    let stays =
        |x: &Plugin, k: &str| !xpreset::holds(x, k) || (dev.samples.is_none() && laid_out(x, k));
    // A preset of older keys (`FILE01.START`, the Sampler's `tune`) under the song's (low 9).
    let mut params = dev.params.clone();
    if let Some(def) = x.builtin() {
        crate::model::fix_keys(def, &mut params);
    }
    params.retain(|k, _| !stays(x, k));
    params.extend(
        x.params
            .iter()
            .filter(|(k, _)| stays(x, k))
            .map(|(k, v)| (k.clone(), *v)),
    );
    x.params = params;
    x.state = dev.state.clone();
    if let Some(samples) = &dev.samples {
        x.samples = samples.clone();
    }
    x.preset = Some(name.to_string());
}

/// A new insert of the preset's device at the end of the effects (the master's too, as
/// `plugin.add` allows).
fn insert_fx(p: &mut Project, tid: TrackId, dev: &PresetDevice, name: &str) -> CmdResult<PluginId> {
    let id = PluginId(p.alloc());
    let mut x = plugin_of(dev, name, id);
    x.kind = PluginKind::Effect;
    p.track_mut(tid)?.inserts.push(x);
    Ok(id)
}

/// The preset's device on the first instrument's seat, in the place of what was there (as
/// `plugin.replace` does); the other instruments of a multi stay. The rack's seat passes to
/// it (PRJ-026); the old instrument's automation lanes and the send rows its sidechain made
/// on other strips go away with it.
fn replace_instrument(
    p: &mut Project,
    tid: TrackId,
    dev: &PresetDevice,
    name: &str,
) -> CmdResult<PluginId> {
    let id = PluginId(p.alloc());
    let mut x = plugin_of(dev, name, id);
    x.kind = PluginKind::Instrument;
    let t = p.track_mut(tid)?;
    let Some(i) = t
        .inserts
        .iter()
        .position(|x| x.kind == PluginKind::Instrument)
    else {
        t.inserts.insert(0, x);
        return Ok(id);
    };
    let before = std::mem::replace(&mut t.inserts[i], x);
    let old = before.id;
    let gone_keys: Vec<SendId> = before
        .sidechain
        .iter()
        .flat_map(|sc| sc.sources.iter().map(|s| s.id))
        .collect();
    if let Some(r) = t.rack.as_mut() {
        r.replace_plugin(old, id);
    }
    t.automation
        .retain(|l| !matches!(&l.target, AutoTarget::Param(pid, _) if *pid == old));
    for other in p.tracks.keys().copied().collect::<Vec<_>>() {
        p.track_mut(other)?
            .automation
            .retain(|l| !matches!(&l.target, AutoTarget::Send(id) if gone_keys.contains(id)));
    }
    Ok(id)
}

/// A new plug-in row carrying the preset's device and settings; the knobs no preset holds
/// start at their defaults.
fn plugin_of(dev: &PresetDevice, name: &str, id: PluginId) -> Plugin {
    let mut x = Plugin {
        pad_outputs: Default::default(),
        samples: dev.samples.clone().unwrap_or_default(),
        id,
        name: dev.name.clone(),
        kind: dev.kind,
        format: dev.format.clone(),
        uid: dev.uid.clone(),
        bypass: false,
        deactivated: false,
        params: dev.params.clone(),
        state: dev.state.clone(),
        isolation: Default::default(),
        sidechain: None,
        note_source: None,
        preset: Some(name.to_string()),
    };
    x.fix_keys();
    x.params = std::mem::take(&mut x.params)
        .into_iter()
        .filter(|(k, _)| xpreset::holds(&x, k))
        .collect();
    x
}
