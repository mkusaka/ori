//! `git diff`. Ported from builtin/diff.c.
//!
//! Copyright (c) 2006 Junio C Hamano

use crate::alloc::ObjectRef;
use crate::combine_diff::diff_tree_combined;
use crate::config::repo_config;
use crate::diff::*;
use crate::diff_lib::*;
use crate::diff_merges::diff_merges_set_dense_combined_if_unset;
use crate::diff_no_index::diff_no_index;
use crate::diffcore::{DiffFilespec, diff_queue};
use crate::hash::{HashAlgo, ObjectId};
use crate::lockfile::LockFile;
use crate::object::*;
use crate::pathspec::{PATHSPEC_FROMTOP, PATHSPEC_LITERAL};
use crate::precompose_utf8::precompose_argv_prefix;
use crate::read_cache::{REFRESH_QUIET, REFRESH_UNMERGED};
use crate::repository::{Repository, the_repository};
use crate::revision::setup_revisions;
use crate::revision::{NO_AGE, RevCmd, RevInfo, SYMMETRIC_LEFT, UNINTERESTING};
use crate::setup::{path_inside_repo, setup_git_directory_gently, setup_work_tree};
use crate::tag::deref_tag;
use crate::tree::lookup_tree;
use crate::tree_diff::diff_tree_oid;
use crate::usage::b;
use crate::wrapper::{chdir, lstat};

/// Why there is no repository to compare with
#[derive(Clone, Copy, PartialEq, Eq)]
enum NoIndex {
    Explicit,
    Implicit,
}

fn usage() -> ! {
    usagef!(
        "git diff [<options>] [<commit>] [--] [<path>...]
   or: git diff [<options>] --cached [--merge-base] [<commit>] [--] [<path>...]
   or: git diff [<options>] [--merge-base] <commit> [<commit>...] <commit> [--] [<path>...]
   or: git diff [<options>] <commit>...<commit> [--] [<path>...]
   or: git diff [<options>] <blob> <blob>
   or: git diff [<options>] --no-index [--] <path> <path> [<pathspec>...]
{}",
        COMMON_DIFF_OPTIONS_HELP
    )
}

fn blob_path(entry: &ObjectArrayEntry) -> &[u8] {
    entry.path.as_deref().or(entry.name.as_deref()).unwrap_or_default()
}

/// One side of a comparison
struct Side<'a> {
    mode: u32,
    oid: ObjectId,
    oid_valid: bool,
    path: &'a [u8],
}

fn stuff_change<'a>(opt: &mut DiffOptions, mut old: Side<'a>, mut new: Side<'a>) {
    if !old.oid.is_null() && !new.oid.is_null() && old.oid == new.oid && old.mode == new.mode {
        return;
    }

    if opt.flags.reverse_diff {
        std::mem::swap(&mut old.mode, &mut new.mode);
        std::mem::swap(&mut old.oid, &mut new.oid);
        std::mem::swap(&mut old.path, &mut new.path);
    }

    if let Some(prefix) = &opt.prefix
        && !(old.path.starts_with(&prefix[..opt.prefix_length]) && new.path.starts_with(&prefix[..opt.prefix_length]))
    {
        return;
    }

    let one = DiffFilespec::new(old.path);
    let two = DiffFilespec::new(new.path);
    one.fill(&old.oid, old.oid_valid, old.mode);
    two.fill(&new.oid, new.oid_valid, new.mode);

    diff_queue(&mut opt.queue, one, two);
}

/// Blob vs file in the working tree
fn builtin_diff_b_f(revs: &mut RevInfo, args: &[Vec<u8>], blob: &ObjectArrayEntry) {
    if args.len() > 1 {
        usage();
    }

    revs.prune_data.guard(PATHSPEC_FROMTOP | PATHSPEC_LITERAL);
    let path = revs.prune_data.items[0].match_.clone();

    let Some(st) = lstat(&path) else {
        die_errno!("failed to stat '{}'", b(&path));
    };
    let mode = u32::from(st.st_mode);
    if !matches!(mode & S_IFMT, S_IFREG | S_IFLNK) {
        die!("'{}': not a regular file or symlink", b(&path));
    }

    diff_set_mnemonic_prefix(&mut revs.diffopt, b"o/", b"w/");

    let mode = canon_mode(mode);
    let blob_mode = if blob.mode == S_IFINVALID { mode } else { blob.mode };
    let old =
        Side { mode: blob_mode, oid: blob.item.oid, oid_valid: true, path: blob.path.as_deref().unwrap_or(&path) };
    let new = Side { mode, oid: revs.repo.hash_algo().null_oid(), oid_valid: false, path: &path };
    stuff_change(&mut revs.diffopt, old, new);
    diffcore_std(&mut revs.diffopt);
    diff_flush(&mut revs.diffopt);
}

