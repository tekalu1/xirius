//! Where each command runs when the song is on another PC (ARC-060): the marks the
//! handler does not imply. An edit runs on both sides and a look or the screen runs near
//! ([`crate::command::CommandDef::remote`]); every other `Session` command needs a line
//! here, or it has no mark and is refused. The commands the session adds
//! (`transport.*`, `export.*`, `audio.*`, ...) are marked here too, as their labels are.
//!
//! What the PC with the song takes from the other is checked there again
//! ([`check_incoming`]): the mark, and every path the song would be given.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::command::Remote::{self, Both, Far, Near, Never};
use crate::command::{CommandDef, Registry};
use crate::error::{CmdError, CmdResult, ErrorCode};
use crate::model::{ClipBody, Plugin, Project};

/// (command, mark).
pub const MARKS: &[(&str, Remote)] = &[
    // The clipboard holds parts of the song and is not sent: each side copies its own.
    ("edit.copy", Both),
    ("range.copy", Both),
    ("section.copy", Both),
    ("channel.inserts.copy", Both),
    ("channel.settings.copy", Both),
    // Run where the song is; the other side waits for the answer and the song's change.
    ("history.list", Far),
    ("history.undo", Far),
    ("history.redo", Far),
    ("history.jump", Far),
    ("project.save", Far),
    ("version.save", Far),
    ("version.list", Far),
    ("version.restore", Far),
    ("track.freeze", Far),
    ("clip.bounce", Far),
    ("clip.normalize", Far),
    ("plugin.restart", Far),
    ("preset.list", Far),
    ("preset.load", Far),
    // The preferences, keys and sound devices of the PC asked on.
    ("prefs.get", Near),
    ("prefs.set", Near),
    ("prefs.reset", Near),
    ("keymap.get", Near),
    ("keymap.which", Near),
    ("keymap.set", Near),
    ("keymap.unset", Near),
    ("keymap.reset", Near),
    ("keymap.preset", Near),
    ("keymap.conflicts", Near),
    ("keymap.import", Near),
    ("keymap.export", Near),
    ("mousemap.get", Near),
    ("mousemap.set", Near),
    ("mousemap.conflicts", Near),
    ("mousemap.unset", Near),
    ("mousemap.reset", Near),
    ("macro.list", Near),
    ("audio.get", Near),
    ("audio.set", Near),
    ("audio.input.select", Near),
    ("audio.input.detect", Near),
    ("audio.output.set", Near),
    ("audio.devices", Near),
    ("audio.test-tone", Near),
    ("midi.get", Near),
    ("midi.set", Near),
    // The disk and the files of the song's PC.
    ("project.new", Never),
    ("project.open", Never),
    ("project.close", Never),
    ("project.save-as", Never),
    ("project.cleanup", Never),
    ("version.open", Never),
    ("file.reveal_os", Never),
    ("file.rename", Never),
    ("file.trash", Never),
    ("file.add.folder", Never),
    ("file.list", Never),
    ("file.collect", Never),
    ("file.locate", Never),
    ("location.list", Never),
    ("location.add", Never),
    ("location.rename", Never),
    ("location.remove", Never),
    ("clip.import", Never),
    ("midi.import", Never),
    // `disk` renames files on the disk.
    ("clip.relink", Never),
    // The edits a run on the song's PC makes from what it rendered or read there (their
    // files are its own): never asked from the other side.
    ("clip.import.batch", Never),
    ("clip.import.place", Never),
    ("midi.import.place", Never),
    ("clip.reverse.apply", Never),
    ("clip.normalize.apply", Never),
    ("clip.tempo.detect.apply", Never),
    ("bounce.apply", Never),
    ("track.freeze.apply", Never),
    ("record.take.add", Never),
    // Exporting, recording, scanning.
    ("view.export-run", Never),
    ("export.selection", Never),
    ("export.mixdown", Never),
    ("export.stems", Never),
    ("export.midi", Never),
    ("export.dawproject", Never),
    ("export.update", Never),
    ("export.import", Never),
    ("export.delete", Never),
    ("record.start", Never),
    ("record.stop", Never),
    ("record.status", Never),
    ("record.punch", Never),
    ("record.preroll", Never),
    ("record.postroll", Never),
    ("record.count-in", Never),
    ("record.input-quantize", Never),
    ("plugin.rescan", Never),
    // The AI's work and permission.
    ("ai.permission.get", Never),
    ("ai.permission.set", Never),
    ("ai.request.begin", Never),
    ("ai.request.end", Never),
    ("ai.request.status", Never),
    ("ai.request.accept", Never),
    ("ai.request.revert", Never),
    ("ai.batch", Never),
    ("ai.activity", Never),
    ("ai.pending", Never),
    ("ai.decide", Never),
    ("ai.decision.get", Never),
    ("app.quit", Never),
    // A macro's steps would each need this check (refused until they get it).
    ("macro.run", Never),
    // Not decided yet (ARC-060 leaves them refused; W9 allows what the remote needs).
    ("plugin.samples.load", Never),
    ("plugin.samples.step", Never),
    ("clip.tempo.detect", Never),
    ("clip.reverse", Never),
    ("clip.ara.attach", Never),
    ("range.bounce", Never),
    ("track.bounce", Never),
    ("tool.alt", Never),
    ("midimap.list", Never),
    ("midimap.set", Never),
    ("midimap.unset", Never),
    ("macro.set", Never),
    ("macro.rename", Never),
    ("macro.remove", Never),
    ("edit.ripple", Never),
    ("browser.favorite", Never),
    ("browser.hide", Never),
    ("view.browser.hidden", Never),
    ("select.step", Never),
    ("track.preset.save", Never),
    ("track.preset.apply", Never),
    ("track.preset.add", Never),
    ("track.preset.update", Never),
    ("track.preset.list", Never),
    ("browser.preset.apply", Never),
    ("browser.preset.list", Never),
    ("browser.preset.favourite", Never),
    ("browser.preset.save", Never),
    ("browser.preset.copy", Never),
    ("preset.save", Never),
    ("preset.remove", Never),
    ("preset.rename", Never),
    ("preset.factory.restore", Never),
    ("plugin.preset.save", Never),
    ("plugin.preset.open", Never),
    ("export.status", Never),
    ("export.cancel", Never),
    ("export.open", Never),
    ("export.preview", Never),
    ("export.reveal_os", Never),
    ("export.touch", Never),
    ("export.watch", Never),
    ("transport.play", Never),
    ("transport.stop", Never),
    ("transport.seek", Never),
    ("transport.goto", Never),
    ("transport.loop", Never),
    ("transport.status", Never),
    ("plugin.scan.status", Never),
    ("browser.plugin.list", Never),
    ("plugin.status", Never),
    ("plugin.reload", Never),
    ("plugin.stats", Never),
    ("engine.stats", Never),
    ("plugin.collect", Never),
    ("mix.preview.base", Never),
    ("mix.preview.draft", Never),
    ("mix.preview.stop", Never),
    ("mix.listen", Never),
    ("song.recent", Never),
    ("app.update.check", Never),
];

