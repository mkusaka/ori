//! Finding the commit that introduced a change. Ported from bisect.c.

use crate::alloc::CommitRef;
use crate::commit::{CommitList, clear_commit_marks_many, list_free, list_from, list_iter, lookup_commit_reference};
use crate::commit_reach::repo_get_merge_bases_many;
use crate::commit_slab::CommitSlab;
use crate::hash::ObjectId;
use crate::list_objects::mark_edges_uninteresting;
use crate::log_tree::add_name_decoration;

use crate::oid_array::OidArray;
use crate::path::{file_exists, repo_git_path};
use crate::pretty::{CmitFmt, PrettyPrintContext, repo_format_commit_message};
use crate::quote::sq_dequote_to_vec;
use crate::refs::{ActionOnErr, DecorationType, REF_NO_DEREF, Reference, RefsForEachRefOptions, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::{ALL_REV_FLAGS, RevInfo, TREESAME, UNINTERESTING, setup_revisions};
use crate::run_command::{ChildProcess, run_command};
use crate::stdio;
use crate::strbuf::{self, getwholeline};
use crate::string_list::StringList;
use crate::usage::{b, errno};
use crate::wrapper::{close, fopen_read, open, s_isreg, stat, unlink_or_warn, xfopen_read};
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
    let mut line = || {
        let mut term = Vec::new();
        getwholeline(&mut term, &mut fp, b'\n').then(|| {
            term.pop_if(|c| *c == b'\n');
            strbuf::until_nul(&term).to_vec()
        })
    };
    let bad = line().unwrap_or_else(|| die!("could not read bad term from file '{}'", b(&filename)));
    let good = line().unwrap_or_else(|| die!("could not read good term from file '{}'", b(&filename)));
    (bad, good)
}

/// How a bisection step ended. The internal success codes are not errors:
/// callers check for negative values to return early, and turn them into 0 at
/// the very end.
pub const BISECT_OK: i32 = 0;
pub const BISECT_FAILED: i32 = -1;
pub const BISECT_ONLY_SKIPPED_LEFT: i32 = -2;
pub const BISECT_MERGE_BASE_CHECK: i32 = -3;
pub const BISECT_NO_TESTABLE_COMMIT: i32 = -4;
pub const BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND: i32 = -10;
pub const BISECT_INTERNAL_SUCCESS_MERGE_BASE: i32 = -11;

/// What the references below refs/bisect/ say.
#[derive(Default)]
struct BisectRefs {
    good_revs: OidArray,
    skipped_revs: OidArray,
    current_bad_oid: Option<ObjectId>,
    term_bad: Vec<u8>,
    term_good: Vec<u8>,
}

thread_local! {
    /// Kept between the steps of `git bisect run`, which add to the arrays.
    static BISECT_REFS: Cell<BisectRefs> = Cell::default();
}

impl BisectRefs {
    fn register_ref(&mut self, ref_: &Reference<'_>) {
        if ref_.name == self.term_bad {
            self.current_bad_oid = Some(ref_.oid);
        } else if ref_.name.strip_prefix(&self.term_good[..]).is_some_and(|rest| rest.starts_with(b"-")) {
            self.good_revs.append(ref_.oid);
        } else if ref_.name.starts_with(b"skip-") {
            self.skipped_revs.append(ref_.oid);
        }
    }

    fn read_bisect_refs(&mut self) -> i32 {
        let prefix = b"refs/bisect/";
        let opts = RefsForEachRefOptions { prefix: Some(prefix), trim_prefix: prefix.len(), ..Default::default() };
        get_main_ref_store(the_repository()).for_each_ref_ext(&opts, &mut |ref_| {
            self.register_ref(ref_);
            0
        })
    }

    fn bad_oid(&self) -> &ObjectId {
        self.current_bad_oid.as_ref().expect("checked by check_good_are_ancestors_of_bad()")
    }

    /// `join_oid_array_hex()` of the good revisions
    fn good_hex(&self) -> String {
        let hexs: Vec<String> = self.good_revs.oid.iter().map(ObjectId::to_string).collect();
        hexs.join(" ")
    }
}

fn read_bisect_paths(array: &mut Vec<Vec<u8>>) {
    let filename = repo_git_path(the_repository(), "BISECT_NAMES");
    let mut fp = xfopen_read(&filename);
    let mut str = Vec::new();
    while getwholeline(&mut str, &mut fp, b'\n') {
        strbuf::trim(&mut str);
        let str = strbuf::until_nul(&str);
        if !sq_dequote_to_vec(str, array) {
            die!("Badly quoted content in file '{}': {}", b(&filename), b(str));
        }
    }
}

