//! Writing the history and the automatic save points (PRJ-022).
//!
//! An edit writes its state and the index; on a slow disk (a USB drive, a synced folder)
//! that takes long enough to stop the window. A session the screen holds hands these
//! writes to a thread of its own ([`Session::write_in_background`]): one job after another,
//! in the order they were made. A command-line run keeps them in its own thread (the
//! default), so its answer is only given once the files are written.
//!
//! What reads the files or writes the song itself (a save, a save as, a named version,
//! opening another song, closing) first waits for the thread ([`Session::flush_writes`]).
//! A write that fails is kept until [`Session::take_write_errors`] hands it over; one made
//! on the spot for an edit comes back in the edit's message instead.

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::CmdResult;
use crate::model::Project;
use crate::session::{AUTO_KEEP, Session};
use crate::store::{HistoryIndex, Manifest, Store, VersionInfo};

/// Failed writes kept for [`Session::take_write_errors`]; more than this are counted only.
const ERRORS_KEPT: usize = 20;

pub(super) enum Job {
    /// Saved cursor after adopting an external project; ordered after its step.
    Manifest {
        store: Store,
        manifest: Manifest,
        saved_step: u64,
    },
    /// A step: its state, then the index naming it, then the states it left behind go.
    /// `before` is the index cut back to the cursor, written first when the step replaces
    /// the steps that were ahead (so the old index never names a state written over).
    Step {
        store: Store,
        before: Option<HistoryIndex>,
        n: u64,
        state: Arc<Project>,
        index: HistoryIndex,
        remove: Vec<u64>,
    },
    /// The cursor moved (undo, redo, a jump) or steps were taken back: the index, then the
    /// states no longer named.
    Index {
        store: Store,
        index: HistoryIndex,
        remove: Vec<u64>,
    },
    /// An automatic save point: its file and the list, then the manifest counting it, then
    /// the oldest automatic points beyond [`AUTO_KEEP`] go.
    Version {
        store: Store,
        info: VersionInfo,
        state: Arc<Project>,
        manifest: Manifest,
    },
    /// A state alone.
    State {
        store: Store,
        n: u64,
        id: u64,
        state: Arc<Project>,
    },
    /// The first state of a history started afresh on open, and that it is the one saved: the
    /// step kept so far is one of the history before.
    Base {
        store: Store,
        n: u64,
        id: u64,
        state: Arc<Project>,
        manifest: Manifest,
    },
    /// The blobs no kept state points to go (after a save).
    Prune {
        store: Store,
        first: u64,
        last: u64,
        /// The states below `first` stay: one of them is still to be read.
        before: bool,
    },
}

fn run(job: Job) -> CmdResult<()> {
    match job {
        Job::Manifest {
            store,
            manifest,
            saved_step,
        } => {
            store.update_manifest(&manifest)?;
            store.write_saved_step(saved_step)?;
        }
        Job::Step {
            store,
            before,
            n,
            state,
            index,
            remove,
        } => {
            if let Some(b) = before {
                store.write_index(&b)?;
            }
            store.write_state(n, index.id(n), &state)?;
            store.write_index(&index)?;
            for abs in remove {
                store.remove_state(abs);
            }
        }
        Job::Index {
            store,
            index,
            remove,
        } => {
            store.write_index(&index)?;
            for abs in remove {
                store.remove_state(abs);
            }
        }
        Job::Version {
            store,
            info,
            state,
            manifest,
        } => {
            // Another process may have taken the number: the list gives the next free one.
            let added = store.add_version(number(&info), &info.name, info.kind, &state)?;
            let mut manifest = manifest;
            manifest.next_version = manifest.next_version.max(number(&added) + 1);
            store.count_version(&manifest)?;
            store.prune_auto(AUTO_KEEP)?;
        }
        Job::State {
            store,
            n,
            id,
            state,
        } => store.write_state(n, id, &state)?,
        Job::Base {
            store,
            n,
            id,
            state,
            manifest,
        } => {
            store.write_state(n, id, &state)?;
            // The manifest is every PC's: only the one whose step is in it writes it.
            if store.is_first() {
                store.count_version(&manifest)?;
            } else {
                store.write_saved_step(manifest.saved_step)?;
            }
        }
        Job::Prune {
            store,
            first,
            last,
            before,
        } => {
            // Only clearing up: the next save tries again.
            let _ = store.prune_blobs(first, last, before);
        }
    }
    Ok(())
}

