//! A rename on the disk that a step of the history carries (BRW-013): `file.rename` points the
//! song at the new name with a `clip.relink` whose `disk` names the rename, so moving across
//! that step (undo, redo, a jump in the history, discarding what was not saved) renames the
//! file or the folder back or again. When the disk cannot follow (the name to go back to is
//! taken, the file is gone), the history does not move either: the song never names a file
//! the disk does not have because of an undo.
//!
//! A path inside the song folder is kept relative to it, so a copy of the song made by
//! "save as" renames its own files.
//!
//! A song that comes from another PC (PRJ-036) takes the renames made there since it was saved:
//! going on from there, its first step carries them ([`TAKE_OVER`]); starting from what was
//! saved, they are made undone. Not all of what that PC did may have come, so the disk follows
//! as far as it can and the history moves all the same.

use super::*;
use crate::model::Project;

/// One rename the disk is to make, and how to say it.
struct Move {
    from: PathBuf,
    to: PathBuf,
    /// Left out when the disk cannot follow.
    may_skip: bool,
}

/// Renames in the order they were made, each the old name and the new.
pub(super) type Renames = Vec<(String, String)>;

/// The renames a step made, as `[{from, to}]` (empty for any other step).
fn of_step(step: &Step) -> Renames {
    if step.command != "clip.relink" && step.command != TAKE_OVER {
        return Vec::new();
    }
    step.args
        .get("disk")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m.get("from")?.as_str()?.to_string(),
                m.get("to")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

/// The renames inside the song's folder made between the step it was saved at and the one it is
/// at.
pub(super) fn since_saved(index: &crate::store::HistoryIndex, saved: u64) -> Renames {
    let (first, last) = (index.first, index.first + index.steps.len() as u64);
    let (saved, at) = (saved.clamp(first, last), index.cursor.clamp(first, last));
    let of = |a: u64, b: u64| {
        index.steps[(a - first) as usize..(b - first) as usize]
            .iter()
            .flat_map(of_step)
    };
    let mut out: Renames = if saved <= at {
        of(saved, at).collect()
    } else {
        let mut undone: Renames = of(at, saved).map(|(from, to)| (to, from)).collect();
        undone.reverse();
        undone
    };
    out.retain(|(from, to)| inside(from) && inside(to));
    out
}

/// Whether a path is a name in the song's folder.
fn inside(file: &str) -> bool {
    let p = Path::new(file);
    p.components().next().is_some()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// The files and folders `song` names in its own folder.
pub(super) fn names_inside(song: &Project) -> Vec<PathBuf> {
    crate::commands::remote::song_files(song)
        .into_iter()
        .filter(|f| inside(f))
        .map(PathBuf::from)
        .collect()
}

/// Those of `renames` that gave one of `names`, or a folder it is in, another name.
pub(super) fn that_moved(mut names: Vec<PathBuf>, renames: Renames) -> Renames {
    let mut out = Renames::new();
    for (from, to) in renames {
        let mut moved = false;
        for name in &mut names {
            if let Ok(rest) = name.strip_prefix(&from) {
                let new = Path::new(&to);
                *name = if rest.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(rest)
                };
                moved = true;
            }
        }
        if moved {
            out.push((from, to));
        }
    }
    out
}

/// Undoes `renames` on the disk, as far as it can.
pub(super) fn undo_in(dir: &Path, renames: &Renames) {
    for (from, to) in renames.iter().rev() {
        let m = Move {
            from: on_disk(to, Some(dir)),
            to: on_disk(from, Some(dir)),
            may_skip: true,
        };
        if m.possible() {
            let _ = fs::rename(&m.from, &m.to);
        }
    }
}

impl Move {
    fn possible(&self) -> bool {
        fs::symlink_metadata(&self.from).is_ok() && fs::symlink_metadata(&self.to).is_err()
    }
}

/// `file` on the disk: a relative one is in the song folder.
fn on_disk(file: &str, dir: Option<&Path>) -> PathBuf {
    let p = Path::new(file);
    match dir {
        Some(d) if p.is_relative() => std::path::absolute(d)
            .unwrap_or_else(|_| d.to_path_buf())
            .join(p),
        _ => p.to_path_buf(),
    }
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Whether two paths are one entry that a rename may change the case of (Windows and the Mac
/// ignore it).
fn case_only(a: &Path, b: &Path) -> bool {
    cfg!(any(windows, target_os = "macos"))
        && a != b
        && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

impl Session {
    /// Whether moving the history to `abs` crosses a step that renamed something on the disk.
    pub(super) fn moves_disk(&self, abs: u64) -> bool {
        !self.disk_moves(abs).is_empty()
    }

    /// The renames moving the history from where it is to `abs` makes, in order.
    fn disk_moves(&self, abs: u64) -> Vec<Move> {
        let h = &self.hist;
        let dir = self.store.as_ref().map(|s| s.dir.as_path());
        let mut out = Vec::new();
        if abs < h.cursor {
            for n in (abs.max(h.first) + 1..=h.cursor).rev() {
                let step = &h.steps[h.rel(n) - 1];
                for (from, to) in of_step(step).into_iter().rev() {
                    out.push(Move {
                        from: on_disk(&to, dir),
                        to: on_disk(&from, dir),
                        may_skip: step.command == TAKE_OVER,
                    });
                }
            }
        } else {
            for n in h.cursor + 1..=abs.min(h.last()) {
                let step = &h.steps[h.rel(n) - 1];
                for (from, to) in of_step(step) {
                    out.push(Move {
                        from: on_disk(&from, dir),
                        to: on_disk(&to, dir),
                        may_skip: step.command == TAKE_OVER,
                    });
                }
            }
        }
        out
    }

    /// What moving the history to `abs` renames on the disk, as `[{from, to}]` with full paths
    /// (empty when nothing): the screen follows it in its file lists.
    pub(super) fn disk_renames(&self, abs: u64) -> Vec<Value> {
        self.disk_moves(abs)
            .iter()
            .map(|m| json!({ "from": m.from.to_string_lossy(), "to": m.to.to_string_lossy() }))
            .collect()
    }

    /// Renames what the steps between here and `abs` renamed, back (undo) or again (redo). On
    /// an error the disk is left as it was and the history does not move.
    pub(super) fn move_disk(&self, abs: u64) -> CmdResult<()> {
        let back = abs < self.hist.cursor;
        let mut made: Vec<Move> = Vec::new();
        for m in self.disk_moves(abs) {
            if m.may_skip && !m.possible() {
                continue;
            }
            match rename(&m, back) {
                Ok(()) => made.push(m),
                Err(_) if m.may_skip => {}
                Err(e) => {
                    for done in made.iter().rev() {
                        let _ = fs::rename(&done.to, &done.from);
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

fn rename(m: &Move, back: bool) -> CmdResult<()> {
    let (old, new) = (name_of(&m.from), name_of(&m.to));
    let (cannot, not_done) = if back {
        (format!("名前を {new} に戻せません"), "取り消していません")
    } else {
        (
            format!("名前を {new} に変更できません"),
            "やり直していません",
        )
    };
    if fs::symlink_metadata(&m.from).is_err() {
        return Err(CmdError::not_found(format!(
            "{old} が見つからないため、{cannot}（{not_done}）"
        )));
    }
    if fs::symlink_metadata(&m.to).is_ok() && !case_only(&m.from, &m.to) {
        return Err(CmdError::conflict(format!(
            "{new} が既にあるため、{old} の{cannot}（{not_done}）"
        )));
    }
    fs::rename(&m.from, &m.to)
        .map_err(|e| CmdError::io(format!("{old} の{cannot}: {e}（{not_done}）")))
}