/// Moves the skipped commits to the second list that is returned.
///
/// In this function, passing `skipped_first` is very special.
/// It means that we want to know if the first commit in the list is
/// skipped because we will want to test a commit away from it if it is
/// indeed skipped.
/// So if the first commit is skipped, we cannot take the shortcut to
/// just return when we find the first non skipped commit, we
/// have to return a fully filtered list.
fn filter_skipped(
    list: Vec<CommitRef>,
    skipped_revs: &mut OidArray,
    show_all: bool,
    count: &mut i32,
    skipped_first: Option<&mut bool>,
) -> (Vec<CommitRef>, Vec<CommitRef>) {
    let (mut filtered, mut tried) = (Vec::new(), Vec::new());
    *count = 0;
    if skipped_revs.is_empty() {
        return (list, tried);
    }
    let first = list.first().is_some_and(|commit| skipped_revs.lookup(&commit.object.oid).is_some());
    let first = skipped_first.map(|skipped| {
        *skipped = first;
        first
    });
    for commit in list {
        if skipped_revs.lookup(&commit.object.oid).is_some() {
            tried.push(commit);
            continue;
        }
        if !show_all && first != Some(true) {
            return (vec![commit], tried);
        }
        filtered.push(commit);
        *count += 1;
    }
    (filtered, tried)
}

const PRN_MODULO: i32 = 32768;

/// This is a pseudo random number generator based on "man 3 rand".
/// It is not used properly because the seed is the argument and it
/// is increased by one between each call, but that should not matter
/// for this application.
fn get_prn(count: i32) -> i32 {
    let count = (count as u32).wrapping_mul(1103515245).wrapping_add(12345);
    ((count / 65536) % PRN_MODULO as u32) as i32
}

/// Custom integer square root from
/// https://en.wikipedia.org/wiki/Integer_square_root
fn sqrti(val: i32) -> i32 {
    if val == 0 {
        return 0;
    }
    let mut x = val as f32;
    loop {
        let y = (x + val as f32 / x) / 2.0;
        let d = (y - x).abs();
        x = y;
        if d < 0.5 {
            return x as i32;
        }
    }
}

fn skip_away(mut list: Vec<CommitRef>, count: i32, current_bad_oid: &ObjectId) -> Vec<CommitRef> {
    let prn = get_prn(count);
    let index = (count.wrapping_mul(prn) / PRN_MODULO).wrapping_mul(sqrti(prn)) / sqrti(PRN_MODULO);
    let Some(index) = usize::try_from(index).ok().filter(|&index| index < list.len()) else { return list };
    let is_bad = list[index].object.oid == *current_bad_oid;
    list.split_off(if is_bad { index.saturating_sub(1) } else { index })
}

fn managed_skipped(list: Vec<CommitRef>, refs: &mut BisectRefs) -> (Vec<CommitRef>, Vec<CommitRef>) {
    let (mut count, mut skipped_first) = (0, false);
    let (list, tried) = filter_skipped(list, &mut refs.skipped_revs, false, &mut count, Some(&mut skipped_first));
    (if skipped_first { skip_away(list, count, refs.bad_oid()) } else { list }, tried)
}

/// A walk over the bad and the good commits, which are given to it with the
/// prefixes `bad` and `good`.
fn bisect_rev_setup(
    r: &'static Repository,
    refs: &BisectRefs,
    prefix: Option<&[u8]>,
    [bad, good]: [&str; 2],
    read_paths: bool,
) -> RevInfo {
    let mut revs = RevInfo::new(r, prefix);
    revs.abbrev = 0;
    revs.commit_format = CmitFmt::Unspecified;

    // The first argument will be ignored by setup_revisions().
    let mut rev_argv = vec![b"bisect_rev_setup".to_vec(), xstrfmt!("{}{}", bad, refs.bad_oid())];
    rev_argv.extend(refs.good_revs.oid.iter().map(|oid| xstrfmt!("{}{}", good, oid)));
    rev_argv.push(b"--".to_vec());
    if read_paths {
        read_bisect_paths(&mut rev_argv);
    }
    setup_revisions(rev_argv, &mut revs, None);
    revs
}

fn bisect_common(revs: &mut RevInfo) {
    if !revs.prepare_walk() {
        die!(raw "revision walk setup failed");
    }
    if revs.tree_objects {
        mark_edges_uninteresting(revs, &mut |_| (), false);
    }
}

