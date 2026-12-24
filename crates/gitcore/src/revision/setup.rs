//! Parsing the command line of commands that take revisions.

use super::{
    ANCESTRY_PATH, BOTTOM, REVARG_CANNOT_BE_FILENAME, REVARG_COMMITTISH, RefExclusions, RevCmd, RevCmdlineEntry,
    RevInfo, SYMMETRIC_LEFT, UNINTERESTING,
};
use crate::alloc::{CommitRef, ObjectRef};
use crate::bisect::read_bisect_terms;
use crate::blob::lookup_blob;
use crate::cache_tree::CacheTree;
use crate::commit::{RevSortOrder, list_insert, list_iter, lookup_commit_or_die, lookup_commit_reference};
use crate::commit_graph::{disable_commit_graph, generation_numbers_enabled};
use crate::commit_reach::repo_get_merge_bases;
use crate::config::repo_config;
use crate::cstdlib::{c_str, strtol_i, strtoumax as strtoul};
use crate::date::{DateModeType, Timestamp, approxidate, parse_date_format};
use crate::diff::{
    DIFF_FORMAT_NAME, DIFF_FORMAT_NAME_STATUS, DIFF_FORMAT_NO_OUTPUT, DIFF_FORMAT_PATCH, DIFF_FORMAT_RAW,
    DIFF_FORMAT_SUMMARY, DIFF_PICKAXE_IGNORE_CASE, DIFF_PICKAXE_KINDS_MASK, diff_opt_parse, diff_setup_done,
    parse_long_opt,
};
use crate::diff_merges::{diff_merges_parse_opts, diff_merges_setup_revs};
use crate::environment::{
    DEFAULT_ABBREV, GIT_LOG_OUTPUT_ENCODING, MINIMUM_ABBREV, get_log_output_encoding, strip_namespace,
};
use crate::graph::Graph;
use crate::grep::{
    GrepHeaderField, GrepPatToken, GrepPatternType, append_grep_pattern, append_header_grep_pattern,
    compile_grep_patterns,
};
use crate::hash::ObjectId;
use crate::list_objects_filter_options::ListObjectsFilterChoice;
use crate::object::s_isgitlink;
use crate::object_name::{
    GET_OID_COMMITTISH, GET_OID_RECORD_PATH, get_oid_with_context, repo_get_oid, repo_get_oid_committish,
};
use crate::odb::source_packed::{KEPT_PACK_IN_CORE, KEPT_PACK_ON_DISK};
use crate::pager::pager_in_use;
use crate::parse::strtoumax;
use crate::parse_options::{Opt, ParseOptCtx, die_for_incompatible_opts, usage_with_options};
use crate::path::worktree_git_path;
use crate::pathspec::{
    PATHSPEC_ALL_MAGIC, PATHSPEC_LITERAL, PATHSPEC_LITERAL_PATH, PATHSPEC_PREFER_FULL, ce_path_match, parse_pathspec,
};
use crate::pretty::get_commit_format;
use crate::read_cache::IndexState;
use crate::reflog_walk::ReflogWalkInfo;
use crate::refs::{
    REF_ISBROKEN, REF_ISSYMREF, RESOLVE_REF_NO_RECURSE, RESOLVE_REF_READING, Reference, Refs, RefsForEachRefOptions,
    get_main_ref_store, get_worktree_ref_store, parse_hide_refs_config, ref_is_hidden,
};
use crate::repository::the_repository;
use crate::setup::{verify_filename, verify_non_filename};
use crate::stdio::stdin;
use crate::strbuf::getline;
use crate::tree::lookup_tree;
use crate::usage::{b, errno, set_errno};
use crate::utf8::is_encoding_utf8;
use crate::wildmatch::wildmatch;
use crate::worktree::{Worktree, get_worktrees, other_head_refs, worktree_ref};
use std::collections::HashMap;

/// `struct setup_revision_opt`
#[derive(Clone, Default)]
pub struct SetupRevisionOpt {
    pub def: Option<Vec<u8>>,
    pub tweak: Option<fn(&mut RevInfo)>,
    pub assume_dashdash: bool,
    pub allow_exclude_promisor_objects: bool,
    /// `REVARG_*`
    pub revarg_opt: u32,
}

impl RefExclusions {
    /// `ref_excluded()`
    pub fn excludes(&self, path: &[u8]) -> bool {
        self.excluded_refs.iter().any(|pattern| wildmatch(pattern, path, 0))
            || ref_is_hidden(strip_namespace(path), path, &self.hidden_refs)
    }

    /// `clear_ref_exclusions()`
    pub fn clear(&mut self) {
        *self = RefExclusions::default();
    }

    /// `add_ref_exclusion()`
    pub fn add(&mut self, exclude: &[u8]) {
        self.excluded_refs.push(exclude.to_vec());
    }

    /// `exclude_hidden_refs()`
    pub fn exclude_hidden_refs(&mut self, section: &[u8]) {
        if !matches!(section, b"fetch" | b"receive" | b"uploadpack") {
            die!("unsupported section for hidden refs: {}", b(section));
        }
        if self.hidden_refs_configured {
            die!("--exclude-hidden= passed more than once");
        }
        repo_config(Some(the_repository()), &mut |var, value, _| {
            self.hidden_refs_configured = true;
            parse_hide_refs_config(var, value, section, &mut self.hidden_refs)
        });
    }
}

fn parse_count(arg: &[u8]) -> i32 {
    strtol_i(arg).unwrap_or_else(|| die!("'{}': not an integer", b(arg)))
}

fn parse_age(arg: &[u8]) -> Timestamp {
    set_errno(0);
    let (num, used) = strtoumax(arg, 10);
    if errno() != 0 || used != arg.len() || used == 0 {
        die!("'{}': not a number of seconds since epoch", b(arg));
    }
    num
}

fn die_for_incompatible_opt2(option1: &str, option2: &str) -> ! {
    die_for_incompatible_opts(&[(true, option1), (true, option2)]);
    unreachable!("both options are given")
}

/// Splits at the first occurrence of `mark`, and returns what comes before and
/// after it.
fn split_at_mark<'a>(arg: &'a [u8], mark: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let at = arg.windows(mark.len()).position(|w| w == mark)?;
    Some((&arg[..at], &arg[at + mark.len()..]))
}