fn builtin_diff_blobs(revs: &mut RevInfo, args: &[Vec<u8>], blobs: &[ObjectArrayEntry]) {
    if args.len() > 1 {
        usage();
    }

    fn side(entry: &ObjectArrayEntry) -> Side<'_> {
        let mode = if entry.mode == S_IFINVALID { canon_mode(S_IFREG | 0o644) } else { entry.mode };
        Side { mode, oid: entry.item.oid, oid_valid: true, path: blob_path(entry) }
    }
    stuff_change(&mut revs.diffopt, side(&blobs[0]), side(&blobs[1]));
    diffcore_std(&mut revs.diffopt);
    diff_flush(&mut revs.diffopt);
}

fn builtin_diff_index(revs: &mut RevInfo, args: &[Vec<u8>]) {
    let mut option = 0;
    for arg in &args[1..] {
        match arg.as_slice() {
            b"--cached" | b"--staged" => option |= DIFF_INDEX_CACHED,
            b"--merge-base" => option |= DIFF_INDEX_MERGE_BASE,
            _ => usage(),
        }
    }
    // Make sure there is one revision (i.e. pending object),
    // and there is no revision filtering parameters.
    if revs.pending.len() != 1 || revs.max_count != -1 || revs.min_age != NO_AGE || revs.max_age != NO_AGE {
        usage();
    }
    if option & DIFF_INDEX_CACHED == 0 {
        setup_work_tree(revs.repo);
        revs.repo.read_index_preload(Some(&revs.diffopt.pathspec), 0);
    } else {
        revs.repo.read_index();
    }
    run_diff_index(revs, option);
}

fn builtin_diff_tree(revs: &mut RevInfo, args: &[Vec<u8>], ent0: &ObjectRef, ent1: &ObjectRef) {
    let mut merge_base = false;
    for arg in &args[1..] {
        if arg != b"--merge-base" {
            usage();
        }
        merge_base = true;
    }

    let (one, two) = if merge_base {
        (diff_get_merge_base(revs), revs.pending[1].item.oid)
    } else if ent1.has(UNINTERESTING) {
        // We saw two trees, ent0 and ent1. If ent1 is uninteresting,
        // swap them.
        (ent1.oid, ent0.oid)
    } else {
        (ent0.oid, ent1.oid)
    };
    diff_tree_oid(Some(&one), Some(&two), b"", &mut revs.diffopt);
    revs.log_tree_diff_flush();
}

fn builtin_diff_combined(revs: &mut RevInfo, args: &[Vec<u8>], ent: &[ObjectRef], first_non_parent: Option<usize>) {
    if args.len() > 1 {
        usage();
    }
    let Some(first_non_parent) = first_non_parent else {
        die!("no merge given, only parents.");
    };

    diff_merges_set_dense_combined_if_unset(revs);

    let mut parents: Vec<ObjectId> = ent.iter().map(|obj| obj.oid).collect();
    let merge = parents.remove(first_non_parent);
    diff_tree_combined(&merge, &parents, revs);
}

fn refresh_index_quietly() {
    let r = the_repository();
    let mut lock_file = LockFile::new();
    if r.hold_locked_index(&mut lock_file, 0) < 0 {
        return;
    }
    r.index().discard();
    r.read_index();
    r.index().refresh(REFRESH_QUIET | REFRESH_UNMERGED, None, None, None);
    r.update_index_if_able(&mut lock_file);
}

fn builtin_diff_files(revs: &mut RevInfo, args: &[Vec<u8>]) {
    let mut options = 0;
    for arg in args[1..].iter().take_while(|arg| arg.starts_with(b"-")) {
        match arg.as_slice() {
            b"--base" => revs.max_count = 1,
            b"--ours" => revs.max_count = 2,
            b"--theirs" => revs.max_count = 3,
            b"-q" => options |= DIFF_SILENT_ON_REMOVED,
            b"-h" => usage(),
            _ => {
                error!("invalid option: {}", b(arg));
                usage();
            }
        }
    }

    // "diff --base" should not combine merges because it was not
    // asked to. "diff -c" should not densify (if the user wants
    // dense one, --cc can be explicitly asked for, or just rely
    // on the default).
    if revs.max_count == -1 && revs.diffopt.output_format & DIFF_FORMAT_PATCH != 0 {
        diff_merges_set_dense_combined_if_unset(revs);
    }

    setup_work_tree(revs.repo);
    revs.repo.read_index_preload(Some(&revs.diffopt.pathspec), 0);
    run_diff_files(revs, options);
}

