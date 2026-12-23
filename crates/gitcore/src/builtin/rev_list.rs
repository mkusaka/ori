//! `git rev-list`. Ported from builtin/rev-list.c.

use crate::alloc::{CommitRef, ObjectRef};
use crate::bisect::{FIND_BISECTION_ALL, FIND_BISECTION_FIRST_PARENT_ONLY, estimate_bisect_steps, find_bisection};
use crate::commit::{
    CommitList, SAVE_COMMIT_BUFFER, detach_commit_buffer, list_count, list_free, list_from, list_insert, list_iter,
};
use crate::commit_reach::reduce_heads;
use crate::config::repo_config;
use crate::environment::{DEFAULT_ABBREV, get_log_output_encoding, git_default_config};
use crate::hash::ObjectId;
use crate::list_objects::{ShowObjects, mark_edges_uninteresting, traverse_commit_list, traverse_commit_list_filtered};
use crate::list_objects_filter_options::ListObjectsFilterChoice;
use crate::object::ObjectType;
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::{ObjectInfo, WANT_DISK_SIZE};
use crate::oidset::{OidMap, OidSet};
use crate::pack_bitmap::{prepare_bitmap_walk, test_bitmap_walk};
use crate::packfile::is_promisor_object;
use crate::parse::git_parse_ulong;
use crate::parse_options::die_for_incompatible_opts;
use crate::pretty::{CmitFmt, PrettyPrintContext, pretty_print_commit};
use crate::progress::{Progress, start_delayed_progress};
use crate::quote::{QUOTE_PATH_QUOTE_SP, quote_path};
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::revision::{
    BOUNDARY, NO_AGE, NOT_USER_GIVEN, PATCHSAME, RevInfo, SYMMETRIC_LEFT, SetupRevisionOpt, UNINTERESTING,
    get_revision_mark, setup_revisions,
};
use crate::stdio;
use crate::strbuf::add_humanised_bytes;
use crate::tree_verify::verify_commits_incremental;
use crate::usage::{b, show_usage_if_asked};
use crate::write_or_die::maybe_flush_stdout_or_die;
use std::cell::Cell;
use std::sync::atomic::Ordering;

const INCREMENTAL_MAX_COMMITS: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectivityCheckMode {
    Full,
    Incremental,
    /// Incremental up to this number of commits.
    Auto(u64),
}

fn parse_connectivity_check(arg: &[u8], max_commits: &mut u64) -> ConnectivityCheckMode {
    match arg {
        b"full" => ConnectivityCheckMode::Full,
        b"incremental" => ConnectivityCheckMode::Incremental,
        b"auto" => ConnectivityCheckMode::Auto(*max_commits),
        _ => match arg.strip_prefix(b"auto=").and_then(git_parse_ulong) {
            Some(cutoff) => {
                *max_commits = cutoff;
                ConnectivityCheckMode::Auto(cutoff)
            }
            None => die!("unknown --connectivity-check mode '{}'", b(arg)),
        },
    }
}

const USAGE: &str = "git rev-list [<options>] <commit>... [--] [<path>...]

  limiting output:
    --max-count=<n>
    --max-age=<epoch>
    --min-age=<epoch>
    --sparse
    --no-merges
    --min-parents=<n>
    --no-min-parents
    --max-parents=<n>
    --no-max-parents
    --remove-empty
    --all
    --branches
    --tags
    --remotes
    --stdin
    --exclude-hidden=[fetch|receive|uploadpack]
    --quiet
  ordering output:
    --topo-order
    --date-order
    --reverse
  formatting output:
    --parents
    --children
    --objects | --objects-edge
    --disk-usage[=human]
    --unpacked
    --header | --pretty
    --[no-]object-names
    --abbrev=<n> | --no-abbrev
    --abbrev-commit
    --left-right
    --count
    -z
  special purpose:
    --bisect
    --bisect-vars
    --bisect-all";

/// `struct missing_objects_map_entry`
struct MissingObject {
    path: Vec<u8>,
    ty: ObjectType,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingAction {
    /// fail if any missing objects are encountered
    Error,
    /// silently allow ALL missing objects
    AllowAny,
    /// print ALL missing objects in special section
    Print,
    /// same as Print but also prints missing object info
    PrintInfo,
    /// silently allow all missing PROMISOR objects
    AllowPromisor,
}

impl MissingAction {
    fn should_collect_missing(self) -> bool {
        matches!(self, MissingAction::Print | MissingAction::PrintInfo)
    }
}

/// `struct rev_list_info`, with what upstream keeps in global variables
struct RevListInfo {
    /// `REV_LIST_QUIET`
    quiet: bool,
    show_timestamp: bool,
    hdr_termination: u8,
    header_prefix: Option<&'static str>,

