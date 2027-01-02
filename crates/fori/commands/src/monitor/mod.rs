//! One observation per driver. Only the client combines the provider's
//! interval with evidence from a previous whole-worktree scan.
mod git;
mod private;
mod refresh;
mod state;
mod summary;

use crate::{stage::Snapshot, working::Updates};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object, watch::Cursor};
use fori_index::{
    Comparison,
    changes::{Changes, Coverage, MonitorUpdate},
};
use fori_repo::Repository;
use fori_work::{Scan, Untracked};
use state::State;

pub(crate) enum Pass {
    Refresh,
    Stage { start: usize },
}

#[derive(Default)]
pub(crate) struct Observation {
    pub(crate) reuse: bool,
    pub(crate) active: bool,
    pub(crate) sparse_event: bool,
    baseline: Option<(State, Cursor)>,
    update: Option<MonitorUpdate>,
    force: bool,
    private: bool,
    partial: Option<refresh::Refresh>,
}

pub(crate) fn query<H: HashKind>(repo: &Repository, base: &Snapshot<H>) -> Result<Observation> {
    let old = base.index.monitor();
    let git = git::Git::configured(repo)?;
    if base.index.shared_base().is_some() {
        if git.is_some() {
            return Err(Error::unsupported("split index with fsmonitor"));
        }
        // A private marker for one file cannot cover the shared base.
        return Ok(Observation::default());
    }
    let private = git.is_none() && repo.config.boolean("fori.watch", false)?;
    if git.is_none() && !private {
        return Ok(if old.is_some() {
            Observation { update: Some(base.index.monitor_update(None)?), force: true, ..Observation::default() }
        } else {
            Observation::default()
        });
    }
    let root = repo.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
    if let Some(provider) = git {
        let coverage = provider.since(root, old.map(|m| m.token()));
        let state = State::bind(repo, base, true);
        let saved = state.as_ref().and_then(State::read);
        // The Git cursor is always the one in this exact DIRC. The private
        // witness stores only a marker for this provider, not a second FSMN.
        let marker = Cursor { epoch: 0, position: 0 };
        let reuse = old.is_some_and(|m| !m.token().is_empty())
            && saved == Some(marker)
            && matches!(&coverage, Coverage::Delta { events, .. } if events.is_empty());
        if !reuse
            && saved.is_some()
            && let Some(state) = &state
        {
            state.retire();
        }
        trace("git", &coverage, reuse);
        let force = old.is_none()
            || match &coverage {
                Coverage::Full(_) => old.is_some_and(|m| base.index.slots().any(|s| m.valid(s))),
                Coverage::Delta { events, .. } => events.iter().take(101).count() > 100,
            };
        let baseline =
            if old.is_some() && matches!(coverage, Coverage::Delta { .. }) { state.map(|s| (s, marker)) } else { None };
        let update = if reuse {
            None
        } else {
            Some(base.index.after_monitor(&coverage, repo.config.boolean("core.ignorecase", false)?)?)
        };
        let sparse_event = base.index.has_sparse_directories() && below_sparse_directory(base, &coverage)?;
        Ok(Observation { reuse, active: true, baseline, update, force, sparse_event, ..Observation::default() })
    } else {
        let state = State::bind(repo, base, false);
        let saved = state.as_ref().and_then(|s| s.read_private(base.index.as_bytes()));
        let coverage = private::Client(&repo.layout.git_dir).since(root, saved.as_ref().map(|saved| &saved.cursor));
        let partial = match (&coverage, saved) {
            (Coverage::Delta { events, .. }, Some(saved)) => refresh::Refresh::plan(repo, base, saved, events),
            _ => None,
        };
        let reuse = old.is_none() && partial.as_ref().is_some_and(refresh::Refresh::reuse);
        trace("private", &coverage, reuse);
        let baseline = state.zip(coverage.through().copied());
        let update = if old.is_some() { Some(base.index.monitor_update(None)?) } else { None };
        Ok(Observation {
            reuse,
            active: true,
            baseline,
            update,
            force: old.is_some(),
            private: true,
            partial,
            ..Observation::default()
        })
    }
}

