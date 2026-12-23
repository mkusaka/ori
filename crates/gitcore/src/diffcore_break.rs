//! Breaking rewrites into deletion and creation. Ported from diffcore-break.c.
//!
//! Copyright (C) 2005 Junio C Hamano

use crate::diff::*;
use crate::diffcore::*;
use crate::object::{ObjectType, S_IFMT, S_IFREG};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::repository::Repository;
use std::rc::Rc;

/// `dst` is recorded as a modification of `src`. Are they so
/// different that we are better off recording this as a pair
/// of delete and create?
///
/// There are two criteria used in this algorithm. For the
/// purposes of helping later rename/copy, we take both delete
/// and insert into account and estimate the amount of "edit".
/// If the edit is very large, we break this pair so that
/// rename/copy can pick the pieces up to match with other
/// files.
///
/// On the other hand, we would want to ignore inserts for the
/// pure "complete rewrite" detection. As long as most of the
/// existing contents were removed from the file, it is a
/// complete rewrite, and if sizable chunk from the original
/// still remains in the result, it is not a rewrite. It does
/// not matter how much or how little new material is added to
/// the file.
///
/// The score we leave for such a broken filepair uses the
/// latter definition so that later clean-up stage can find the
/// pieces that should not have been broken according to the
/// latter definition after rename/copy runs, and merge the
/// broken pair that have a score lower than given criteria
/// back together. The break operation itself happens
/// according to the former definition.
///
/// Returns the merge score, which is the amount of deletion, if we want the
/// pair to be broken.
fn should_break(
    r: &'static Repository,
    queue: &DiffQueue,
    src: &DiffFilespec,
    dst: &DiffFilespec,
    break_score: i32,
) -> Option<i32> {
    let is_regular = |spec: &DiffFilespec| spec.mode.get() & S_IFMT == S_IFREG;
    if is_regular(src) != is_regular(dst) {
        return Some(MAX_SCORE as i32); // even their types are different
    }
    if same_valid_oid(src, dst) {
        return None; // they are the same
    }

    let prefetch = || diff_queued_diff_prefetch(r, queue);
    let options = PopulateOptions {
        missing_object_cb: if repo_has_promisor_remote(r) { Some(&prefetch) } else { None },
        ..Default::default()
    };
    if !diff_populate_filespec(r, src, &options) || !diff_populate_filespec(r, dst, &options) {
        return None; // error but caught downstream
    }

    let (src_size, dst_size) = (src.size.get(), dst.size.get());
    let max_size = src_size.max(dst_size);
    if max_size < MINIMUM_BREAK_SIZE {
        return None; // we do not break too small filepair
    }
    if src_size == 0 {
        return None; // we do not let empty files get renamed
    }

    let (src_copied, mut literal_added) = diffcore_count_changes(r, src, dst);

    // sanity
    let src_copied = src_copied.min(src_size);
    if dst_size < literal_added + src_copied {
        literal_added = dst_size.saturating_sub(src_copied);
    }
    let src_removed = src_size - src_copied;

    // Compute merge-score, which is "how much is removed
    // from the source material". The clean-up stage will
    // merge the surviving pair together if the score is
    // less than the minimum, after rename/copy runs.
    let merge_score = (src_removed as f64 * MAX_SCORE / src_size as f64) as i32;
    if merge_score > break_score {
        return Some(merge_score);
    }

    // Extent of damage, which counts both inserts and
    // deletes.
    let delta_size = src_removed + literal_added;
    if (delta_size as f64 * MAX_SCORE / max_size as f64) < f64::from(break_score) {
        return None;
    }

    // If you removed a lot without adding new material, that is
    // not really a rewrite.
    if ((src_size * break_score as u64) as f64) < src_removed as f64 * MAX_SCORE
        && literal_added * 20 < src_removed
        && literal_added * 20 < src_copied
    {
        return None;
    }
    Some(merge_score)
}

