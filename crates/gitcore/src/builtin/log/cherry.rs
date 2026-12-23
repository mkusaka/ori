//! `git cherry`

use crate::alloc::CommitRef;
use crate::commit::lookup_commit_reference;
use crate::diff::{DiffOptions, diffcore_std};
use crate::environment::DEFAULT_ABBREV;
use crate::hash::ObjectId;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::odb::OBJECT_INFO_FOR_PREFETCH;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_abbrev, opt_verbose};
use crate::patch_ids::PatchIds;
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::promisor_remote::{promisor_remote_get_direct, repo_has_promisor_remote};
use crate::remote::{branch_get, branch_get_upstream};
use crate::repository::{Repository, the_repository};
use crate::revision::*;
use crate::tree_diff::{diff_root_tree_oid, diff_tree_oid};
use crate::usage::b;
use crate::userdiff::userdiff_find_by_path;
use std::cell::Cell;
use std::collections::BTreeSet;

const CHERRY_USAGE: [&str; 1] = ["git cherry [-v] [<upstream> [<head> [<limit>]]]"];

/// Given a range `a..b`, get all patch ids for `b..a`.
pub(super) fn get_patch_ids(rev: &RevInfo) -> PatchIds {
    let r = the_repository();
    let [o1, o2] = rev.pending[..].iter().map(|entry| entry.item).collect::<Vec<_>>()[..] else {
        die!("need exactly one range");
    };
    let (flags1, flags2) = (o1.flags(), o2.flags());
    let (c1, c2) = (lookup_commit_reference(r, &o1.oid), lookup_commit_reference(r, &o2.oid));

    if flags1 & UNINTERESTING == flags2 & UNINTERESTING {
        die!("not a range");
    }

    let mut ids = PatchIds::new(r);

    let mut check_rev = RevInfo::new(r, rev.prefix.as_deref());
    check_rev.max_parents = 1;
    o1.replace_flags(flags1 ^ UNINTERESTING);
    o2.replace_flags(flags2 ^ UNINTERESTING);
    check_rev.add_pending_object(Some(o1), b"o1");
    check_rev.add_pending_object(Some(o2), b"o2");
    if !check_rev.prepare_walk() {
        die!("revision walk setup failed");
    }

    while let Some(commit) = check_rev.get_revision() {
        ids.add(commit);
    }

    // reset for next revision walk
    for c in [c1, c2].into_iter().flatten() {
        crate::commit::clear_commit_marks(c, SEEN | UNINTERESTING | SHOWN | ADDED);
    }
    o1.replace_flags(flags1);
    o2.replace_flags(flags2);
    ids
}

/// Returns whether `arg` names a commit.
fn add_pending_commit(arg: &[u8], revs: &mut RevInfo, flags: u32) -> bool {
    let r = the_repository();
    let Some(commit) = repo_get_oid(r, arg).and_then(|oid| lookup_commit_reference(r, &oid)) else {
        return false;
    };
    commit.object.set_flags(flags);
    revs.add_pending_object(Some(commit.obj()), arg);
    true
}

fn print_commit(sign: char, commit: CommitRef, verbose: bool, abbrev: i32, revs: &RevInfo) {
    let mut line = Vec::new();
    addf!(line, "{} {}", sign, repo_find_unique_abbrev(the_repository(), &commit.object.oid, abbrev));
    if verbose {
        line.push(b' ');
        pp_commit_easy(CmitFmt::Oneline, commit, &mut line);
    }
    line.push(b'\n');
    revs.diffopt.out().write(&line);
}