/// What is needed to handle `A...B`
struct Symdiff {
    /// All `rev.pending` indices that the caller should ignore (extra merge
    /// bases, of which there might be many, and A in A...B). Note that the
    /// chosen merge base and right side are NOT marked.
    skip: Vec<bool>,
    /// Whether there are multiple merge bases
    warn: bool,
    // The names to use in a warning about multiple merge bases
    base: Vec<u8>,
    left: Vec<u8>,
    right: Vec<u8>,
}

/// Check for symmetric-difference arguments, and if present, arrange
/// everything we need to know to handle them correctly. As a bonus,
/// weed out all bogus range-based revision specifications, e.g.,
/// "git diff A..B C..D" or "git diff A..B C" get rejected.
fn symdiff_prepare(rev: &RevInfo) -> Option<Symdiff> {
    let (mut lpos, mut rpos, mut basepos) = (None, None, None);
    let (mut is_symdiff, mut basecount, mut othercount) = (false, 0, 0);
    let mut skip = vec![false; rev.pending.len()];

    // Use the whence fields to find merge bases and left and
    // right parts of symmetric difference, so that we do not
    // depend on the order that revisions are parsed. If there
    // are any revs that aren't from these sources, we have a
    // "git diff C A...B" or "git diff A...B C" case. Or we
    // could even get "git diff A...B C...E", for instance.
    //
    // If we don't have just one merge base, we pick one
    // at random.
    //
    // NB: Left and Right are also used for A..B,
    // so we must check for SYMMETRIC_LEFT too. The two arrays
    // rev.pending and rev.cmdline are parallel.
    for (i, entry) in rev.cmdline.iter().enumerate() {
        match entry.whence {
            RevCmd::MergeBase => {
                basepos.get_or_insert(i);
                basecount += 1;
                skip[i] = true; // do mark all bases
            }
            RevCmd::Left => {
                if lpos.replace(i).is_some() {
                    usage();
                }
                if rev.pending[i].item.has(SYMMETRIC_LEFT) {
                    is_symdiff = true;
                    skip[i] = true; // do mark A
                }
            }
            RevCmd::Right => {
                if rpos.replace(i).is_some() {
                    usage();
                }
                // don't mark B
            }
            RevCmd::ParentsOnly | RevCmd::Ref | RevCmd::Rev => othercount += 1,
        }
    }

    // Forbid any additional revs for both A...B and A..B.
    if lpos.is_some() && othercount > 0 {
        usage();
    }

    let (true, Some(lpos), Some(rpos)) = (is_symdiff, lpos, rpos) else { return None };
    let name = |i: usize| rev.pending[i].name.clone().unwrap_or_default();
    let (left, right) = (name(lpos), name(rpos));
    let Some(basepos) = basepos else {
        die!("{}...{}: no merge base", b(&left), b(&right));
    };
    skip[basepos] = false; // unmark the base we want
    Some(Symdiff { skip, warn: basecount > 1, base: name(basepos), left, right })
}

