//! `git show-branch`. Ported from builtin/show-branch.c.

use crate::alloc::CommitRef;
use crate::color::parse_color_option;
use crate::color::{COLUMN_COLORS_ANSI, GIT_COLOR_RESET, GitColorbool, git_color_config, git_config_colorbool};
use crate::commit::{
    CommitList, RevSortOrder, compare_commits_by_commit_date, list_insert, list_iter, list_sort_by_date,
    lookup_commit_reference, lookup_commit_reference_gently, sort_in_topological_order,
};
use crate::commit_slab::CommitSlab;
use crate::config::{config_error_nonbool, git_config_bool, repo_config};
use crate::cstdlib::{c_str, strtoumax};
use crate::date::{DateModeType, approxidate, show_date};
use crate::diff::want_color;
use crate::dir::count_slashes;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::hash::ObjectId;
use crate::object::FLAG_BITS;
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::parse_options::*;
use crate::parse_options_cb::opt_color;
use crate::pretty::{CmitFmt, pp_commit_easy};
use crate::prio_queue::PrioQueue;
use crate::refs::{RESOLVE_REF_READING, Reference, ReflogCutoff, get_main_ref_store, repo_dwim_ref};
use crate::repository::{Repository, the_repository};
use crate::stdio::puts;
use crate::usage::b;
use crate::wildmatch::wildmatch;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SHOW_BRANCH_USAGE: &[&str] = &[
    "git show-branch [-a | --all] [-r | --remotes] [--topo-order | --date-order]
                [--current] [--color[=<when>] | --no-color] [--sparse]
                [--more=<n> | --list | --independent | --merge-base]
                [--no-name | --sha1-name] [--topics]
                [(<rev> | <glob>)...]",
    "git show-branch (-g | --reflog)[=<n>[,<base>]] [--list] [<ref>]",
];

const UNINTERESTING: u32 = 1;
const REV_SHIFT: u32 = 2;
/// should not exceed bits_per_int - REV_SHIFT
const MAX_REVS: usize = (FLAG_BITS - REV_SHIFT) as usize;
const DEFAULT_REFLOG: i32 = 4;

/// The flags of all revisions.
fn all_revs(num_rev: usize) -> u32 {
    ((1 << num_rev) - 1) << REV_SHIFT
}

#[derive(Clone)]
struct CommitName {
    /// which head's ancestor?
    head_name: Rc<[u8]>,
    /// how many parents away from head_name
    generation: i32,
}

#[derive(Default)]
struct Names(CommitSlab<Option<CommitName>>);

impl Names {
    fn get(&self, commit: CommitRef) -> Option<&CommitName> {
        self.0.peek(commit)?.as_ref()
    }

    /// Name the commit as nth generation ancestor of head_name;
    /// we count only the first-parent relationship for naming purposes.
    fn name_commit(&mut self, commit: CommitRef, head_name: Rc<[u8]>, generation: i32) {
        *self.0.at(commit) = Some(CommitName { head_name, generation });
    }

    /// Names the unnamed first parents of `c`. Returns how many there are.
    fn name_first_parent_chain(&mut self, mut c: CommitRef) -> usize {
        let mut i = 0;
        while let Some(name) = self.get(c).cloned()
            && let Some(p) = list_iter(c.parents()).next()
            && self.get(p).is_none()
        {
            self.name_commit(p, name.head_name, name.generation + 1);
            i += 1;
            c = p;
        }
        i
    }

