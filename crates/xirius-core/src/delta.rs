//! What changed between two states of a song, as something the other side can apply
//! (ARC-060): the song is on one PC, and a copy on another follows it.
//!
//! Only the fields that changed travel, and inside them only the members that changed
//! ([`Patch`]). A track left as it was is the same `Arc` on both sides, so it is passed over
//! without looking inside; a track made again with the same contents is compared and passed
//! over too. A text of 4 KiB or more (a plug-in's state) is cut out as the song file cuts it
//! (`history/blobs/`, [`crate::store`]): by its SHA-256, so a side that already has it need
//! not be sent it again ([`SongDelta::forget_blobs`], [`SongDelta::apply_with`]).
//!
//! The display's [`crate::diff::ChangeSet`] is a summary of at most 200 lines, not this.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CmdError, CmdResult, ErrorCode};
use crate::id::TrackId;
use crate::model::{Project, Track};
use crate::store::{blob_ref, extract_blobs, is_valid_blob_hash, sha256_hex};

/// A change of one JSON value.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Patch {
    /// The value is this now.
    Set(Value),
    /// The member is gone (a field left at its default, a track deleted).
    Remove,
    /// The value is an object on both sides: these members changed, the rest did not.
    Fields(BTreeMap<String, Patch>),
}

impl Patch {
    /// How `before` became `after`; `None` when they are equal.
    pub fn between(before: &Value, after: &Value) -> Option<Patch> {
        if before == after {
            return None;
        }
        let (Value::Object(a), Value::Object(b)) = (before, after) else {
            return Some(Patch::Set(after.clone()));
        };
        let mut fields = BTreeMap::new();
        for (k, bv) in b {
            match a.get(k) {
                Some(av) => {
                    if let Some(p) = Patch::between(av, bv) {
                        fields.insert(k.clone(), p);
                    }
                }
                None => {
                    fields.insert(k.clone(), Patch::Set(bv.clone()));
                }
            }
        }
        for k in a.keys().filter(|k| !b.contains_key(*k)) {
            fields.insert(k.clone(), Patch::Remove);
        }
        Some(Patch::Fields(fields))
    }

