//! Reachability between commits. Ported from commit-reach.c. Lists are slices
//! and vectors here.

use crate::alloc::CommitRef;
use crate::commit::{
    GENERATION_NUMBER_INFINITY, GENERATION_NUMBER_V1_MAX, GENERATION_NUMBER_ZERO, clear_commit_marks,
    clear_commit_marks_many, compare_commits_by_commit_date, compare_commits_by_gen_then_commit_date, list_iter,
};
use crate::commit_graph::{
    commit_graph_generation, corrected_commit_dates_enabled, ensure_generations_valid, generation_numbers_enabled,
    load_commit_graph_info,
};
use crate::commit_slab::CommitSlab;
use crate::ewah::Bitmap;
use crate::hash::ObjectId;
use crate::object::{ObjectArray, add_object_array};
use crate::prio_queue::PrioQueue;
use crate::qsort::{qsort_by, qsort_by_key};
use crate::repository::{Repository, the_repository};
use crate::tag::deref_tag;
use crate::trace2;
use std::cmp::Ordering;

// Remember to update object flag allocation in object.rs
use paint::{PARENT1, PARENT2, STALE};
const RESULT: u32 = 1 << 19;
const ENQUEUED: u32 = 1 << 20;
/// Of revision.h.
const SEEN: u32 = 1 << 0;

const ALL_FLAGS: u32 = PARENT1 | PARENT2 | STALE | RESULT | ENQUEUED;

// `enum merge_base_flags`
pub const MERGE_BASE_IGNORE_MISSING_COMMITS: u32 = 1 << 0;
pub const MERGE_BASE_FIND_ALL: u32 = 1 << 1;

fn compare_commits_by_gen(a: &CommitRef, b: &CommitRef) -> Ordering {
    (commit_graph_generation(*a), a.date()).cmp(&(commit_graph_generation(*b), b.date()))
}

fn sort_by_date(commits: &mut [CommitRef]) {
    commits.sort_by(|a, b| compare_commits_by_commit_date(*a, *b));
}

fn new_queue() -> PrioQueue<'static, CommitRef> {
    PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_gen_then_commit_date(*a, *b))
}

/// Priority queue with per-side commit counters for [`paint_down_to_common`].
/// Each non-stale queued commit occupies exactly one bucket: `PARENT1`-only,
/// `PARENT2`-only, or both (a pending merge-base candidate).
struct PaintState {
    queue: PrioQueue<'static, CommitRef>,
    parent1_count: usize,
    parent2_count: usize,
    mb_candidate_count: usize,
    min_generation: u64,
    last_gen: u64,
    topo_ceiling: u64,
}

impl PaintState {
    fn count_update(&mut self, flags: u32, increment: bool) {
        const BOTH: u32 = PARENT1 | PARENT2;
        const BOTH_STALE: u32 = BOTH | STALE;
        let count = match flags & BOTH_STALE {
            PARENT1 => &mut self.parent1_count,
            PARENT2 => &mut self.parent2_count,
            BOTH => &mut self.mb_candidate_count,
            BOTH_STALE => return,
            _ => BUG!("unexpected paint state"),
        };
        if increment { *count += 1 } else { *count -= 1 }
    }

    fn put(&mut self, c: CommitRef, add_flags: u32) {
        let old_flags = c.object.flags();
        c.object.set_flags(add_flags | ENQUEUED);
        if old_flags & ENQUEUED != 0 {
            self.count_update(old_flags, false);
        } else {
            self.queue.put(c);
        }
        self.count_update(c.object.flags(), true);
    }

    /// Dequeue the next commit for the paint walk, or return `None` when
    /// no more merge bases can be discovered.
    fn get(&mut self) -> Option<CommitRef> {
        let commit = self.queue.get()?;
        commit.object.clear_flags(ENQUEUED);
        let generation = commit_graph_generation(commit);
        if self.min_generation != 0 && generation > self.last_gen {
            BUG!("bad generation skip {} > {} at {}", generation, self.last_gen, commit.object.oid);
        }
        self.last_gen = generation;

        // generation cutoff
        if generation < self.min_generation {
            return None;
        }

        // Check exit condition before decrementing: the counters
        // still include this commit, so the last non-stale commit
        // sees a non-zero count and is returned for processing.
        if self.mb_candidate_count == 0 {
            // only stale entries remain
            if self.parent1_count == 0 && self.parent2_count == 0 {
                return None;
            }
            // one side is exhausted
            if (self.parent1_count == 0 || self.parent2_count == 0) && generation < self.topo_ceiling {
                return None;
            }
        }
        self.count_update(commit.object.flags(), false);
        Some(commit)
    }
}

