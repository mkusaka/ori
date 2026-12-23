//! Finding the commit that introduced a change. Ported from bisect.c.

use crate::alloc::CommitRef;
use crate::commit::{CommitList, list_free, list_from, list_iter};
use crate::commit_slab::CommitSlab;
use crate::log_tree::add_name_decoration;
use crate::path::repo_git_path;
use crate::refs::DecorationType;
use crate::repository::the_repository;
use crate::revision::{TREESAME, UNINTERESTING};
use crate::strbuf::getwholeline;
use crate::usage::{b, errno};
use crate::wrapper::fopen_read;
use std::cell::Cell;

// Remember to update object flag allocation in object.rs
const COUNTED: u32 = 1 << 16;

/// Return all commits, sorted by how well they halve the rest.
pub const FIND_BISECTION_ALL: u32 = 1 << 0;
pub const FIND_BISECTION_FIRST_PARENT_ONLY: u32 = 1 << 1;

/// This is a truly stupid algorithm, but it's only
/// used for bisection, and we just don't care enough.
///
/// We care just barely enough to avoid recursing for
/// non-merge entries.
fn count_distance(commit: CommitRef) -> i32 {
    let mut nr = 0;
    let mut entry = Some(commit);
    while let Some(commit) = entry.filter(|commit| !commit.object.has(UNINTERESTING | COUNTED)) {
        nr += i32::from(!commit.object.has(TREESAME));
        commit.object.set_flags(COUNTED);
        let mut parents = list_iter(commit.parents());
        entry = parents.next();
        nr += parents.map(count_distance).sum::<i32>();
    }
    nr
}

fn approx_halfway(commit: CommitRef, weight: i32, nr: i32) -> bool {
    // Don't short-cut something we are not going to return!
    if commit.object.has(TREESAME) {
        return false;
    }
    // For small number of commits 2 and 3 are halfway of 5, and
    // 3 is halfway of 6 but 2 and 4 are not.
    //
    // For large number of commits we are not so strict, it's
    // good enough if it's within ~0.1% of the halfway point,
    // e.g. 5000 is exactly halfway of 10000, but we consider
    // the values [4996, 5004] as halfway as well.
    let diff = (2 * weight - nr).abs();
    diff <= 1 || diff < nr / 1024
}

/// The tree-changing commits with how far they are from either end.
fn distances<'a>(
    list: &'a [CommitRef],
    nr: i32,
    weights: &'a CommitSlab<i32>,
) -> impl Iterator<Item = (CommitRef, i32)> + 'a {
    list.iter().filter(|commit| !commit.object.has(TREESAME)).map(move |&commit| {
        let distance = weight(weights, commit);
        (commit, distance.min(nr - distance))
    })
}

fn best_bisection(list: &[CommitRef], nr: i32, weights: &CommitSlab<i32>) -> Vec<CommitRef> {
    let mut best = list.first().map(|&first| (first, -1));
    for (commit, distance) in distances(list, nr, weights) {
        if best.is_some_and(|(_, best_distance)| distance > best_distance) {
            best = Some((commit, distance));
        }
    }
    best.map(|(commit, _)| commit).into_iter().collect()
}

fn best_bisection_sorted(list: &[CommitRef], nr: i32, weights: &CommitSlab<i32>) -> Vec<CommitRef> {
    let mut array: Vec<_> = distances(list, nr, weights).collect();
    array.sort_by_key(|(commit, distance)| (-distance, commit.object.oid));
    if array.is_empty() {
        return list.iter().take(1).copied().collect();
    }
    let decorate = |(commit, distance): (CommitRef, i32)| {
        add_name_decoration(DecorationType::None, &xstrfmt!("dist={}", distance), commit.obj());
        commit
    };
    array.into_iter().map(decorate).collect()
}

fn weight(weights: &CommitSlab<i32>, commit: CommitRef) -> i32 {
    weights.peek(commit).copied().unwrap_or(0)
}

