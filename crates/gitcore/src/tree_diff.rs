//! Helper functions for tree diff generation. Ported from tree-diff.c.

use crate::diff::*;
use crate::dir::within_depth;
use crate::hash::ObjectId;
use crate::object::{S_IFDIR, S_IFMT};
use crate::pathspec::*;
use crate::tree::base_name_compare;
use crate::tree_walk::{Interesting, NameEntry, TreeDesc, fill_tree_descriptor, tree_entry_interesting};
use std::cmp::Ordering;
use std::rc::Rc;

/// Returns true if and only if "dir" is a leading directory of "path"
fn is_dir_prefix(path: &[u8], dir: &[u8]) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

fn check_recursion_depth(name: &[u8], ps: &Pathspec, max_depth: i32) -> bool {
    if ps.items.is_empty() {
        return within_depth(name, 1, max_depth);
    }

    // We look through the pathspecs in reverse-sorted order, because we
    // want to find the longest match first (e.g., "a/b" is better for
    // checking depth than "a/b/c").
    for item in ps.items.iter().rev() {
        // If the name to match is longer than the pathspec, then we
        // are only interested if the pathspec matches and we are
        // within the allowed depth.
        if name.len() >= item.match_.len() {
            if !is_dir_prefix(name, &item.match_) {
                continue;
            }
            return within_depth(&name[item.match_.len()..], 1, max_depth);
        }

        // Otherwise, our name is shorter than the pathspec. We need to
        // check if it is a prefix of the pathspec; if so, we must
        // always recurse in order to process further (the resulting
        // paths we find might or might not match our pathspec, but we
        // cannot know until we recurse).
        if is_dir_prefix(&item.match_, name) {
            return true;
        }
    }
    false
}

fn should_recurse(name: &[u8], opt: &DiffOptions) -> bool {
    if !opt.flags.recursive {
        return false;
    }
    if !opt.max_depth_valid {
        return true;
    }

    // We catch this during diff_setup_done, but let's double-check
    // against any internal munging.
    if opt.pathspec.has_wildcard {
        BUG!("wildcard pathspecs are incompatible with max-depth");
    }
    check_recursion_depth(name, &opt.pathspec, opt.max_depth)
}

/// Compare two tree entries, taking into account only path/S_ISDIR(mode),
/// but not their sha1's.
///
/// NOTE files and directories *always* compare differently, even when having
///      the same name - thanks to base_name_compare().
///
/// NOTE empty (=invalid) descriptor(s) take part in comparison as +infty,
///      so that they sort *after* valid tree entries.
///
///      Due to this convention, if trees are scanned in sorted order, all
///      non-empty descriptors will be processed first.
fn tree_entry_pathcmp(t1: &TreeDesc<'_>, t2: &TreeDesc<'_>) -> Ordering {
    match (t1.entry(), t2.entry()) {
        // empty descriptors sort after valid tree entries
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(e1), Some(e2)) => base_name_compare(e1.path, e1.mode, e2.path, e2.mode),
    }
}

/// convert path -> opt->diff_*() callbacks
///
/// emits diff to first parent only, and tells diff tree-walker that we are done
/// with p and it can be freed.
fn emit_diff_first_parent_only(opt: &mut DiffOptions, p: &CombineDiffPath) -> bool {
    let p0 = &p.parent[0];
    if p.mode != 0 && p0.mode != 0 {
        opt.call_change(&DiffChange {
            old_mode: p0.mode,
            new_mode: p.mode,
            old_oid: &p0.oid,
            new_oid: &p.oid,
            old_oid_valid: true,
            new_oid_valid: true,
            fullpath: &p.path,
            old_dirty_submodule: 0,
            new_dirty_submodule: 0,
        });
    } else {
        let (addremove, oid, mode) = if p.mode != 0 { (b'+', &p.oid, p.mode) } else { (b'-', &p0.oid, p0.mode) };
        let change = DiffAddRemove { addremove, mode, oid, oid_valid: true, fullpath: &p.path, dirty_submodule: 0 };
        opt.call_add_remove(&change);
    }
    false // we are done with p
}

/// A parent tree
struct Parent<'a> {
    desc: TreeDesc<'a>,
    /// `S_IFXMIN_NEQ`: the entry != entry of tp[imin] (see
    /// `ll_diff_tree_paths()` for what it means there)
    ///
    /// we will update/use/emit entry for diff only with it unset.
    neq: bool,
}

/// The entry of a parent if it is present and is the one of tp[imin]
fn valid_entry<'a>(tp: &Parent<'a>) -> Option<NameEntry<'a>> {
    if tp.neq { None } else { tp.desc.entry().copied() }
}