pub fn cmd_diff(mut args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();

    // Were we asked to do --no-index explicitly?
    let mut no_index = None;
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        if arg == b"--" {
            i += 1;
            break;
        }
        if arg == b"--no-index" {
            no_index = Some(NoIndex::Explicit);
        }
        if arg.first() != Some(&b'-') {
            break;
        }
        i += 1;
    }

    let mut nongit = 0;
    let mut prefix = setup_git_directory_gently(r, Some(&mut nongit));
    let nongit = nongit != 0;
    if !nongit {
        r.settings_mut().command_requires_full_index = false;
    }

    // Treat git diff with at least one path outside of the
    // repo the same as if the command would have been executed
    // outside of a git repository. In this case it behaves
    // the same way as "git diff --no-index <a> <b>", which acts
    // as a colourful "diff" replacement.
    let is_outside = |path: &Vec<u8>| !path_inside_repo(r, prefix, path);
    if no_index.is_none() && (nongit || args.len() == i + 2 && args[i..].iter().any(is_outside)) {
        no_index = Some(NoIndex::Implicit);
    }

    // When operating outside of a Git repository we need to have a hash
    // algorithm at hand so that we can generate the blob hashes. We
    // default to SHA1 here, but may eventually want to change this to be
    // configurable via a command line option.
    if nongit {
        r.set_hash_algo(HashAlgo::Sha1);
    }

    init_diff_ui_defaults();
    repo_config(Some(r), &mut git_diff_ui_config);

    // If we are ignoring the fact that our current directory may
    // be part of a working tree controlled by a Git repository to
    // pretend to be a "better GNU diff", we should undo the
    // effect of the setup code that did a chdir() to the top of
    // the working tree. Where we came from is recorded in the
    // prefix.
    if let (Some(_), Some(dir)) = (no_index, prefix) {
        if chdir(dir) != 0 {
            die!("cannot come back to cwd");
        }
        prefix = None;
    }

    prefix = precompose_argv_prefix(&mut args, prefix);

    let mut rev = RevInfo::new(r, prefix);

    // Set up defaults that will apply to both no-index and regular diffs.
    init_diffstat_widths(&mut rev.diffopt);
    rev.diffopt.flags.allow_external = true;
    rev.diffopt.flags.allow_textconv = true;

    // If this is a no-index diff, just run it and exit there.
    if let Some(reason) = no_index {
        return diff_no_index(
            std::mem::replace(&mut rev.diffopt, DiffOptions::new(r)),
            prefix,
            r.hash_algo(),
            reason == NoIndex::Implicit,
            args,
        );
    }

    // Otherwise, we are doing the usual "git" diff; set up any
    // further defaults that apply to regular diffs.
    rev.diffopt.skip_stat_unmatch = i32::from(DIFF_AUTO_REFRESH_INDEX.get());

    // Default to intent-to-add entries invisible in the
    // index. This makes them show up as new files in diff-files
    // and not at all in diff-cached.
    rev.diffopt.ita_invisible_in_index = true;

    if nongit {
        die!("Not a git repository");
    }
    let args = setup_revisions(args, &mut rev, None);
    if rev.diffopt.output_format == 0 {
        rev.diffopt.output_format = DIFF_FORMAT_PATCH;
        diff_setup_done(&mut rev.diffopt);
    }

    rev.diffopt.flags.recursive = true;
    rev.diffopt.rotate_to_strict = true;

    setup_diff_pager(&rev.diffopt);

    // Do we have --cached and not have a pending object, then
    // default to HEAD by hand. Eek.
    let is_cached = |arg: &Vec<u8>| arg == b"--cached" || arg == b"--staged";
    if rev.pending.is_empty() && args[1..].iter().take_while(|arg| *arg != b"--").any(is_cached) {
        rev.add_head_to_pending();
        if rev.pending.is_empty() {
            let tree = lookup_tree(r, r.hash_algo().empty_tree());
            rev.add_pending_object(tree.map(|tree| tree.obj()), b"HEAD");
        }
    }

    let sdiff = symdiff_prepare(&rev);
    let mut ent = Vec::new();
    let mut blobs: Vec<ObjectArrayEntry> = Vec::new();
    let mut first_non_parent = None;
    for (i, entry) in rev.pending.iter().enumerate() {
        let name = entry.name.as_deref().unwrap_or_default();
        let flags = entry.item.flags() & UNINTERESTING;
        let obj = if entry.item.parsed() { Some(entry.item) } else { r.parse_object(&entry.item.oid) };
        let Some(mut obj) = deref_tag(r, obj, None) else {
            die!("invalid object '{}' given.", b(name));
        };
        if let Some(commit) = obj.as_commit() {
            let Some(tree) = commit.tree(r) else {
                die!("unable to read tree object for commit '{}'", b(name));
            };
            obj = tree.obj();
        }

        match obj.type_() {
            ObjectType::Tree => {
                if sdiff.as_ref().is_some_and(|sdiff| sdiff.skip[i]) {
                    continue;
                }
                obj.set_flags(flags);
                ent.push(obj);
                // Without an entry, it is the HEAD by hand.
                if first_non_parent.is_none()
                    && rev.cmdline.get(i).is_none_or(|entry| entry.whence != RevCmd::ParentsOnly)
                {
                    first_non_parent = Some(ent.len() - 1);
                }
            }
            ObjectType::Blob => {
                if blobs.len() >= 2 {
                    die!("more than two blobs given: '{}'", b(name));
                }
                blobs.push(entry.clone());
            }
            _ => die!("unhandled object '{}' given.", b(name)),
        }
    }
    let paths = rev.prune_data.items.len();

    // Now, do the arguments look reasonable?
    match (&ent[..], blobs.len()) {
        ([], 0) => builtin_diff_files(&mut rev, &args),
        ([], 1) if paths == 1 => builtin_diff_b_f(&mut rev, &args, &blobs[0]),
        ([], 2) if paths == 0 => builtin_diff_blobs(&mut rev, &args, &blobs),
        ([_], 0) => builtin_diff_index(&mut rev, &args),
        ([ent0, ent1], 0) => {
            if let Some(sdiff) = sdiff.filter(|sdiff| sdiff.warn) {
                warning!("{}...{}: multiple merge bases, using {}", b(&sdiff.left), b(&sdiff.right), b(&sdiff.base));
            }
            builtin_diff_tree(&mut rev, &args, ent0, ent1);
        }
        ([_, ..], 0) => builtin_diff_combined(&mut rev, &args, &ent, first_non_parent),
        _ => usage(),
    }
    let result = rev_result_code(&mut rev);
    if rev.diffopt.skip_stat_unmatch > 1 {
        refresh_index_quietly();
    }
    result
}