/// Zero or positive weight is the number of interesting commits it can
/// reach, including itself.  Especially, weight = 0 means it does not
/// reach any tree-changing commits (e.g. just above uninteresting one
/// but traversal is with pathspec).
///
/// weight = -1 means it has one parent and its distance is yet to
/// be computed.
///
/// weight = -2 means it has more than one parent and its distance is
/// unknown.  After running count_distance() first, they will get zero
/// or positive distance.
fn do_find_bisection(list: &[CommitRef], nr: i32, weights: &mut CommitSlab<i32>, bisect_flags: u32) -> Vec<CommitRef> {
    let find_all = bisect_flags & FIND_BISECTION_ALL != 0;
    let first_parent_only = bisect_flags & FIND_BISECTION_FIRST_PARENT_ONLY != 0;
    let interesting_parents = |commit: CommitRef| {
        list_iter(commit.parents())
            .take(if first_parent_only { 1 } else { usize::MAX })
            .filter(|parent| !parent.object.has(UNINTERESTING))
    };
    let mut counted = 0;
    for &commit in list {
        *weights.at(commit) = match interesting_parents(commit).count() {
            0 if !commit.object.has(TREESAME) => {
                counted += 1;
                1
            }
            // it is known not to reach any tree-changing commit
            0 => 0,
            1 => -1,
            _ => -2,
        };
    }

    // If you have only one parent in the resulting set
    // then you can reach one commit more than that parent
    // can reach.  So we do not have to run the expensive
    // count_distance() for single strand of pearls.
    //
    // However, if you have more than one parents, you cannot
    // just add their distance and one for yourself, since
    // they usually reach the same ancestor and you would
    // end up counting them twice that way.
    //
    // So we will first count distance of merges the usual
    // way, and then fill the blanks using cheaper algorithm.
    for &commit in list {
        if weight(weights, commit) != -2 {
            continue;
        }
        if first_parent_only {
            BUG!("shouldn't be calling count-distance in fp mode");
        }
        let distance = count_distance(commit);
        *weights.at(commit) = distance;
        list.iter().for_each(|commit| commit.object.clear_flags(COUNTED));

        // Does it happen to be at half-way?
        if !find_all && approx_halfway(commit, distance, nr) {
            return vec![commit];
        }
        counted += 1;
    }

    while counted < nr {
        for &commit in list {
            if weight(weights, commit) >= 0 {
                continue;
            }
            let Some(known) = interesting_parents(commit).map(|parent| weight(weights, parent)).find(|&w| w >= 0)
            else {
                continue;
            };

            // The weight of the commit is unknown but that of the parent is known.
            // Add one for the commit itself if it is to be counted,
            // otherwise inherit it from the parent directly.
            let mut distance = known;
            if !commit.object.has(TREESAME) {
                distance += 1;
                counted += 1;
            }
            *weights.at(commit) = distance;

            // Does it happen to be at half-way?
            if !find_all && approx_halfway(commit, distance, nr) {
                return vec![commit];
            }
        }
    }

    if find_all { best_bisection_sorted(list, nr, weights) } else { best_bisection(list, nr, weights) }
}

/// Find bisection. Returns the number of
/// commits that the best commit reaches, and the count of
/// non-SAMETREE commits. If nothing is found, `commits` will be empty.
/// Otherwise, it will be either all non-SAMETREE commits or the single
/// best commit, as chosen by [`FIND_BISECTION_ALL`].
pub fn find_bisection(commits: &Cell<CommitList>, bisect_flags: u32) -> (i32, i32) {
    let old = commits.take();
    let mut list: Vec<_> = list_iter(old).filter(|commit| !commit.object.has(UNINTERESTING)).collect();
    list.reverse();
    list_free(old);
    let nr = list.iter().filter(|commit| !commit.object.has(TREESAME)).count() as i32;

    // Do the real work of finding bisection commit.
    let mut weights = CommitSlab::new();
    let best = do_find_bisection(&list, nr, &mut weights, bisect_flags);
    let reaches = best.first().map_or(0, |&commit| weight(&weights, commit));
    commits.set(list_from(best));
    (reaches, nr)
}

/// Estimate the number of bisect steps left (after the current step)
///
/// For any x between 0 included and 2^n excluded, the probability for
/// n - 1 steps left looks like:
///
/// P(2^n + x) == (2^n - x) / (2^n + x)
///
/// and P(2^n + x) < 0.5 means 2^n < 3x
pub fn estimate_bisect_steps(all: i32) -> i32 {
    if all < 3 {
        return 0;
    }
    let n = all.ilog2() as i32;
    let e = 1 << n;
    let x = all - e;
    if e < 3 * x { n } else { n - 1 }
}

/// `read_bisect_terms()`: the terms for bad and good commits.
pub fn read_bisect_terms() -> (Vec<u8>, Vec<u8>) {
    let filename = repo_git_path(the_repository(), "BISECT_TERMS");
    let Some(mut fp) = fopen_read(&filename) else {
        if errno() == libc::ENOENT {
            return (b"bad".to_vec(), b"good".to_vec());
        }
        die_errno!("could not read file '{}'", b(&filename));
    };
    let mut line = |which: &str| {
        let mut term = Vec::new();
        if !getwholeline(&mut term, &mut fp, b'\n') {
            die!("could not read {} term from file '{}'", which, b(&filename));
        }
        term.pop_if(|c| *c == b'\n');
        term
    };
    (line("bad"), line("good"))
}