/// new path should be added to combine diff
///
/// 3 cases on how/when it should be called and behaves:
///
///  t, !tp         -> path added, all parents lack it
/// !t,  tp         -> path removed from all parents
///  t,  tp         -> path modified/added
///                    (M for tp[i]=tp[imin], A otherwise)
///
/// `tp` has one entry for each parent, empty where the path is not that of
/// tp[imin].
fn emit_path(
    tail: &mut Vec<CombineDiffPath>,
    base: &mut Vec<u8>,
    opt: &mut DiffOptions,
    t: Option<&NameEntry<'_>>,
    tp: &[Option<NameEntry<'_>>],
    depth: i32,
) {
    // If a path was removed, take path from imin parent. Also take
    // mode from that parent, to decide on recursion(1).
    //
    // 1) all modes for tp[i]=tp[imin] should be the same wrt
    //    S_ISDIR, thanks to base_name_compare().
    let Some(entry) = t.or_else(|| tp.iter().flatten().next()) else {
        BUG!("at least something has to be valid");
    };
    let old_baselen = base.len();
    base.extend_from_slice(entry.path);

    let recurse = entry.mode & S_IFMT == S_IFDIR && should_recurse(base, opt);
    if !recurse || opt.flags.tree_in_recursive {
        let null_oid = opt.repo.hash_algo().null_oid();
        let status = |tpi_valid: bool| match (t, tpi_valid) {
            (None, _) => DIFF_STATUS_DELETED,
            (_, true) => DIFF_STATUS_MODIFIED,
            (_, false) => DIFF_STATUS_ADDED,
        };
        let parent = |tpi: &Option<NameEntry<'_>>| CombineDiffParent {
            status: status(tpi.is_some()),
            mode: tpi.map_or(0, |entry| entry.mode),
            oid: tpi.map_or(null_oid, |entry| entry.oid),
            path: None,
        };
        let p = CombineDiffPath {
            path: base.clone(),
            mode: t.map_or(0, |entry| entry.mode),
            oid: t.map_or(null_oid, |entry| entry.oid),
            parent: tp.iter().map(parent).collect(),
        };
        let pathchange = opt.pathchange.clone();
        if pathchange.is_none_or(|pathchange| pathchange(opt, &p)) {
            tail.push(p);
        }
    }

    if recurse {
        let parents_oid: Vec<Option<ObjectId>> = tp.iter().map(|tpi| tpi.map(|entry| entry.oid)).collect();
        base.push(b'/');
        ll_diff_tree_paths(tail, t.map(|entry| &entry.oid), &parents_oid, base, opt, depth + 1);
    }
    base.truncate(old_baselen);
}

fn skip_uninteresting<'a>(t: &mut TreeDesc<'a>, end: TreeDesc<'a>, base: &mut Vec<u8>, opt: &DiffOptions) {
    while let Some(entry) = t.entry() {
        match tree_entry_interesting(opt.repo, entry, base, &opt.pathspec) {
            Interesting::EntryNot => t.update(),
            Interesting::AllEntriesNot => *t = end,
            _ => break,
        }
    }
}