fn error_if_skipped_commits(tried: &[CommitRef], term_bad: &[u8], bad: Option<&ObjectId>) -> i32 {
    if tried.is_empty() {
        return BISECT_OK;
    }
    printf!("There are only 'skip'ped commits left to test.\nThe first '{}' commit could be any of:\n", b(term_bad));
    for oid in tried.iter().map(|commit| &commit.object.oid).chain(bad) {
        printf!("{}\n", oid);
    }
    printf!(_("We cannot bisect more!\n"));
    BISECT_ONLY_SKIPPED_LEFT
}

fn is_expected_rev(oid: &ObjectId) -> bool {
    get_main_ref_store(the_repository()).read_ref(b"BISECT_EXPECTED_REV").is_some_and(|expected| *oid == expected)
}

pub fn bisect_checkout(bisect_rev: &ObjectId, no_checkout: bool) -> i32 {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    refs.update_ref(None, b"BISECT_EXPECTED_REV", bisect_rev, None, 0, ActionOnErr::Die);

    if no_checkout {
        refs.update_ref(None, b"BISECT_HEAD", bisect_rev, None, 0, ActionOnErr::Die);
    } else {
        let mut cmd = ChildProcess::new();
        cmd.git_cmd = true;
        cmd.arg("checkout").arg("-q").arg(bisect_rev.to_string()).arg("--");
        if run_command(&mut cmd) != 0 {
            // Errors in `run_command()` itself, signaled by res < 0,
            // and errors in the child process, signaled by res > 0
            // can both be treated as regular BISECT_FAILED (-1).
            return BISECT_FAILED;
        }
    }

    let commit = get_commit_reference(r, bisect_rev);
    let mut commit_msg = Vec::new();
    repo_format_commit_message(r, commit, b"[%H] %s%n", &mut commit_msg, &PrettyPrintContext::default());
    stdio::stdout().write(&commit_msg);
    BISECT_OK
}

fn get_commit_reference(r: &'static Repository, oid: &ObjectId) -> CommitRef {
    lookup_commit_reference(r, oid).unwrap_or_else(|| die!("Not a valid commit name {}", oid))
}

fn get_bad_and_good_commits(r: &'static Repository, refs: &BisectRefs) -> Vec<CommitRef> {
    std::iter::once(refs.bad_oid()).chain(&refs.good_revs.oid).map(|oid| get_commit_reference(r, oid)).collect()
}

fn handle_bad_merge_base(refs: &BisectRefs) -> i32 {
    let (term_bad, term_good) = (&refs.term_bad, &refs.term_good);
    if is_expected_rev(refs.bad_oid()) {
        let (bad_hex, good_hex) = (refs.bad_oid(), refs.good_hex());
        if term_bad == b"bad" && term_good == b"good" {
            eprintf!(
                _("The merge base {} is bad.\nThis means the bug has been fixed between {} and [{}].\n"),
                bad_hex,
                bad_hex,
                good_hex
            );
        } else if term_bad == b"new" && term_good == b"old" {
            eprintf!(
                _("The merge base {} is new.\nThe property has changed between {} and [{}].\n"),
                bad_hex,
                bad_hex,
                good_hex
            );
        } else {
            eprintf!(
                _("The merge base {} is '{}'.\nThis means the first '{}' commit is between {} and [{}].\n"),
                bad_hex,
                b(term_bad),
                b(term_good),
                bad_hex,
                good_hex
            );
        }
        return BISECT_MERGE_BASE_CHECK;
    }

    eprintf!(
        _("Some '{}' revs are not ancestors of the '{}' rev.\n\
         git bisect cannot work properly in this case.\n\
         Maybe you mistook '{}' and '{}' revs?\n"),
        b(term_good),
        b(term_bad),
        b(term_good),
        b(term_bad)
    );
    BISECT_FAILED
}

fn handle_skipped_merge_base(refs: &BisectRefs, mb: &ObjectId) {
    let bad_hex = refs.bad_oid();
    warning!(
        "the merge base between {} and [{}] must be skipped.\n\
         So we cannot be sure the first '{}' commit is between {} and {}.\n\
         We continue anyway.",
        bad_hex,
        refs.good_hex(),
        b(&refs.term_bad),
        mb,
        bad_hex
    );
}

