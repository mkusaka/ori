//! Checkout decisions consume facts gathered by the driver under the index lock.
mod delay;
mod execute;
mod order;
mod plan;
mod preimages;
mod smudge;
pub use delay::Delayed;
pub use execute::{BatchWriter, Worktree, Written};
use fori_core::{HashKind, RepoPath};
use fori_diff::Item;
pub use plan::{Decision, Plan, plan};
pub use smudge::Smudge;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disk {
    Missing,
    Clean,
    Modified,
    Untracked,
    Ignored,
    /// All children have their own removal decisions; no other contents remain.
    VacatedDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    IndexOnly,
    Protect { overwrite_ignored: bool },
    Discard,
}

#[derive(Clone, Copy, Debug)]
pub enum Trees<H: HashKind> {
    One,
    Two {
        old: Option<Item<H>>,
        initial: bool,
    },
    Three {
        base: Option<Item<H>>,
        ours: Option<Item<H>>,
        ours_directory: bool,
        theirs_directory: bool,
        aggressive: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct PathState<'a, H: HashKind> {
    pub path: RepoPath<'a>,
    pub trees: Trees<H>,
    pub index: Option<Item<H>>,
    pub target: Option<Item<H>>,
    pub disk: Disk,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Staged,
    Modified,
    Untracked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change<H: HashKind> {
    Keep,
    Replace(Option<Item<H>>),
    Conflict { base: Option<Item<H>>, ours: Option<Item<H>>, theirs: Option<Item<H>> },
}

impl<H: HashKind> PathState<'_, H> {
    // The staged deletion case is distinct from an initial checkout with no index.
    fn resolve(self) -> Result<Change<H>, Refusal> {
        let Self { trees, index, target, .. } = self;
        match trees {
            Trees::One => Ok(Change::Replace(target)),
            Trees::Two { old, initial } => {
                if initial && index.is_none() && target.is_some() {
                    Ok(Change::Replace(target))
                } else if old == target || index == target {
                    Ok(Change::Keep)
                } else if index == old {
                    Ok(Change::Replace(target))
                } else {
                    Err(Refusal::Staged)
                }
            }
            Trees::Three { base, ours, ours_directory, theirs_directory, aggressive } => {
                // Only a fast-forward can also accept an index already at theirs.
                let forward = target.is_some() && !ours_directory && ours == base && ours != target;
                if index.is_some() && index != ours && !(forward && index == target) {
                    return Err(Refusal::Staged);
                }
                if forward {
                    Ok(Change::Replace(target))
                } else if ours.is_some() && (ours == target || (!theirs_directory && base == target)) {
                    Ok(Change::Replace(ours))
                } else if base.is_none() && ours.is_none() && target.is_none() {
                    Ok(Change::Keep)
                } else if aggressive
                    && ((ours.is_none() && (target.is_none() || target == base)) || (target.is_none() && ours == base))
                {
                    Ok(Change::Replace(None))
                } else {
                    Ok(Change::Conflict { base, ours, theirs: target })
                }
            }
        }
    }

    pub fn decide(self, mode: Mode) -> Result<Change<H>, Refusal> {
        let change = self.resolve()?;
        match change {
            Change::Keep => return Ok(change),
            Change::Replace(next) if self.index == next => {
                if mode == Mode::Discard && next.is_some() && self.disk != Disk::Clean {
                    return Ok(change);
                }
                return Ok(Change::Keep);
            }
            _ => {}
        }
        if let Mode::Protect { overwrite_ignored } = mode {
            match self.disk {
                Disk::Modified => return Err(Refusal::Modified),
                Disk::Untracked => return Err(Refusal::Untracked),
                Disk::Ignored if !overwrite_ignored => return Err(Refusal::Untracked),
                _ => {}
            }
        }
        Ok(change)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod decisions {
    use super::*;
    use fori_core::{Id, Sha1};

    const PROTECT: Mode = Mode::Protect { overwrite_ignored: true };

    fn file(byte: u8) -> Item<Sha1> {
        Item { mode: 0o100644, id: Id::from_bytes(&[byte; 20]).unwrap_or_else(Id::null) }
    }

    #[test]
    fn switching_preserves_staged_deletions_except_on_first_checkout() {
        let a = Some(file(1));
        let mut state = PathState {
            path: RepoPath::new(b"p").unwrap(),
            trees: Trees::Two { old: a, initial: false },
            index: None,
            target: a,
            disk: Disk::Missing,
        };
        assert_eq!(state.decide(PROTECT), Ok(Change::Keep));
        state.target = Some(file(2));
        assert_eq!(state.decide(PROTECT), Err(Refusal::Staged));
        state.trees = Trees::Two { old: a, initial: true };
        assert_eq!(state.decide(PROTECT), Ok(Change::Replace(state.target)));
    }

    #[test]
    fn local_edits_only_block_writes() {
        let a = Some(file(1));
        let mut state = PathState {
            path: RepoPath::new(b"p").unwrap(),
            trees: Trees::Two { old: a, initial: false },
            index: a,
            target: Some(file(2)),
            disk: Disk::Modified,
        };
        assert_eq!(state.decide(PROTECT), Err(Refusal::Modified));
        state.index = state.target;
        assert_eq!(state.decide(PROTECT), Ok(Change::Keep));
        state.trees = Trees::One;
        assert_eq!(state.decide(Mode::Discard), Ok(Change::Replace(state.target)));
    }

    #[test]
    fn plan_orders_removals_and_shares_directories() {
        let paths: &[&[u8]] = &[b"a", b"b/c/d", b"b/c/e", b"b/f"];
        let states = paths.iter().map(|p| PathState {
            path: RepoPath::new(p).unwrap(),
            trees: Trees::One,
            index: Some(file(1)),
            target: Some(file(2)),
            disk: Disk::Clean,
        });
        let Decision::Ready(plan) = plan(states, PROTECT).unwrap() else { panic!("clean plan rejected") };
        let dirs: Vec<_> = plan.directories.into_iter().map(RepoPath::as_bytes).collect();
        assert_eq!(dirs, [&b"b"[..], b"b/c"]);
        let order: Vec<_> = plan.removals.into_iter().map(RepoPath::as_bytes).collect();
        assert_eq!(order, [&b"b/c/d"[..], b"b/c/e", b"b/f", b"a"]);
        assert!(plan.files.iter().map(|(path, _)| path.as_bytes()).eq(paths.iter().copied()));
    }

    #[test]
    fn three_way_keeps_stages_for_divergent_edits() {
        let base = Some(file(1));
        let ours = Some(file(2));
        let theirs = Some(file(3));
        let state = PathState {
            path: RepoPath::new(b"f").unwrap(),
            index: ours,
            target: theirs,
            disk: Disk::Clean,
            trees: Trees::Three { base, ours, ours_directory: false, theirs_directory: false, aggressive: true },
        };
        assert_eq!(state.decide(PROTECT), Ok(Change::Conflict { base, ours, theirs }));
    }

    #[test]
    fn protect_ignored_is_independent_of_force() {
        let mut state = PathState {
            path: RepoPath::new(b"p").unwrap(),
            trees: Trees::One,
            index: None,
            target: Some(file(1)),
            disk: Disk::Ignored,
        };
        assert_eq!(state.decide(PROTECT), Ok(Change::Replace(state.target)));
        assert_eq!(state.decide(Mode::Protect { overwrite_ignored: false }), Err(Refusal::Untracked));
        state.disk = Disk::Untracked;
        assert_eq!(state.decide(PROTECT), Err(Refusal::Untracked));
    }
}