mod paint;

struct PaintParents<'a, I> {
    iter: I,
    state: &'a mut PaintState,
    repo: &'static Repository,
}

impl<I: Iterator<Item = CommitRef>> paint::Parents for PaintParents<'_, I> {
    type Id = CommitRef;
    fn next(&mut self) -> Option<CommitRef> {
        self.iter.next()
    }
    fn has(&self, p: CommitRef, mask: u32) -> bool {
        p.object.flags() & mask == mask
    }
    fn parse(&self, p: CommitRef) -> bool {
        p.parse(self.repo) == 0
    }
    fn put(&mut self, p: CommitRef, mask: u32) {
        self.state.put(p, mask);
    }
}

/// See Documentation/technical/paint-down-to-common.adoc
///
/// All input commits in `one` and `twos` must have been parsed! `None` after an
/// error.
fn paint_down_to_common(
    r: &'static Repository,
    one: CommitRef,
    twos: &[CommitRef],
    min_generation: u64,
    mb_flags: u32,
) -> Option<Vec<CommitRef>> {
    // Generation ordering is required for the side-exhaustion and
    // single-result early exits, which rely on topological traversal
    // order (children visited before parents) in the ordered region.
    let mut state = PaintState {
        queue: new_queue(),
        parent1_count: 0,
        parent2_count: 0,
        mb_candidate_count: 0,
        min_generation,
        last_gen: GENERATION_NUMBER_INFINITY,
        topo_ceiling: if corrected_commit_dates_enabled(r) {
            GENERATION_NUMBER_INFINITY
        } else {
            GENERATION_NUMBER_V1_MAX
        },
    };
    one.object.set_flags(PARENT1);
    if twos.is_empty() {
        return Some(vec![one]);
    }
    state.put(one, 0);
    for &two in twos {
        state.put(two, PARENT2);
    }

    let mut result = Vec::new();
    let mut steps = 0;
    while let Some(commit) = state.get() {
        steps += 1;
        let (common, flags) = paint::classify(commit.object.flags());
        if common && !commit.object.has(RESULT) {
            commit.object.set_flags(RESULT);
            result.push(commit);
            // When the queue is generation-ordered,
            // no remaining common ancestor can be a
            // descendant of this one.
            if mb_flags & MERGE_BASE_FIND_ALL == 0 && state.last_gen < state.topo_ceiling {
                break;
            }
        }
        let mut parents = PaintParents { iter: list_iter(commit.parents()), state: &mut state, repo: r };
        if let Some(p) = paint::propagate(&mut parents, flags) {
            // Missing: parsing dies for corrupt commits.
            if mb_flags & MERGE_BASE_IGNORE_MISSING_COMMITS != 0 {
                return Some(Vec::new());
            }
            error!("could not parse commit {}", p.object.oid);
            return None;
        }
    }
    trace2::data_intmax("paint_down_to_common", Some(r), "steps", steps);
    sort_by_date(&mut result);
    Some(result)
}

fn merge_bases_many(
    r: &'static Repository,
    one: CommitRef,
    twos: &[CommitRef],
    mb_flags: u32,
) -> Option<Vec<CommitRef>> {
    if twos.contains(&one) {
        // We do not mark this even with RESULT so we do not
        // have to clean it up.
        return Some(vec![one]);
    }
    for c in std::iter::once(&one).chain(twos) {
        if c.parse(r) != 0 {
            error!("could not parse commit {}", c.object.oid);
            return None;
        }
    }
    let mut result = paint_down_to_common(r, one, twos, 0, mb_flags)?;
    result.retain(|c| !c.object.has(STALE));
    Some(result)
}

/// `get_octopus_merge_bases()`: `None` after an error.
pub fn get_octopus_merge_bases(commits: &[CommitRef]) -> Option<Vec<CommitRef>> {
    let Some((first, rest)) = commits.split_first() else { return Some(Vec::new()) };
    let mut result = vec![*first];
    for &i in rest {
        let mut new_commits = Vec::new();
        for &j in &result {
            new_commits.extend(repo_get_merge_bases(the_repository(), i, j)?);
        }
        result = new_commits;
    }
    Some(result)
}

