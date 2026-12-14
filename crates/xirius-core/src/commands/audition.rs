//! Content checks and selections shared by readers and atomic edits (AI-040).
use super::*;
use crate::id::{IdKind, PluginId, TrackId};
use sha2::{Digest, Sha256};

pub fn revision(p: &Project) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, p).expect("serializable project");
    format!("{:x}", hash.finalize())
}
pub fn check(p: &Project, a: &Args) -> CmdResult<()> {
    if a.opt_str("revision").is_some_and(|v| v != revision(p)) {
        return Err(CmdError::conflict(
            "曲の版が変わりました。対象を再取得してください",
        ));
    }
    Ok(())
}
fn filters() -> Vec<ArgDef> {
    vec![
        ArgDef::id_list("tracks", IdKind::Track, "対象トラックの ID"),
        ArgDef::text("range", "開始..終了、loop または section:名前"),
        ArgDef::flag("details", "除外した各音の ID と理由も返す"),
        ArgDef::flag("compact", "対象 ID と除外理由別の件数を返す"),
        ArgDef::flag("overlap", "区間内で始まる音に加えて前から続く音も対象"),
        ArgDef::int("pitch-min", "最低音").range(0., 127.),
        ArgDef::int("pitch-max", "最高音").range(0., 127.),
        ArgDef::int("length-min", "最短 tick").range(1., i32::MAX as f64),
        ArgDef::int("length-max", "最長 tick").range(1., i32::MAX as f64),
    ]
}
fn present(mut data: Value, args: &Args) -> Value {
    if args.flag("compact") {
        if let Some(notes) = data.get_mut("notes") {
            for n in notes.as_array_mut().unwrap() {
                *n = n["id"].take();
            }
        }
        data.as_object_mut().unwrap().remove("changes");
    }
    data
}
fn selection(p: &Project, a: &Args) -> CmdResult<Value> {
    check(p, a)?;
    let tracks = a.ids::<TrackId>("tracks")?;
    if (a.has("tracks") && tracks.is_empty()) || tracks.iter().any(|id| !p.tracks.contains_key(id))
    {
        return Err(CmdError::invalid("対象トラックを確認してください"));
    }
    let (from, to) = a
        .opt_str("range")
        .map(|s| super::edit_range::parse_range(p, s))
        .transpose()?
        .unwrap_or((0, i64::MAX));
    let pitch = a.opt_i64("pitch-min").unwrap_or(0)..=a.opt_i64("pitch-max").unwrap_or(127);
    let length = a.opt_i64("length-min").unwrap_or(1)..=a.opt_i64("length-max").unwrap_or(i64::MAX);
    if from >= to || pitch.is_empty() || length.is_empty() {
        return Err(CmdError::invalid("範囲を確認してください"));
    }
    let mut notes = vec![];
    let mut excluded = vec![];
    let mut counts = std::collections::BTreeMap::new();
    for t in p.tracks.values() {
        for c in &t.clips {
            for n in c.notes() {
                let at = c.start + n.start;
                let reason = if !tracks.is_empty() && !tracks.contains(&t.id) {
                    "track"
                } else if at >= to || (at < from && (!a.flag("overlap") || at + n.length <= from)) {
                    "range"
                } else if !pitch.contains(&i64::from(n.pitch)) {
                    "pitch"
                } else if !length.contains(&n.length) {
                    "length"
                } else {
                    ""
                };
                if reason.is_empty() {
                    notes.push(json!({"id":n.id,"clip":c.id,"track":t.id,"at":at,"pitch":n.pitch,"length":n.length,"velocity":n.velocity,"crosses_boundary":at<from||at+n.length>to}));
                } else {
                    *counts.entry(reason).or_insert(0usize) += 1;
                    if a.flag("details") {
                        excluded.push(json!({"id":n.id,"reason":reason}))
                    }
                }
            }
        }
    }
    let mut result = json!({"revision":revision(p),"notes":notes,"count":notes.len(),"excluded":counts,"from":from,"to":to});
    if a.flag("details") {
        result["excluded_notes"] = json!(excluded);
    }
    Ok(result)
}