    progress: Option<Progress>,
    progress_counter: u64,

    missing_objects: OidMap<MissingObject>,
    missing_action: MissingAction,
    missing_only: bool,

    /// display only the oid of each object encountered
    show_object_names: bool,
    line_term: u8,
    info_term: u8,

    show_disk_usage: bool,
    total_disk_usage: i64,
    human_readable: bool,
}

fn put(buf: impl AsRef<[u8]>) {
    stdio::stdout().write(buf.as_ref());
}

fn get_object_disk_usage(obj: ObjectRef) -> i64 {
    let mut oi = ObjectInfo::new(WANT_DISK_SIZE);
    if the_repository().objects().read_object_info(&obj.oid, Some(&mut oi), 0).is_err() {
        die!("unable to get disk usage of {}", obj.oid);
    }
    oi.disk_size
}

fn finish_commit(commit: CommitRef) {
    let parents = commit.parents();
    commit.set_parents(None);
    list_free(parents);
    detach_commit_buffer(commit);
}

impl RevListInfo {
    fn count_progress(&mut self) {
        self.progress_counter += 1;
        if let Some(progress) = &mut self.progress {
            progress.display(self.progress_counter);
        }
    }

    fn add_missing_object_entry(&mut self, oid: &ObjectId, path: &[u8], ty: ObjectType) {
        self.missing_objects.entry(*oid).or_insert_with(|| MissingObject { path: path.to_vec(), ty });
    }

    fn print_missing_object(&self, oid: &ObjectId, entry: &MissingObject) {
        let info_term = char::from(self.info_term);
        // --missing-only filters present objects out of the walk output.
        // It still uses the selected --missing= format for missing ones,
        // except the human "?" prefix is omitted (script-friendly OIDs).
        let mut sb = match (self.line_term, self.missing_only) {
            (0, _) => xstrfmt!("{}{}missing=yes", oid, info_term),
            (_, true) => xstrfmt!("{}", oid),
            (_, false) => xstrfmt!("?{}", oid),
        };
        if self.missing_action == MissingAction::PrintInfo {
            if !entry.path.is_empty() {
                addf!(sb, "{}path=", info_term);
                if self.line_term != 0 {
                    sb.extend_from_slice(&quote_path(&entry.path, None, QUOTE_PATH_QUOTE_SP));
                } else {
                    sb.extend_from_slice(&entry.path);
                }
            }
            if entry.ty != ObjectType::None {
                addf!(sb, "{}type={}", info_term, entry.ty.name());
            }
        }
        sb.push(self.line_term);
        put(sb);
    }

    /// Whether or not we try to dynamically fetch missing objects
    /// from the server, we currently DO NOT have the object.  We
    /// can either print, allow (ignore), or conditionally allow
    /// (ignore) them.
    fn finish_missing_object(&mut self, obj: ObjectRef, name: &[u8]) {
        match self.missing_action {
            MissingAction::Error => die!("missing {} object '{}'", obj.type_().name(), obj.oid),
            MissingAction::AllowAny => {}
            MissingAction::Print | MissingAction::PrintInfo => {
                self.add_missing_object_entry(&obj.oid, name, obj.type_());
            }
            MissingAction::AllowPromisor => {
                if !is_promisor_object(the_repository(), &obj.oid) {
                    die!("unexpected missing {} object '{}'", obj.type_().name(), obj.oid);
                }
            }
        }
    }