/// `check_merge_bases()` checks that merge bases are not "bad" (or "new").
///
/// - If one is "bad" (or "new"), it means the user assumed something wrong
///   and we must return error with a non 0 error code.
/// - If one is "good" (or "old"), that's good, we have nothing to do.
/// - If one is "skipped", we can't know but we should warn.
/// - If we don't know, we should check it out and ask the user to test.
/// - If a merge base must be tested, on success return
///   [`BISECT_INTERNAL_SUCCESS_MERGE_BASE`], a special condition
///   for early success, this will be converted back to 0 at the end.
fn check_merge_bases(refs: &mut BisectRefs, rev: &[CommitRef], no_checkout: bool) -> i32 {
    let Some(result) = repo_get_merge_bases_many(the_repository(), rev[0], &rev[1..]) else { stdio::exit(128) };
    for commit in result {
        let mb = &commit.object.oid;
        if mb == refs.bad_oid() {
            return handle_bad_merge_base(refs);
        } else if refs.good_revs.lookup(mb).is_some() {
            continue;
        } else if refs.skipped_revs.lookup(mb).is_some() {
            handle_skipped_merge_base(refs, mb);
        } else {
            printf!(_("Bisecting: a merge base must be tested\n"));
            return match bisect_checkout(mb, no_checkout) {
                // indicate early success
                BISECT_OK => BISECT_INTERNAL_SUCCESS_MERGE_BASE,
                res => res,
            };
        }
    }
    BISECT_OK
}

fn check_ancestors(r: &'static Repository, refs: &BisectRefs, rev: &[CommitRef], prefix: Option<&[u8]>) -> bool {
    let mut revs = bisect_rev_setup(r, refs, prefix, ["^", ""], false);
    bisect_common(&mut revs);
    let res = list_iter(revs.commits.get()).next().is_some();
    // Clean up objects used, as they will be reused.
    clear_commit_marks_many(rev, ALL_REV_FLAGS);
    res
}

/// `check_good_are_ancestors_of_bad()` checks that all "good" revs are
/// ancestor of the "bad" rev.
///
/// If that's not the case, we need to check the merge bases.
/// If a merge base must be tested by the user, its source code will be
/// checked out to be tested by the user and we will return.
fn check_good_are_ancestors_of_bad(
    r: &'static Repository,
    refs: &mut BisectRefs,
    prefix: Option<&[u8]>,
    no_checkout: bool,
) -> i32 {
    if refs.current_bad_oid.is_none() {
        return error!("a '{}' revision is needed", b(&refs.term_bad));
    }
    let filename = repo_git_path(the_repository(), "BISECT_ANCESTORS_OK");
    // Check if file BISECT_ANCESTORS_OK exists.
    // Bisecting with no good rev is ok.
    if stat(&filename).is_some_and(|st| s_isreg(st.st_mode)) || refs.good_revs.is_empty() {
        return BISECT_OK;
    }

    // Check if all good revs are ancestor of the bad rev.
    let rev = get_bad_and_good_commits(r, refs);
    let mut res = BISECT_OK;
    if check_ancestors(r, refs, &rev, prefix) {
        res = check_merge_bases(refs, &rev, no_checkout);
    }
    if res == BISECT_OK {
        let fd = open(&filename, libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY, 0o600);
        if fd < 0 {
            // BISECT_ANCESTORS_OK file is not absolutely necessary,
            // the bisection process will continue at the next
            // bisection step.
            // So, just signal with a warning that something
            // might be wrong.
            warning_errno!("could not create file '{}'", b(&filename));
        } else {
            close(fd);
        }
    }
    res
}

/// Display a commit summary to the user.
fn show_commit(commit: CommitRef) {
    let mut show = ChildProcess::new();
    // Call git show with --no-pager, as it would otherwise
    // paginate the "git show" output only, not the output
    // from bisect_next_all(); this can be fixed by moving
    // it into a --format parameter, but that would override
    // the user's default options for "git show", which we
    // are trying to honour.
    for arg in ["--no-pager", "show", "--stat", "--summary", "--no-abbrev-commit", "--diff-merges=first-parent"] {
        show.arg(arg);
    }
    show.arg(commit.object.oid.to_string());
    show.git_cmd = true;
    if run_command(&mut show) != 0 {
        die!("unable to start 'show' for object '{}'", commit.object.oid);
    }
}

/// Finds the next commit to test and checks it out, or reports the result.
/// Returns [`BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND`] if the bisection process
/// finished successfully.
pub fn bisect_next_all(r: &'static Repository, prefix: Option<&[u8]>) -> i32 {
    let mut refs = BISECT_REFS.take();
    let res = refs.bisect_next_all(r, prefix);
    BISECT_REFS.set(refs);
    res
}