fn remove_redundant_no_gen(r: &'static Repository, array: &mut Vec<CommitRef>) -> bool {
    let mut redundant = vec![false; array.len()];
    for c in array.iter() {
        c.parse(r);
    }
    for i in 0..array.len() {
        if redundant[i] {
            continue;
        }
        let filled_index: Vec<usize> = (0..array.len()).filter(|&j| i != j && !redundant[j]).collect();
        let work: Vec<CommitRef> = filled_index.iter().map(|&j| array[j]).collect();
        let generations = std::iter::once(&array[i]).chain(&work).map(|c| commit_graph_generation(*c));
        let min_generation = generations.min().expect("not empty");
        let common = paint_down_to_common(r, array[i], &work, min_generation, MERGE_BASE_FIND_ALL);
        if common.is_some() {
            redundant[i] = array[i].object.has(PARENT2);
            for (j, c) in filled_index.into_iter().zip(&work) {
                redundant[j] |= c.object.has(PARENT1);
            }
        }
        clear_commit_marks(array[i], ALL_FLAGS);
        clear_commit_marks_many(&work, ALL_FLAGS);
        if common.is_none() {
            return false;
        }
    }
    // Now collect the result
    let mut redundant = redundant.into_iter();
    array.retain(|_| redundant.next() == Some(false));
    true
}

fn remove_redundant_with_gen(r: &'static Repository, array: &mut Vec<CommitRef>) {
    // Sort the input by generation number, ascending. This allows
    // us to increase the "min_generation" limit when we discover
    // the commit with lowest generation is STALE. The index
    // min_gen_pos points to the current position within 'array'
    // that is not yet known to be STALE.
    let mut count_still_independent = array.len();
    let mut min_gen_pos = 0;
    let mut sorted = array.clone();
    qsort_by(&mut sorted, compare_commits_by_gen);
    let mut min_generation = commit_graph_generation(sorted[0]);

    // Mark all parents of the input as STALE
    let mut walk_start = Vec::with_capacity(array.len());
    for c in array.iter() {
        c.parse(r);
        c.object.set_flags(RESULT);
        for p in list_iter(c.parents()) {
            p.parse(r);
            if !p.object.has(STALE) {
                p.object.set_flags(STALE);
                walk_start.push(p);
            }
        }
    }
    qsort_by(&mut walk_start, compare_commits_by_gen);

    // remove STALE bit for now to allow walking through parents
    for c in &walk_start {
        c.object.clear_flags(STALE);
    }

    // Start walking from the highest generation. Hopefully, it will
    // find all other items during the first-parent walk, and we can
    // terminate early. Otherwise, we will do the same amount of work
    // as before.
    for &start in walk_start.iter().rev() {
        if count_still_independent <= 1 {
            break;
        }
        // push the STALE bits up to min generation
        let mut stack = vec![start];
        start.object.set_flags(STALE);
        while let Some(&c) = stack.last() {
            c.parse(r);
            if c.object.has(RESULT) {
                c.object.clear_flags(RESULT);
                count_still_independent -= 1;
                if count_still_independent <= 1 {
                    break;
                }
                if c.object.oid == sorted[min_gen_pos].object.oid {
                    while min_gen_pos < sorted.len() - 1 && sorted[min_gen_pos].object.has(STALE) {
                        min_gen_pos += 1;
                    }
                    min_generation = commit_graph_generation(sorted[min_gen_pos]);
                }
            }
            let next = if commit_graph_generation(c) < min_generation {
                None
            } else {
                list_iter(c.parents()).find(|p| !p.object.has(STALE))
            };
            match next {
                Some(p) => {
                    p.object.set_flags(STALE);
                    stack.push(p);
                }
                // pop if all parents have been visited already
                None => _ = stack.pop(),
            }
        }
    }

    // clear result
    for c in array.iter() {
        c.object.clear_flags(RESULT);
    }
    // rearrange array
    array.retain(|c| !c.object.has(STALE));
    // clear marks
    clear_commit_marks_many(&walk_start, STALE);
}

/// Some commit in the array may be an ancestor of another commit. Keeps the
/// independent commits; false after an error.
fn remove_redundant(r: &'static Repository, array: &mut Vec<CommitRef>) -> bool {
    // If we have a single commit with finite generation
    // number, then the _with_gen algorithm is preferred.
    if generation_numbers_enabled(r) && array.iter().any(|c| commit_graph_generation(*c) < GENERATION_NUMBER_INFINITY) {
        remove_redundant_with_gen(r, array);
        return true;
    }
    remove_redundant_no_gen(r, array)
}