    fn show_commit_message(&self, revs: &RevInfo, commit: CommitRef) {
        let mut ctx = PrettyPrintContext {
            abbrev: revs.abbrev,
            date_mode: revs.date_mode.clone(),
            date_mode_explicit: revs.date_mode_explicit,
            fmt: revs.commit_format,
            output_encoding: Some(get_log_output_encoding()),
            color: revs.diffopt.use_color,
            rev: Some(revs),
            ..Default::default()
        };
        let mut buf = Vec::new();
        pretty_print_commit(&mut ctx, commit, &mut buf);
        if buf.is_empty() {
            // If the message buffer is empty, just show
            // the rest of the graph output for this
            // commit.
            if revs.graph.is_some() && revs.graph_show_remainder() {
                put("\n");
            }
            if revs.commit_format == CmitFmt::Oneline {
                put("\n");
            }
            return;
        }

        if revs.graph.is_none() {
            put(&buf);
        } else {
            if revs.commit_format != CmitFmt::Oneline {
                revs.graph_show_oneline();
            }
            revs.graph_show_commit_msg(&buf);
        }

        // Add a newline after the commit message.
        //
        // Usually, this newline produces a blank
        // padding line between entries, in which case
        // we need to add graph padding on this line.
        //
        // However, the commit message may not end in a
        // newline.  In this case the newline simply
        // ends the last line of the commit message,
        // and we don't need any graph output.  (This
        // always happens with CmitFmt::Oneline, and it
        // happens with CmitFmt::Userformat when the
        // format doesn't explicitly end in a newline.)
        if revs.graph.is_some() && buf.ends_with(b"\n") {
            revs.graph_show_padding();
        }
        put([self.hdr_termination]);
    }

    fn show_bisect_vars(&mut self, revs: &mut RevInfo, reaches: i32, all: i32, show_all: bool) -> i32 {
        let Some(best) = revs.commits.get() else { return 1 };
        // Upstream filters out skipped commits, but there are none unless
        // the references of a bisection have been read.
        let hex = best.item.get().object.oid.to_string();

        // The commits can reach "reaches" commits among
        // "all" commits.  If it is good, then there are
        // (all-reaches) commits left to be bisected.
        // On the other hand, if it is bad, then the set
        // to bisect is "reaches".
        // A bisect set of size N has (N-1) commits further
        // to test, as we already know one bad one.
        let cnt = reaches.max(all - reaches);

        if show_all {
            traverse_commit_list(revs, self);
            put("------\n");
        }

        printf!("bisect_rev='{}'\n", hex);
        printf!("bisect_nr={}\n", cnt - 1);
        printf!("bisect_good={}\n", all - reaches - 1);
        printf!("bisect_bad={}\n", reaches - 1);
        printf!("bisect_all={}\n", all);
        printf!("bisect_steps={}\n", estimate_bisect_steps(all));
        0
    }

    fn print_disk_usage(&self, size: i64) {
        let mut sb = Vec::new();
        if self.human_readable {
            add_humanised_bytes(&mut sb, size, false);
        } else {
            addf!(sb, "{}", size as u64);
        }
        stdio::puts(sb);
    }

    fn parse_missing_action_value(&mut self, repo: &Repository, value: &[u8]) {
        self.missing_action = match value {
            b"error" => {
                self.missing_action = MissingAction::Error;
                return;
            }
            b"allow-any" => MissingAction::AllowAny,
            b"print" => MissingAction::Print,
            b"print-info" => MissingAction::PrintInfo,
            b"allow-promisor" => MissingAction::AllowPromisor,
            _ => return,
        };
        repo.fetch_if_missing.set(false);
    }

    fn try_bitmap_disk_usage(&self, revs: &mut RevInfo, filter_provided_objects: bool) -> bool {
        if !self.show_disk_usage {
            return false;
        }
        let Some(bitmap_git) = prepare_bitmap_walk(revs, filter_provided_objects) else { return false };
        self.print_disk_usage(bitmap_git.get_disk_usage(revs));
        true
    }
}

impl ShowObjects for RevListInfo {
    fn show_commit(&mut self, revs: &mut RevInfo, commit: CommitRef) {
        let obj = commit.obj();
        self.count_progress();

        if revs.do_not_die_on_missing_objects && revs.missing_commits.contains(&obj.oid) {
            self.finish_missing_object(obj, b"");
            return;
        }
        if self.missing_only {
            finish_commit(commit);
            return;
        }
        if self.show_disk_usage {
            self.total_disk_usage += get_object_disk_usage(obj);
        }
        if self.quiet {
            finish_commit(commit);
            return;
        }

        if revs.graph.is_some() {
            revs.graph_show_commit();
        }

        if revs.count {
            if obj.has(PATCHSAME) {
                revs.count_same += 1;
            } else if obj.has(SYMMETRIC_LEFT) {
                revs.count_left += 1;
            } else {
                revs.count_right += 1;
            }
            finish_commit(commit);
            return;
        }

        if self.show_timestamp {
            printf!("{} ", commit.date());
        }
        if let Some(header_prefix) = self.header_prefix {
            put(header_prefix);
        }

        if revs.include_header {
            if revs.graph.is_none() && self.line_term != 0 {
                put(get_revision_mark(Some(revs), commit));
            }
            if revs.abbrev_commit && revs.abbrev != 0 {
                put(repo_find_unique_abbrev(the_repository(), &obj.oid, revs.abbrev));
            } else {
                printf!("{}", obj.oid);
            }
            if self.line_term == 0 && obj.has(BOUNDARY) {
                printf!("{}boundary=yes", char::from(self.info_term));
            }
        }
        if revs.print_parents {
            for parent in list_iter(commit.parents()) {
                printf!(" {}", parent.object.oid);
            }
        }
        if let Some(children) = &revs.children {
            for child in list_iter(children.get(&commit).copied().flatten()) {
                printf!(" {}", child.object.oid);
            }
        }
        revs.show_decorations_of(commit);
        if revs.commit_format == CmitFmt::Oneline {
            put(" ");
        } else if revs.include_header {
            put([self.line_term]);
        }

        if revs.verbose_header {
            self.show_commit_message(revs, commit);
        } else if revs.graph.is_some() && revs.graph_show_remainder() {
            put("\n");
        }
        maybe_flush_stdout_or_die("stdout");
        finish_commit(commit);
    }