impl BisectRefs {
    fn bisect_next_all(&mut self, r: &'static Repository, prefix: Option<&[u8]>) -> i32 {
        // If no_checkout is true, the bisection process does not
        // checkout the trial commit but instead simply updates BISECT_HEAD.
        let no_checkout = get_main_ref_store(the_repository()).ref_exists(b"BISECT_HEAD");
        (self.term_bad, self.term_good) = read_bisect_terms();
        if self.read_bisect_refs() != 0 {
            die!("reading bisect refs failed");
        }
        let mut bisect_flags = 0;
        if file_exists(&repo_git_path(the_repository(), "BISECT_FIRST_PARENT")) {
            bisect_flags |= FIND_BISECTION_FIRST_PARENT_ONLY;
        }
        if !self.skipped_revs.is_empty() {
            bisect_flags |= FIND_BISECTION_ALL;
        }

        let res = check_good_are_ancestors_of_bad(r, self, prefix, no_checkout);
        if res != BISECT_OK {
            return res;
        }

        let mut revs = bisect_rev_setup(r, self, prefix, ["", "^"], true);
        revs.first_parent_only = bisect_flags & FIND_BISECTION_FIRST_PARENT_ONLY != 0;
        revs.limited = true;
        bisect_common(&mut revs);

        let (reaches, all) = find_bisection(&revs.commits, bisect_flags);
        let commits = list_iter(revs.commits.get()).collect();
        let (commits, tried) = managed_skipped(commits, self);

        let Some(&found) = commits.first() else {
            // We should return error here only if the "bad"
            // commit is also a "skip" commit.
            let res = error_if_skipped_commits(&tried, &self.term_bad, None);
            if res < 0 {
                return res;
            }
            printf!(_("{} was both '{}' and '{}'\n"), self.bad_oid(), b(&self.term_good), b(&self.term_bad));
            return BISECT_FAILED;
        };
        if all == 0 {
            eprintf!(_("No testable commit found.\nMaybe you started with bad path arguments?\n"));
            return BISECT_NO_TESTABLE_COMMIT;
        }

        let bisect_rev = &found.object.oid;
        if bisect_rev == self.bad_oid() {
            let res = error_if_skipped_commits(&tried, &self.term_bad, Some(bisect_rev));
            if res != BISECT_OK {
                return res;
            }
            printf!("{} is the first '{}' commit\n", bisect_rev, b(&self.term_bad));
            show_commit(found);
            return BISECT_INTERNAL_SUCCESS_1ST_BAD_FOUND;
        }

        let nr = all - reaches - 1;
        let steps = estimate_bisect_steps(all);
        let steps_msg = trn!(steps as u64, "(roughly {} step)", "(roughly {} steps)", steps);
        // TRANSLATORS: the last argument is the "(roughly %d steps)" translation.
        printf!(
            "{}",
            trn!(
                nr as u64,
                "Bisecting: {} revision left to test after this {}\n",
                "Bisecting: {} revisions left to test after this {}\n",
                nr,
                steps_msg
            )
        );
        // Clean up objects used, as they will be reused.
        r.parsed_objects.clear_commit_marks(ALL_REV_FLAGS);
        bisect_checkout(bisect_rev, no_checkout)
    }
}

/// Removes everything that belongs to a bisection.
pub fn bisect_clean_state() -> i32 {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    // There may be some refs packed during bisection
    let mut refs_for_removal = StringList::new();
    let opts = RefsForEachRefOptions { prefix: Some(b"refs/bisect/"), ..Default::default() };
    refs.for_each_ref_ext(&opts, &mut |ref_| {
        refs_for_removal.append(ref_.name);
        0
    });
    refs_for_removal.append(b"BISECT_HEAD");
    refs_for_removal.append(b"BISECT_EXPECTED_REV");
    let result = refs.delete_refs(Some(b"bisect: remove"), &refs_for_removal, REF_NO_DEREF);
    let files = [
        "BISECT_ANCESTORS_OK",
        "BISECT_LOG",
        "BISECT_NAMES",
        "BISECT_RUN",
        "BISECT_TERMS",
        "BISECT_FIRST_PARENT",
        "BISECT_RESET_WHEN_FOUND",
        // Cleanup BISECT_START last to support the --no-checkout option
        // introduced in the commit 4796e823a.
        "BISECT_START",
    ];
    for file in files {
        unlink_or_warn(&repo_git_path(r, file));
    }
    result
}