    fn apply(&self, v: &mut Value, blobs: &Blobs<'_>) -> CmdResult<()> {
        match self {
            Patch::Set(x) => {
                let mut x = x.clone();
                blobs.resolve(&mut x)?;
                *v = x;
            }
            Patch::Remove => return Err(corrupt("値そのものは取り除けません")),
            Patch::Fields(fields) => {
                let Value::Object(o) = v else {
                    return Err(corrupt("欄の差分の先がオブジェクトではありません"));
                };
                for (k, p) in fields {
                    match p {
                        Patch::Remove => {
                            o.remove(k);
                        }
                        Patch::Set(_) => {
                            p.apply(o.entry(k.clone()).or_insert(Value::Null), blobs)?
                        }
                        Patch::Fields(_) => {
                            let Some(member) = o.get_mut(k) else {
                                return Err(corrupt(format!("欄 `{k}` がありません")));
                            };
                            p.apply(member, blobs)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn values_mut(&mut self, f: &mut impl FnMut(&mut Value)) {
        match self {
            Patch::Set(v) => f(v),
            Patch::Remove => {}
            Patch::Fields(fields) => fields.values_mut().for_each(|p| p.values_mut(f)),
        }
    }
}

/// The fields of [`Project`] besides `tracks`, each compared and patched on its own.
macro_rules! song_fields {
    ($m:ident) => {
        $m!(
            original_timing,
            packed,
            name,
            ppq,
            next_id,
            folders,
            root,
            tempo,
            timesig,
            sections,
            markers,
            settings,
            media,
            loop_range,
            clip_fx,
            ara,
            cleared
        )
    };
}

/// How one state of a song became another.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct SongDelta {
    /// The song's own fields that changed, by their name in the song file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Patch>,
    /// The tracks that changed: [`Patch::Set`] a new one, [`Patch::Remove`] a deleted one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tracks: BTreeMap<TrackId, Patch>,
    /// The long texts the patches name as `{"$blob": "<sha256>"}`, by their hash.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub blobs: BTreeMap<String, String>,
}

impl SongDelta {
    /// How `before` became `after`.
    pub fn between(before: &Project, after: &Project) -> CmdResult<SongDelta> {
        let mut d = SongDelta::default();
        macro_rules! compare {
            ($($f:ident),*) => {{
                // Every field is named: a field added to the song and not here fails to build.
                let Project { tracks: _, $($f),* } = after;
                $(
                    if before.$f != *$f {
                        let p = Patch::between(&to_value(&before.$f)?, &to_value($f)?);
                        d.fields.extend(p.map(|p| (stringify!($f).to_string(), p)));
                    }
                )*
            }};
        }
        song_fields!(compare);
        for (id, b) in &after.tracks {
            match before.tracks.get(id) {
                None => {
                    d.tracks.insert(*id, Patch::Set(to_value(&**b)?));
                }
                Some(a) if Arc::ptr_eq(a, b) || a == b => {}
                Some(a) => {
                    if let Some(p) = Patch::between(&to_value(&**a)?, &to_value(&**b)?) {
                        d.tracks.insert(*id, p);
                    }
                }
            }
        }
        for id in before.tracks.keys() {
            if !after.tracks.contains_key(id) {
                d.tracks.insert(*id, Patch::Remove);
            }
        }
        let mut cut = Vec::new();
        for p in d.fields.values_mut().chain(d.tracks.values_mut()) {
            p.values_mut(&mut |v| extract_blobs(v, &mut cut));
        }
        d.blobs.extend(cut);
        Ok(d)
    }

    /// Nothing changed.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.tracks.is_empty()
    }

    /// Leaves out the long texts the other side already has (`has` answers by hash): it
    /// gives them to [`SongDelta::apply_with`].
    pub fn forget_blobs(&mut self, has: impl Fn(&str) -> bool) {
        self.blobs.retain(|hash, _| !has(hash));
    }

    /// `base` with this change made: equal to the `after` it was taken from when `base` is
    /// equal to its `before`. The tracks it does not name stay the same `Arc`.
    pub fn apply(&self, base: &Project) -> CmdResult<Project> {
        self.apply_with(base, |_| None)
    }

    /// As [`SongDelta::apply`], with `known` giving a long text this delta left out.
    pub fn apply_with(
        &self,
        base: &Project,
        known: impl Fn(&str) -> Option<String>,
    ) -> CmdResult<Project> {
        let blobs = Blobs {
            sent: &self.blobs,
            known: &known,
            waiting: false,
        };
        self.apply_blobs(&blobs, base)
    }

    /// As [`SongDelta::apply_with`], with a long text neither sent nor known standing as
    /// [`waiting_text`] until [`fill_waiting`] puts it in: the song shows before its long
    /// texts (a plugin's state) arrive.
    pub fn apply_waiting(
        &self,
        base: &Project,
        known: impl Fn(&str) -> Option<String>,
    ) -> CmdResult<Project> {
        let blobs = Blobs {
            sent: &self.blobs,
            known: &known,
            waiting: true,
        };
        self.apply_blobs(&blobs, base)
    }

    fn apply_blobs(&self, blobs: &Blobs<'_>, base: &Project) -> CmdResult<Project> {
        let mut p = base.clone();
        for (name, patch) in &self.fields {
            macro_rules! patch_field {
                ($($f:ident),*) => {
                    match name.as_str() {
                        $(stringify!($f) => p.$f = patched(&p.$f, patch, blobs)?,)*
                        _ => return Err(corrupt(format!("曲に欄 `{name}` はありません"))),
                    }
                };
            }
            song_fields!(patch_field);
        }
        for (id, patch) in &self.tracks {
            if *patch == Patch::Remove {
                if p.tracks.remove(id).is_none() {
                    return Err(corrupt(format!("トラック {id} がありません")));
                }
                continue;
            }
            let before = match (p.tracks.get(id), patch) {
                (Some(t), _) => to_value(&**t)?,
                (None, Patch::Set(_)) => Value::Null,
                (None, _) => return Err(corrupt(format!("トラック {id} がありません"))),
            };
            let track: Track = patched_value(before, patch, blobs)?;
            p.tracks.insert(*id, Arc::new(track));
        }
        Ok(p)
    }
}

/// The long texts an apply may take: those sent with the delta, then those the side has.
struct Blobs<'a> {
    sent: &'a BTreeMap<String, String>,
    known: &'a dyn Fn(&str) -> Option<String>,
    /// A text not had stands as [`waiting_text`] instead of failing.
    waiting: bool,
}

/// Starts what stands for a long text not had yet: no text of a song starts so.
const WAITING: &str = "\u{1}xirius-waiting-text:";

/// What stands for the long text `hash` until it arrives ([`SongDelta::apply_waiting`]).
pub fn waiting_text(hash: &str) -> String {
    format!("{WAITING}{hash}")
}

/// The long texts `song` still waits for, by hash.
pub fn waiting_in(song: &Project) -> CmdResult<BTreeSet<String>> {
    fn walk(v: &Value, found: &mut BTreeSet<String>) {
        match v {
            Value::String(s) => {
                if let Some(hash) = s.strip_prefix(WAITING) {
                    found.insert(hash.to_string());
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, found)),
            Value::Object(o) => o.values().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    let mut found = BTreeSet::new();
    walk(&to_value(song)?, &mut found);
    Ok(found)
}

/// `song` with the long texts it waited for that `known` has put in, each checked against its
/// hash; the others still wait.
pub fn fill_waiting(song: &Project, known: impl Fn(&str) -> Option<String>) -> CmdResult<Project> {
    fn walk(v: &mut Value, known: &dyn Fn(&str) -> Option<String>) -> bool {
        match v {
            Value::String(s) => {
                let text = s
                    .strip_prefix(WAITING)
                    .and_then(|hash| known(hash).filter(|t| sha256_hex(t.as_bytes()) == hash));
                text.map(|t| *s = t).is_some()
            }
            Value::Array(a) => a.iter_mut().fold(false, |f, v| walk(v, known) | f),
            Value::Object(o) => o.values_mut().fold(false, |f, v| walk(v, known) | f),
            _ => false,
        }
    }
    let mut whole = to_value(song)?;
    if !walk(&mut whole, &known) {
        return Ok(song.clone());
    }
    let mut filled: Project = serde_json::from_value(whole).map_err(|e| corrupt(e.to_string()))?;
    // The tracks the texts were not in stay the same `Arc`.
    for (id, t) in filled.tracks.iter_mut() {
        if let Some(old) = song.tracks.get(id)
            && **old == **t
        {
            *t = old.clone();
        }
    }
    Ok(filled)
}

impl Blobs<'_> {
    fn resolve(&self, v: &mut Value) -> CmdResult<()> {
        match v {
            Value::Object(o) => {
                if let Some(hash) = blob_ref(o) {
                    *v = Value::String(self.text(hash)?);
                    return Ok(());
                }
                for val in o.values_mut() {
                    self.resolve(val)?;
                }
            }
            Value::Array(a) => {
                for item in a {
                    self.resolve(item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn text(&self, hash: &str) -> CmdResult<String> {
        if !is_valid_blob_hash(hash) {
            return Err(corrupt("不正な blob ハッシュ"));
        }
        let text = match self.sent.get(hash).cloned().or_else(|| (self.known)(hash)) {
            Some(t) => t,
            None if self.waiting => return Ok(waiting_text(hash)),
            None => return Err(corrupt(format!("blob {hash} がありません"))),
        };
        if sha256_hex(text.as_bytes()) != hash {
            return Err(corrupt(format!("blob {hash} のハッシュが一致しません")));
        }
        Ok(text)
    }
}

fn to_value<T: Serialize + ?Sized>(x: &T) -> CmdResult<Value> {
    serde_json::to_value(x).map_err(|e| corrupt(e.to_string()))
}

fn patched<T: Serialize + DeserializeOwned>(
    x: &T,
    patch: &Patch,
    blobs: &Blobs<'_>,
) -> CmdResult<T> {
    patched_value(to_value(x)?, patch, blobs)
}

fn patched_value<T: DeserializeOwned>(
    mut v: Value,
    patch: &Patch,
    blobs: &Blobs<'_>,
) -> CmdResult<T> {
    patch.apply(&mut v, blobs)?;
    serde_json::from_value(v).map_err(|e| corrupt(e.to_string()))
}

fn corrupt(message: impl std::fmt::Display) -> CmdError {
    CmdError::new(ErrorCode::Corrupt, format!("曲の差分: {message}"))
}