fn get_merge_bases_many_0(
    r: &'static Repository,
    one: CommitRef,
    twos: &[CommitRef],
    cleanup: bool,
    mb_flags: u32,
) -> Option<Vec<CommitRef>> {
    let mut result = merge_bases_many(r, one, twos, mb_flags)?;
    if twos.contains(&one) {
        return Some(result);
    }
    if cleanup || result.len() > 1 {
        clear_commit_marks(one, ALL_FLAGS);
        clear_commit_marks_many(twos, ALL_FLAGS);
    }
    if result.len() > 1 {
        // There are more than one
        if !remove_redundant(r, &mut result) {
            return None;
        }
        sort_by_date(&mut result);
    }
    Some(result)
}

/// `repo_get_merge_bases_many()`: the merge bases of `one` and a hypothetical
/// merge of `twos`; `None` after an error.
pub fn repo_get_merge_bases_many(r: &'static Repository, one: CommitRef, twos: &[CommitRef]) -> Option<Vec<CommitRef>> {
    get_merge_bases_many_0(r, one, twos, true, MERGE_BASE_FIND_ALL)
}

/// `repo_get_merge_bases_many_dirty()`: to be used only when object flags after
/// this call no longer matter. Without `MERGE_BASE_FIND_ALL` and with generation
/// numbers available, returns after finding the first merge-base.
pub fn repo_get_merge_bases_many_dirty(
    r: &'static Repository,
    one: CommitRef,
    twos: &[CommitRef],
    mb_flags: u32,
) -> Option<Vec<CommitRef>> {
    get_merge_bases_many_0(r, one, twos, false, mb_flags)
}

/// `repo_get_merge_bases()`
pub fn repo_get_merge_bases(r: &'static Repository, one: CommitRef, two: CommitRef) -> Option<Vec<CommitRef>> {
    repo_get_merge_bases_many(r, one, &[two])
}

/// `repo_is_descendant_of()`: is `commit` a descendant of one of the elements of
/// `with_commit`? `None` after an error.
pub fn repo_is_descendant_of(r: &'static Repository, commit: CommitRef, with_commit: &[CommitRef]) -> Option<bool> {
    if with_commit.is_empty() {
        return Some(true);
    }
    if generation_numbers_enabled(r) {
        return Some(can_all_from_reach(r, &[commit], with_commit, false));
    }
    for &other in with_commit {
        if repo_in_merge_bases_many(r, other, &[commit], false)? {
            return Some(true);
        }
    }
    Some(false)
}

/// `repo_in_merge_bases_many()`: is `commit` an ancestor of one of the
/// `references`? `None` after an error.
pub fn repo_in_merge_bases_many(
    r: &'static Repository,
    commit: CommitRef,
    references: &[CommitRef],
    ignore_missing_commits: bool,
) -> Option<bool> {
    let missing = ignore_missing_commits.then_some(false);
    if commit.parse(r) != 0 {
        return missing;
    }
    let mut max_generation = GENERATION_NUMBER_ZERO;
    for c in references {
        if c.parse(r) != 0 {
            return missing;
        }
        max_generation = max_generation.max(commit_graph_generation(*c));
    }
    let generation = commit_graph_generation(commit);
    if generation > max_generation {
        return Some(false);
    }
    let ignore = if ignore_missing_commits { MERGE_BASE_IGNORE_MISSING_COMMITS } else { 0 };
    let bases = paint_down_to_common(r, commit, references, generation, MERGE_BASE_FIND_ALL | ignore);
    let ret = bases.map(|_| commit.object.has(PARENT2));
    clear_commit_marks(commit, ALL_FLAGS);
    clear_commit_marks_many(references, ALL_FLAGS);
    ret
}

/// `repo_in_merge_bases()`: is `commit` an ancestor of (i.e. reachable from) the
/// `reference`? `None` after an error.
pub fn repo_in_merge_bases(r: &'static Repository, commit: CommitRef, reference: CommitRef) -> Option<bool> {
    repo_is_descendant_of(r, reference, &[commit])
}

/// `reduce_heads()`: without those that can be reached from other commits in the
/// list. Destroys the `STALE` bit of the commits. Empty after an error.
pub fn reduce_heads(heads: &[CommitRef]) -> Vec<CommitRef> {
    // Uniquify
    for c in heads {
        c.object.clear_flags(STALE);
    }
    let mut array = Vec::new();
    for c in heads {
        if !c.object.has(STALE) {
            c.object.set_flags(STALE);
            array.push(*c);
        }
    }
    for c in &array {
        c.object.clear_flags(STALE);
    }
    if array.is_empty() || !remove_redundant(the_repository(), &mut array) {
        return Vec::new();
    }
    array
}

