//! Checkout decisions consume facts gathered by the driver under the index lock.
mod decision;
mod delay;
mod execute;
mod observe;
mod order;
mod plan;
mod preimages;
mod smudge;
pub use delay::Delayed;
pub use execute::{BatchWriter, Worktree, Written};
use fori_core::{HashKind, RepoPath};
use fori_diff::Item;
pub use order::{Disk, Mode, Refusal};
pub use plan::{Decision, Plan, plan};
pub use smudge::Smudge;

pub type Trees<H> = decision::Trees<Item<H>>;
pub type Change<H> = decision::Change<Item<H>>;

#[derive(Clone, Copy, Debug)]
pub struct PathState<'a, H: HashKind> {
    pub path: RepoPath<'a>,
    pub trees: Trees<H>,
    pub index: Option<Item<H>>,
    pub target: Option<Item<H>>,
    pub disk: Disk,
}

impl<H: HashKind> PathState<'_, H> {
    pub fn decide(self, mode: Mode) -> Result<Change<H>, Refusal> {
        decision::decide(self.trees, self.index, self.target, mode, self.disk, |a, b| a == b)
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
