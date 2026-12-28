//! Which step of the history the song was last saved at (PRJ-032, PRJ-033).
//!
//! A step is known by its number, and the number of a step undone goes to the next edit. So once
//! the state saved leaves the history, no step is the saved one ([`NO_STEP`]): the edit that
//! gets its number is not saved.

use super::*;

/// [`Session::saved_step`] of a song whose saved state is no step of its history: no step gets
/// there. One that a manifest (TOML) can hold.
const NO_STEP: u64 = i64::MAX as u64;

/// How many of the last saves are read to tell whether a state was one.
pub(super) const SAVES: usize = 8;

/// The song without what is written into a state after it was made, by no edit of a person's:
/// what the next id is, the record arm that follows the selection, and the plugins' own states
/// and values. A built-in device has none of its own: its values are edits.
pub(super) fn bare(p: &Project) -> Project {
    let mut p = p.clone();
    p.next_id = 0;
    p.ara = Default::default();
    let own = |x: &crate::model::Plugin| {
        x.format != "builtin" && (x.state.is_some() || !x.params.is_empty())
    };
    for t in p.tracks.values_mut() {
        if !(t.armed || t.monitor || t.inserts.iter().any(own)) {
            continue;
        }
        let t = Arc::make_mut(t);
        t.armed = false;
        t.monitor = false;
        for x in t.inserts.iter_mut().filter(|x| own(x)) {
            x.state = None;
            x.params.clear();
        }
    }
    p
}

/// Do the two differ in no edit of a person's?
fn same_edits(a: &Project, b: &Project) -> bool {
    a == b || bare(a) == bare(b)
}

/// The versions the saves left, newest first.
pub(super) fn saves(versions: &[VersionInfo]) -> impl Iterator<Item = &VersionInfo> {
    versions
        .iter()
        .rev()
        .filter(|v| v.kind == VersionKind::Named && v.name == SAVE_NAME)
}

/// The step a song opened from the disk was last saved at. `written` is the number kept there,
/// `versions` the list of the PC the history is of, and `saved` what `project.json` holds.
pub(super) fn step_on_open(
    store: &Store,
    written: Option<u64>,
    versions: &[VersionInfo],
    hist: &History,
    current: &Project,
    saved: &Project,
) -> u64 {
    let Some(n) = written else {
        return hist.first;
    };
    // The step did not get to the disk: a later one would take its number.
    if n > hist.last() {
        return NO_STEP;
    }
    // An Xirius that went by the number alone called an edit saved that is in no save. A state
    // that is in one is only older than a file written since. Another process's lane is left
    // as it is: where it got to is kept as a version when it closes.
    let reused = store.lane_id().k == 0
        && n == hist.cursor
        && !same_edits(current, saved)
        && !saves(versions).take(SAVES).any(|v| {
            store
                .read_listed_version(v)
                .is_ok_and(|p| same_edits(&p, current))
        });
    if reused { NO_STEP } else { n }
}

/// The step the operations not saved are counted from. When the state saved is no longer in the
/// history, they are the ones made since the last save.
pub(super) fn count_from(saved_step: u64, versions: &[VersionInfo], hist: &History) -> u64 {
    if saved_step <= hist.last() {
        return saved_step;
    }
    let Some(save) = saves(versions).next() else {
        return hist.first;
    };
    let before = hist.steps.iter().rev().find(|s| s.at_ms <= save.created_ms);
    before.map_or(hist.first, |s| s.n)
}

impl Session {
    /// The steps after `n` are about to leave the history, and their numbers go to others: when
    /// the saved one is among them, no step is saved any more. The disk is told first, so it
    /// never calls the step that takes the number saved.
    pub(super) fn let_go_of_saved_after(&mut self, n: u64) -> CmdResult<()> {
        if self.saved_step <= n || self.saved_step > self.hist.last() {
            return Ok(());
        }
        self.saved_step = NO_STEP;
        if self.store.is_some() {
            self.queue_manifest()?;
        }
        Ok(())
    }

    /// The song's file was written, and the save did not come to its end.
    pub(super) fn no_step_is_saved(&mut self) {
        self.saved_step = NO_STEP;
        // What failed is told already; the disk has the step saved before, which is not this one.
        let _ = self.write_manifest();
    }

    fn has_step(&self, n: u64) -> bool {
        (self.hist.first..=self.hist.last()).contains(&n)
    }

    /// Goes to the step last saved, and to what `project.json` holds (`saved`) where that step
    /// differs from it or is no longer in the history.
    pub(super) fn go_to_saved(&mut self, saved: &Arc<Project>) -> CmdResult<()> {
        if self.hist.cursor != self.saved_step && self.has_step(self.saved_step) {
            self.jump(self.saved_step)?;
        }
        if self.hist.cursor == self.saved_step {
            if *self.current != **saved {
                let mut base = (**saved).clone();
                base.next_id = base.next_id.max(self.hist.id_floor);
                // Another state than the one the steps after it went on from.
                *self.hist.id(self.hist.cursor) = new_state_id();
                let made = self.hist.rel(self.hist.cursor).checked_sub(1);
                if let Some(step) = made.and_then(|i| self.hist.steps.get_mut(i)) {
                    step.from_file = true;
                }
                self.amend(|p| *p = base)?;
                self.persist_cursor();
            }
        } else if *self.current == **saved {
            self.saved_step = self.hist.cursor;
            self.write_manifest()?;
        } else {
            let mut base = (**saved).clone();
            base.next_id = base.next_id.max(self.hist.id_floor);
            let changes = diff(&self.current, &base);
            self.push_step(base, RELOAD, json!({}), &Author::Human, changes.summary());
            self.saved_step = self.hist.cursor;
            self.write_manifest()?;
        }
        self.saved = Some(self.current.clone());
        Ok(())
    }
}
