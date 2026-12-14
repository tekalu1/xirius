//! Adapter for a single main group. Splice only edited JSON tokens: the
//! controller, binary suffix and unknown numeric fields must survive exactly.
use super::*;
use crate::{
    dawproject::vstpreset::{self, State},
    model::Plugin,
};
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Container<'a> {
    #[serde(borrow, rename = "projectContent")]
    content: &'a RawValue,
}
#[derive(Deserialize)]
struct Score<'a> {
    #[serde(borrow)]
    tracks: Vec<Track<'a>>,
}
#[derive(Deserialize)]
struct Track<'a> {
    #[serde(borrow, rename = "mainGroup")]
    group: Group<'a>,
}
#[derive(Deserialize)]
struct Group<'a> {
    #[serde(borrow)]
    notes: Vec<Row<'a>>,
    parameters: Option<&'a RawValue>,
}
#[derive(Deserialize)]
struct Row<'a> {
    #[serde(borrow)]
    onset: &'a RawValue,
    duration: &'a RawValue,
    pitch: &'a RawValue,
    lyrics: &'a RawValue,
    phonemes: Option<&'a RawValue>,
    attributes: Option<&'a RawValue>,
}
fn unsupported() -> CmdError {
    CmdError::invalid("未対応の音源または内部譜面です")
}
fn parse<'a, T: Deserialize<'a>>(s: &'a str) -> CmdResult<T> {
    serde_json::from_str(s).map_err(|_| unsupported())
}
fn replace(text: &mut String, original: &str, raw: &RawValue, value: &Value) {
    let start = raw.get().as_ptr() as usize - original.as_ptr() as usize;
    text.replace_range(start..start + raw.get().len(), &value.to_string());
}
pub(super) struct Document {
    state: State,
    end: usize,
    content: String,
    pub notes: Vec<Value>,
}
impl Document {
    pub fn open(p: &Plugin) -> CmdResult<Self> {
        let name = p.name.to_ascii_lowercase();
        if !p.format.eq_ignore_ascii_case("vst3") || !name.contains("synthesizer v studio 2") {
            return Err(unsupported());
        }
        let state = p
            .state
            .as_deref()
            .and_then(vstpreset::from_text)
            .ok_or_else(unsupported)?;
        let end = state
            .component
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(unsupported)?;
        let outer = std::str::from_utf8(&state.component[..end]).map_err(|_| unsupported())?;
        let content: String = parse(parse::<Container>(outer)?.content.get())?;
        let score: Score = parse(&content)?;
        let [track] = score.tracks.as_slice() else {
            return Err(unsupported());
        };
        let mut notes = vec![];
        for (index, n) in track.group.notes.iter().enumerate() {
            let onset: i64 = parse(n.onset.get())?;
            let duration: i64 = parse(n.duration.get())?;
            let pitch: u8 = parse(n.pitch.get())?;
            let lyrics: String = parse(n.lyrics.get())?;
            if onset < 0 || duration <= 0 || pitch > 127 || onset.checked_add(duration).is_none() {
                return Err(unsupported());
            }
            notes.push(json!({"index":index,"onset":onset,"duration":duration,"pitch":pitch,"lyrics":lyrics}));
        }
        Ok(Self {
            state,
            end,
            content,
            notes,
        })
    }

