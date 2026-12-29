//! Which history a session writes to when more than one process has the song open (PRJ-023).
//!
//! The screen and the `xirius` program (a command line, the AI's MCP server) may have one song
//! open at the same time. Each process takes a lane: an OS lock on `history/lanes/<k>.lock`,
//! held until the session closes and let go by the OS when the process dies. The first takes
//! lane 0, whose history is `history/`, as before; the others take the next free lane, whose
//! history is `history/lanes/<k>/`. So no process writes over another's steps, cuts them off
//! or clears up their states.
//!
//! A lane's marker (`session.lock` at the top for lane 0, in the lane's folder for the others)
//! is there while a process has the lane. Found by the one taking a lane no process holds, it
//! tells that the last one to have it went down without closing.
//!
//! The process that takes lane 0 closes the other lanes no process holds: where each got to is
//! kept as a version ([`VersionKind::OtherProcess`](crate::store::VersionKind)) when it differs
//! from the song as it opens, and the lane goes.
//!
//! A PC that came after the first to a folder a service keeps the same on several has its lanes
//! in a [`Place`] of its own (PRJ-036): no lock here reaches another PC.

use super::opening::io::{self as fs, File, TryLockError};
use std::path::{Path, PathBuf};

use crate::error::{CmdError, CmdResult};
use crate::session::LOCK;
use crate::store::{LANES, LaneId, Place, Store, list_dir, open_lock_inside};

/// Processes that may have one song open at the same time.
pub const MAX_LANES: u32 = 16;

/// A history lane this process holds (dropping it lets the lane go).
pub(crate) struct Lane {
    pub(crate) id: LaneId,
    /// `None` when no lock can be had here (a folder that cannot be written to): the session
    /// then goes by the markers alone.
    file: Option<File>,
}

fn lock_path(dir: &Path, lane: LaneId) -> PathBuf {
    lane.place
        .base(dir)
        .join(LANES)
        .join(format!("{}.lock", lane.k))
}

/// The file that is there while a process has `lane` (lane 0's is the `session.lock` at the top
/// of its place, the song's own for the first PC).
pub(crate) fn marker(dir: &Path, lane: LaneId) -> PathBuf {
    let base = lane.place.base(dir);
    if lane.k == 0 {
        base.join(LOCK)
    } else {
        base.join(LANES).join(lane.k.to_string()).join(LOCK)
    }
}

/// The lock of `lane`, when no process holds it.
pub(crate) fn try_hold(dir: &Path, lane: LaneId) -> std::io::Result<Option<File>> {
    let path = lock_path(dir, lane);
    let f = open_lock_inside(dir, &path)?;
    super::opening::before("try_lock", &path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Lane {
    /// The first lane of `place` in `dir` no process holds; with `first_only`, lane 0 or none
    /// (a new song folder).
    ///
    /// A lane whose lock cannot be asked for (a service holds the file) may be another process's:
    /// the next is taken, and nothing is written over that one's history.
    pub(crate) fn take(dir: &Path, place: Place, first_only: bool) -> CmdResult<Lane> {
        let mut held = false;
        let mut untold = Vec::new();
        for k in 0..MAX_LANES {
            let id = LaneId { place, k };
            match try_hold(dir, id) {
                Ok(Some(file)) => {
                    return Ok(Lane {
                        id,
                        file: Some(file),
                    });
                }
                Ok(None) => held = true,
                Err(e) => untold.push((id, e)),
            }
            // Two of them: it is not a file somebody holds, but a folder with no locks.
            if first_only || untold.len() == 2 {
                break;
            }
        }
        // With no locks no process has one either: it is told by the markers, which can be
        // written where a history can.
        if !held && let Some(&(id, _)) = untold.iter().find(|(id, _)| !marked(dir, *id)) {
            return Ok(Lane { id, file: None });
        }
        if let Some((id, e)) = untold.pop() {
            return Err(CmdError::io(format!(
                "{} を開けません: {e}",
                lock_path(dir, id).display()
            )));
        }
        Err(CmdError::conflict(format!(
            "ほかに {} のプロセスがこの曲を開いているため、開けません",
            if first_only { 1 } else { MAX_LANES }
        )))
    }

    /// Whether no other process can have the lane.
    pub(crate) fn is_locked(&self) -> bool {
        self.file.is_some()
    }

    /// Lets the lane go without removing its marker, as a process that went down would.
    pub(crate) fn drop_lock(&mut self) {
        self.file = None;
    }
}

/// Does the marker of `lane` name a process that runs? It is asked only where a lock cannot be:
/// another process may have got the number of one that went down.
fn marked(dir: &Path, lane: LaneId) -> bool {
    fs::read_to_string(marker(dir, lane))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .is_some_and(crate::recovery::pid_alive)
}

/// Does a process other than the one holding `own` have the song in `dir` open? Only the lock
/// files there are tried ([`lock_files`]): each may take a while on a slow drive. When it cannot
/// be told which there are, one may.
pub fn others_open(dir: &Path, own: Option<LaneId>) -> bool {
    lock_files(dir).map_or(true, |lanes| others_open_among(dir, own, &lanes))
}

/// [`others_open`] for one place: the other processes of the PC whose place it is.
pub(crate) fn others_here(dir: &Path, place: Place, own: Option<LaneId>) -> bool {
    lock_files_of(dir, place).map_or(true, |lanes| others_open_among(dir, own, &lanes))
}

/// Does a process of this PC hold a lane of `place`? Only one seen to: what cannot be told is
/// none.
pub(crate) fn held_here(dir: &Path, place: Place) -> bool {
    lock_files_of(dir, place).is_ok_and(|lanes| others_open_among(dir, None, &lanes))
}

/// Did a process go down in a lane of `place` with something not saved, and nobody has opened the
/// lane since? Its marker is still there, and no process holds the lane. What cannot be told
/// counts as one that did.
pub(crate) fn went_down(dir: &Path, place: Place) -> bool {
    let Ok(lanes) = lock_files_of(dir, place) else {
        return true;
    };
    lanes.into_iter().any(|l| {
        let store = Store::at(dir, l);
        !matches!(fs::there(&marker(dir, l)), Ok(false))
            && !others_open_among(dir, None, &[l])
            && match store.read_index() {
                Ok(Some(i)) => !matches!(store.saved_step(), Ok(Some(n)) if n == i.cursor),
                Ok(None) => false,
                Err(_) => true,
            }
    })
}

/// The lanes with a lock file in `dir`: a process holds a lane through its file, so those are
/// all [`others_open_among`] has to try. A lane taken first after this has a file this did not
/// see (and the folder `history/lanes` is changed).
pub fn lock_files(dir: &Path) -> CmdResult<Vec<LaneId>> {
    let mut all = Vec::new();
    for place in Store::places(dir)? {
        all.extend(lock_files_of(dir, place)?);
    }
    Ok(all)
}

fn lock_files_of(dir: &Path, place: Place) -> CmdResult<Vec<LaneId>> {
    let mut lanes: Vec<u32> = list_dir(&place.base(dir).join(LANES))?
        .into_iter()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_suffix(".lock")?.parse::<u32>().ok()
        })
        .filter(|&k| k < MAX_LANES)
        .collect();
    lanes.sort_unstable();
    Ok(lanes.into_iter().map(|k| LaneId { place, k }).collect())
}

