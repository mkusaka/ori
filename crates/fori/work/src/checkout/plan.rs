use super::decision::Change as Resolution;
#[cfg(verus_only)]
use super::order::allowed;
use super::order::{Disk, Mode};
#[cfg(not(verus_only))]
use super::{Change, PathState, Refusal};
#[cfg(not(verus_only))]
use fori_core::{Error, HashKind, RepoPath, Result};
#[cfg(not(verus_only))]
use fori_diff::Item;
#[cfg(not(verus_only))]
use std::cmp::Reverse;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
#[derive(Debug)]
pub struct Plan<'a, H: HashKind> {
    pub removals: Vec<RepoPath<'a>>,
    /// Preflight identities in final removal order, when the planner observed them.
    pub expected: Vec<Option<crate::FileStat>>,
    /// Deleted tracked leaves already absent on disk. Prune empty parents
    /// without unlinking anything which has since appeared at the leaf.
    pub prune_only: Vec<RepoPath<'a>>,
    pub directories: Vec<RepoPath<'a>>,
    pub files: Vec<(RepoPath<'a>, Item<H>)>,
    pub edits: Vec<(RepoPath<'a>, Change<H>)>,
}

#[cfg(not(verus_only))]
impl<'a, H: HashKind> Plan<'a, H> {
    /// Align index and directory observations with removals sorted deepest first.
    pub fn expect_removals(&mut self, mut observed: Vec<(RepoPath<'_>, crate::FileStat)>) -> Result<()> {
        if self.removals.iter().eq(observed.iter().map(|(path, _)| path)) {
            self.expected = observed.into_iter().map(|(_, stat)| Some(stat)).collect();
        } else if !observed.is_empty() {
            observed.sort_unstable_by_key(|(path, _)| *path);
            if observed.windows(2).any(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1) {
                return Err(Error::invalid("worktree changed during checkout planning"));
            }
            self.expected = self
                .removals
                .iter()
                .map(|name| observed.binary_search_by_key(name, |(path, _)| *path).ok().map(|i| observed[i].1))
                .collect();
        }
        Ok(())
    }

    /// Include preflighted obstructions outside the tree/index union.
    pub fn displace(&mut self, names: impl IntoIterator<Item = &'a Vec<u8>>) -> Result<()> {
        let mut names = names.into_iter().peekable();
        if names.peek().is_none() {
            return Ok(());
        }
        for name in names {
            append_preflighted(&mut self.removals, RepoPath::new(name)?);
        }
        self.removals.sort_by_cached_key(|p| (Reverse(p.as_bytes().iter().filter(|&&b| b == b'/').count()), *p));
        self.removals.dedup();
        Ok(())
    }
}

#[cfg(not(verus_only))]
#[derive(Debug)]
pub enum Decision<'a, H: HashKind> {
    Ready(Plan<'a, H>),
    Refused(Vec<(RepoPath<'a>, Refusal)>),
}

/// The input is the union of tree and index paths, in index order. Disk facts
/// for blocking directories must include untracked contents below the directory.
#[cfg(not(verus_only))]
pub fn plan<'a, H: HashKind>(paths: impl IntoIterator<Item = PathState<'a, H>>, mode: Mode) -> Result<Decision<'a, H>> {
    let mut plan = Plan {
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: Vec::new(),
        edits: Vec::new(),
    };
    let mut refusals = Vec::new();
    let mut source =
        (paths.into_iter(), None, &mut plan.edits, &mut plan.prune_only, &mut plan.directories, &mut refusals);
    collect(
        &mut source,
        &mut plan.removals,
        &mut plan.files,
        |(paths, previous, edits, prune_only, directories, refusals), files| {
            let Some(state) = paths.next() else { return Ok(None) };
            let path = state.path;
            if !advance(previous, path, |a, b| a < b) {
                return Err(Error::invalid("checkout paths not in index order"));
            }
            let change = match state.decide(mode) {
                Err(reason) => {
                    refusals.push((path, reason));
                    return Ok(Some(None));
                }
                Ok(Change::Keep) => return Ok(Some(None)),
                Ok(change) => change,
            };
            edits.push((path, change));
            let Some(next) = worktree(mode, change) else { return Ok(Some(None)) };
            if prune_only_path(state.disk, next.is_none(), state.index.is_some(), || path.as_bytes().contains(&b'/')) {
                prune_only.push(path);
            }
            if next.is_some() {
                let prior = files.last().map(|(p, _)| p.as_bytes()).unwrap_or_default();
                let bytes = path.as_bytes();
                for (i, &byte) in bytes.iter().enumerate() {
                    if byte == b'/' {
                        let (parent, _) =
                            super::order::prefix(bytes, i).ok_or_else(|| Error::invalid("checkout directory"))?;
                        if !prior.strip_prefix(parent).is_some_and(|tail| tail.starts_with(b"/")) {
                            directories.push(RepoPath::new(parent)?);
                        }
                    }
                }
            }
            Ok(Some(Some((path, state.disk, next))))
        },
    )?;
    if !refusals.is_empty() {
        return Ok(Decision::Refused(refusals));
    }
    plan.removals.sort_by_cached_key(|p| Reverse(p.as_bytes().iter().filter(|&&b| b == b'/').count()));
    Ok(Decision::Ready(plan))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires (*old(previous)) is Some ==> less.requires(((*old(previous))->Some_0, path)),
    ensures *final(previous) == Some(path), (*old(previous)) is None ==> ret,
        (*old(previous)) is Some ==> less.ensures(((*old(previous))->Some_0, path), ret),
))]
#[inline]
fn advance<P: Copy>(previous: &mut Option<P>, path: P, less: impl FnOnce(P, P) -> bool) -> bool {
    let saved = *previous;
    *previous = Some(path);
    match saved {
        None => true,
        Some(prior) => less(prior, path),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> !(mode is IndexOnly) && change is Replace,
        ret is Some ==> change == Resolution::Replace(ret->Some_0),
))]
#[inline]
pub(super) fn worktree<T>(mode: Mode, change: Resolution<T>) -> Option<Option<T>> {
    let Resolution::Replace(next) = change else { return None };
    if matches!(mode, Mode::IndexOnly) { None } else { Some(next) }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires disk is Missing && deletion && tracked ==> nested.requires(()),
    ensures ret ==> disk is Missing && deletion && tracked && nested.ensures((), true),
        disk is Missing && deletion && tracked ==> nested.ensures((), ret),
))]
#[inline]
fn prune_only_path(disk: Disk, deletion: bool, tracked: bool, nested: impl FnOnce() -> bool) -> bool {
    matches!(disk, Disk::Missing) && deletion && tracked && nested()
}