/// Whether `next`, the job right after `job`, writes over all `job` would: the same state of
/// the same history again, with the index cut back first (a field turned on, UI-319). Then
/// `job` need not be written.
fn replaces(next: &Job, job: &Job) -> bool {
    match (next, job) {
        (
            Job::Step {
                store: a,
                before: Some(_),
                n: m,
                ..
            },
            Job::Step {
                store: b,
                n,
                remove,
                ..
            },
        ) => a.dir == b.dir && a.lane_id() == b.lane_id() && m == n && remove.is_empty(),
        _ => false,
    }
}

fn number(info: &VersionInfo) -> u64 {
    info.own_number().unwrap_or(0)
}

#[derive(Default)]
struct Shared {
    /// Jobs handed to the thread and not yet done.
    pending: Mutex<usize>,
    done: Condvar,
    errors: Mutex<Errors>,
    /// A write failed since the history was last written whole: the disk may lack a state or
    /// the index naming it, and the next save writes them again (UI-288).
    behind: AtomicBool,
    /// Waited before each job: a slow disk for the tests.
    delay: Mutex<Duration>,
}

#[derive(Default)]
struct Errors {
    kept: Vec<crate::error::CmdError>,
    /// Failed writes beyond [`ERRORS_KEPT`].
    more: usize,
}

impl Shared {
    fn wait_delay(&self) {
        let d = *self.delay.lock().unwrap_or_else(PoisonError::into_inner);
        if !d.is_zero() {
            thread::sleep(d);
        }
    }

    fn failed(&self, message: crate::error::CmdError) {
        self.behind.store(true, Ordering::Release);
        let mut e = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
        if e.kept.last() == Some(&message) {
            return;
        }
        if e.kept.len() < ERRORS_KEPT {
            e.kept.push(message);
        } else {
            e.more += 1;
        }
    }

    fn finish_one(&self) {
        #[cfg(any(test, feature = "test-io"))]
        {
            let last = *self.pending.lock().unwrap_or_else(PoisonError::into_inner) == 1;
            if last {
                // A held completion receipt must not hold the UI's memory-only
                // pending-count lock. Keep the count pending until release.
                let _ = crate::io_test::before("writer_complete", std::path::Path::new(""));
            }
        }
        let mut n = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        *n = n.saturating_sub(1);
        if *n == 0 {
            self.done.notify_all();
        }
    }
}

struct Thread {
    tx: mpsc::Sender<Job>,
    handle: JoinHandle<()>,
}

/// Where a session's writes go: done on the spot, or by a thread of its own.
#[derive(Default)]
pub(super) struct Writer {
    shared: Arc<Shared>,
    thread: Option<Thread>,
    /// The jobs of a session that may yet not be used, kept until it is ([`Writer::release`]).
    held: Mutex<Option<Vec<Job>>>,
}

pub(super) fn message(e: &crate::error::CmdError) -> String {
    format!("履歴を書き込めませんでした: {}", e.message)
}

impl Writer {
    pub(super) fn is_background(&self) -> bool {
        self.thread.is_some()
    }

    pub(super) fn set_background(&mut self, on: bool) {
        if on == self.is_background() {
            return;
        }
        if !on {
            self.stop();
            return;
        }
        let (tx, rx) = mpsc::channel::<Job>();
        let shared = self.shared.clone();
        let handle = thread::Builder::new()
            .name("xirius-history-writer".into())
            .spawn(move || {
                let mut queued = VecDeque::new();
                while let Some(job) = queued.pop_front().or_else(|| rx.recv().ok()) {
                    queued.extend(rx.try_iter());
                    if queued.front().is_some_and(|next| replaces(next, &job)) {
                        shared.finish_one();
                        continue;
                    }
                    shared.wait_delay();
                    match catch_unwind(AssertUnwindSafe(|| run(job))) {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => shared.failed(e),
                        Err(_) => {
                            shared.failed(crate::error::CmdError::io("履歴を書き込めませんでした"))
                        }
                    }
                    shared.finish_one();
                }
            });
        // Without a thread the writes are made on the spot, as before.
        if let Ok(handle) = handle {
            self.thread = Some(Thread { tx, handle });
        }
    }