    fn show_object(&mut self, revs: &mut RevInfo, obj: ObjectRef, name: &[u8]) {
        let r = the_repository();
        if r.objects().read_object_info(&obj.oid, None, 0).is_err() {
            self.finish_missing_object(obj, name);
            return;
        }
        if revs.verify_objects && !obj.parsed() && obj.type_() != ObjectType::Commit {
            r.parse_object(&obj.oid);
        }

        self.count_progress();
        if self.missing_only {
            return;
        }
        if self.show_disk_usage {
            self.total_disk_usage += get_object_disk_usage(obj);
        }
        if self.quiet {
            return;
        }

        if revs.count {
            // The object count is always accumulated in the .count_right
            // field for traversal that is not a left-right traversal,
            // and cmd_rev_list() made sure that a .count request that
            // wants to count non-commit objects, which is handled by
            // show_object(), does not ask for .left_right.
            revs.count_right += 1;
            return;
        }

        printf!("{}", obj.oid);
        if self.show_object_names {
            if self.line_term != 0 {
                put([self.info_term]);
                put(name.split(|&c| c == b'\n').next().unwrap_or_default());
            } else if !name.is_empty() {
                printf!("{}path={}", char::from(self.info_term), b(name));
            }
        }
        put([self.line_term]);
    }
}

fn try_bitmap_count(revs: &mut RevInfo, filter_provided_objects: bool) -> bool {
    // This function only handles counting, not general traversal.
    if !revs.count {
        return false;
    }
    // A bitmap result can't know left/right, etc, because we don't
    // actually traverse.
    if revs.left_right || revs.cherry_mark {
        return false;
    }
    // If we're counting reachable objects, we can't handle a max count of
    // commits to traverse, since we don't know which objects go with which
    // commit.
    if revs.max_count >= 0 && (revs.tag_objects || revs.tree_objects || revs.blob_objects) {
        return false;
    }

    // This must be saved before doing any walking, since the revision
    // machinery will count it down to zero while traversing.
    let max_count = u32::try_from(revs.max_count).unwrap_or(u32::MAX);

    let Some(bitmap_git) = prepare_bitmap_walk(revs, filter_provided_objects) else { return false };
    let [commits, trees, blobs, tags] = bitmap_git.count_bitmap_commit_list();
    let wanted = |count, wanted| if wanted { count } else { 0 };
    let total = commits.min(max_count)
        + wanted(trees, revs.tree_objects)
        + wanted(blobs, revs.blob_objects)
        + wanted(tags, revs.tag_objects);
    printf!("{}\n", total);
    true
}

fn try_bitmap_traversal(revs: &mut RevInfo, filter_provided_objects: bool) -> bool {
    // We can't use a bitmap result with a traversal limit, since the set
    // of commits we'd get would be essentially random.
    //
    // We can't know which commits were left/right in a single traversal,
    // and we don't yet know how to traverse them separately.
    if revs.max_count >= 0 || revs.left_right {
        return false;
    }
    let Some(bitmap_git) = prepare_bitmap_walk(revs, filter_provided_objects) else { return false };
    bitmap_git.traverse_bitmap_commit_list(revs, &mut |oid, _, _, _, _| {
        printf!("{}\n", oid);
        0
    });
    true
}

/// If `revs.maximal_only` is set and no other walk modifiers are provided,
/// run a faster computation to filter the independent commits and prepare
/// them for output. Set `revs.no_walk` to prevent later walking.
///
/// If this algorithm doesn't apply, then no changes are made to `revs`.
fn prepare_maximal_independent(revs: &mut RevInfo) {
    if !revs.maximal_only
        || list_iter(revs.commits.get()).any(|commit| commit.object.has(UNINTERESTING))
        || revs.limited
        || revs.topo_order
        || revs.first_parent_only
        || revs.reverse
        || revs.max_count >= 0
        || revs.skip_count >= 0
        || revs.min_age != NO_AGE
        || revs.max_age != NO_AGE
        || revs.min_parents > 0
        || revs.max_parents >= 0
        || !revs.prune_data.items.is_empty()
        || revs.count
        || revs.left_right
        || revs.boundary != 0
        || revs.tag_objects
        || revs.tree_objects
        || revs.blob_objects
        || revs.filter.choice != ListObjectsFilterChoice::Disabled
        || revs.reflog_info.is_some()
        || revs.diff
        || !revs.grep_filter.pattern_list.is_empty()
        || !revs.grep_filter.header_list.is_empty()
        || revs.verbose_header
        || revs.print_parents
        || revs.edge_hint
        || revs.unpacked
        || revs.no_kept_objects
        || revs.line_level_traverse
    {
        return;
    }

    let commits = revs.commits.take();
    let heads: Vec<CommitRef> = list_iter(commits).collect();
    list_free(commits);

    // Modify 'revs' to only output this commit list.
    revs.commits.set(list_from(reduce_heads(&heads)));
    revs.no_walk = true;
}

fn sorted<'a>(oids: impl Iterator<Item = &'a ObjectId>) -> Vec<&'a ObjectId> {
    let mut oids: Vec<_> = oids.collect();
    oids.sort();
    oids
}