type ForEachRef = fn(&Refs, &mut dyn FnMut(&Reference<'_>) -> i32) -> i32;

impl RevInfo {
    /// `add_rev_cmdline()`
    fn add_rev_cmdline(&mut self, item: Option<ObjectRef>, name: &[u8], whence: RevCmd, flags: u32) {
        self.cmdline.push(RevCmdlineEntry { item, name: name.to_vec(), whence, flags });
    }

    /// `add_rev_cmdline_list()` and `add_pending_commit_list()`
    fn add_merge_bases(&mut self, bases: &[CommitRef], flags: u32) {
        for base in bases {
            let name = base.object.oid.to_string();
            self.add_rev_cmdline(Some(base.obj()), name.as_bytes(), RevCmd::MergeBase, flags);
        }
        for base in bases {
            let name = base.object.oid.to_string();
            base.object.set_flags(flags);
            self.add_pending_object(Some(base.obj()), name.as_bytes());
        }
    }

    fn handle_one_ref(&mut self, reference: &Reference<'_>, flags: u32) -> i32 {
        if self.ref_excludes.excludes(reference.name) {
            return 0;
        }
        let object = self.get_reference(reference.name, &reference.oid, flags);
        self.add_rev_cmdline(object, reference.name, RevCmd::Ref, flags);
        self.add_pending_object(object, reference.name);
        0
    }

    fn handle_refs(&mut self, refs: &Refs, flags: u32, for_each: ForEachRef) {
        self.rev_input_given = true;
        for_each(refs, &mut |reference| self.handle_one_ref(reference, flags));
    }

    fn handle_refs_ext(&mut self, refs: &Refs, flags: u32, opts: &RefsForEachRefOptions<'_>) {
        self.rev_input_given = true;
        refs.for_each_ref_ext(opts, &mut |reference| self.handle_one_ref(reference, flags));
    }

    fn handle_one_reflog(&mut self, wt: Option<&Worktree>, refname_in_wt: &[u8], flags: u32) {
        let refname = worktree_ref(wt, refname_in_wt);
        let mut warned_bad_reflog = false;
        get_main_ref_store(the_repository()).for_each_reflog_ent(&refname, &mut |ent| {
            for oid in [&ent.old_oid, &ent.new_oid] {
                if oid.is_null() {
                    continue;
                }
                if let Some(o) = self.repo.parse_object(oid) {
                    o.set_flags(flags);
                    // ??? CMDLINEFLAGS ???
                    self.add_pending_object(Some(o), b"");
                } else if !warned_bad_reflog {
                    warning!("reflog of '{}' references pruned commits", b(&refname));
                    warned_bad_reflog = true;
                }
            }
            0
        });
    }

    /// `add_reflogs_to_pending()`
    pub fn add_reflogs_to_pending(&mut self, flags: u32) {
        get_main_ref_store(the_repository()).for_each_reflog(&mut |refname| {
            self.handle_one_reflog(None, refname, flags);
            0
        });

        if self.single_worktree {
            return;
        }
        for wt in get_worktrees(the_repository()).iter().filter(|wt| !wt.is_current) {
            get_worktree_ref_store(wt).for_each_reflog(&mut |refname| {
                self.handle_one_reflog(Some(wt), refname, flags);
                0
            });
        }
    }

    fn add_cache_tree(&mut self, it: &CacheTree, path: &mut Vec<u8>, flags: u32) {
        let baselen = path.len();

        if it.entry_count >= 0 {
            let Some(tree) = lookup_tree(self.repo, &it.oid) else {
                die!("unable to add index tree to traversal");
            };
            tree.object.set_flags(flags);
            self.add_pending_object_with_path(Some(tree.obj()), b"", 0o040_000, Some(path));
        }

        for sub in &it.down {
            if baselen != 0 {
                path.push(b'/');
            }
            path.extend_from_slice(&sub.name);
            self.add_cache_tree(&sub.cache_tree, path, flags);
            path.truncate(baselen);
        }
    }

    fn add_resolve_undo_to_pending(&mut self, istate: &IndexState) {
        let resolve_undo = istate.resolve_undo.borrow();
        for item in resolve_undo.iter().flat_map(|list| list.iter()) {
            let Some(ru) = &item.util else { continue };
            for (mode, oid) in ru.mode.iter().zip(&ru.oid) {
                if mode & 0o170_000 != 0o100_000 {
                    continue;
                }
                let Some(blob) = lookup_blob(self.repo, oid) else {
                    warning!("resolve-undo records `{}` which is missing", oid);
                    continue;
                };
                self.add_pending_object_with_path(Some(blob.obj()), b"", *mode, Some(&item.string));
            }
        }
    }

    fn do_add_index_objects_to_pending(&mut self, istate: &IndexState, flags: u32) {
        // TODO: audit for interaction with sparse-index.
        istate.ensure_full_index();
        for i in 0..istate.nr() {
            let ce = istate.ce(i);
            if s_isgitlink(ce.mode()) {
                continue;
            }
            let Some(blob) = lookup_blob(self.repo, &ce.oid()) else {
                die!("unable to add index blob to traversal");
            };
            blob.object.set_flags(flags);
            self.add_pending_object_with_path(Some(blob.obj()), b"", ce.mode(), Some(ce.name()));
        }

        if let Some(cache_tree) = &*istate.cache_tree.borrow() {
            self.add_cache_tree(cache_tree, &mut Vec::new(), flags);
        }

        self.add_resolve_undo_to_pending(istate);
    }

    /// `add_index_objects_to_pending()`
    pub fn add_index_objects_to_pending(&mut self, flags: u32) {
        self.repo.read_index();
        self.do_add_index_objects_to_pending(&self.repo.index(), flags);

        if self.single_worktree {
            return;
        }

        // The current index is already taken care of
        for wt in get_worktrees(the_repository()).iter().filter(|wt| !wt.is_current) {
            let istate = IndexState::new(self.repo);
            if istate.read_from(&worktree_git_path(wt.repo, wt.id.as_deref(), "index"), &wt.git_dir()) > 0 {
                self.do_add_index_objects_to_pending(&istate, flags);
            }
        }
    }

    fn add_alternate_refs_to_pending(&mut self, flags: u32) {
        let name = b".alternate";
        the_repository().objects().for_each_alternate_ref(&mut |oid| {
            let obj = self.get_reference(name, oid, flags);
            self.add_rev_cmdline(obj, name, RevCmd::Rev, flags);
            self.add_pending_object(obj, name);
        });
    }

    /// Returns whether the argument is used up. An error, -1 in C, counts as well.
    fn add_parents_only(&mut self, arg_: &[u8], mut flags: u32, exclude_parent: usize) -> bool {
        let mut arg = arg_;
        if let Some(rest) = arg.strip_prefix(b"^") {
            flags ^= UNINTERESTING | BOTTOM;
            arg = rest;
        }
        let Some(mut oid) = repo_get_oid_committish(the_repository(), arg) else { return false };
        let commit = loop {
            let Some(it) = self.get_reference(arg, &oid, 0) else {
                return !self.ignore_missing && !self.do_not_die_on_missing_objects;
            };
            let Some(tag) = it.as_tag() else {
                let Some(commit) = it.as_commit() else { return false };
                break commit;
            };
            let Some(tagged) = tag.tagged() else { return false };
            oid = tagged.oid;
        };
        let parents: Vec<CommitRef> = list_iter(commit.parents()).collect();
        if exclude_parent > parents.len() {
            return false;
        }
        for (i, parent) in parents.into_iter().enumerate() {
            if exclude_parent != 0 && i + 1 != exclude_parent {
                continue;
            }
            parent.object.set_flags(flags);
            self.add_rev_cmdline(Some(parent.obj()), arg_, RevCmd::ParentsOnly, flags);
            self.add_pending_object(Some(parent.obj()), arg);
        }
        true
    }

    fn prepare_show_merge(&mut self) {
        let repo = the_repository();
        let Some(oid) = repo_get_oid(repo, b"HEAD") else { die!("--merge without HEAD?") };
        let head = lookup_commit_or_die(&oid, b"HEAD");
        let (other_name, oid) = lookup_other_head();
        let other = lookup_commit_or_die(&oid, other_name);
        self.add_pending_object(Some(head.obj()), b"HEAD");
        self.add_pending_object(Some(other.obj()), other_name);
        let Some(bases) = repo_get_merge_bases(repo, head, other) else { std::process::exit(128) };
        self.add_merge_bases(&bases, UNINTERESTING | BOTTOM);
        head.object.set_flags(SYMMETRIC_LEFT);

        let istate = self.repo.index();
        if istate.nr() == 0 {
            self.repo.read_index();
        }
        let mut prune: Vec<Vec<u8>> = Vec::new();
        let mut i = 0;
        while i < istate.nr() {
            let ce = istate.ce(i);
            i += 1;
            if ce.stage() == 0 {
                continue;
            }
            if ce_path_match(&istate, &ce, &self.prune_data, None) != 0 {
                prune.push(ce.name().to_vec());
            }
            while i < istate.nr() && ce.same_name(&istate.ce(i)) {
                i += 1;
            }
        }
        self.prune_data = parse_pathspec(
            PATHSPEC_ALL_MAGIC & !PATHSPEC_LITERAL,
            PATHSPEC_PREFER_FULL | PATHSPEC_LITERAL_PATH,
            Some(b""),
            &prune,
        );
        self.limited = true;
    }

    fn dotdot_missing(&self, full_name: &[u8], symmetric: bool) -> bool {
        if self.ignore_missing {
            return true;
        }
        if symmetric {
            die!("Invalid symmetric difference expression {}", b(full_name));
        }
        die!("Invalid revision range {}", b(full_name));
    }

    /// Returns whether the argument is a range.
    fn handle_dotdot(&mut self, arg: &[u8], flags: u32, cant_be_filename: bool) -> bool {
        let Some((a_name, mut b_name)) = split_at_mark(arg, b"..") else { return false };
        let symmetric = b_name.starts_with(b".");
        if symmetric {
            b_name = &b_name[1..];
        }
        let head = |name| if name == b"" { &b"HEAD"[..] } else { name };
        let (a_name, b_name) = (head(a_name), head(b_name));
        let flags_exclude = flags ^ (UNINTERESTING | BOTTOM);
        let oc_flags = GET_OID_COMMITTISH | GET_OID_RECORD_PATH;

        let Ok((a_oid, a_oc)) = get_oid_with_context(self.repo, a_name, oc_flags) else { return false };
        let Ok((b_oid, b_oc)) = get_oid_with_context(self.repo, b_name, oc_flags) else { return false };

        if !cant_be_filename {
            verify_non_filename(the_repository(), self.prefix.as_deref(), arg);
        }

        let a_obj = self.repo.parse_object(&a_oid);
        let b_obj = self.repo.parse_object(&b_oid);
        let (Some(a_obj), Some(b_obj)) = (a_obj, b_obj) else { return self.dotdot_missing(arg, symmetric) };

        let a_flags = if symmetric {
            // A...B -- find merge bases between the two
            let a = lookup_commit_reference(self.repo, &a_obj.oid);
            let b = lookup_commit_reference(self.repo, &b_obj.oid);
            let (Some(a), Some(b)) = (a, b) else { return self.dotdot_missing(arg, symmetric) };

            let Some(exclude) = repo_get_merge_bases(the_repository(), a, b) else { return false };
            self.add_merge_bases(&exclude, flags_exclude);
            flags | SYMMETRIC_LEFT
        } else {
            // just A..B
            flags_exclude
        };

        a_obj.set_flags(a_flags);
        b_obj.set_flags(flags);
        self.add_rev_cmdline(Some(a_obj), a_name, RevCmd::Left, a_flags);
        self.add_rev_cmdline(Some(b_obj), b_name, RevCmd::Right, flags);
        self.add_pending_object_with_path(Some(a_obj), a_name, a_oc.mode, a_oc.path.as_deref());
        self.add_pending_object_with_path(Some(b_obj), b_name, b_oc.mode, b_oc.path.as_deref());
        true
    }

    fn handle_revision_arg_1(&mut self, arg_: &[u8], flags: u32, revarg_opt: u32) -> bool {
        let mut arg = arg_;
        let cant_be_filename = revarg_opt & REVARG_CANNOT_BE_FILENAME != 0;
        let mut get_sha1_flags = GET_OID_RECORD_PATH;

        let flags = if flags & UNINTERESTING != 0 { flags | BOTTOM } else { flags & !BOTTOM };

        if !cant_be_filename && arg == b".." {
            // Just ".."?  That is not a range but the
            // pathspec for the parent directory.
            return false;
        }

        // Any of the options prevents the check for files here.
        if self.handle_dotdot(arg, flags, revarg_opt != 0) {
            return true;
        }

        if let Some((arg_minus_at, b"")) = split_at_mark(arg, b"^@")
            && self.add_parents_only(arg_minus_at, flags, 0)
        {
            return true;
        }
        if let Some((arg_minus_excl, b"")) = split_at_mark(arg, b"^!")
            && self.add_parents_only(arg_minus_excl, flags ^ (UNINTERESTING | BOTTOM), 0)
        {
            arg = arg_minus_excl;
        }
        if let Some((arg_minus_dash, number)) = split_at_mark(arg, b"^-") {
            let exclude_parent = if number.is_empty() { Some(1) } else { strtol_i(number) };
            let Some(exclude_parent) = exclude_parent.and_then(|n| usize::try_from(n).ok()).filter(|n| *n >= 1) else {
                return false;
            };
            if self.add_parents_only(arg_minus_dash, flags ^ (UNINTERESTING | BOTTOM), exclude_parent) {
                arg = arg_minus_dash;
            }
        }

        let mut local_flags = 0;
        if let Some(rest) = arg.strip_prefix(b"^") {
            local_flags = UNINTERESTING | BOTTOM;
            arg = rest;
        }

        if revarg_opt & REVARG_COMMITTISH != 0 {
            get_sha1_flags |= GET_OID_COMMITTISH;
        }

        // Even if revs->do_not_die_on_missing_objects is set, we
        // should error out if we can't even get an oid, as
        // `--missing=print` should be able to report missing oids.
        let Ok((oid, oc)) = get_oid_with_context(self.repo, arg, get_sha1_flags) else { return self.ignore_missing };
        if !cant_be_filename {
            verify_non_filename(the_repository(), self.prefix.as_deref(), arg);
        }
        let object = self.get_reference(arg, &oid, flags ^ local_flags);
        if object.is_none() {
            return self.ignore_missing || self.do_not_die_on_missing_objects;
        }
        self.add_rev_cmdline(object, arg_, RevCmd::Rev, flags ^ local_flags);
        self.add_pending_object_with_path(object, arg, oc.mode, oc.path.as_deref());
        true
    }

    /// `handle_revision_arg()`: adds a revision or range. Returns whether it is
    /// one; `revarg_opt` are `REVARG_*`.
    pub fn handle_revision_arg(&mut self, arg: &[u8], flags: u32, revarg_opt: u32) -> bool {
        let ok = self.handle_revision_arg_1(arg, flags, revarg_opt);
        self.rev_input_given |= ok;
        ok
    }

    fn add_header_grep(&mut self, field: GrepHeaderField, pattern: &[u8]) {
        append_header_grep_pattern(&mut self.grep_filter, field, pattern);
    }

    fn set_max_count(&mut self, arg: &[u8]) {
        self.max_count = parse_count(arg);
        self.no_walk = false;
    }

    fn show_objects(&mut self) {
        self.tag_objects = true;
        self.tree_objects = true;
        self.blob_objects = true;
    }

    fn show_linear_break(&mut self, bar: &[u8]) {
        self.break_bar = Some(bar.to_vec());
        self.track_linear = true;
        self.track_first_time = true;
    }

    fn set_ancestry_path(&mut self) {
        self.ancestry_path = true;
        self.simplify_history = false;
        self.limited = true;
    }

    fn set_simplify_merges(&mut self) {
        self.simplify_merges = true;
        self.topo_order = true;
        self.rewrite_parents = true;
        self.simplify_history = false;
        self.limited = true;
    }

    fn set_topo_order(&mut self, order: RevSortOrder) {
        self.sort_order = order;
        self.topo_order = true;
    }

    /// The options that take an argument in either form. Returns the number of
    /// arguments used.
    fn handle_option_with_argument(&mut self, args: &[Vec<u8>]) -> Option<usize> {
        let opt = |name| parse_long_opt(name, args);

        if let Some((arg, n)) = opt("max-count") {
            if self.max_count_oldest {
                die_for_incompatible_opt2("--max-count", "--max-count-oldest");
            }
            self.set_max_count(arg);
            self.max_count_oldest = false;
            return Some(n);
        }
        if let Some((arg, _)) = opt("max-count-oldest") {
            if !self.max_count_oldest && self.max_count != -1 {
                die_for_incompatible_opt2("--max-count", "--max-count-oldest");
            }
            if self.skip_count > 0 {
                die_for_incompatible_opt2("--skip", "--max-count-oldest");
            }
            self.set_max_count(arg);
            self.max_count_oldest = true;
            self.max_count_stage = false;
            // C forgets the detached argument, which is handled once more.
            return Some(1);
        }
        if let Some((arg, n)) = opt("skip") {
            if self.max_count_oldest {
                die_for_incompatible_opt2("--skip", "--max-count-oldest");
            }
            self.skip_count = parse_count(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("max-age") {
            self.max_age = parse_age(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("since").or_else(|| opt("after")) {
            self.max_age = approxidate(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("since-as-filter") {
            self.max_age_as_filter = approxidate(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("min-age") {
            self.min_age = parse_age(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("before").or_else(|| opt("until")) {
            self.min_age = approxidate(arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("date") {
            self.date_mode = parse_date_format(arg, pager_in_use);
            self.date_mode_explicit = true;
            return Some(n);
        }
        // Grepping the commit log
        if let Some((arg, n)) = opt("author") {
            self.add_header_grep(GrepHeaderField::Author, arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("committer") {
            self.add_header_grep(GrepHeaderField::Committer, arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("grep-reflog") {
            self.add_header_grep(GrepHeaderField::Reflog, arg);
            return Some(n);
        }
        if let Some((arg, n)) = opt("grep") {
            append_grep_pattern(&mut self.grep_filter, arg, b"command line", 0, GrepPatToken::PatternBody);
            return Some(n);
        }
        if let Some((arg, n)) = opt("encoding") {
            GIT_LOG_OUTPUT_ENCODING.set(Some(if arg == b"none" { Vec::new() } else { arg.to_vec() }));
            return Some(n);
        }
        None
    }

    /// The options that take an argument after `=` only. Returns `None` if it is
    /// not one of them.
    fn handle_option_with_stuck_argument(&mut self, arg: &[u8]) -> Option<i32> {
        if arg.first() == Some(&b'-') && arg.get(1).is_some_and(u8::is_ascii_digit) {
            // accept -<digit>, like traditional "head"
            self.set_max_count(&arg[1..]);
        } else if let Some(value) = arg.strip_prefix(b"-n") {
            self.set_max_count(value);
        } else if let Some(value) = arg.strip_prefix(b"--ancestry-path=") {
            self.set_ancestry_path();
            let oid = repo_get_oid_committish(self.repo, value);
            let commit = oid.and_then(|oid| {
                self.get_reference(value, &oid, ANCESTRY_PATH);
                lookup_commit_reference(self.repo, &oid)
            });
            let Some(commit) = commit else {
                return Some(error!("could not get commit for --ancestry-path argument {}", b(value)));
            };
            list_insert(commit, &self.ancestry_path_bottoms);
        } else if let Some(value) = arg.strip_prefix(b"--min-parents=") {
            self.min_parents = parse_count(value);
        } else if let Some(value) = arg.strip_prefix(b"--max-parents=") {
            self.max_parents = parse_count(value);
        } else if arg.starts_with(b"--unpacked=") {
            die!("--unpacked=<packfile> no longer supported");
        } else if let Some(value) = arg.strip_prefix(b"--no-kept-objects=") {
            self.no_kept_objects = true;
            self.keep_pack_cache_flags |= match value {
                b"in-core" => KEPT_PACK_IN_CORE,
                b"on-disk" => KEPT_PACK_ON_DISK,
                _ => 0,
            };
        } else if let Some(value) = arg.strip_prefix(b"--pretty=").or_else(|| arg.strip_prefix(b"--format=")) {
            // Detached form ("--pretty X" as opposed to "--pretty=X")
            // not allowed, since the argument is optional.
            self.verbose_header = true;
            self.pretty_given = true;
            get_commit_format(Some(value), self);
        } else if let Some(value) = arg.strip_prefix(b"--expand-tabs=") {
            let Some(val) = strtol_i(value).filter(|val| *val >= 0) else {
                die!("'{}': not a non-negative integer", b(value));
            };
            self.expand_tabs_in_log = val;
        } else if let Some(value) = arg.strip_prefix(b"--show-linear-break=") {
            self.show_linear_break(value);
        } else if let Some(value) = arg.strip_prefix(b"--show-notes=") {
            self.notes_opt.use_default_notes.get_or_insert(true);
            self.notes_opt.enable_ref(&mut self.show_notes, value);
            self.show_notes_given = true;
        } else if let Some(value) = arg.strip_prefix(b"--notes=") {
            self.notes_opt.enable_ref(&mut self.show_notes, value);
            self.show_notes_given = true;
        } else if let Some(value) = arg.strip_prefix(b"--graph-lane-limit=") {
            self.graph_max_lanes = parse_count(value);
        } else {
            let value = arg.strip_prefix(b"--abbrev=")?;
            let hexsz = the_repository().hash_algo().hexsz() as i32;
            self.abbrev = (strtoul(value).0 as i32).max(MINIMUM_ABBREV.get()).min(hexsz);
        }
        Some(1)
    }

    /// The options without an argument. Returns whether it is one of them.
    fn handle_simple_option(&mut self, arg: &[u8], opt: Option<&SetupRevisionOpt>) -> bool {
        match arg {
            b"--maximal-only" => self.maximal_only = true,
            b"--first-parent" => self.first_parent_only = true,
            b"--exclude-first-parent-only" => self.exclude_first_parent_only = true,
            b"--ancestry-path" => {
                self.set_ancestry_path();
                self.ancestry_path_implicit_bottoms = true;
            }
            b"-g" | b"--walk-reflogs" => self.reflog_info = Some(Box::new(ReflogWalkInfo::default())),
            b"--merge" => self.show_merge = true,
            b"--topo-order" => self.set_topo_order(RevSortOrder::InGraphOrder),
            b"--simplify-merges" => self.set_simplify_merges(),
            b"--simplify-by-decoration" => {
                self.set_simplify_merges();
                self.simplify_by_decoration = true;
                self.prune = true;
            }
            b"--date-order" => self.set_topo_order(RevSortOrder::ByCommitDate),
            b"--author-date-order" => self.set_topo_order(RevSortOrder::ByAuthorDate),
            b"--parents" => {
                self.rewrite_parents = true;
                self.print_parents = true;
            }
            b"--dense" => self.dense = true,
            b"--sparse" => self.dense = false,
            b"--in-commit-order" => self.tree_blobs_in_commit_order = true,
            b"--remove-empty" => self.remove_empty_trees = true,
            b"--merges" => self.min_parents = 2,
            b"--no-merges" => self.max_parents = 1,
            b"--no-min-parents" => self.min_parents = 0,
            b"--no-max-parents" => self.max_parents = -1,
            b"--boundary" => self.boundary = 1,
            b"--left-right" => self.left_right = true,
            b"--left-only" => {
                if self.right_only {
                    die!("options '{}' and '{}' cannot be used together", "--left-only", "--right-only/--cherry");
                }
                self.left_only = true;
                self.limited = true;
            }
            b"--right-only" => {
                if self.left_only {
                    die!("options '{}' and '{}' cannot be used together", "--right-only", "--left-only");
                }
                self.right_only = true;
                self.limited = true;
            }
            b"--cherry" => {
                if self.left_only {
                    die!("options '{}' and '{}' cannot be used together", "--cherry", "--left-only");
                }
                self.cherry_mark = true;
                self.right_only = true;
                self.max_parents = 1;
                self.limited = true;
            }
            b"--count" => self.count = true,
            b"--cherry-mark" => {
                if self.cherry_pick {
                    die!("options '{}' and '{}' cannot be used together", "--cherry-mark", "--cherry-pick");
                }
                self.cherry_mark = true;
                self.limited = true; // needs limit_list()
            }
            b"--cherry-pick" => {
                if self.cherry_mark {
                    die!("options '{}' and '{}' cannot be used together", "--cherry-pick", "--cherry-mark");
                }
                self.cherry_pick = true;
                self.limited = true;
            }
            b"--objects" => self.show_objects(),
            b"--objects-edge" => {
                self.show_objects();
                self.edge_hint = true;
            }
            b"--objects-edge-aggressive" => {
                self.show_objects();
                self.edge_hint = true;
                self.edge_hint_aggressive = true;
            }
            b"--verify-objects" => {
                self.show_objects();
                self.verify_objects = true;
                disable_commit_graph(self.repo);
            }
            b"--unpacked" => self.unpacked = true,
            b"--no-kept-objects" => {
                self.no_kept_objects = true;
                self.keep_pack_cache_flags |= KEPT_PACK_IN_CORE | KEPT_PACK_ON_DISK;
            }
            b"-r" => {
                self.diff = true;
                self.diffopt.flags.recursive = true;
            }
            b"-t" => {
                self.diff = true;
                self.diffopt.flags.recursive = true;
                self.diffopt.flags.tree_in_recursive = true;
            }
            b"-v" => self.verbose_header = true,
            b"--pretty" => {
                self.verbose_header = true;
                self.pretty_given = true;
                get_commit_format(None, self);
            }
            b"--expand-tabs" => self.expand_tabs_in_log = 8,
            b"--no-expand-tabs" => self.expand_tabs_in_log = 0,
            b"--show-notes" | b"--notes" => {
                self.notes_opt.enable_default(&mut self.show_notes);
                self.show_notes_given = true;
            }
            b"--show-signature" => self.show_signature = true,
            b"--no-show-signature" => self.show_signature = false,
            b"--show-linear-break" => self.show_linear_break(b"                    .........."),
            b"--show-notes-by-default" => self.show_notes_by_default = true,
            b"--no-notes" => {
                self.notes_opt.disable(&mut self.show_notes);
                self.show_notes_given = true;
            }
            b"--standard-notes" => {
                self.show_notes_given = true;
                self.notes_opt.use_default_notes = Some(true);
            }
            b"--no-standard-notes" => self.notes_opt.use_default_notes = Some(false),
            b"--oneline" => {
                self.verbose_header = true;
                get_commit_format(Some(b"oneline"), self);
                self.pretty_given = true;
                self.abbrev_commit = true;
            }
            b"--graph" => {
                Graph::clear(self);
                self.graph = Some(Graph::init(self));
            }
            b"--no-graph" => Graph::clear(self),
            b"--graph-indent" => {
                self.no_graph_indent = false;
                self.graph_indent_set = true;
            }
            b"--no-graph-indent" => {
                self.no_graph_indent = true;
                self.graph_indent_set = true;
            }
            b"--encode-email-headers" => self.encode_email_headers = true,
            b"--no-encode-email-headers" => self.encode_email_headers = false,
            b"--root" => self.show_root_diff = true,
            b"--no-commit-id" => self.no_commit_id = true,
            b"--always" => self.always_show_header = true,
            b"--no-abbrev" => self.abbrev = 0,
            b"--abbrev" => self.abbrev = DEFAULT_ABBREV.get(),
            b"--abbrev-commit" => {
                self.abbrev_commit = true;
                self.abbrev_commit_given = true;
            }
            b"--no-abbrev-commit" => self.abbrev_commit = false,
            b"--full-diff" => {
                self.diff = true;
                self.full_diff = true;
            }
            b"--show-pulls" => self.show_pulls = true,
            b"--full-history" => self.simplify_history = false,
            b"--relative-date" => {
                self.date_mode.mode_type = DateModeType::Relative;
                self.date_mode_explicit = true;
            }
            b"--log-size" => self.show_log_size = true,
            // Grepping the commit log
            b"--basic-regexp" => self.grep_filter.pattern_type_option = GrepPatternType::Bre,
            b"--extended-regexp" | b"-E" => self.grep_filter.pattern_type_option = GrepPatternType::Ere,
            b"--regexp-ignore-case" | b"-i" => {
                self.grep_filter.ignore_case = true;
                self.diffopt.pickaxe_opts |= DIFF_PICKAXE_IGNORE_CASE;
            }
            b"--fixed-strings" | b"-F" => self.grep_filter.pattern_type_option = GrepPatternType::Fixed,
            b"--perl-regexp" | b"-P" => self.grep_filter.pattern_type_option = GrepPatternType::Pcre,
            b"--all-match" => self.grep_filter.all_match = true,
            b"--invert-grep" => self.grep_filter.no_body_match = true,
            b"--reverse" => self.reverse = !self.reverse,
            b"--children" => {
                self.children = Some(HashMap::new());
                self.limited = true;
            }
            b"--ignore-missing" => self.ignore_missing = true,
            b"--exclude-promisor-objects" if opt.is_some_and(|opt| opt.allow_exclude_promisor_objects) => {
                if self.repo.fetch_if_missing.get() {
                    BUG!("exclude_promisor_objects can only be used when fetch_if_missing is 0");
                }
                self.exclude_promisor_objects = true;
            }
            _ => return false,
        }
        true
    }

    /// `handle_revision_opt()`: handles the option at `args[at]`. Returns the
    /// number of arguments used, or a negative number for an error. An unknown
    /// option goes to `unkv`; the result is 0 except for pseudo revisions.
    fn handle_revision_opt(
        &mut self,
        args: &mut Vec<Vec<u8>>,
        at: usize,
        unkv: &mut Vec<Vec<u8>>,
        opt: Option<&SetupRevisionOpt>,
    ) -> i32 {
        const PSEUDO: [&[u8]; 11] = [
            b"--all",
            b"--branches",
            b"--tags",
            b"--remotes",
            b"--reflog",
            b"--not",
            b"--no-walk",
            b"--do-walk",
            b"--bisect",
            b"--indexed-objects",
            b"--alternate-refs",
        ];
        const PSEUDO_PREFIXES: [&[u8]; 7] =
            [b"--glob=", b"--exclude=", b"--exclude-hidden=", b"--branches=", b"--tags=", b"--remotes=", b"--no-walk="];
        let arg = args[at].clone();
        let arg = &arg[..];

        // pseudo revision arguments
        if PSEUDO.contains(&arg) || PSEUDO_PREFIXES.iter().any(|prefix| arg.starts_with(prefix)) {
            unkv.push(arg.to_vec());
            return 1;
        }

        if let Some(used) = self.handle_option_with_argument(&args[at..]) {
            return used as i32;
        }
        match arg {
            b"-n" => {
                let Some(count) = args.get(at + 1) else { return error!(raw "-n requires an argument") };
                self.set_max_count(count);
                return 2;
            }
            b"--default" => {
                let Some(def) = args.get(at + 1) else { return error!("bad --default argument") };
                self.def = Some(def.clone());
                return 2;
            }
            _ => {}
        }
        if self.handle_simple_option(arg, opt) {
            return 1;
        }
        if let Some(ret) = self.handle_option_with_stuck_argument(arg) {
            return ret;
        }
        let used = diff_merges_parse_opts(self, &args[at..]);
        if used != 0 {
            return used as i32;
        }

        let used = diff_opt_parse(&mut self.diffopt, args, at, self.prefix.as_deref());
        if used == 0 {
            unkv.push(arg.to_vec());
        }
        used as i32
    }

    /// `parse_revision_opt()`: handles the next option of an incremental parse.
    pub fn parse_revision_opt(&mut self, ctx: &mut ParseOptCtx<'_>, options: &[Opt<'_>], usage: &[impl AsRef<[u8]>]) {
        let (args, at, out) = ctx.parts();
        let n = self.handle_revision_opt(args, at, out, None);
        if n == 0 {
            error!(raw "unknown option `{}'", b(out.last().expect("the option was kept")));
        }
        let Some(n) = usize::try_from(n).ok().filter(|n| *n != 0) else {
            // The error has been reported.
            usage_with_options(usage, options);
        };
        ctx.advance(n);
    }

    /// `revision_opts_finish()`
    pub fn revision_opts_finish(&mut self) {
        if self.graph.is_some() {
            if self.track_linear {
                die!("options '{}' and '{}' cannot be used together", "--show-linear-break", "--graph");
            }
            self.topo_order = true;
            self.rewrite_parents = true;
        }
    }

    /// `handle_revision_pseudo_opt()`: handles the option that `args` begin with.
    /// Returns the number of arguments used, or a negative number for an error.
    fn handle_revision_pseudo_opt(&mut self, args: &[Vec<u8>], flags: &mut u32) -> i32 {
        let arg = &args[0][..];
        // We need some something like get_submodule_worktrees()
        // before we can go through all worktrees of a submodule,
        // .e.g with adding all HEADs from --all, which is not
        // supported right now, so stick to single worktree.
        if !std::ptr::eq(self.repo, the_repository()) && !self.single_worktree {
            BUG!("--single-worktree cannot be used together with submodule");
        }
        let refs = get_main_ref_store(self.repo);

        // The kinds of refs that can have a pattern.
        let kinds: [(&str, &[u8], ForEachRef); 3] = [
            ("--branches", b"refs/heads/", |refs, f| refs.for_each_branch_ref(f)),
            ("--tags", b"refs/tags/", |refs, f| refs.for_each_tag_ref(f)),
            ("--remotes", b"refs/remotes/", |refs, f| refs.for_each_remote_ref(f)),
        ];
        for (name, prefix, for_each) in kinds {
            let Some(rest) = arg.strip_prefix(name.as_bytes()) else { continue };
            let pattern = rest.strip_prefix(b"=");
            if pattern.is_none() && !rest.is_empty() {
                continue;
            }
            if self.ref_excludes.hidden_refs_configured {
                return error!("options '{}' and '{}' cannot be used together", "--exclude-hidden", name);
            }
            if pattern.is_none() {
                self.handle_refs(&refs, *flags, for_each);
            } else {
                let opts = RefsForEachRefOptions {
                    prefix: Some(prefix),
                    trim_prefix: prefix.len(),
                    pattern,
                    ..RefsForEachRefOptions::default()
                };
                self.handle_refs_ext(&get_main_ref_store(the_repository()), *flags, &opts);
            }
            self.ref_excludes.clear();
            return 1;
        }

        // NOTE!
        //
        // Commands like "git shortlog" will not accept the options below
        // unless parse_revision_opt queues them (as opposed to erroring
        // out).
        //
        // When implementing your new pseudo-option, remember to
        // register it in the list at the top of handle_revision_opt.
        match arg {
            b"--all" => {
                self.handle_refs(&refs, *flags, |refs, f| refs.for_each_ref(f));
                self.handle_refs(&refs, *flags, |refs, f| refs.head_ref(f));
                if !self.single_worktree {
                    other_head_refs(the_repository(), &mut |reference| self.handle_one_ref(reference, *flags));
                }
                self.ref_excludes.clear();
            }
            b"--bisect" => {
                let (bad, good) = read_bisect_terms();
                for (term, flags) in [(bad, *flags), (good, *flags ^ (UNINTERESTING | BOTTOM))] {
                    let prefix = [b"refs/bisect/", &term[..]].concat();
                    let opts = RefsForEachRefOptions { prefix: Some(&prefix), ..RefsForEachRefOptions::default() };
                    self.handle_refs_ext(&refs, flags, &opts);
                }
                self.bisect = true;
            }
            b"--reflog" => self.add_reflogs_to_pending(*flags),
            b"--indexed-objects" => self.add_index_objects_to_pending(*flags),
            b"--alternate-refs" => self.add_alternate_refs_to_pending(*flags),
            b"--not" => *flags ^= UNINTERESTING | BOTTOM,
            b"--no-walk" => self.no_walk = true,
            b"--do-walk" => self.no_walk = false,
            b"--single-worktree" => self.single_worktree = true,
            b"--no-filter" => self.filter.set_no_filter(),
            _ => {
                if let Some((pattern, used)) = parse_long_opt("glob", args) {
                    let opts = RefsForEachRefOptions { pattern: Some(pattern), ..RefsForEachRefOptions::default() };
                    self.handle_refs_ext(&get_main_ref_store(the_repository()), *flags, &opts);
                    self.ref_excludes.clear();
                    return used as i32;
                }
                if let Some((pattern, used)) = parse_long_opt("exclude", args) {
                    self.ref_excludes.add(pattern);
                    return used as i32;
                }
                if let Some((section, used)) = parse_long_opt("exclude-hidden", args) {
                    self.ref_excludes.exclude_hidden_refs(section);
                    return used as i32;
                }
                if let Some(value) = arg.strip_prefix(b"--no-walk=") {
                    // Detached form ("--no-walk X" as opposed to "--no-walk=X")
                    // not allowed, since the argument is optional.
                    self.no_walk = true;
                    self.unsorted_input = match value {
                        b"sorted" => false,
                        b"unsorted" => true,
                        _ => return error!("invalid argument to --no-walk"),
                    };
                } else if let Some(value) = arg.strip_prefix(b"--filter=") {
                    self.filter.parse(value);
                } else {
                    return 0;
                }
            }
        }
        1
    }

    fn read_revisions_from_stdin(&mut self, prune: &mut Vec<Vec<u8>>) {
        let mut seen_dashdash = false;
        let mut seen_end_of_options = false;
        let mut flags = 0;

        let warn_on_ambiguity = &the_repository().cfg().warn_on_object_refname_ambiguity;
        let save_warning = warn_on_ambiguity.replace(false);

        let mut line = Vec::new();
        while getline(&mut line, &mut stdin()) {
            if line.is_empty() {
                break;
            }

            let line = c_str(&line);
            if line == b"--" {
                seen_dashdash = true;
                break;
            }

            if !seen_end_of_options && line.starts_with(b"-") {
                if line == b"--end-of-options" {
                    seen_end_of_options = true;
                    continue;
                }

                if self.handle_revision_pseudo_opt(&[line.to_vec()], &mut flags) > 0 {
                    continue;
                }

                die!("invalid option '{}' in --stdin mode", b(line));
            }

            if !self.handle_revision_arg(line, flags, REVARG_CANNOT_BE_FILENAME) {
                die!(raw "bad revision '{}'", b(line));
            }
        }
        if seen_dashdash {
            // `read_pathspec_from_stdin()`
            while getline(&mut line, &mut stdin()) {
                prune.push(c_str(&line).to_vec());
            }
        }

        warn_on_ambiguity.set(save_warning);
    }

    /// The last part of `setup_revisions()`, which looks at the options together.
    fn finish_setup(&mut self) {
        if self.line_level_traverse {
            if self.want_ancestry() {
                self.limited = true;
            }
            self.topo_order = true;
            if self.diffopt.output_format == 0 {
                self.diffopt.output_format = DIFF_FORMAT_PATCH;
            }
        }

        // Did the user ask for any diff output? Run the diff!
        if self.diffopt.output_format & !DIFF_FORMAT_NO_OUTPUT != 0 {
            self.diff = true;
        }

        // Pickaxe, diff-filter and rename following need diffs
        if self.diffopt.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK != 0
            || self.diffopt.filter != 0
            || self.diffopt.filter_not != 0
            || self.diffopt.flags.follow_renames
        {
            self.diff = true;
        }

        if self.diffopt.objfind.is_some() {
            self.simplify_history = false;
        }

        if self.topo_order && !generation_numbers_enabled(the_repository()) {
            self.limited = true;
        }

        if !self.prune_data.items.is_empty() {
            self.pruning.pathspec = self.prune_data.clone();
            // Can't prune commits with rename following: the paths change..
            if !self.diffopt.flags.follow_renames {
                self.prune = true;
            }
            if !self.full_diff {
                self.diffopt.pathspec = self.prune_data.clone();
            }
        }

        diff_merges_setup_revs(self);

        self.diffopt.abbrev = self.abbrev;

        diff_setup_done(&mut self.diffopt);

        if !is_encoding_utf8(Some(&get_log_output_encoding())) {
            self.grep_filter.ignore_locale = true;
        }
        compile_grep_patterns(&mut self.grep_filter);

        if self.reflog_info.is_some() && self.limited {
            die!("cannot combine --walk-reflogs with history-limiting options");
        }
        if self.rewrite_parents && self.children.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--parents", "--children");
        }
        if self.filter.choice != ListObjectsFilterChoice::Disabled && !self.blob_objects {
            die!("object filtering requires --objects");
        }

        // Limitations on the graph functionality
        die_for_incompatible_opts(&[
            (self.graph.is_some(), "--graph"),
            (self.reverse, "--reverse"),
            (self.reflog_info.is_some(), "--walk-reflogs"),
        ]);

        die_for_incompatible_opts(&[(self.boundary != 0, "--boundary"), (self.maximal_only, "--maximal-only")]);

        if self.no_walk && self.graph.is_some() {
            die!("options '{}' and '{}' cannot be used together", "--no-walk", "--graph");
        }

        for (given, option) in
            [(self.graph_max_lanes > 0, "--graph-lane-limit"), (self.graph_indent_set, "--[no-]graph-indent")]
        {
            if given && self.graph.is_none() {
                die!("the option '{}' requires '{}'", option, "--graph");
            }
        }

        if self.reflog_info.is_none() && self.grep_filter.use_reflog_filter {
            die!("the option '{}' requires '{}'", "--grep-reflog", "--walk-reflogs");
        }

        let line_log_formats = DIFF_FORMAT_PATCH
            | DIFF_FORMAT_NO_OUTPUT
            | DIFF_FORMAT_RAW
            | DIFF_FORMAT_NAME
            | DIFF_FORMAT_NAME_STATUS
            | DIFF_FORMAT_SUMMARY;
        if self.line_level_traverse && (self.full_diff || self.diffopt.output_format & !line_log_formats != 0) {
            die!("-L does not yet support the requested diff format");
        }

        if self.expand_tabs_in_log < 0 {
            self.expand_tabs_in_log = self.expand_tabs_in_log_default;
        }

        if !self.show_notes_given && self.show_notes_by_default {
            self.notes_opt.enable_default(&mut self.show_notes);
            self.show_notes_given = true;
        }
    }
}

fn lookup_other_head() -> (&'static [u8], ObjectId) {
    let refs = get_main_ref_store(the_repository());
    for other_head in [&b"MERGE_HEAD"[..], b"CHERRY_PICK_HEAD", b"REVERT_HEAD", b"REBASE_HEAD"] {
        if let Ok(resolved) = refs.resolve_ref_unsafe(other_head, RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE) {
            if resolved.oid.is_null() {
                die!("{} exists but is a symbolic ref", b(other_head));
            }
            return (other_head, resolved.oid);
        }
    }
    die!("--merge requires an ongoing merge, cherry-pick, revert or rebase");
}

fn diagnose_missing_default(def: &[u8]) -> ! {
    let resolved = get_main_ref_store(the_repository())
        .resolve_ref_unsafe(def, 0)
        .ok()
        .filter(|resolved| resolved.flags & (REF_ISSYMREF | REF_ISBROKEN) == REF_ISSYMREF);
    let Some(resolved) = resolved else { die!("your current branch appears to be broken") };
    let refname = resolved.name.strip_prefix(b"refs/heads/").unwrap_or(&resolved.name);
    die!("your current branch '{}' does not have any commits yet", b(refname));
}

/// `setup_revisions()`: Parse revision information, filling in the "rev_info"
/// structure, and removing the used arguments from the argument list.
///
/// Returns the arguments left that weren't recognized, after the name of the
/// command, `args[0]`, which is kept.
pub fn setup_revisions(mut args: Vec<Vec<u8>>, revs: &mut RevInfo, opt: Option<&SetupRevisionOpt>) -> Vec<Vec<u8>> {
    let mut prune_data: Vec<Vec<u8>> = Vec::new();
    let mut seen_end_of_options = false;

    // First, search for "--"
    let mut seen_dashdash = opt.is_some_and(|opt| opt.assume_dashdash);
    if !seen_dashdash && let Some(i) = args.iter().skip(1).position(|arg| arg == b"--") {
        prune_data = args.split_off(i + 2);
        args.pop();
        seen_dashdash = true;
    }

    // Second, deal with arguments and options
    let mut flags = 0;
    let mut revarg_opt = opt.map_or(0, |opt| opt.revarg_opt);
    if seen_dashdash {
        revarg_opt |= REVARG_CANNOT_BE_FILENAME;
    }
    let mut left: Vec<Vec<u8>> = args.first().cloned().into_iter().collect();
    let mut i = 1;
    while i < args.len() {
        if !seen_end_of_options && args[i].starts_with(b"-") {
            let used = revs.handle_revision_pseudo_opt(&args[i..], &mut flags);
            if let Ok(used @ 1..) = usize::try_from(used) {
                i += used;
                continue;
            }

            if args[i] == b"--stdin" {
                if revs.disable_stdin {
                    left.push(args[i].clone());
                } else {
                    if revs.read_from_stdin {
                        die!("--stdin given twice?");
                    }
                    revs.read_from_stdin = true;
                    revs.read_revisions_from_stdin(&mut prune_data);
                }
                i += 1;
                continue;
            }

            if args[i] == b"--end-of-options" {
                seen_end_of_options = true;
                i += 1;
                continue;
            }

            let used = revs.handle_revision_opt(&mut args, i, &mut left, opt);
            match usize::try_from(used) {
                Ok(used) => i += used.max(1),
                Err(_) => std::process::exit(128),
            }
            continue;
        }

        if !revs.handle_revision_arg(&args[i], flags, revarg_opt) {
            if seen_dashdash || args[i].starts_with(b"^") {
                die!(raw "bad revision '{}'", b(&args[i]));
            }

            // If we didn't have a "--":
            // (1) all filenames must exist;
            // (2) all rev-args must not be interpretable
            //     as a valid filename.
            // but the latter we have checked in the main loop.
            for (j, arg) in args[i..].iter().enumerate() {
                verify_filename(the_repository(), revs.prefix.as_deref(), arg, j == 0);
            }

            prune_data.extend_from_slice(&args[i..]);
            break;
        }
        i += 1;
    }
    revs.revision_opts_finish();

    if !prune_data.is_empty() {
        // If we need to introduce the magic "a lone ':' means no
        // pathspec whatsoever", here is the place to do so.
        revs.prune_data = parse_pathspec(0, 0, revs.prefix.as_deref(), &prune_data);
    }

    if revs.def.is_none() {
        revs.def = opt.and_then(|opt| opt.def.clone());
    }
    if let Some(tweak) = opt.and_then(|opt| opt.tweak) {
        tweak(revs);
    }
    if revs.show_merge {
        revs.prepare_show_merge();
    }
    if let Some(def) = &revs.def
        && revs.pending.is_empty()
        && !revs.rev_input_given
    {
        let def = def.clone();
        let Ok((oid, oc)) = get_oid_with_context(revs.repo, &def, 0) else { diagnose_missing_default(&def) };
        let object = revs.get_reference(&def, &oid, 0);
        revs.add_pending_object_with_path(object, &def, oc.mode, None);
    }

    revs.finish_setup();
    left
}