/// `ref_newer()`: whether updating a reference is a fast-forward.
pub fn ref_newer(new_oid: &ObjectId, old_oid: &ObjectId) -> bool {
    let r = the_repository();
    let commit = |oid| deref_tag(r, r.parse_object(oid), None).and_then(|o| o.as_commit());
    // Both new_commit and old_commit must be commit-ish and new_commit is descendant of
    // old_commit. Otherwise we require --force.
    let Some(old_commit) = commit(old_oid) else { return false };
    let Some(new_commit) = commit(new_oid) else { return false };
    if new_commit.parse(r) < 0 {
        return false;
    }
    repo_is_descendant_of(r, new_commit, &[old_commit]).unwrap_or_else(|| crate::stdio::exit(128))
}

/// `enum contains_result`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ContainsResult {
    #[default]
    Unknown,
    No,
    Yes,
    InProgress,
}

/// `struct contains_cache`
pub type ContainsCache = CommitSlab<ContainsResult>;

/// Test whether the candidate is contained in the list.
/// Do not recurse to find out, though, but return `Unknown` if inconclusive.
fn contains_test(candidate: CommitRef, want: &[CommitRef], cache: &mut ContainsCache, cutoff: u64) -> ContainsResult {
    let cached = cache.at(candidate);
    // If we already have the answer cached, return that.
    if *cached != ContainsResult::Unknown {
        return *cached;
    }
    // or are we it?
    if want.iter().any(|c| c.object.oid == candidate.object.oid) {
        *cached = ContainsResult::Yes;
        return ContainsResult::Yes;
    }
    // Otherwise, we don't know; prepare to recurse
    candidate.parse_or_die();
    if commit_graph_generation(candidate) < cutoff {
        return ContainsResult::No;
    }
    ContainsResult::Unknown
}

fn contains_tag_algo(candidate: CommitRef, want: &[CommitRef], cache: &mut ContainsCache) -> ContainsResult {
    let mut cutoff = GENERATION_NUMBER_INFINITY;
    for &c in want {
        load_commit_graph_info(the_repository(), c);
        cutoff = cutoff.min(commit_graph_generation(c));
    }
    let result = contains_test(candidate, want, cache, cutoff);
    if result != ContainsResult::Unknown {
        return result;
    }

    // Mimicking the real stack, this stack lives on the heap, avoiding stack
    // overflows. The items point to the commits whose ancestors are to be
    // inspected.
    *cache.at(candidate) = ContainsResult::InProgress;
    let mut stack = vec![(candidate, candidate.parents())];
    while let Some((commit, parents)) = stack.last_mut() {
        let commit = *commit;
        let Some(parent) = *parents else {
            *cache.at(commit) = ContainsResult::No;
            stack.pop();
            continue;
        };
        // A parent may have just been popped and marked, or may still
        // be active when replacement refs create a cycle.
        match contains_test(parent.item.get(), want, cache, cutoff) {
            ContainsResult::Yes => {
                *cache.at(commit) = ContainsResult::Yes;
                stack.pop();
            }
            ContainsResult::No => *parents = parent.next.get(),
            ContainsResult::InProgress => die!("commit ancestry contains a cycle"),
            ContainsResult::Unknown => {
                *cache.at(parent.item.get()) = ContainsResult::InProgress;
                stack.push((parent.item.get(), parent.item.get().parents()));
            }
        }
    }
    contains_test(candidate, want, cache, cutoff)
}

/// `commit_contains()`: is one of `list` an ancestor of `commit`?
/// `with_commit_tag_algo` is a member of the `ref_filter`.
pub fn commit_contains(
    with_commit_tag_algo: bool,
    commit: CommitRef,
    list: &[CommitRef],
    cache: &mut ContainsCache,
) -> bool {
    if with_commit_tag_algo || generation_numbers_enabled(the_repository()) {
        return contains_tag_algo(commit, list, cache) == ContainsResult::Yes;
    }
    repo_is_descendant_of(the_repository(), commit, list).unwrap_or_else(|| die!("failed to check reachability"))
}

/// `can_all_from_reach_with_flag()`: whether every commit in `from` can reach at
/// least one commit that is marked with `with_flag`. As we traverse, uses
/// `assign_flag` as a marker for commits that are already visited. Does not walk
/// commits with date below `min_commit_date` or generation below
/// `min_generation`.
pub fn can_all_from_reach_with_flag(
    r: &'static Repository,
    from: &ObjectArray,
    with_flag: u32,
    assign_flag: u32,
    min_commit_date: u64,
    min_generation: u64,
) -> bool {
    let mut list: Vec<CommitRef> = Vec::with_capacity(from.len());
    let result = can_all_reach(r, from, &mut list, with_flag, assign_flag, min_commit_date, min_generation);
    clear_commit_marks_many(&list, RESULT | assign_flag);
    for entry in from {
        entry.item.clear_flags(assign_flag);
    }
    result
}