/// Unlike upstream, which follows its hash tables, prints omitted and missing
/// objects in the order of their names.
pub fn cmd_rev_list(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let (mut bisect_list, mut bisect_show_vars, mut bisect_find_all) = (false, false, false);
    let (mut use_bitmap_index, mut filter_provided_objects, mut print_omitted) = (false, false, false);
    let mut connectivity_max_commits = INCREMENTAL_MAX_COMMITS;
    let mut connectivity_check = ConnectivityCheckMode::Full;
    let mut show_progress = None;

    show_usage_if_asked(&args, USAGE);

    repo_config(Some(repo), &mut git_default_config);
    let mut revs = RevInfo::new(repo, prefix);
    revs.abbrev = DEFAULT_ABBREV.get();
    revs.commit_format = CmitFmt::Unspecified;
    revs.include_header = true;

    let mut info = RevListInfo {
        quiet: false,
        show_timestamp: false,
        hdr_termination: 0,
        header_prefix: None,
        progress: None,
        progress_counter: 0,
        missing_objects: OidMap::default(),
        missing_action: MissingAction::Error,
        missing_only: false,
        show_object_names: true,
        line_term: b'\n',
        info_term: b' ',
        show_disk_usage: false,
        total_disk_usage: 0,
        human_readable: false,
    };

    // Scan the argument list before invoking setup_revisions(), so that we
    // know if fetch_if_missing needs to be set to 0.
    //
    // "--exclude-promisor-objects" acts as a pre-filter on missing objects
    // by not crossing the boundary from realized objects to promisor
    // objects.
    //
    // Let "--missing" to conditionally set fetch_if_missing.
    //
    // NEEDSWORK: The next loop is utterly broken.  It tries to
    // notice an option is used, but without understanding if each
    // option takes an argument, which fundamentally would not
    // work.  It would not know "--grep
    // --exclude-promisor-objects" is not triggering
    // "--exclude-promisor-objects" option, for example.
    for arg in &args[1..] {
        if arg == b"--exclude-promisor-objects" {
            repo.fetch_if_missing.set(false);
            revs.exclude_promisor_objects = true;
        } else if let Some(arg) = arg.strip_prefix(b"--connectivity-check=") {
            connectivity_check = parse_connectivity_check(arg, &mut connectivity_max_commits);
            // Check the original objects, like fsck and pack-objects do.
            disable_replace_refs();
        } else if let Some(arg) = arg.strip_prefix(b"--missing=") {
            info.parse_missing_action_value(repo, arg);
        } else if arg == b"--missing-only" {
            info.missing_only = true;
        } else if arg == b"-z" {
            info.line_term = 0;
            info.info_term = 0;
        }
    }

    if info.missing_only && !info.missing_action.should_collect_missing() {
        die!("--missing-only requires --missing=print or --missing=print-info");
    }
    let has_missing_action = info.missing_action != MissingAction::Error;
    die_for_incompatible_opts(&[
        (revs.exclude_promisor_objects, "--exclude_promisor_objects"),
        (has_missing_action, "--missing"),
    ]);
    if has_missing_action {
        revs.do_not_die_on_missing_objects = true;
    }

    let s_r_opt = SetupRevisionOpt { allow_exclude_promisor_objects: true, ..Default::default() };
    let args = setup_revisions(args, &mut revs, Some(&s_r_opt));

    bisect_list |= revs.bisect;
    info.quiet |= revs.diffopt.flags.quick;
    for arg in &args[1..] {
        match arg.as_slice() {
            b"--header" => revs.verbose_header = true,
            b"--timestamp" => info.show_timestamp = true,
            b"--bisect" => bisect_list = true,
            b"--bisect-all" => {
                bisect_list = true;
                bisect_find_all = true;
                revs.show_decorations = true;
            }
            b"--bisect-vars" => {
                bisect_list = true;
                bisect_show_vars = true;
            }
            b"--use-bitmap-index" => use_bitmap_index = true,
            b"--test-bitmap" => {
                test_bitmap_walk(&mut revs);
                return 0;
            }
            b"--filter-provided-objects" => filter_provided_objects = true,
            b"--filter-print-omitted" => print_omitted = true,
            b"--no-object-names" => info.show_object_names = false,
            b"--object-names" => info.show_object_names = true,
            b"--commit-header" => revs.include_header = true,
            b"--no-commit-header" => revs.include_header = false,
            // already handled above
            b"--exclude-promisor-objects" | b"--missing-only" => {}
            arg if arg.starts_with(b"--connectivity-check=") || arg.starts_with(b"--missing=") => {}
            arg => {
                if let Some(title) = arg.strip_prefix(b"--progress=") {
                    show_progress = Some(title);
                } else if let Some(format) = arg.strip_prefix(b"--disk-usage") {
                    match format {
                        b"" => {}
                        b"=human" => info.human_readable = true,
                        [b'=', format @ ..] => die!(
                            "invalid value for '{}': '{}', the only allowed format is '{}'",
                            "--disk-usage=<format>",
                            b(format),
                            "human"
                        ),
                        _ => usagef!("{}", USAGE),
                    }
                    info.show_disk_usage = true;
                    info.quiet = true;
                } else {
                    usagef!("{}", USAGE);
                }
            }
        }
    }

    // Reject options currently incompatible with -z. For some options, this
    // is not an inherent limitation and support may be implemented in the
    // future.
    if info.line_term == 0
        && (revs.graph.is_some()
            || revs.verbose_header
            || info.show_disk_usage
            || info.show_timestamp
            || bisect_list
            || use_bitmap_index
            || revs.edge_hint
            || revs.left_right
            || revs.cherry_mark)
    {
        die!("-z option used with unsupported option");
    }

    if revs.commit_format != CmitFmt::Userformat {
        revs.include_header = true;
    }
    if revs.commit_format != CmitFmt::Unspecified {
        // The command line has a --pretty
        info.hdr_termination = b'\n';
        let bare = revs.commit_format == CmitFmt::Oneline || !revs.include_header;
        info.header_prefix = Some(if bare { "" } else { "commit " });
    } else if revs.verbose_header {
        // Only --header was specified
        revs.commit_format = CmitFmt::Raw;
    }

    let objects = revs.tag_objects || revs.tree_objects || revs.blob_objects;
    if revs.commits.get().is_none()
        && revs.reflog_info.as_ref().is_none_or(|info| info.is_empty())
        && !objects
        && revs.pending.is_empty()
        && !revs.rev_input_given
        && !revs.read_from_stdin
        || revs.diff
    {
        usagef!("{}", USAGE);
    }

    if revs.show_notes {
        die!("rev-list does not support display of notes");
    }
    if revs.count && objects && (revs.left_right || revs.cherry_mark) {
        die!("marked counting and '{}' cannot be used together", "--objects");
    }
    die_for_incompatible_opts(&[(info.missing_only, "--missing-only"), (revs.count, "--count")]);
    die_for_incompatible_opts(&[(info.missing_only, "--missing-only"), (info.show_disk_usage, "--disk-usage")]);

    let grep = !revs.grep_filter.pattern_list.is_empty() || !revs.grep_filter.header_list.is_empty();
    SAVE_COMMIT_BUFFER.store(revs.verbose_header || grep, Ordering::Relaxed);
    if bisect_list {
        revs.limited = true;
    }

    info.progress = show_progress.map(|title| start_delayed_progress(repo, &b(title).to_string(), 0));

    if use_bitmap_index
        && (try_bitmap_count(&mut revs, filter_provided_objects)
            || info.try_bitmap_disk_usage(&mut revs, filter_provided_objects)
            || try_bitmap_traversal(&mut revs, filter_provided_objects))
    {
        return 0;
    }

    if !revs.prepare_walk() {
        die!(raw "revision walk setup failed");
    }

    prepare_maximal_independent(&mut revs);

    // Without a boundary of negative revisions, as in a clone or a
    // push into an empty repository, every incoming commit is new.
    // The incremental check would still work, but it would verify
    // the whole object graph like the full check, with extra
    // per-commit overhead on top, so use the full check.
    //
    // Otherwise the walk is limited, and revs.commits already holds
    // all incoming commits, so counting them for "auto" is cheap.
    let incremental = revs.limited
        && match connectivity_check {
            ConnectivityCheckMode::Full => false,
            ConnectivityCheckMode::Incremental => true,
            ConnectivityCheckMode::Auto(max_commits) => list_count(revs.commits.get()) as u64 <= max_commits,
        };
    if incremental {
        let new_commits: Cell<CommitList> = Cell::new(None);
        while let Some(commit) = revs.get_revision() {
            list_insert(commit, &new_commits);
        }
        if verify_commits_incremental(repo, &new_commits, revs.exclude_promisor_objects) != 0 {
            die!("connectivity check failed");
        }
        list_free(new_commits.take());
    }

    if revs.tree_objects {
        mark_edges_uninteresting(&revs, &mut |commit| printf!("-{}\n", commit.object.oid), false);
    }

    if bisect_list {
        let all = if bisect_find_all { FIND_BISECTION_ALL } else { 0 };
        let first_parent = if revs.first_parent_only { FIND_BISECTION_FIRST_PARENT_ONLY } else { 0 };
        let (reaches, all) = find_bisection(&revs.commits, all | first_parent);
        if bisect_show_vars {
            return info.show_bisect_vars(&mut revs, reaches, all, bisect_find_all);
        }
    }

    if filter_provided_objects {
        revs.pending.iter().for_each(|pending| pending.item.set_flags(NOT_USER_GIVEN));
        list_iter(revs.commits.get()).for_each(|commit| commit.object.set_flags(NOT_USER_GIVEN));
    }

    let mut omitted_objects = OidSet::default();
    let collect_missing = info.missing_action.should_collect_missing();
    if collect_missing {
        // Add missing tips
        for oid in std::mem::take(&mut revs.missing_commits) {
            info.add_missing_object_entry(&oid, b"", ObjectType::None);
        }
    }

    traverse_commit_list_filtered(&mut revs, &mut info, print_omitted.then_some(&mut omitted_objects));

    for oid in sorted(omitted_objects.iter()) {
        printf!("~{}\n", oid);
    }
    if collect_missing {
        for oid in sorted(info.missing_objects.keys()) {
            info.print_missing_object(oid, &info.missing_objects[oid]);
        }
    }

    if let Some(progress) = info.progress.take() {
        progress.stop();
    }

    if revs.count {
        if revs.left_right && revs.cherry_mark {
            printf!("{}\t{}\t{}\n", revs.count_left, revs.count_right, revs.count_same);
        } else if revs.left_right {
            printf!("{}\t{}\n", revs.count_left, revs.count_right);
        } else if revs.cherry_mark {
            printf!("{}\t{}\n", revs.count_left + revs.count_right, revs.count_same);
        } else {
            printf!("{}\n", revs.count_left + revs.count_right);
        }
    }

    if info.show_disk_usage {
        info.print_disk_usage(info.total_disk_usage);
    }
    0
}