/// Enumerate blob names from a single commit's diff, inserting them into `blobs`.
/// Skips files whose userdiff driver explicitly declares binary status,
/// since patch-ID uses the object names for those and
/// never reads blob content.
fn collect_diff_blob_oids(commit: CommitRef, opts: &mut DiffOptions, blobs: &mut BTreeSet<ObjectId>) {
    // Merge commits are filtered out by patch_id_defined() in patch_ids.rs,
    // so we'll never be called with one.
    match commit.parents() {
        Some(parent) => diff_tree_oid(Some(&parent.item.get().object.oid), Some(&commit.object.oid), b"", opts),
        None => diff_root_tree_oid(&commit.object.oid, b"", opts),
    }
    diffcore_std(opts);

    let r = opts.repo;
    for p in std::mem::take(&mut opts.queue) {
        // Skip binary files
        if userdiff_find_by_path(Some(&r.index()), &p.one.path.borrow()).is_some_and(|drv| drv.binary > 0) {
            continue;
        }
        for side in [&p.one, &p.two] {
            if side.valid() && r.objects().read_object_info(&side.oid.get(), None, OBJECT_INFO_FOR_PREFETCH).is_err() {
                blobs.insert(side.oid.get());
            }
        }
    }
}

/// Prefetch blobs for git cherry in partial clones.
///
/// Called between the revision walk (which builds the head-side
/// commit list) and the comparison of the patch ids.
///
/// Commits whose header-only ids collide are the ones that would need the
/// full patch id during the lookup and cause blobs to be read on demand, and we
/// want to prefetch them all at once instead.
fn prefetch_cherry_blobs(repo: &'static Repository, list: &[CommitRef], ids: &mut PatchIds) {
    // Exit if we're not in a partial clone
    if !repo_has_promisor_remote(repo) {
        return;
    }

    // Find header-only collisions, gather blobs from those commits
    let mut blobs = BTreeSet::new();
    for &c in list {
        let candidates = ids.header_matches(c);
        for &other in &candidates {
            collect_diff_blob_oids(other, &mut ids.diffopts, &mut blobs);
        }
        if !candidates.is_empty() {
            collect_diff_blob_oids(c, &mut ids.diffopts, &mut blobs);
        }
    }

    // If we have any blobs to fetch, fetch them
    if !blobs.is_empty() {
        promisor_remote_get_direct(repo, &blobs.into_iter().collect::<Vec<_>>());
    }
}

pub fn cmd_cherry(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let verbose = Cell::new(0);
    let abbrev = Cell::new(0);
    let options = [opt_abbrev(&abbrev, || DEFAULT_ABBREV.get()), opt_verbose(&verbose, "be verbose")];

    parse_options(&mut args, prefix, &options, &CHERRY_USAGE, 0);

    let upstream = match args.len() {
        1..=3 => args[0].clone(),
        _ => match branch_get_upstream(branch_get(None)) {
            Ok(upstream) => upstream.to_vec(),
            Err(_) => {
                eprintf!(_("Could not find a tracked remote branch, please specify <upstream> manually.\n"));
                usage_with_options(&CHERRY_USAGE, &options);
            }
        },
    };
    let given = if args.len() <= 3 { &args[..] } else { &[] };
    let head = given.get(1).map_or(b"HEAD".as_slice(), Vec::as_slice);

    let mut revs = RevInfo::new(r, prefix);
    revs.max_parents = 1;

    if !add_pending_commit(head, &mut revs, 0) {
        die!("unknown commit {}", b(head));
    }
    if !add_pending_commit(&upstream, &mut revs, UNINTERESTING) {
        die!("unknown commit {}", b(&upstream));
    }

    // Don't say anything if head and upstream are the same.
    if let [o1, o2] = &revs.pending[..]
        && o1.item.oid == o2.item.oid
    {
        return 0;
    }

    let mut ids = get_patch_ids(&revs);

    if let Some(limit) = given.get(2)
        && !add_pending_commit(limit, &mut revs, UNINTERESTING)
    {
        die!("unknown commit {}", b(limit));
    }

    // reverse the list of commits
    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }
    let mut list = Vec::new();
    while let Some(commit) = revs.get_revision() {
        list.push(commit);
    }
    list.reverse();

    prefetch_cherry_blobs(r, &list, &mut ids);

    for commit in list {
        let sign = if ids.has(commit) { '-' } else { '+' };
        print_commit(sign, commit, verbose.get() != 0, abbrev.get(), &revs);
    }
    0
}