/// All but the cleanup. Adds the commits in `from` to `list`.
fn can_all_reach(
    r: &'static Repository,
    from: &ObjectArray,
    list: &mut Vec<CommitRef>,
    with_flag: u32,
    assign_flag: u32,
    min_commit_date: u64,
    min_generation: u64,
) -> bool {
    for entry in from {
        if entry.item.has(assign_flag) {
            continue;
        }
        let Some(c) = deref_tag(r, Some(entry.item), Some(b"a from object")).and_then(|o| o.as_commit()) else {
            // no way to tell if this is reachable by
            // looking at the ancestry chain alone, so
            // leave a note to ourselves not to worry about
            // this object anymore.
            entry.item.set_flags(assign_flag);
            continue;
        };
        if c.parse(r) != 0 || commit_graph_generation(c) < min_generation {
            return false;
        }
        list.push(c);
    }
    qsort_by(list, compare_commits_by_gen);

    let found = |c: &CommitRef| c.object.flags() & (with_flag | RESULT) != 0;
    for &start in list.iter() {
        // DFS from here
        start.object.set_flags(assign_flag);
        let mut stack = vec![start];
        while let Some(&c) = stack.last() {
            if found(&c) {
                stack.pop();
                if let Some(child) = stack.last() {
                    child.object.set_flags(RESULT);
                }
                continue;
            }
            let mut next = None;
            for p in list_iter(c.parents()) {
                if found(&p) {
                    c.object.set_flags(RESULT);
                }
                if !p.object.has(assign_flag) {
                    p.object.set_flags(assign_flag);
                    if p.parse(r) != 0 || p.date() < min_commit_date || commit_graph_generation(p) < min_generation {
                        continue;
                    }
                    next = Some(p);
                    break;
                }
            }
            match next {
                Some(p) => stack.push(p),
                None => _ = stack.pop(),
            }
        }
        if !found(&start) {
            return false;
        }
    }
    true
}

/// `can_all_from_reach()`: whether every commit in `from` can reach at least one
/// in `to`.
pub fn can_all_from_reach(
    r: &'static Repository,
    from: &[CommitRef],
    to: &[CommitRef],
    cutoff_by_min_date: bool,
) -> bool {
    let mut min_commit_date = if cutoff_by_min_date { from[0].date() } else { 0 };
    let mut min_generation = GENERATION_NUMBER_INFINITY;
    let mut from_objs = ObjectArray::default();
    for c in from {
        add_object_array(c.obj(), None, &mut from_objs);
    }
    for c in from.iter().chain(to) {
        if c.parse(r) == 0 {
            min_commit_date = min_commit_date.min(c.date());
            min_generation = min_generation.min(commit_graph_generation(*c));
        }
    }
    for c in to {
        c.object.set_flags(PARENT2);
    }
    let result = can_all_from_reach_with_flag(r, &from_objs, PARENT2, PARENT1, min_commit_date, min_generation);
    clear_commit_marks_many(from, PARENT1);
    clear_commit_marks_many(to, PARENT2);
    result
}

/// `get_reachable_subset()`: the commits in `to` that are reachable from at least
/// one commit in `from`, which get `reachable_flag`. Uses the `PARENT1` and
/// `PARENT2` flags, so be sure these flags are not set before.
pub fn get_reachable_subset(from: &[CommitRef], to: &[CommitRef], reachable_flag: u32) -> Vec<CommitRef> {
    let r = the_repository();
    let mut found_commits = Vec::new();
    let mut min_generation = GENERATION_NUMBER_INFINITY;
    let mut num_to_find = 0;
    let mut queue = new_queue();
    for &c in to {
        c.parse(r);
        min_generation = min_generation.min(commit_graph_generation(c));
        if !c.object.has(PARENT1) {
            c.object.set_flags(PARENT1);
            num_to_find += 1;
        }
    }
    for &c in from {
        if !c.object.has(PARENT2) {
            c.object.set_flags(PARENT2);
            c.parse(r);
            queue.put(c);
        }
    }
    while num_to_find > 0
        && let Some(current) = queue.get()
    {
        if current.object.has(PARENT1) {
            current.object.clear_flags(PARENT1);
            current.object.set_flags(reachable_flag);
            found_commits.push(current);
            num_to_find -= 1;
        }
        for p in list_iter(current.parents()) {
            p.parse(r);
            if commit_graph_generation(p) < min_generation || p.object.has(PARENT2) {
                continue;
            }
            p.object.set_flags(PARENT2);
            queue.put(p);
        }
    }
    clear_commit_marks_many(to, PARENT1);
    clear_commit_marks_many(from, PARENT2);
    // Upstream adds to the front of a list.
    found_commits.reverse();
    found_commits
}