fn below_sparse_directory<H: HashKind>(base: &Snapshot<H>, coverage: &Coverage<Vec<u8>>) -> Result<bool> {
    use fori_index::changes::Event;
    let Coverage::Delta { events, .. } = coverage else { return Ok(false) };
    for event in events.iter() {
        let (Event::Path(path) | Event::Directory(path)) = event;
        // A collapsed ancestor is the row immediately before the insertion
        // point for path/. The directory itself does not require expansion.
        if let Some(pos) = base.index.directory(path).start.checked_sub(1)
            && let Some(slot) = base.index.slot(pos)
        {
            let name = base.index.path(slot)?;
            if name.ends_with(b"/") && path.starts_with(name) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn trace<T>(provider: &str, coverage: &Coverage<T>, reuse: bool) {
    if std::env::var_os("FORI_TRACE_WATCH").is_some() {
        let interval = match coverage {
            Coverage::Full(None) => "unavailable",
            Coverage::Full(Some(_)) => "full",
            Coverage::Delta { events, .. } if events.is_empty() => "empty",
            Coverage::Delta { .. } => "changed",
        };
        eprintln!("watch {provider} {interval} reuse={reuse}");
    }
}

impl Observation {
    /// A valid bit from the original DIRC may have been revoked by this query.
    pub(crate) fn still_valid(&self, slot: fori_index::Slot) -> bool {
        self.update.as_ref().is_some_and(|update| update.valid(slot))
    }

    pub(crate) fn scan<H: HashKind>(&mut self, repo: &Repository, base: &Snapshot<H>, mode: Untracked) -> Result<Scan> {
        match self.baseline.as_mut().and_then(|(state, _)| state.rules.take()) {
            Some(rules) => {
                let (scan, local_rules) = fori_work::scan_with_ignore(repo, &base.index, mode, rules)?;
                if !local_rules
                    && let Some((state, _)) = self.baseline.take()
                    && matches!(mode, Untracked::Normal | Untracked::All | Untracked::BelowPrefix)
                {
                    state.retire();
                }
                Ok(scan)
            }
            None => fori_work::scan(repo, &base.index, mode),
        }
    }

    pub(crate) fn scope(&self) -> fori_work::ScanScope<'_> {
        self.partial.as_ref().map_or_else(fori_work::ScanScope::default, refresh::Refresh::scope)
    }

    pub(crate) fn scan_incremental<H: HashKind>(
        &mut self,
        repo: &Repository,
        base: &Snapshot<H>,
        mode: Untracked,
        partial: bool,
    ) -> Result<Scan> {
        if partial
            && self.scope().active()
            && let Some((state, _)) = &self.baseline
            && let Some(rules) = state.rules.clone()
            && let Ok((scan, true)) = match mode {
                Untracked::No => fori_work::scan_scoped(repo, &base.index, mode, self.scope()).map(|scan| (scan, true)),
                Untracked::Normal | Untracked::All => {
                    fori_work::scan_scoped_with_ignore(repo, &base.index, mode, rules, self.scope())
                }
                _ => Ok((Scan::default(), false)),
            }
            && !scan.tracked.iter().flatten().any(|f| f.nlink > 1)
        {
            if std::env::var_os("FORI_TRACE_WATCH").is_some() {
                eprintln!("watch private partial");
            }
            return Ok(scan);
        }
        self.partial = None;
        self.scan(repo, base, mode)
    }

    pub(crate) fn remember<H: HashKind>(
        &self,
        repo: &Repository,
        base: &Snapshot<H>,
        scan: &Scan,
        mode: Untracked,
        clean: bool,
    ) -> Result<()> {
        if let Some((state, cursor)) = &self.baseline {
            if self.private {
                if matches!(mode, Untracked::Normal | Untracked::All) {
                    refresh::Refresh::remember(self.partial.as_ref(), state, *cursor, repo, base, scan)?;
                }
            } else if clean && mode != Untracked::No && state::ordinary(base, scan) {
                let _ = state.save(*cursor);
            }
        }
        Ok(())
    }

    /// A failed optional lock leaves both the token and its bits untouched.
    /// A partial observation cannot clear any unexamined dirty slot.
    pub(crate) fn apply<H: HashKind>(
        self,
        repo: &Repository,
        base: &Snapshot<H>,
        scan: &Scan,
        pass: Pass,
        updates: &mut Updates<H>,
    ) -> Result<()> {
        let Some(mut update) = self.update else { return Ok(()) };
        updates.force_write |= self.force;
        if update.enabled() {
            let start = match pass {
                Pass::Refresh => 0,
                Pass::Stage { start } => start,
            };
            let policy = repo.policies()?.stat;
            let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
            for (slot, actual) in base.index.slots().skip(start).zip(&scan.tracked) {
                let Some(file) = actual else {
                    update.invalidate(slot)?;
                    continue;
                };
                let e = base.index.entry(slot)?;
                if e.stage == 0
                    && e.mode != 0o160000
                    && !e.flags.intent_to_add
                    && !e.flags.skip_worktree
                    && !e.flags.assume_valid
                    // Git stages with DIFF_RACY_IS_MODIFIED. Even an equal
                    // rehash then leaves an invalidated racy entry dirty;
                    // only a refresh certifies it for the next reader.
                    && (!e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
                        || update.valid(slot)
                        || (matches!(pass, Pass::Refresh) && updates.has_compared(slot)))
                    && e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false) == Comparison::Clean
                {
                    updates.force_write |= !update.valid(slot);
                    update.checked(slot)?;
                } else {
                    update.invalidate(slot)?;
                }
            }
        }
        updates.monitor = Some(update);
        Ok(())
    }
}