pub fn mark(name: &str) -> Option<Remote> {
    MARKS.iter().find(|(n, _)| *n == name).map(|(_, m)| *m)
}

/// Whether the PC with the song runs `name` with `raw` asked from another PC: only a command
/// marked [`Remote::Both`] or [`Remote::Far`], and only with paths `song` already names (a
/// clip's file, a frozen track's, a device's sample, the media folder). What the other side
/// decided is not trusted.
pub fn check_incoming(
    registry: &Registry,
    name: &str,
    raw: &Map<String, Value>,
    song: &Project,
) -> CmdResult<()> {
    let def = registry.get(name).ok_or_else(|| {
        CmdError::new(
            ErrorCode::UnknownCommand,
            format!("コマンド `{name}` が見つかりません"),
        )
    })?;
    match def.remote() {
        Some(Remote::Both | Remote::Far) => {}
        Some(Remote::Near) => return Err(denied(def, "それぞれの PC で実行するコマンドです")),
        Some(Remote::Never) | None => return Err(denied(def, "遠隔からは実行できません")),
    }
    let raw = Registry::spelled(def, raw)?;
    let mut paths = Vec::new();
    for a in def.args.iter().filter(|a| a.path) {
        match raw.get(a.name) {
            // A preset's bare name is one of the song PC's own presets, found in its own
            // folder; only a file is a path.
            Some(Value::String(s)) if NAMED.contains(&(name, a.name)) && bare_name(s) => {}
            Some(v) => paths_in(v, &mut paths),
            None => {}
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    let named = song_files(song);
    match paths.iter().find(|p| !named.contains(**p)) {
        Some(p) => Err(denied(
            def,
            &format!("曲が使っていないファイル `{p}` は遠隔から指定できません"),
        )),
        None => Ok(()),
    }
}

/// The (command, argument) pairs whose text is a name unless it looks like a file.
const NAMED: &[(&str, &str)] = &[("preset.load", "preset")];

/// A name, not a file: no folder in it and not a `.xpreset` (as the session reads it), and
/// nothing that climbs or names a drive.
fn bare_name(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['/', '\\', ':'])
        && !s.to_lowercase().ends_with(".xpreset")
        && s != "."
        && s != ".."
}

/// The paths of an argument marked [`crate::command::ArgDef::path`]: a text, or in a list of
/// objects their `file`, `path`, `from` and `to`.
fn paths_in<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|i| paths_in(i, out)),
        Value::Object(o) => {
            for k in ["file", "path", "from", "to"] {
                if let Some(v) = o.get(k) {
                    paths_in(v, out);
                }
            }
        }
        _ => {}
    }
}

/// Every file and folder `song` names: what a path from another PC may be.
pub fn song_files(song: &Project) -> BTreeSet<&str> {
    let mut out = BTreeSet::from([song.media.folder.as_str()]);
    for t in song.tracks.values() {
        for c in &t.clips {
            if let ClipBody::Audio { file, .. } = &c.body {
                out.insert(file);
            }
        }
        if let Some(z) = &t.frozen {
            out.insert(&z.file);
        }
        for x in &t.inserts {
            out.extend(x.samples.iter().map(String::as_str));
        }
    }
    out
}

/// Whether `heard`, the song another PC made from `song` for a drag to sound, names only what
/// `song` names: its files and folders, and its plug-ins (the same kind, format, id, name and
/// process, with a state `song` holds). A drag sounds without a command, so this is the check
/// [`check_incoming`] would have made.
pub fn within_song(song: &Project, heard: &Project) -> bool {
    if !song_files(heard).is_subset(&song_files(song)) {
        return false;
    }
    let plugins: Vec<&Plugin> = song.tracks.values().flat_map(|t| &t.inserts).collect();
    let states: BTreeSet<&str> = plugins.iter().filter_map(|p| p.state.as_deref()).collect();
    heard.tracks.values().flat_map(|t| &t.inserts).all(|x| {
        plugins.iter().any(|p| {
            p.kind == x.kind
                && p.format == x.format
                && p.uid == x.uid
                && p.name == x.name
                && p.isolation == x.isolation
        }) && x.state.as_deref().is_none_or(|s| states.contains(s))
    })
}

fn denied(def: &CommandDef, why: &str) -> CmdError {
    CmdError::new(ErrorCode::Denied, format!("{}: {why}", def.name))
}