    fn name_commits(&mut self, list: &[CommitRef], rev: &[CommitRef], ref_name: &[Vec<u8>]) {
        // First give names to the given heads
        for &c in list {
            if self.get(c).is_none()
                && let Some(i) = rev.iter().position(|&r| r == c)
            {
                self.name_commit(c, ref_name[i].as_slice().into(), 0);
            }
        }

        // Then commits on the first parent ancestry chain
        while list.iter().map(|&c| self.name_first_parent_chain(c)).sum::<usize>() > 0 {}

        // Finally, any unnamed commits
        loop {
            let mut changed = false;
            for &c in list {
                let Some(n) = self.get(c).cloned() else { continue };
                for (nth, p) in (1..).zip(list_iter(c.parents())) {
                    if self.get(p).is_some() {
                        continue;
                    }
                    let mut newname = n.head_name.to_vec();
                    add_generation(&mut newname, n.generation);
                    newname.push(b'^');
                    if nth != 1 {
                        newname.extend_from_slice(nth.to_string().as_bytes());
                    }
                    self.name_commit(p, newname.into(), 0);
                    changed = true;
                    self.name_first_parent_chain(p);
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn show_one_commit(&self, commit: CommitRef, no_name: bool) {
        let mut pretty = b"(unavailable)".to_vec();
        if commit.object.parsed() {
            pretty.clear();
            pp_commit_easy(CmitFmt::Oneline, commit, &mut pretty);
        }
        if !no_name {
            let mut name = Vec::new();
            match self.get(commit) {
                Some(n) => {
                    name.extend_from_slice(&n.head_name);
                    add_generation(&mut name, n.generation);
                }
                None => {
                    let r = the_repository();
                    name = repo_find_unique_abbrev(r, &commit.object.oid, DEFAULT_ABBREV.get()).into_bytes();
                }
            }
            printf!("[{}] ", b(&name));
        }
        let pretty = c_str(&pretty);
        puts(pretty.strip_prefix(b"[PATCH] ").unwrap_or(pretty));
    }
}

fn add_generation(name: &mut Vec<u8>, generation: i32) {
    match generation {
        0 => {}
        1 => name.push(b'^'),
        n => name.extend_from_slice(format!("~{n}").as_bytes()),
    }
}

fn mark_seen(commit: CommitRef, seen: &Cell<CommitList>) -> bool {
    let new = commit.object.flags() == 0;
    if new {
        list_insert(commit, seen);
    }
    new
}

fn join_revs(queue: &mut PrioQueue<'_, CommitRef>, seen: &Cell<CommitList>, num_rev: usize, mut extra: i32) {
    let all_revs = all_revs(num_rev);
    let all_mask = all_revs | ((1 << REV_SHIFT) - 1);

    while !queue.is_empty() {
        let still_interesting = queue.iter().any(|c| !c.object.has(UNINTERESTING));
        if !still_interesting && extra <= 0 {
            break;
        }
        let Some(commit) = queue.get() else { break };
        let mut flags = commit.object.flags() & all_mask;

        mark_seen(commit, seen);
        if flags & all_revs == all_revs {
            flags |= UNINTERESTING;
        }
        for p in list_iter(commit.parents()) {
            if p.object.flags() & flags == flags {
                continue;
            }
            p.parse(the_repository());
            if mark_seen(p, seen) && !still_interesting {
                extra -= 1;
            }
            p.object.set_flags(flags);
            queue.put(p);
        }
    }

    // Postprocess to complete well-poisoning.
    //
    // At this point we have all the commits we have seen in
    // seen list.  Mark anything that can be reached from
    // uninteresting commits not interesting.
    loop {
        let mut changed = false;
        for c in list_iter(seen.get()) {
            if c.object.flags() & all_revs != all_revs && !c.object.has(UNINTERESTING) {
                continue;
            }
            // The current commit is either a merge base or
            // already uninteresting one.  Mark its parents
            // as uninteresting commits _only_ if they are
            // already parsed.  No reason to find new ones
            // here.
            for p in list_iter(c.parents()) {
                if !p.object.has(UNINTERESTING) {
                    p.object.set_flags(UNINTERESTING);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

fn find_digit_prefix(s: &mut &[u8]) -> i32 {
    let len = s.iter().take_while(|c| c.is_ascii_digit()).count();
    let (digits, rest) = s.split_at(len);
    *s = rest;
    digits.iter().fold(0, |ver: i32, &c| ver.wrapping_mul(10).wrapping_add((c - b'0').into()))
}

fn version_cmp(mut a: &[u8], mut b: &[u8]) -> i32 {
    // Digits compare like the end of the string.
    let next = |s: &[u8]| s.first().filter(|c| !c.is_ascii_digit()).map_or(0, |&c| i32::from(c as libc::c_char));
    loop {
        let (va, vb) = (find_digit_prefix(&mut a), find_digit_prefix(&mut b));
        if va != vb {
            return va.wrapping_sub(vb);
        }
        loop {
            let (ca, cb) = (next(a), next(b));
            if ca != cb {
                return ca - cb;
            }
            if ca == 0 {
                break;
            }
            (a, b) = (&a[1..], &b[1..]);
        }
        if a.is_empty() && b.is_empty() {
            return 0;
        }
    }
}

#[derive(Default)]
struct RefNames(Vec<Vec<u8>>);

impl RefNames {
    fn sort_range(&mut self, bottom: usize) {
        self.0[bottom..].sort_by(|a, b| version_cmp(a, b).cmp(&0));
    }

    fn append_ref(&mut self, refname: &[u8], oid: &ObjectId, allow_dups: bool) {
        if lookup_commit_reference_gently(the_repository(), oid, true).is_none() {
            return;
        }
        // Avoid adding the same thing twice
        if !allow_dups && self.0.iter().any(|name| name == refname) {
            return;
        }
        if self.0.len() >= MAX_REVS {
            warning!(
                "{}",
                trn!(
                    MAX_REVS as u64,
                    "ignoring {}; cannot handle more than {} ref",
                    "ignoring {}; cannot handle more than {} refs",
                    b(refname),
                    MAX_REVS
                )
            );
            return;
        }
        self.0.push(refname.to_vec());
    }

    /// Appends the reference without `prefix` if it has it.
    fn append_ref_in(&mut self, ref_: &Reference<'_>, prefix: &[u8]) {
        let Some(short) = ref_.name.strip_prefix(prefix) else { return };
        // If both heads/foo and tags/foo exists, get_sha1 would
        // get confused.
        let unambiguous = repo_get_oid(the_repository(), short) == Some(ref_.oid);
        self.append_ref(if unambiguous { short } else { &ref_.name[5..] }, &ref_.oid, false);
    }

    /// We want to allow pattern hold/<asterisk> to show all
    /// branches under refs/heads/hold/, and v0.99.9? to show
    /// refs/tags/v0.99.9a and friends.
    fn append_matching_ref(&mut self, ref_: &Reference<'_>, pattern: &[u8]) {
        let mut slash = count_slashes(ref_.name);
        let mut tail = ref_.name;
        while !tail.is_empty() && count_slashes(pattern) < slash {
            if tail[0] == b'/' {
                slash -= 1;
            }
            tail = &tail[1..];
        }
        if tail.is_empty() || !wildmatch(pattern, tail, 0) {
            return;
        }
        if ref_.name.starts_with(b"refs/heads/") {
            self.append_ref_in(ref_, b"refs/heads/");
        } else if ref_.name.starts_with(b"refs/tags/") {
            self.append_ref(&ref_.name[5..], &ref_.oid, false);
        } else {
            self.append_ref(ref_.name, &ref_.oid, false);
        }
    }

    /// Appends the references that `f` selects, sorted. Returns whether there are any.
    fn snarf(&mut self, mut f: impl FnMut(&mut Self, &Reference<'_>)) -> bool {
        let orig_cnt = self.0.len();
        get_main_ref_store(the_repository()).for_each_ref(&mut |ref_| {
            f(self, ref_);
            0
        });
        self.sort_range(orig_cnt);
        self.0.len() > orig_cnt
    }

    fn append_one_rev(&mut self, av: &[u8]) {
        if let Some(revkey) = repo_get_oid(the_repository(), av) {
            self.append_ref(av, &revkey, false);
            return;
        }
        if av.iter().any(|c| b"*?[".contains(c)) {
            // glob style match
            if !self.snarf(|names, ref_| names.append_matching_ref(ref_, av)) && self.0.len() < MAX_REVS {
                error!("no matching refs with {}", b(av));
            }
            return;
        }
        die!("bad sha1 reference {}", b(av));
    }
}

fn rev_is_head(head: &[u8], name: &[u8]) -> bool {
    let head = head.strip_prefix(b"refs/heads/").unwrap_or(head);
    let short = name.strip_prefix(b"refs/heads/").or_else(|| name.strip_prefix(b"heads/"));
    head == short.unwrap_or(name)
}

fn show_merge_base(seen: CommitList, num_rev: usize) -> i32 {
    let all_revs = all_revs(num_rev);
    let mut exit_status = 1;
    for commit in list_iter(seen) {
        if !commit.object.has(UNINTERESTING) && commit.object.flags() & all_revs == all_revs {
            puts(commit.object.oid.to_string());
            exit_status = 0;
            commit.object.set_flags(UNINTERESTING);
        }
    }
    exit_status
}

fn show_independent(rev: &[CommitRef], rev_mask: &[u32]) {
    for (commit, &flag) in rev.iter().zip(rev_mask) {
        if commit.object.flags() == flag {
            puts(commit.object.oid.to_string());
        }
        commit.object.set_flags(UNINTERESTING);
    }
}

/// If the commit is tip of the named branches, do not
/// omit it.
/// Otherwise, if it is a merge that is reachable from only one
/// tip, it is not that interesting.
fn omit_in_dense(commit: CommitRef, rev: &[CommitRef]) -> bool {
    !rev.contains(&commit) && (commit.object.flags() & all_revs(rev.len())).count_ones() == 1
}

/// Replaces the names by entries of the reflog of `av`. Returns their messages.
fn append_reflog(ref_name: &mut RefNames, args: &[Vec<u8>], reflog: i32, reflog_base: Option<Vec<u8>>) -> Vec<Vec<u8>> {
    let r = the_repository();
    let refs = get_main_ref_store(r);
    let av = match args {
        [] => match refs.resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING) {
            Ok(head) => head.name,
            Err(_) => die!("no branches given, and HEAD is not valid"),
        },
        [av] => av.clone(),
        _ => die!("--reflog option needs one branch name"),
    };
    if reflog > MAX_REVS as i32 {
        die!(
            "{}",
            trn!(
                MAX_REVS as u64,
                "only {} entry can be shown at one time.",
                "only {} entries can be shown at one time.",
                MAX_REVS
            )
        );
    }
    let (_, Some((mut oid, ref_))) = repo_dwim_ref(r, &av, false) else { die!("no such ref {}", b(&av)) };

    // Has the base been specified?
    let mut base = 0;
    if let Some(reflog_base) = reflog_base {
        let (value, len) = strtoumax(&reflog_base);
        base = value as i32;
        if len < reflog_base.len() {
            // Ah, that is a date spec...
            let mut cutoff = ReflogCutoff::default();
            refs.read_ref_at(&ref_, false, approxidate(&reflog_base), -1, &mut oid, &mut cutoff);
            base = cutoff.cnt;
        }
    }

    let mut reflog_msg = Vec::new();
    for i in 0..reflog {
        let nth = base.wrapping_add(i);
        let mut log = ReflogCutoff::default();
        if refs.read_ref_at(&ref_, false, 0, nth, &mut oid, &mut log) != 0 {
            break;
        }
        let msg = log.msg.split(|&c| c == b'\n').next().filter(|msg| !msg.is_empty()).unwrap_or(b"(none)");
        let date = show_date(log.time, log.tz, &DateModeType::Relative.into());
        reflog_msg.push(xstrfmt!("({}) {}", b(&date), b(msg)));
        ref_name.append_ref(&xstrfmt!("{}@{{{}}}", b(&av), nth), &oid, true);
    }
    reflog_msg
}

pub fn cmd_show_branch(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let use_color = Cell::new(GitColorbool::Unknown);
    let mut default_args: Vec<Vec<u8>> = Vec::new();
    repo_config(Some(r), &mut |var, value, kvi| {
        if var == b"showbranch.default" {
            let Some(value) = value else { return config_error_nonbool(var) };
            // The default is passed to parse_options(), so we need to
            // mimic the real argv a bit better.
            if default_args.is_empty() {
                default_args.push(b"show-branch".to_vec());
            }
            default_args.push(value.to_vec());
            return 0;
        }
        if var == b"color.showbranch" {
            use_color.set(git_config_colorbool(Some(var), value, git_config_bool));
            return 0;
        }
        if git_color_config(var, value, git_config_bool) < 0 {
            return -1;
        }
        git_default_config(var, value, kvi)
    });

    let (all_heads, all_remotes) = (Cell::new(false), Cell::new(false));
    let (extra, reflog) = (Cell::new(0), Cell::new(0));
    let (no_name, sha1_name, with_current_branch) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let (merge_base, independent) = (Cell::new(false), Cell::new(false));
    let (topics, sparse) = (Cell::new(false), Cell::new(false));
    let sort_order = Cell::new(RevSortOrder::InGraphOrder);
    let reflog_base = RefCell::new(None);
    let options = [
        opt_bool(b'a', "all", &all_heads, "show remote-tracking and local branches"),
        opt_bool(b'r', "remotes", &all_remotes, "show remote-tracking branches"),
        opt_color(&use_color, "color '*!+-' corresponding to the branch", parse_color_option),
        opt_integer(0, "more", &extra, "show <n> more commits after the common ancestor")
            .flags(PARSE_OPT_OPTARG)
            .defval(1),
        opt_set_int(0, "list", &extra, "synonym to more=-1", -1),
        opt_bool(0, "no-name", &no_name, "suppress naming strings"),
        opt_bool(0, "current", &with_current_branch, "include the current branch"),
        opt_bool(0, "sha1-name", &sha1_name, "name commits with their object names"),
        opt_bool(0, "merge-base", &merge_base, "show possible merge bases"),
        opt_bool(0, "independent", &independent, "show refs unreachable from any other ref"),
        opt_set(0, "topo-order", &sort_order, "show commits in topological order", RevSortOrder::InGraphOrder),
        opt_bool(0, "topics", &topics, "show only commits not on the first branch"),
        opt_bool(0, "sparse", &sparse, "show merges reachable from only one tip"),
        opt_set(
            0,
            "date-order",
            &sort_order,
            "topologically sort, maintaining date order where possible",
            RevSortOrder::ByCommitDate,
        ),
        opt_callback(
            b'g',
            "reflog",
            "<n>[,<base>]",
            "show <n> most recent ref-log entries starting at base",
            |_, arg, unset| {
                bug_on_opt_neg(unset);
                let arg = arg.unwrap_or_default();
                let (n, len) = strtoumax(arg);
                reflog.set(n as i32);
                reflog_base.replace(match &arg[len..] {
                    [b',', base @ ..] => Some(base.to_vec()),
                    [] => None,
                    _ => return error!("unrecognized reflog param '{}'", b(arg)),
                });
                if reflog.get() <= 0 {
                    reflog.set(DEFAULT_REFLOG);
                }
                0
            },
        )
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
    ];

    // If nothing is specified, try the default first
    if args.len() == 1 && !default_args.is_empty() {
        args = default_args;
    }
    parse_options(&mut args, prefix, &options, SHOW_BRANCH_USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    if all_heads.get() {
        all_remotes.set(true);
    }
    let (mut extra, reflog) = (extra.get(), reflog.get());

    if extra != 0 || reflog != 0 {
        // "listing" mode is incompatible with
        // independent nor merge-base modes.
        if independent.get() || merge_base.get() {
            usage_with_options(SHOW_BRANCH_USAGE, &options);
        }
        if reflog != 0 && (extra > 0 || all_heads.get() || all_remotes.get()) {
            // Asking for --more in reflog mode does not
            // make sense.  --list is Ok.
            //
            // Also --all and --remotes do not make sense either.
            die!(
                "options '{}' and '{}' cannot be used together",
                "--reflog",
                "--all/--remotes/--independent/--merge-base"
            );
        }
    }
    if with_current_branch.get() && reflog != 0 {
        die!("options '{}' and '{}' cannot be used together", "--reflog", "--current");
    }

    // If nothing is specified, show all branches by default
    if args.len() <= topics.get().into() && !all_heads.get() && !all_remotes.get() {
        all_heads.set(true);
    }

    let mut ref_name = RefNames::default();
    let mut reflog_msg = Vec::new();
    if reflog != 0 {
        reflog_msg = append_reflog(&mut ref_name, &args, reflog, reflog_base.take());
    } else {
        for av in &args {
            ref_name.append_one_rev(av);
        }
        if all_heads.get() {
            ref_name.snarf(|names, ref_| names.append_ref_in(ref_, b"refs/heads/"));
        }
        if all_remotes.get() {
            ref_name.snarf(|names, ref_| names.append_ref_in(ref_, b"refs/remotes/"));
        }
    }

    let head = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING).ok();
    if with_current_branch.get()
        && let Some(head) = &head
        // We are only interested in adding the branch
        // HEAD points at.
        && !ref_name.0.iter().any(|name| rev_is_head(&head.name, name))
    {
        ref_name.append_one_rev(head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name));
    }

    let ref_name = ref_name.0;
    if ref_name.is_empty() {
        eprintf!("No revs to be shown.\n");
        return 0;
    }

    let seen = Cell::new(None);
    let mut queue = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
    let mut rev = Vec::new();
    for (i, name) in ref_name.iter().enumerate() {
        let Some(revkey) = repo_get_oid(r, name) else { die!("'{}' is not a valid ref.", b(name)) };
        let Some(commit) = lookup_commit_reference(r, &revkey) else {
            die!("cannot find commit {} ({})", b(name), revkey);
        };
        commit.parse(r);
        mark_seen(commit, &seen);

        // rev#0 uses bit REV_SHIFT, rev#1 uses bit REV_SHIFT+1,
        // and so on.  REV_SHIFT bits from bit 0 are used for
        // internal bookkeeping.
        let flag = 1 << (i as u32 + REV_SHIFT);
        commit.object.set_flags(flag);
        if commit.object.flags() == flag {
            queue.put(commit);
        }
        rev.push(commit);
    }
    let num_rev = rev.len();
    let rev_mask: Vec<u32> = rev.iter().map(|c| c.object.flags()).collect();

    if extra >= 0 {
        join_revs(&mut queue, &seen, num_rev, extra);
    }
    list_sort_by_date(&seen);

    if merge_base.get() {
        return show_merge_base(seen.get(), num_rev);
    }
    if independent.get() {
        show_independent(&rev, &rev_mask);
        return 0;
    }

    let mut names = Names::default();
    let no_name = no_name.get();
    let mark = |i: usize, mark: char| {
        if want_color(use_color.get()) {
            let color = COLUMN_COLORS_ANSI[i % COLUMN_COLORS_ANSI.len()];
            printf!("{}{}{}", b(color), mark, b(GIT_COLOR_RESET));
        } else {
            printf!("{}", mark);
        }
    };

    // Show list; --more=-1 means list-only
    let mut head_at = None;
    if num_rev > 1 || extra < 0 {
        for (i, name) in ref_name.iter().enumerate() {
            let is_head = head.as_ref().is_some_and(|h| rev_is_head(&h.name, name) && h.oid == rev[i].object.oid);
            if extra < 0 {
                printf!("{} [{}] ", if is_head { '*' } else { ' ' }, b(name));
            } else {
                printf!("{:i$}", "");
                mark(i, if is_head { '*' } else { '!' });
                printf!(" [{}] ", b(name));
            }
            if reflog == 0 {
                // header lines never need name
                names.show_one_commit(rev[i], true);
            } else {
                puts(&reflog_msg[i]);
            }
            if is_head {
                head_at = Some(i);
            }
        }
        if extra >= 0 {
            puts("-".repeat(num_rev));
        }
    }
    if extra < 0 {
        return 0;
    }

    // Sort topologically
    sort_in_topological_order(r, &seen, sort_order.get());
    let seen: Vec<_> = list_iter(seen.get()).collect();

    // Give names to commits
    if !sha1_name.get() && !no_name {
        names.name_commits(&seen, &rev, &ref_name);
    }

    let all_revs = all_revs(num_rev);
    let mut shown_merge_point = false;
    for commit in seen {
        let this_flag = commit.object.flags();
        let is_merge_point = this_flag & all_revs == all_revs;
        shown_merge_point |= is_merge_point;

        if num_rev > 1 {
            let is_merge = list_iter(commit.parents()).nth(1).is_some();
            if topics.get() && !is_merge_point && this_flag & (1 << REV_SHIFT) != 0 {
                continue;
            }
            if !sparse.get() && is_merge && omit_in_dense(commit, &rev) {
                continue;
            }
            for i in 0..num_rev {
                if this_flag & (1 << (i as u32 + REV_SHIFT)) == 0 {
                    printf!(" ");
                } else if is_merge {
                    mark(i, '-');
                } else {
                    mark(i, if head_at == Some(i) { '*' } else { '+' });
                }
            }
            printf!(" ");
        }
        names.show_one_commit(commit, no_name);

        if shown_merge_point {
            extra -= 1;
            if extra < 0 {
                break;
            }
        }
    }
    0
}