    /// Hands a job over. On the spot, its error comes back; from the thread it comes later
    /// through [`Writer::take_errors`].
    pub(super) fn submit(&self, job: Job) -> CmdResult<()> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(jobs) = held.as_mut() {
            jobs.push(job);
            return Ok(());
        }
        drop(held);
        if let Some(t) = &self.thread {
            *self
                .shared
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner) += 1;
            match t.tx.send(job) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(job)) => {
                    // The thread is gone: write here.
                    self.shared.finish_one();
                    return self.run_here(job);
                }
            }
        }
        self.run_here(job)
    }

    /// Keeps the jobs from now on instead of writing them.
    pub(super) fn hold(&self) {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(Vec::new());
    }

    /// Writes the jobs kept since [`Writer::hold`]; false when one could not be (its error is
    /// kept, and the next save writes the history again).
    pub(super) fn release(&self) -> bool {
        let held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut done = true;
        for job in held.into_iter().flatten() {
            if let Err(e) = self.run_here(job) {
                self.keep_error(e);
                done = false;
            }
        }
        done
    }

    /// A job written on the spot: its error goes back to the caller, and the next save
    /// writes the history again.
    fn run_here(&self, job: Job) -> CmdResult<()> {
        self.shared.wait_delay();
        let done = run(job);
        if done.is_err() {
            self.mark_behind();
        }
        done
    }

    pub(super) fn pending(&self) -> bool {
        *self
            .shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            > 0
    }

    pub(super) fn has_errors(&self) -> bool {
        let errors = self
            .shared
            .errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !errors.kept.is_empty() || errors.more > 0
    }

    /// Waits until every job handed over is done.
    pub(super) fn flush(&self) {
        let n = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(any(test, feature = "test-io"))]
        if *n > 0 {
            let _ = crate::io_test::before("writer_pending", std::path::Path::new(""));
        }
        let _n = self
            .shared
            .done
            .wait_while(n, |n| *n > 0)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Keeps a failed write made on the spot whose caller has no answer to carry it in.
    pub(super) fn keep_error(&self, message: crate::error::CmdError) {
        self.shared.failed(message);
    }

    pub(super) fn take_errors(&self) -> Vec<crate::error::CmdError> {
        let mut e = self
            .shared
            .errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut out = std::mem::take(&mut e.kept);
        if e.more > 0 {
            out.push(crate::error::CmdError::io(format!(
                "ほかに {} 件の書き込みに失敗しました",
                e.more
            )));
            e.more = 0;
        }
        out
    }

    /// Whether a write failed since the last call (the history on the disk may be behind).
    pub(super) fn take_behind(&self) -> bool {
        self.shared.behind.swap(false, Ordering::AcqRel)
    }

    pub(super) fn mark_behind(&self) {
        self.shared.behind.store(true, Ordering::Release);
    }

    pub(super) fn set_delay(&self, d: Duration) {
        *self
            .shared
            .delay
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = d;
    }

    /// Lets the thread finish what it was given, and ends it.
    fn stop(&mut self) {
        if let Some(t) = self.thread.take() {
            drop(t.tx);
            let _ = t.handle.join();
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Session {
    /// Hands the history's and the automatic save points' writes to a thread of their own,
    /// so an edit returns before they reach the disk (the screen's session). Off, they are
    /// written before the command returns (the default).
    pub fn write_in_background(&mut self, on: bool) {
        self.writer.set_background(on);
    }

    pub fn writes_in_background(&self) -> bool {
        self.writer.is_background()
    }

    /// Writes handed to the thread and not done yet.
    pub fn writes_pending(&self) -> bool {
        self.writer.pending()
    }

    /// Waits until the writes handed to the thread are done.
    pub fn flush_writes(&self) {
        self.writer.flush();
    }

    /// The writes the thread could not make since the last call, oldest first.
    pub fn take_write_errors(&self) -> Vec<String> {
        self.writer.take_errors().iter().map(message).collect()
    }

    /// OS kinds are retained for the save warning (UI-288).
    pub fn take_write_failures(&self) -> Vec<crate::error::CmdError> {
        self.writer.take_errors()
    }

    /// Waits this long before each write, as a slow disk would (for the tests).
    #[doc(hidden)]
    pub fn simulate_slow_disk(&self, delay: Duration) {
        self.writer.set_delay(delay);
    }
}