/// ∀ pi=p\[imin\]  pi↓
fn update_tp_entries(tp: &mut [Parent<'_>]) {
    tp.iter_mut().filter(|tpi| !tpi.neq).for_each(|tpi| tpi.desc.update());
}

/// generate paths for combined diff D(sha1,parents_oid[])
///
/// Resulting paths are appended to the list of paths, and also, are
/// emitted on the go via opt->pathchange() callback, so it is possible to
/// process the result as batch or incrementally.
///
/// The paths are generated scanning new tree and all parents trees
/// simultaneously, similarly to what diff_tree() was doing for 2 trees.
/// The theory behind such scan is as follows:
///
/// ```text
/// D(T,P1...Pn) calculation scheme
/// -------------------------------
///
/// D(T,P1...Pn) = D(T,P1) ^ ... ^ D(T,Pn)      (regarding resulting paths set)
///
///      D(T,Pj)         - diff between T..Pj
///      D(T,P1...Pn)    - combined diff from T to parents P1,...,Pn
///
///
/// We start from all trees, which are sorted, and compare their entries in
/// lock-step:
///
///       T     P1       Pn
///       -     -        -
///      |t|   |p1|     |pn|
///      |-|   |--| ... |--|      imin = argmin(p1...pn)
///      | |   |  |     |  |
///      |-|   |--|     |--|
///      |.|   |. |     |. |
///       .     .        .
///       .     .        .
///
/// at any time there could be 3 cases:
///
///      1)  t < p[imin];
///      2)  t > p[imin];
///      3)  t = p[imin].
///
/// Schematic deduction of what every case means, and what to do, follows:
///
/// 1)  t < p[imin]  ->  ∀j t ∉ Pj  ->  "+t" ∈ D(T,Pj)  ->  D += "+t";  t↓
///
/// 2)  t > p[imin]
///
///     2.1) ∃j: pj > p[imin]  ->  "-p[imin]" ∉ D(T,Pj)  ->  D += ø;  ∀ pi=p[imin]  pi↓
///     2.2) ∀i  pi = p[imin]  ->  pi ∉ T  ->  "-pi" ∈ D(T,Pi)  ->  D += "-p[imin]";  ∀i pi↓
///
/// 3)  t = p[imin]
///
///     3.1) ∃j: pj > p[imin]  ->  "+t" ∈ D(T,Pj)  ->  only pi=p[imin] remains to investigate
///     3.2) pi = p[imin]  ->  investigate δ(t,pi)
///      |
///      |
///      v
///
///     3.1+3.2) looking at δ(t,pi) ∀i: pi=p[imin] - if all != ø  ->
///
///                       ⎧δ(t,pi)  - if pi=p[imin]
///              ->  D += ⎨
///                       ⎩"+t"     - if pi>p[imin]
///
///
///     in any case t↓  ∀ pi=p[imin]  pi↓
/// ```
///
/// NOTE
///
/// Usual diff D(A,B) is by definition the same as combined diff `D(A,[B])`,
/// so this diff paths generator can, and is used, for plain diffs
/// generation too.
///
/// Please keep attention to the common `D(A,[B])` case when working on the
/// code, in order not to slow it down.
///
/// NOTE
/// there must be at least one parent.
fn ll_diff_tree_paths(
    tail: &mut Vec<CombineDiffPath>,
    oid: Option<&ObjectId>,
    parents_oid: &[Option<ObjectId>],
    base: &mut Vec<u8>,
    opt: &mut DiffOptions,
    depth: i32,
) {
    let r = opt.repo;
    if depth > r.settings().max_allowed_tree_depth {
        die!(raw "exceeded maximum allowed tree depth");
    }

    // load parents first, as they are probably already cached.
    //
    // ( log_tree_diff() parses commit->parent before calling here via
    //   diff_tree_oid(parent, commit) )
    let algo = r.hash_algo();
    let tptree: Vec<Vec<u8>> = parents_oid.iter().map(|oid| fill_tree_descriptor(r, oid.as_ref())).collect();
    let mut tp: Vec<Parent<'_>> =
        tptree.iter().map(|tree| Parent { desc: TreeDesc::new(algo, tree), neq: false }).collect();
    let ttree = fill_tree_descriptor(r, oid);
    let mut t = TreeDesc::new(algo, &ttree);
    let end = TreeDesc::new(algo, &[]);

    // Enable recursion indefinitely
    opt.pathspec.recursive = opt.flags.recursive;

    let mut entries = Vec::with_capacity(tp.len());
    loop {
        if diff_can_quit_early(opt) || opt.max_changes != 0 && opt.queue.len() as i64 > i64::from(opt.max_changes) {
            break;
        }

        if !opt.pathspec.items.is_empty() {
            skip_uninteresting(&mut t, end, base, opt);
            for tpi in &mut tp {
                skip_uninteresting(&mut tpi.desc, end, base, opt);
            }
        }

        // comparing is finished when all trees are done
        if t.size() == 0 && tp.iter().all(|tpi| tpi.desc.size() == 0) {
            break;
        }

        // lookup imin = argmin(p1...pn),
        // mark entries whether they =p[imin] along the way
        let mut imin = 0;
        tp[0].neq = false;
        for i in 1..tp.len() {
            let cmp = tree_entry_pathcmp(&tp[i].desc, &tp[imin].desc);
            if cmp.is_lt() {
                imin = i;
            }
            tp[i].neq = cmp.is_gt();
        }
        // fixup markings for entries before imin
        for tpi in &mut tp[..imin] {
            tpi.neq = true; // pi > p[imin]
        }

        // compare t vs p[imin]
        let cmp = tree_entry_pathcmp(&t, &tp[imin].desc);
        let entry = if cmp.is_gt() { None } else { t.entry().copied() };
        entries.clear();
        entries.extend(tp.iter().map(|tpi| if cmp.is_lt() { None } else { valid_entry(tpi) }));

        let skip = !opt.flags.find_copies_harder
            && match cmp {
                // t = p[imin]: is there a pi = p[imin] with diff(t,pi) = ø ?
                //
                // D += {δ(t,pi) if pi=p[imin];  "+a" if pi > p[imin]}
                Ordering::Equal => entries
                    .iter()
                    .flatten()
                    .any(|tpi| entry.is_some_and(|entry| (entry.oid, entry.mode) == (tpi.oid, tpi.mode))),
                // t < p[imin]: D += "+t"
                Ordering::Less => false,
                // t > p[imin]: ∀i pi=p[imin] -> D += "-p[imin]"
                Ordering::Greater => tp.iter().any(|tpi| tpi.neq),
            };
        if !skip {
            emit_path(tail, base, opt, entry.as_ref(), &entries, depth);
        }

        // t↓,  ∀ pi=p[imin]  pi↓
        if cmp.is_le() {
            t.update();
        }
        if cmp.is_ge() {
            update_tp_entries(&mut tp);
        }
    }
}

pub fn diff_tree_paths(
    oid: Option<&ObjectId>,
    parents_oid: &[Option<ObjectId>],
    base: &mut Vec<u8>,
    opt: &mut DiffOptions,
) -> Vec<CombineDiffPath> {
    let mut paths = Vec::new();
    ll_diff_tree_paths(&mut paths, oid, parents_oid, base, opt, 0);
    paths
}

/// Does it look like the resulting diff might be due to a rename?
///  - single entry
///  - not a valid previous file
fn diff_might_be_rename(opt: &DiffOptions) -> bool {
    matches!(&opt.queue[..], [p] if !p.one.valid())
}

fn try_to_follow_renames(
    old_oid: Option<&ObjectId>,
    new_oid: Option<&ObjectId>,
    base: &mut Vec<u8>,
    opt: &mut DiffOptions,
) {
    // follow-rename code is very specific, we need exactly one
    // path. Magic that matches more than one path is not
    // supported.
    opt.pathspec.guard(PATHSPEC_FROMTOP | PATHSPEC_LITERAL);

    // Remove the file creation entry from the diff queue, and remember it
    let mut choice = opt.queue.remove(0);
    let followed = opt.pathspec.items[0].match_.clone();

    let mut diff_opts = DiffOptions::new(opt.repo);
    diff_opts.flags.recursive = true;
    diff_opts.flags.find_copies_harder = true;
    diff_opts.output_format = DIFF_FORMAT_NO_OUTPUT;
    diff_opts.single_follow = Some(followed.clone());
    diff_opts.break_opt = opt.break_opt;
    diff_opts.rename_score = opt.rename_score;
    diff_setup_done(&mut diff_opts);
    ll_diff_tree_oid(old_oid, new_oid, base, &mut diff_opts);
    diffcore_std(&mut diff_opts);

    // Go through the new set of filepairing, and see if we find a more interesting one
    let is_source = |status| matches!(status, DIFF_STATUS_RENAMED | DIFF_STATUS_COPIED);
    let source = diff_opts.queue.into_iter().find(|p| is_source(p.status.get()) && p.two.path()[..] == followed[..]);
    opt.found_follow = source.is_some();

    // Found a source? Not only do we use that for the new
    // queue, we will also use that as the path in
    // the future!
    if let Some(p) = source {
        // Update the path we use from now on..
        let path = p.one.path();
        opt.pathspec =
            parse_pathspec(PATHSPEC_ALL_MAGIC & !PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, Some(b""), &[&path[..]]);

        // The caller expects us to return a set of vanilla
        // filepairs to let a later call to diffcore_std()
        // it makes to sort the renames out (among other
        // things), but we already have found renames
        // ourselves; found_follow signals diffcore_std() not to muck with
        // rename information.
        choice = p;
    }

    // Discard all the non-relevant file pairs, and re-instate the one we want
    // (which might be either the original one, or the rename/copy we found)
    opt.queue = vec![choice];
}

fn ll_diff_tree_oid(old_oid: Option<&ObjectId>, new_oid: Option<&ObjectId>, base: &mut Vec<u8>, opt: &mut DiffOptions) {
    let pathchange_old = opt.pathchange.replace(Rc::new(emit_diff_first_parent_only));
    diff_tree_paths(new_oid, &[old_oid.copied()], base, opt);
    opt.pathchange = pathchange_old;
}

pub fn diff_tree_oid(old_oid: Option<&ObjectId>, new_oid: Option<&ObjectId>, base_str: &[u8], opt: &mut DiffOptions) {
    let mut base = base_str.to_vec();
    ll_diff_tree_oid(old_oid, new_oid, &mut base, opt);
    if base_str.is_empty() && opt.flags.follow_renames && diff_might_be_rename(opt) {
        try_to_follow_renames(old_oid, new_oid, &mut base, opt);
    }
}

pub fn diff_root_tree_oid(new_oid: &ObjectId, base: &[u8], opt: &mut DiffOptions) {
    diff_tree_oid(None, Some(new_oid), base, opt);
}