/// A priority queue with O(1) termination check. `max_nonstale` tracks
/// the lowest-priority non-stale commit enqueued so far; once it is
/// popped, every remaining entry is known to be `STALE`.
struct NonstaleQueue {
    pq: PrioQueue<'static, CommitRef>,
    max_nonstale: Option<CommitRef>,
}

impl NonstaleQueue {
    /// `insert_no_dup()`
    fn put(&mut self, c: CommitRef) {
        if c.object.has(PARENT2) {
            return;
        }
        self.pq.put(c);
        c.object.set_flags(PARENT2);
        if !c.object.has(STALE)
            && self.max_nonstale.is_none_or(|old| compare_commits_by_gen_then_commit_date(old, c).is_le())
        {
            self.max_nonstale = Some(c);
        }
    }

    fn get(&mut self) -> Option<CommitRef> {
        let commit = self.pq.get();
        if commit == self.max_nonstale {
            self.max_nonstale = None;
        }
        commit
    }
}

/// `struct ahead_behind_count`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AheadBehindCount {
    /// Which positions in the commits correspond to the tip and base of this
    /// comparison.
    pub tip_index: usize,
    pub base_index: usize,
    /// The number of commits reachable from the tip and not from the base.
    pub ahead: u32,
    /// The number of commits reachable from the base and not from the tip.
    pub behind: u32,
}

/// `ahead_behind()`: computes the ahead/behind counts for each pair.
pub fn ahead_behind(r: &'static Repository, commits: &[CommitRef], counts: &mut [AheadBehindCount]) {
    if commits.is_empty() || counts.is_empty() {
        return;
    }
    for count in counts.iter_mut() {
        count.ahead = 0;
        count.behind = 0;
    }
    ensure_generations_valid(r, commits);

    let new_bitmap = || Bitmap::with_words(commits.len().div_ceil(64));
    let mut queue = NonstaleQueue { pq: new_queue(), max_nonstale: None };
    let mut bit_arrays: CommitSlab<Option<Bitmap>> = CommitSlab::new();
    for (i, &c) in commits.iter().enumerate() {
        bit_arrays.at(c).get_or_insert_with(new_bitmap).set(i);
        queue.put(c);
    }
    while queue.max_nonstale.is_some()
        && let Some(c) = queue.get()
    {
        // The commit is not visited again.
        let bitmap_c = bit_arrays.at(c).take().unwrap_or_else(new_bitmap);
        for count in counts.iter_mut() {
            match (bitmap_c.get(count.tip_index), bitmap_c.get(count.base_index)) {
                (false, true) => count.behind += 1,
                (true, false) => count.ahead += 1,
                _ => {}
            }
        }
        for p in list_iter(c.parents()) {
            p.parse(r);
            let bitmap_p = bit_arrays.at(p).get_or_insert_with(new_bitmap);
            bitmap_p.or(&bitmap_c);
            // If this parent is reachable from every starting
            // commit, then none of its ancestors can contribute
            // to the ahead/behind count. Mark it as STALE, so
            // we can stop the walk when every commit in the
            // queue is STALE.
            if bitmap_p.popcount() == commits.len() {
                p.object.set_flags(STALE);
            }
            queue.put(p);
        }
    }
    // STALE is used here, PARENT2 is used by the queue.
    r.parsed_objects.clear_commit_marks(PARENT2 | STALE);
}