type Row<P, T> = (P, Disk, Option<T>);
type Step<P, T, E> = Result<Option<Option<Row<P, T>>>, E>;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    spec fn steps<S, P, T, E, F: Fn(&mut S, &[(P, T)]) -> Step<P, T, E>>(
        f: F, view: spec_fn(S) -> Seq<Option<Row<P, T>>>, mode: Mode,
    ) -> bool {
        &&& forall|s: &mut S, files: &[(P, T)]| #[trigger] f.requires((s, files))
        &&& forall|s: &mut S, files: &[(P, T)], row: Option<Row<P, T>>|
            #[trigger] f.ensures((s, files), Ok(Some(row))) ==> {
                let data = view(*s);
                &&& data.len() > 0 && data[0] == row && view(*final(s)) == data.skip(1)
                &&& row is Some ==> !(mode is IndexOnly) && allowed(mode, row->Some_0.1)
            }
        &&& forall|s: &mut S, files: &[(P, T)]| #[trigger] f.ensures((s, files), Ok(None)) ==>
            view(*s).len() == 0 && view(*final(s)).len() == 0
    }

    spec fn witnessed<P, T>(input: Seq<Option<Row<P, T>>>, rows: Seq<Row<P, T>>) -> bool {
        forall|j: int| 0 <= j < rows.len() ==> input.contains(Some(#[trigger] rows[j]))
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires steps(next, view@, mode@), old(removals)@.len() == 0, old(files)@.len() == 0,
    ensures ret is Ok ==> exists|rows: Seq<Row<P, T>>| #[trigger] witnessed(view@(*old(source)), rows) &&
        removals_from(rows, final(removals)@, mode@) && writes_from(rows, final(files)@, mode@),
))]
#[inline]
fn collect<S, P: Copy, T: Copy, E>(
    source: &mut S,
    removals: &mut Vec<P>,
    files: &mut Vec<(P, T)>,
    next: impl Fn(&mut S, &[(P, T)]) -> Step<P, T, E>,
    #[cfg(verus_only)] view: Ghost<FnSpec<(S,), Seq<Option<Row<P, T>>>>>,
    #[cfg(verus_only)] mode: Ghost<Mode>,
) -> Result<(), E> {
    #[cfg(verus_only)]
    let input: Ghost<Seq<Option<Row<P, T>>>> = verus_exec_expr!(Ghost(view@(*source)));
    #[cfg(verus_only)]
    let mut seen: Ghost<Seq<Row<P, T>>> = verus_exec_expr!(Ghost(Seq::<Row<P, T>>::empty()));
    #[cfg_attr(verus_only, verus_spec(
        invariant steps(next, view@, mode@),
            witnessed(input@, seen@), removals_from(seen@, removals@, mode@), writes_from(seen@, files@, mode@),
            forall|i: int| 0 <= i < view@(*source).len() ==> input@.contains(#[trigger] view@(*source)[i]),
        decreases view@(*source).len(),
    ))]
    loop {
        #[cfg(verus_only)]
        let remaining: Ghost<Seq<Option<Row<P, T>>>> = verus_exec_expr!(Ghost(view@(*source)));
        let Some(row) = next(source, files)? else { break };
        #[cfg(verus_only)]
        proof! {
            assert forall|i: int| 0 <= i < view@(*source).len() implies input@.contains(#[trigger] view@(*source)[i]) by {
                assert(view@(*source)[i] == remaining@[i+1]);
            }
        }
        if let Some((path, disk, item)) = row {
            record(
                removals,
                files,
                path,
                disk,
                item,
                #[cfg(verus_only)]
                mode,
                #[cfg(verus_only)]
                seen,
            );
            #[cfg(verus_only)]
            {
                let prior = seen;
                seen = verus_exec_expr!(Ghost(prior@.push((path, disk, item))));
                proof! {
                    assert(input@.contains(remaining@[0]));
                    assert forall|j: int| 0 <= j < seen@.len() implies input@.contains(Some(#[trigger] seen@[j])) by {
                        if j < prior@.len() { assert(seen@[j] == prior@[j]); }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg_attr(verus_only, verus_spec(
    requires authorized@.contains(path), forall|i: int| 0 <= i < old(removals)@.len() ==>
        authorized@.contains(#[trigger] old(removals)@[i]),
    ensures final(removals)@ == old(removals)@.push(path), forall|i: int| 0 <= i < final(removals)@.len() ==>
        authorized@.contains(#[trigger] final(removals)@[i]),
))]
#[inline]
fn append_preflighted<P>(removals: &mut Vec<P>, path: P, #[cfg(verus_only)] authorized: Ghost<Set<P>>) {
    removals.push(path);
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn removes<P, T>(rows: Seq<(P, Disk, Option<T>)>, path: P, mode: Mode) -> bool {
        exists|j: int| 0 <= j < rows.len() && (#[trigger] rows[j]).0 == path &&
            !(rows[j].1 is Missing) && allowed(mode, rows[j].1)
    }

    pub(super) open spec fn writes<P, T>(rows: Seq<(P, Disk, Option<T>)>, file: (P, T), mode: Mode) -> bool {
        exists|j: int| 0 <= j < rows.len() && (#[trigger] rows[j]).0 == file.0 &&
            rows[j].2 == Some(file.1) && allowed(mode, rows[j].1)
    }

    pub(super) open spec fn removals_from<P, T>(rows: Seq<(P, Disk, Option<T>)>, out: Seq<P>, mode: Mode) -> bool {
        forall|i: int| 0 <= i < out.len() ==> removes(rows, #[trigger] out[i], mode)
    }

    pub(super) open spec fn writes_from<P, T>(rows: Seq<(P, Disk, Option<T>)>, out: Seq<(P, T)>, mode: Mode) -> bool {
        forall|i: int| 0 <= i < out.len() ==> writes(rows, #[trigger] out[i], mode)
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires allowed(mode@, disk), !(mode@ is IndexOnly),
        removals_from(rows@, old(removals)@, mode@), writes_from(rows@, old(files)@, mode@),
    ensures
        final(removals)@ == if disk is Missing { old(removals)@ } else { old(removals)@.push(path) },
        final(files)@ == match next { None => old(files)@, Some(item) => old(files)@.push((path, item)) },
        removals_from(rows@.push((path, disk, next)), final(removals)@, mode@),
        writes_from(rows@.push((path, disk, next)), final(files)@, mode@),
))]
#[inline]
pub(super) fn record<P: Copy, T: Copy>(
    removals: &mut Vec<P>,
    files: &mut Vec<(P, T)>,
    path: P,
    disk: Disk,
    next: Option<T>,
    #[cfg(verus_only)] mode: Ghost<Mode>,
    #[cfg(verus_only)] rows: Ghost<Seq<(P, Disk, Option<T>)>>,
) {
    if !matches!(disk, Disk::Missing) {
        removals.push(path);
    }
    if let Some(item) = next {
        files.push((path, item));
    }
    #[cfg(verus_only)]
    proof! {
        let new = rows@.push((path, disk, next));
        let n = rows@.len() as int;
        assert forall|i: int| 0 <= i < removals@.len() implies removes(new, #[trigger] removals@[i], mode@) by {
            if i < old(removals)@.len() {
                assert(removes(rows@, old(removals)@[i], mode@));
                let j = choose|j: int| 0 <= j < rows@.len() && (#[trigger] rows@[j]).0 == old(removals)@[i] &&
                    !(rows@[j].1 is Missing) && allowed(mode@, rows@[j].1);
                assert(new[j] == rows@[j]);
            } else {
                assert(new[n].0 == removals@[i] && !(new[n].1 is Missing) && allowed(mode@, new[n].1));
            }
        }
        assert forall|i: int| 0 <= i < files@.len() implies writes(new, #[trigger] files@[i], mode@) by {
            if i < old(files)@.len() {
                assert(writes(rows@, old(files)@[i], mode@));
                let j = choose|j: int| 0 <= j < rows@.len() && (#[trigger] rows@[j]).0 == old(files)@[i].0 &&
                    rows@[j].2 == Some(old(files)@[i].1) && allowed(mode@, rows@[j].1);
                assert(new[j] == rows@[j]);
            } else {
                assert(new[n].0 == files@[i].0 && new[n].2 == Some(files@[i].1) && allowed(mode@, new[n].1));
            }
        }
    }
}