pub(super) fn defs() -> Vec<CommandDef> {
    let id = || ArgDef::id("id", IdKind::Plugin, "音源").req();
    let rev = || ArgDef::text("revision", "取得した曲の版");
    let mut query = filters();
    query.push(rev());
    let mut apply = filters();
    apply.extend([
        rev().req(),
        ArgDef::int("length-by", "長さの加減（tick）").range(-1e9, 1e9),
        ArgDef::int("length", "新しい長さ（tick）").range(1., i32::MAX as f64),
        ArgDef::int("transpose", "半音数").range(-127., 127.),
        ArgDef::int("velocity", "新しい強さ").range(1., 127.),
    ]);
    vec![
        read(
            "note.query",
            "条件で音符と除外理由を取得",
            query,
            |p, _, _, a| Ok(Output::with("対象の音符", present(selection(p, a)?, a))),
        ),
        edit(
            "note.apply",
            "条件に合う音をまとめて変更",
            apply,
            |p, cx, a| {
                let mut data = selection(p, a)?;
                let mut changes = vec![];
                let mut edits = vec![];
                for n in data["notes"].as_array().unwrap() {
                    let mut after = n.clone();
                    if let Some(by) = a.opt_i64("length-by") {
                        if a.has("length") {
                            return Err(CmdError::invalid(
                                "length と length-by は同時に指定できません",
                            ));
                        }
                        after["length"] = json!(n["length"].as_i64().unwrap() + by);
                    }
                    for k in ["length", "velocity"] {
                        if let Some(v) = a.opt_i64(k) {
                            after[k] = json!(v)
                        }
                    }
                    after["pitch"] =
                        json!(n["pitch"].as_i64().unwrap() + a.opt_i64("transpose").unwrap_or(0));
                    if after != *n {
                        after["crosses_boundary"] = json!(
                            after["at"].as_i64().unwrap() + after["length"].as_i64().unwrap()
                                > data["to"].as_i64().unwrap()
                                || n["at"].as_i64().unwrap() < data["from"].as_i64().unwrap()
                        );
                        changes.push(json!({"before":n,"after":after}));
                        edits.push(after);
                    }
                }
                if edits.is_empty() {
                    return Err(CmdError::invalid("変更する音符がありません"));
                }
                super::note::set_notes(p, cx, &Args::from_json(json!({"notes":edits})))?;
                data.as_object_mut().unwrap().remove("notes");
                data["changed"] = json!(changes.len());
                data["changes"] = json!(changes);
                data["result_revision"] = json!(revision(p));
                Ok(Output::with(
                    format!("{} 音を変更しました", changes.len()),
                    present(data, a),
                ))
            },
        ),
        read(
            "plugin.capabilities",
            "音源の設定と内部譜面の対応",
            vec![rev()],
            |p, _, _, a| {
                check(p, a)?;
                let mut rows = vec![];
                for t in p.tracks.values() {
                    for device in &t.inserts {
                        let score = super::synthv::Document::open(device).is_ok();
                        rows.push(json!({"id":device.id,"track":t.id,"name":device.name,"format":device.format,"uid":device.uid,
 "playback":if device.deactivated||device.bypass{"disabled"}else if device.format=="builtin"{"builtin"}else{"unverified"},
 "params":device.params,"parameter_edit":"plugin.param.set",
 "parameter_lookup":if device.format=="builtin"{"plugin.param.list"}else{"mix.listen --param-search"},
 "parameter_range":device.format.eq_ignore_ascii_case("vst3").then_some([0,1]),"score_read":score,"score_edit":score,"recording_sync":"unknown"}));
                    }
                }
                Ok(Output::with(
                    "音源の対応",
                    json!({"revision":revision(p),"plugins":rows}),
                ))
            },
        ),
        read(
            "plugin.score.list",
            "内部譜面を取得",
            vec![id(), rev()],
            |p, _, _, a| {
                check(p, a)?;
                let id: PluginId = a.id("id")?;
                let tid = super::track::plugin_owner(p, id)?;
                let plugin = p.tracks[&tid].inserts.iter().find(|x| x.id == id).unwrap();
                let doc = super::synthv::Document::open(plugin)?;
                Ok(Output::with(
                    "内部譜面",
                    json!({"revision":revision(p),"id":id,"units_per_quarter":705600000,"notes":doc.notes}),
                ))
            },
        ),
        edit(
            "plugin.score.set",
            "内部譜面の一音を変更",
            vec![
                id(),
                rev().req(),
                ArgDef::objects(
                    "notes",
                    "[{index,onset?,duration?,lyrics?,pitch?}] の一括変更",
                ),
                ArgDef::flag("follow", "音符の時刻に合わせて曲線を移動"),
                ArgDef::int("index", "0 からの番号").range(0., i32::MAX as f64),
                ArgDef::int("pitch", "音高").range(0., 127.),
                ArgDef::text("lyrics", "歌詞"),
                ArgDef::int("onset", "位置（四分音符 = 705600000）").range(0., 9e15),
                ArgDef::int("duration", "長さ（四分音符 = 705600000）").range(1., 9e15),
            ],
            |p, _, a| {
                check(p, a)?;
                let id: PluginId = a.id("id")?;
                let tid = super::track::plugin_owner(p, id)?;
                let plugin = p
                    .track_mut(tid)?
                    .inserts
                    .iter_mut()
                    .find(|x| x.id == id)
                    .unwrap();
                let (state, mut data) = super::synthv::Document::open(plugin)?.update(a)?;
                plugin.state = Some(state);
                data["revision"] = json!(revision(p));
                Ok(Output::with("内部譜面を変更しました", data))
            },
        ),
    ]
}