    pub fn update(mut self, a: &Args) -> CmdResult<(String, Value)> {
        let score: Score = parse(&self.content)?;
        let group = &score.tracks[0].group;
        let mut edits = vec![];
        let mut seen = HashSet::new();
        let mut changes = vec![];
        let mut after = self.notes.clone();
        let single = Value::Object(a.0.clone());
        let patches = if let Some(rows) = a.0.get("notes") {
            if ["index", "pitch", "lyrics", "onset", "duration"]
                .iter()
                .any(|k| a.has(k))
            {
                return Err(unsupported());
            }
            rows.as_array().ok_or_else(unsupported)?.as_slice()
        } else {
            std::slice::from_ref(&single)
        };
        for row in patches {
            let i = row["index"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(unsupported)?;
            if !seen.insert(i) {
                return Err(CmdError::invalid("音符の番号が重複しています"));
            }
            let n = group.notes.get(i).ok_or_else(unsupported)?;
            for (key, v) in row.as_object().ok_or_else(unsupported)? {
                let raw = match key.as_str() {
                    "index" => continue,
                    "id" | "revision" | "follow" if !a.has("notes") => continue,
                    "pitch" if v.as_u64().is_some_and(|p| p <= 127) => n.pitch,
                    "onset" if v.as_u64().is_some_and(|p| p <= 9_000_000_000_000_000) => n.onset,
                    "duration"
                        if v.as_u64()
                            .is_some_and(|p| (1..=9_000_000_000_000_000).contains(&p)) =>
                    {
                        n.duration
                    }
                    "lyrics" if v.as_str().is_some_and(|s| !s.contains('\0')) => n.lyrics,
                    _ => return Err(unsupported()),
                };
                if *v == after[i][key] {
                    continue;
                }
                if key == "lyrics" {
                    let attr: Fields = parse(n.attributes.map_or("{}", RawValue::get))?;
                    for r in [n.phonemes, attr.get("phonemes").copied()]
                        .into_iter()
                        .flatten()
                    {
                        let empty = match parse::<Value>(r.get())? {
                            Value::String(_) => json!(""),
                            Value::Array(_) => json!([]),
                            Value::Object(_) => json!({}),
                            Value::Null => continue,
                            _ => return Err(unsupported()),
                        };
                        edits.push((r, empty));
                    }
                }
                edits.push((raw, v.clone()));
                after[i][key] = v.clone();
            }
            if self.notes[i] != after[i] {
                changes.push(json!({"before":self.notes[i],"after":after[i]}))
            }
        }
        if changes.is_empty() {
            return Err(CmdError::invalid("変更する音符の値を指定してください"));
        }
        let mut previous = 0;
        for row in &after {
            let (start, len) = span(row);
            if start < previous {
                return Err(CmdError::conflict("別の音符と重なるか順序が変わります"));
            }
            previous = start + len;
        }
        let mut points = 0;
        if a.flag("follow")
            && let Some(raw) = group.parameters
        {
            let curves: Fields = parse(raw.get())?;
            for curve in curves.values() {
                let props: Fields = parse(curve.get())?;
                let Some(raw) = props.get("points") else {
                    continue;
                };
                let values: Vec<&RawValue> = parse(raw.get())?;
                if !values.len().is_multiple_of(2) {
                    return Err(unsupported());
                }
                let mut last = i64::MIN;
                for pair in values.as_chunks::<2>().0 {
                    let tick: i64 = parse(pair[0].get())?;
                    let mut moved = tick;
                    if let Some(i) = self
                        .notes
                        .partition_point(|n| span(n).0 <= tick)
                        .checked_sub(1)
                    {
                        let (start, len) = span(&self.notes[i]);
                        if tick <= start + len {
                            let (at, duration) = span(&after[i]);
                            moved = at
                                + ((i128::from(tick - start) * i128::from(duration)
                                    + i128::from(len / 2))
                                    / i128::from(len)) as i64;
                        }
                    }
                    if moved < last {
                        return Err(CmdError::conflict("曲線の時刻が逆転します"));
                    }
                    last = moved;
                    if moved != tick {
                        edits.push((pair[0], json!(moved)));
                        points += 1
                    }
                }
            }
        }
        edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.get().as_ptr()));
        let mut content = self.content.clone();
        for (raw, v) in edits {
            replace(&mut content, &self.content, raw, &v)
        }
        let original =
            std::str::from_utf8(&self.state.component[..self.end]).map_err(|_| unsupported())?;
        let mut outer = original.to_owned();
        replace(
            &mut outer,
            original,
            parse::<Container>(original)?.content,
            &Value::String(content),
        );
        let mut bytes = outer.into_bytes();
        bytes.extend_from_slice(&self.state.component[self.end..]);
        u32::try_from(bytes.len()).map_err(|_| unsupported())?;
        self.state.component = bytes;
        Ok((
            vstpreset::to_text(&self.state),
            json!({"changes":changes,"moved_points":points}),
        ))
    }
}
type Fields<'a> = std::collections::BTreeMap<String, &'a RawValue>;
fn span(n: &Value) -> (i64, i64) {
    (
        n["onset"].as_i64().unwrap(),
        n["duration"].as_i64().unwrap(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Session, session::RunOptions};
    fn run(s: &mut Session, cmd: &str, args: Value) -> Value {
        s.run_value(cmd, args, &RunOptions::human()).unwrap().data
    }
    #[test]
    fn score_batch_preserves_streams_and_resets_pronunciation() {
        let mut s = Session::new("score");
        let id = run(
            &mut s,
            "track.add.with-instrument",
            json!({"instrument":"Synthesizer V Studio 2 Pro","format":"vst3","uid":"fixture"}),
        )["plugin"]
            .clone();
        assert!(
            s.run_value("plugin.score.list", json!({"id":id}), &RunOptions::human())
                .is_err()
        );
        let score = json!({"tracks":[{"mainGroup":{"notes":[
 {"onset":0,"duration":100,"pitch":61,"lyrics":"a","phonemes":"x","attributes":{"phonemes":["x"],"other":12},"musicalType":1},
 {"onset":100,"duration":100,"pitch":62,"lyrics":"b","phonemes":"y"}],
 "parameters":{"pitchDelta":{"points":[0,1,50,-0.4,100,3,200,0]},"loudness":{"points":[50,0.5]}}}}]});
        let mut component = json!({"projectContent":score.to_string(),"unknown":9})
            .to_string()
            .into_bytes();
        component.extend([0, 255, 0, 1]);
        let state = State {
            component,
            controller: vec![0, 22, 255, 3],
        };
        run(
            &mut s,
            "plugin.state.set",
            json!({"id":id,"state":vstpreset::to_text(&state)}),
        );
        let read = run(&mut s, "plugin.score.list", json!({"id":id}));
        let rev = &read["revision"];
        assert!(
            s.run_value(
                "plugin.score.set",
                json!({"id":id,"index":0,"duration":120,"revision":rev}),
                &RunOptions::human()
            )
            .is_err()
        );
        let patch = json!({"id":id,"revision":rev,"follow":true,"notes":[{"index":0,"lyrics":"あ","onset":10,"duration":120,"pitch":63},{"index":1,"onset":130}]});
        let result = run(&mut s, "plugin.score.set", patch.clone());
        assert_eq!(result["moved_points"], 5);
        assert!(
            s.run_value("plugin.score.set", patch, &RunOptions::human())
                .is_err()
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song");
        s.save_as(&path).unwrap();
        drop(s);
        let mut s = Session::open(&path).unwrap();
        let read = run(&mut s, "plugin.score.list", json!({"id":id}));
        assert_eq!(read["notes"][0]["lyrics"], "あ");
        let plugin = s
            .project()
            .tracks
            .values()
            .flat_map(|t| &t.inserts)
            .next()
            .unwrap();
        let saved = vstpreset::from_text(plugin.state.as_ref().unwrap()).unwrap();
        assert_eq!(saved.controller, state.controller);
        assert!(saved.component.ends_with(&[0, 255, 0, 1]));
        let doc = Document::open(plugin).unwrap();
        let v: Value = parse(&doc.content).unwrap();
        let group = &v["tracks"][0]["mainGroup"];
        assert_eq!(
            group["parameters"]["pitchDelta"]["points"],
            json!([10, 1, 70, -0.4, 130, 3, 230, 0])
        );
        assert_eq!(group["notes"][0]["phonemes"], "");
        assert_eq!(
            group["notes"][0]["attributes"],
            json!({"other":12,"phonemes":[]})
        );
        assert_eq!(group["notes"][1]["phonemes"], "y");
        assert_eq!(group["notes"][0]["musicalType"], 1);
    }
}