/// [`others_open`], trying the lock files of `lanes` ([`lock_files`] read before).
pub fn others_open_among(dir: &Path, own: Option<LaneId>, lanes: &[LaneId]) -> bool {
    lanes.iter().filter(|&&l| Some(l) != own).any(|&l| {
        LOCKS_TRIED.with(|n| n.set(n.get() + 1));
        let path = lock_path(dir, l);
        match fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => match f.try_lock() {
                Ok(()) => false,
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Error(_)) => marked(dir, l),
            },
            Err(e) => !fs::none_there(e.kind()) && marked(dir, l),
        }
    })
}

thread_local! {
    static LOCKS_TRIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many lock files [`others_open`] has tried on this thread: what looking for another
/// process opens, counted (the tests of REC-026, as [`crate::store::files_read`]).
pub fn locks_tried() -> u64 {
    LOCKS_TRIED.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder where a lock file should be: nobody can open it.
    #[test]
    fn a_lane_whose_lock_cannot_be_asked_for_is_told_by_its_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let at = |k| LaneId {
            place: Place::Song,
            k,
        };
        let block = |k: u32| fs::create_dir_all(dir.join(LANES).join(format!("{k}.lock"))).unwrap();
        let mark = |k| {
            let path = marker(dir, at(k));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, std::process::id().to_string()).unwrap();
        };
        let take = |first_only| {
            let lane = Lane::take(dir, Place::Song, first_only);
            lane.map(|l| (l.id.k, l.is_locked()))
                .map_err(|e| e.to_string())
        };
        block(0);
        // Somebody may have the first: the next can be had for sure.
        assert_eq!(take(false), Ok((1, true)));
        assert!(!others_open(dir, None));
        fs::remove_file(lock_path(dir, at(1))).unwrap();
        block(1);
        assert_eq!(take(false), Ok((0, false)), "no locks here, and no marker");
        mark(0);
        assert!(others_open(dir, None));
        assert!(!others_open(dir, Some(at(0))));
        assert_eq!(take(false), Ok((1, false)));
        assert!(take(true).is_err());
        mark(1);
        assert!(take(false).is_err(), "both are somebody's");
    }

    #[test]
    fn another_process_is_looked_for_in_the_lock_files_there_are_only() {
        let dir = std::env::temp_dir().join(format!("xirius-lane-locks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        assert!(lock_files(&dir).unwrap().is_empty());
        let at = |k| LaneId {
            place: Place::Song,
            k,
        };
        let held = try_hold(&dir, at(3)).unwrap().unwrap();
        drop(try_hold(&dir, at(0)).unwrap().unwrap());
        fs::write(dir.join(LANES).join("blobs.lock"), b"").unwrap();
        let lanes = lock_files(&dir).unwrap();
        assert_eq!(lanes, [at(0), at(3)]);
        let before = locks_tried();
        assert!(others_open_among(&dir, None, &lanes));
        assert!(!others_open_among(&dir, Some(at(3)), &lanes));
        assert_eq!(
            locks_tried() - before,
            2 + 1,
            "the files there are, but its own"
        );
        let before = locks_tried();
        assert!(others_open(&dir, Some(at(0))));
        assert_eq!(locks_tried() - before, 1, "lane 3's");
        drop(held);
        assert!(!others_open_among(&dir, None, &lanes));
        let _ = fs::remove_dir_all(&dir);
    }
}