/// `tips_reachable_from_bases()`: adds `mark` to the flags of all tips that are
/// reachable from one of the `bases`.
pub fn tips_reachable_from_bases(r: &'static Repository, bases: &[CommitRef], tips: &[CommitRef], mark: u32) {
    if bases.is_empty() || tips.is_empty() {
        return;
    }
    // Do a depth-first search starting at 'bases' to search for the
    // tips. Stop at the lowest (un-found) generation number. When
    // finding the lowest commit, increase the minimum generation
    // number to the next lowest (un-found) generation number.
    let mut commits: Vec<(u64, CommitRef)> = tips.iter().map(|&c| (commit_graph_generation(c), c)).collect();
    // Sort with generation number ascending.
    qsort_by_key(&mut commits, |(generation, _)| *generation);
    let mut min_generation_index = 0;
    let mut min_generation = commits[0].0;
    for c in tips {
        c.object.set_flags(RESULT);
    }
    for c in bases {
        c.parse(r);
    }

    let mut stack = bases.to_vec();
    while let Some(&c) = stack.last() {
        // Does it match any of our tips?
        if c.object.has(RESULT) {
            c.object.set_flags(mark);
            let marked = |i: &usize| commits.get(*i).is_some_and(|(_, c)| c.object.has(mark));
            if marked(&min_generation_index) {
                let k = (min_generation_index + 1..).find(|i| !marked(i)).expect("unbounded");
                // Terminate early if all found.
                if k >= commits.len() {
                    break;
                }
                min_generation_index = k;
                min_generation = commits[k].0;
            }
        }
        let next = list_iter(c.parents()).find(|p| {
            p.parse(r);
            // Have we already explored this parent?
            // Is it below the current minimum generation?
            !p.object.has(SEEN) && commit_graph_generation(*p) >= min_generation
        });
        match next {
            // Ok, we will explore from here on.
            Some(p) => {
                p.object.set_flags(SEEN);
                stack.push(p);
            }
            None => _ = stack.pop(),
        }
    }
    for c in tips {
        c.object.clear_flags(RESULT);
    }
    r.parsed_objects.clear_commit_marks(SEEN);
}

/// `get_branch_base_for_tip()`: the index of the potential base that minimizes
/// the number of commits in the first-parent history of `tip` and not in the
/// first-parent history of the base.
///
/// Among a list of long-lived branches that are updated only by merges (with the
/// first parent being the previous position of the branch), this would inform
/// which branch was used to create the tip reference.
///
/// `None` if no common point is found in first-parent histories, which is
/// rare, but possible with multiple root commits.
pub fn get_branch_base_for_tip(r: &'static Repository, tip: CommitRef, bases: &[CommitRef]) -> Option<usize> {
    if bases.is_empty() {
        return None;
    }
    // Check for missing generation numbers.
    let commits = [bases, &[tip]].concat();
    for c in &commits {
        c.parse(r);
    }
    if commits.iter().any(|c| commit_graph_generation(*c) == GENERATION_NUMBER_INFINITY) {
        ensure_generations_valid(r, &commits);
    }

    // The slab initializes integers to zero, so use "-1" for "tip is best" and
    // "i + 1" for "bases[i] is best".
    let mut best_branch_base: CommitSlab<i32> = CommitSlab::new();
    // Initialize queue now that generations are guaranteed.
    let mut queue = new_queue();
    *best_branch_base.at(tip) = -1;
    queue.put(tip);
    for (i, &c) in bases.iter().enumerate() {
        let best = best_branch_base.at(c);
        match *best {
            0 => {
                *best = i as i32 + 1;
                queue.put(c);
            }
            // We agree at this position. Stop now.
            -1 => return Some(i),
            // This has already been marked as best by another commit.
            _ => {}
        }
    }

    let mut best_index: Option<i32> = None;
    let mut branch_point = None;
    while let Some(c) = queue.get() {
        // Have we reached a known branch point? It's optimal.
        if Some(c) == branch_point {
            break;
        }
        let best_for_c = *best_branch_base.at(c);
        c.parse(r);
        let Some(parent) = list_iter(c.parents()).next() else { continue };
        parent.parse(r);
        let best = best_branch_base.at(parent);
        let best_for_p = *best;
        if best_for_p == 0 {
            // 'parent' is new, so pass along best_for_c.
            *best = best_for_c;
            queue.put(parent);
            continue;
        }
        if best_for_p > 0 && best_for_c > 0 {
            // Collision among bases. Minimize.
            *best = best_for_p.min(best_for_c);
            continue;
        }

        // At this point, we have reached a commit that is reachable
        // from the tip, either from 'c' or from an earlier commit to
        // have 'parent' as its first parent.
        //
        // Update 'best_index' to match the minimum of all base indices
        // to reach 'parent'.

        // Exactly one is positive due to initial conditions.
        let positive = if best_for_c < 0 { best_for_p } else { best_for_c };
        best_index = Some(best_index.filter(|&best| best >= 0).map_or(positive, |best| best.min(positive)));

        // No matter what, track that the parent is reachable from tip.
        *best = -1;
        branch_point = Some(parent);
    }
    best_index.filter(|&best| best > 0).map(|best| best as usize - 1)
}
