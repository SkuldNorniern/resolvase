//! undo and redo per buffer. every step has an id, so "saved" means a
//! step, not a stack length.

use crate::edit::{Change, Meta};

/// one undo step: changes in apply order.
#[derive(Clone, Debug)]
pub(crate) struct Step {
    pub id: u64,
    pub changes: Vec<Change>,
    /// a later commit may fold into this step.
    pub open: bool,
    /// caller values for undoing and redoing this step.
    pub before: Option<Meta>,
    pub after: Option<Meta>,
}

impl Step {
    /// text bytes this step keeps for undo and redo.
    fn bytes(&self) -> usize {
        self.changes
            .iter()
            .map(|c| c.deleted.len() + c.inserted.len())
            .sum()
    }
}

/// how much undo a buffer keeps. the oldest steps go first. the newest
/// step always stays, so one huge edit can still be undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryLimit {
    /// most undo steps kept.
    pub steps: usize,
    /// most text bytes kept across undo steps.
    pub bytes: usize,
}

impl Default for HistoryLimit {
    fn default() -> Self {
        Self {
            steps: 10_000,
            bytes: 64 << 20,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    next_id: u64,
    saved: u64,
    /// state under the oldest kept step. root until old steps are dropped.
    base: u64,
    /// bytes held by `undo`.
    undo_bytes: usize,
    limit: HistoryLimit,
}

impl History {
    fn take_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// id of the state the text is in now.
    pub fn state(&self) -> u64 {
        self.undo.last().map_or(self.base, |s| s.id)
    }

    /// marks a state as what is on disk. it may be an older state than
    /// now, when a save took its snapshot before more edits came in.
    pub fn mark_saved(&mut self, state: u64) {
        self.saved = state;
    }

    pub fn is_saved(&self) -> bool {
        self.state() == self.saved
    }

    /// records a commit. `join` folds it into the last step if that one is open.
    pub fn record(&mut self, changes: Vec<Change>, join: bool, meta: (Option<Meta>, Option<Meta>)) {
        self.redo.clear();
        let id = self.take_id();
        let added: usize = changes
            .iter()
            .map(|c| c.deleted.len() + c.inserted.len())
            .sum();
        self.undo_bytes += added;
        match self.undo.last_mut() {
            Some(last) if join && last.open => {
                last.changes.extend(changes);
                // the run keeps its first before and takes the newest after
                if meta.1.is_some() {
                    last.after = meta.1;
                }
                // new content, new id, so an old saved mark can't match it
                last.id = id;
            }
            _ => self.undo.push(Step {
                id,
                changes,
                open: join,
                before: meta.0,
                after: meta.1,
            }),
        }
        self.trim();
    }

    pub fn limit(&self) -> HistoryLimit {
        self.limit
    }

    pub fn set_limit(&mut self, limit: HistoryLimit) {
        self.limit = limit;
        self.trim();
    }

    /// drops the oldest steps past the limit. the state under a dropped
    /// step becomes the base, so a save made there still reads as saved.
    fn trim(&mut self) {
        let mut cut = 0;
        while self.undo.len() - cut > 1
            && (self.undo.len() - cut > self.limit.steps || self.undo_bytes > self.limit.bytes)
        {
            let step = &self.undo[cut];
            self.undo_bytes -= step.bytes();
            self.base = step.id;
            cut += 1;
        }
        self.undo.drain(..cut);
    }

    /// stops the last step from taking more joins.
    pub fn close(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.open = false;
        }
    }

    /// changes that undo the last step, in apply order.
    pub fn undo(&mut self) -> Option<(Vec<Change>, Option<Meta>)> {
        let mut step = self.undo.pop()?;
        self.undo_bytes -= step.bytes();
        step.open = false;
        let back = step.changes.iter().rev().map(Change::inverted).collect();
        let meta = step.before.clone();
        self.redo.push(step);
        Some((back, meta))
    }

    /// changes that redo the last undone step, in apply order.
    pub fn redo(&mut self) -> Option<(Vec<Change>, Option<Meta>)> {
        let step = self.redo.pop()?;
        let forward = step.changes.clone();
        self.undo_bytes += step.bytes();
        let meta = step.after.clone();
        self.undo.push(step);
        Some((forward, meta))
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}