/// When a filepair has as much edit (insert and delete) as `break_score`,
/// it is first considered to be a rewrite and broken into a
/// create and delete filepair. This is to help breaking a
/// file that had too much new stuff added, possibly from
/// moving contents from another file, so that rename/copy can
/// match it with the other file.
///
/// After a pair is broken according to break_score and
/// subjected to rename/copy, both of them may survive intact,
/// due to lack of suitable rename/copy peer. Or, the caller
/// may be calling us without using rename/copy. When that
/// happens, we merge the broken pieces back into one
/// modification together if the pair did not have more than
/// this much delete. For this computation, we do not take
/// insert into account at all. If you start from a 100-line
/// file and delete 97 lines of it, it does not matter if you
/// add 27 lines to it to make a new 30-line file or if you add
/// 997 lines to it to make a 1000-line file. Either way what
/// you did was a rewrite of 97%. On the other hand, if you
/// delete 3 lines, keeping 97 lines intact, it does not matter
/// if you add 3 lines to it to make a new 100-line file or if
/// you add 903 lines to it to make a new 1000-line file.
/// Either way you did a lot of additions and not a rewrite.
/// This merge happens to catch the latter case. A merge_score
/// of 80% would be a good default value (a broken pair that
/// has score lower than merge_score will be merged back
/// together).
pub fn diffcore_break(r: &'static Repository, queue: &mut DiffQueue, break_score: i32) {
    let or_default = |score: i32, default| if score == 0 { default } else { score };
    let merge_score = or_default(break_score >> 16 & 0xFFFF, DEFAULT_MERGE_SCORE);
    let break_score = or_default(break_score & 0xFFFF, DEFAULT_BREAK_SCORE);

    let mut outq = DiffQueue::new();
    for p in queue.iter() {
        // We deal only with in-place edit of blobs.
        // We do not break anything else.
        let is_blob = |spec: &DiffFilespec| spec.valid() && ObjectType::from_mode(spec.mode.get()) == ObjectType::Blob;
        if is_blob(&p.one)
            && is_blob(&p.two)
            && p.one.path() == p.two.path()
            && let Some(score) = should_break(r, queue, &p.one, &p.two, break_score)
        {
            // Split this into delete and create

            // Set score to 0 for the pair that
            // needs to be merged back together
            // should they survive rename/copy.
            // Also we do not want to break very
            // small files.
            let score = if score < merge_score { 0 } else { score };
            let deletion = (p.one.clone(), DiffFilespec::new(p.one.path()));
            let creation = (DiffFilespec::new(p.two.path()), p.two.clone());
            for (one, two) in [deletion, creation] {
                let dp = diff_queue(&mut outq, one, two);
                dp.score.set(score as u16);
                dp.broken_pair.set(true);
            }
            p.one.free_blob();
            p.two.free_blob();
            continue;
        }
        p.one.free_data();
        p.two.free_data();
        outq.push(p.clone());
    }
    *queue = outq;
}

/// `p` and `pp` are broken pairs we want to merge
fn merge_broken(p: &DiffFilepair, pp: &DiffFilepair, outq: &mut DiffQueue) {
    // d must be a delete half
    let (d, c) = if p.one.valid() { (p, pp) } else { (pp, p) };
    // Sanity check
    if !d.one.valid() {
        die!("internal error in merge #1");
    }
    if d.two.valid() {
        die!("internal error in merge #2");
    }
    if c.one.valid() {
        die!("internal error in merge #3");
    }
    if !c.two.valid() {
        die!("internal error in merge #4");
    }

    let dp = diff_queue(outq, d.one.clone(), c.two.clone());
    dp.score.set(p.score.get());
    // We will be one extra user of the same src side of the
    // broken pair, if it was used as the rename source for other
    // paths elsewhere. Increment to mark that the path stays
    // in the resulting tree.
    d.one.rename_used.set(d.one.rename_used.get() + 1);
}

pub fn diffcore_merge_broken(queue: &mut DiffQueue) {
    let mut outq = DiffQueue::new();
    let mut pairs: Vec<Option<Rc<DiffFilepair>>> = std::mem::take(queue).into_iter().map(Some).collect();
    let is_intact = |p: &DiffFilepair| p.broken_pair.get() && p.one.path() == p.two.path();

    for i in 0..pairs.len() {
        // None if we already merged this with its peer
        let Some(p) = pairs[i].take() else { continue };
        if is_intact(&p) {
            // If the peer also survived rename/copy, then
            // we merge them back together.
            let peer = pairs[i + 1..]
                .iter_mut()
                .find(|pp| pp.as_ref().is_some_and(|pp| is_intact(pp) && p.one.path() == pp.two.path()));
            if let Some(pp) = peer.and_then(Option::take) {
                merge_broken(&p, &pp, &mut outq);
                continue;
            }
            // The peer did not survive, so we keep
            // it in the output.
        }
        outq.push(p);
    }
    *queue = outq;
}
