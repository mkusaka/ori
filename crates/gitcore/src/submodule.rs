//! Work on submodules, mostly by running git in them. Ported from submodule.c.

use crate::abspath::{absolute_path, is_dir_sep, is_directory, realpath, realpath_gently};
use crate::advise;
use crate::alloc::CommitRef;
use crate::combine_diff::diff_tree_combined_merge;
use crate::commit::{clear_commit_marks, lookup_commit_reference};
use crate::commit_reach::repo_get_merge_bases;
use crate::config::{git_config_bool, repo_config, repo_config_rename_section_in_file, repo_config_set_in_file_gently};
use crate::diff::*;
use crate::diffcore::{DIRTY_SUBMODULE_MODIFIED, DIRTY_SUBMODULE_UNTRACKED, DiffQueue};
use crate::dir::{connect_work_tree_and_git_dir, is_empty_dir, match_pathspec, read_dir, relocate_gitdir};
use crate::environment::{DEFAULT_ABBREV, get_log_output_encoding};
use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFGITLINK, S_IFMT};
use crate::object_name::{repo_find_unique_abbrev, repo_get_oid};
use crate::oid_array::OidArray;
use crate::parse_options::{Opt, PARSE_OPT_OPTARG, opt_callback};
use crate::path::{file_exists, relative_path, repo_git_path, safe_create_leading_directories};
use crate::pathspec::{Pathspec, parse_pathspec};
use crate::pretty::{PrettyPrintContext, repo_format_commit_message};
use crate::read_cache::{CacheEntry, IndexState};
use crate::refs::{get_main_ref_store, repo_get_submodule_ref_store};
use crate::refspec::Refspec;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SYMMETRIC_LEFT, SetupRevisionOpt, UNINTERESTING, reset_revision_walk, setup_revisions};
use crate::run_command::*;
use crate::setup::{GitfileError, is_git_directory, read_gitfile, read_gitfile_error_die, resolve_gitdir_gently};
use crate::statinfo::DATA_CHANGED;
use crate::stdio::{Stream, exit};
use crate::strbuf;
use crate::string_list::StringList;
use crate::submodule_config::*;
use crate::usage::b;
use crate::worktree::submodule_uses_worktrees;
use crate::wrapper::{close, lstat, rmdir_or_warn, s_islnk, unlink_or_warn};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
pub enum SubmoduleRecurseMode {
    Only = -5,
    Check = -4,
    Error = -3,
    None = -2,
    OnDemand = -1,
    Off = 0,
    #[default]
    Default = 1,
    On = 2,
}

/// `struct submodule_update_strategy`
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SubmoduleUpdateStrategy {
    Unspecified,
    Checkout,
    Rebase,
    Merge,
    None,
    Command(Vec<u8>),
}

pub const SUBMODULE_REMOVAL_DIE_ON_ERROR: u32 = 1 << 0;
pub const SUBMODULE_REMOVAL_IGNORE_UNTRACKED: u32 = 1 << 1;
pub const SUBMODULE_REMOVAL_IGNORE_IGNORED_UNTRACKED: u32 = 1 << 2;

pub const SUBMODULE_MOVE_HEAD_DRY_RUN: u32 = 1 << 0;
pub const SUBMODULE_MOVE_HEAD_FORCE: u32 = 1 << 1;

thread_local! {
    static CONFIG_UPDATE_RECURSE_SUBMODULES: Cell<SubmoduleRecurseMode> =
        const { Cell::new(SubmoduleRecurseMode::Off) };
    static REF_TIPS_BEFORE_FETCH: RefCell<Option<OidArray>> = const { RefCell::new(None) };
    static REF_TIPS_AFTER_FETCH: RefCell<OidArray> = RefCell::default();
}

/// Check if the .gitmodules file is unmerged. Parsing of the .gitmodules file
/// will be disabled because we can't guess what might be configured in
/// .gitmodules unless the user resolves the conflict.
pub fn is_gitmodules_unmerged(istate: &IndexState) -> bool {
    match istate.name_pos(GITMODULES_FILE) {
        Ok(_) => false,
        // .gitmodules not found or isn't merged
        Err(pos) => istate.get(pos).is_some_and(|ce| ce.name() == GITMODULES_FILE),
    }
}

/// Check if the .gitmodules file is safe to write.
///
/// Writing to the .gitmodules file requires that the file exists in the
/// working tree or, if it doesn't, that a brand new .gitmodules file is going
/// to be created (i.e. it's neither in the index nor in the current branch).
///
/// It is not safe to write to .gitmodules if it's not in the working tree but
/// it is in the index or in the current branch, because writing new values
/// (and staging them) would blindly overwrite ALL the old content.
pub fn is_writing_gitmodules_ok() -> bool {
    let missing = |name| repo_get_oid(the_repository(), name).is_none();
    file_exists(GITMODULES_FILE) || (missing(GITMODULES_INDEX) && missing(GITMODULES_HEAD))
}

/// Check if the .gitmodules file has unstaged modifications.  This must be
/// checked before allowing modifications to the .gitmodules file with the
/// intention to stage them later, because when continuing we would stage the
/// modifications the user didn't stage herself too. That might change in a
/// future version when we learn to stage the changes we do ourselves without
/// staging any previous modifications.
pub fn is_staging_gitmodules_ok(istate: &IndexState) -> bool {
    let Ok(pos) = istate.name_pos(GITMODULES_FILE) else { return true };
    lstat(GITMODULES_FILE).is_none_or(|st| istate.ie_modified(&istate.ce(pos), &st, 0) & DATA_CHANGED == 0)
}

/// The submodule at the path, for a change of its section in .gitmodules.
fn submodule_to_change(path: &[u8]) -> Option<Rc<Submodule>> {
    let r = the_repository();
    // Do nothing without .gitmodules
    if !file_exists(GITMODULES_FILE) {
        return None;
    }
    if is_gitmodules_unmerged(&r.index()) {
        die!("Cannot change unmerged .gitmodules, resolve merge conflicts first");
    }
    let submodule = submodule_from_path(r, None, path);
    if submodule.is_none() {
        warning!("Could not find section in .gitmodules where path={}", b(path));
    }
    submodule
}

/// Try to update the "path" entry in the `submodule.<name>` section of the
/// .gitmodules file. Return 0 only if a .gitmodules file was found, a section
/// with the correct path=<oldpath> setting was found and we could update it.
pub fn update_path_in_gitmodules(oldpath: &[u8], newpath: &[u8]) -> i32 {
    let Some(submodule) = submodule_to_change(oldpath) else { return -1 };
    let entry = xstrfmt!("submodule.{}.path", b(&submodule.name));
    config_set_in_gitmodules_file_gently(the_repository(), &entry, Some(newpath))
}

/// Try to remove the `submodule.<name>` section from .gitmodules where the given
/// path is configured. Return 0 only if a .gitmodules file was found, a section
/// with the correct path=<path> setting was found and we could remove it.
pub fn remove_path_from_gitmodules(path: &[u8]) -> i32 {
    let Some(submodule) = submodule_to_change(path) else { return -1 };
    let sect = xstrfmt!("submodule.{}", b(&submodule.name));
    if repo_config_rename_section_in_file(the_repository(), Some(GITMODULES_FILE), &sect, None) < 0 {
        // Maybe the user already did that, don't error out here
        warning!("Could not remove .gitmodules entry for {}", b(path));
        return -1;
    }
    0
}

pub fn stage_updated_gitmodules(istate: &IndexState) {
    if !istate.add_file_to_index(GITMODULES_FILE, 0) {
        die!("staging updated .gitmodules failed");
    }
}

pub fn set_diffopt_flags_from_submodule_config(flags: &mut DiffFlags, path: &[u8]) {
    let r = the_repository();
    let Some(submodule) = submodule_from_path(r, None, path) else { return };
    match submodule_config_string(r, &submodule.name, "ignore").or_else(|| submodule.ignore.clone()) {
        Some(ignore) => handle_ignore_submodules_arg(flags, &ignore),
        None if is_gitmodules_unmerged(&r.index()) => flags.ignore_submodules = true,
        None => {}
    }
}

/// Cheap function that only determines if we're interested in submodules at all
pub fn git_default_submodule_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"submodule.recurse" {
        let recurse = git_config_bool(var, value);
        let mode = if recurse { SubmoduleRecurseMode::On } else { SubmoduleRecurseMode::Off };
        CONFIG_UPDATE_RECURSE_SUBMODULES.set(mode);
    }
    0
}

/// `--recurse-submodules` with `option_parse_recurse_submodules_worktree_updater()`
/// as callback.
pub fn opt_recurse_submodules_worktree_updater<'a>(argh: &'a str, help: &'a str) -> Opt<'a> {
    let name = "recurse-submodules";
    opt_callback(0, name, argh, help, move |_, arg, unset| {
        CONFIG_UPDATE_RECURSE_SUBMODULES.set(match arg {
            _ if unset => SubmoduleRecurseMode::Off,
            Some(_) => parse_update_recurse_submodules_arg(name.as_bytes(), arg),
            None => SubmoduleRecurseMode::On,
        });
        0
    })
    .flags(PARSE_OPT_OPTARG)
}

/// Determine if a submodule has been initialized at a given 'path'
///
/// NEEDSWORK: Emit a warning if submodule.active exists, but is valueless,
/// ie, the config looks like: "[submodule] active\n".
/// Since that is an invalid pathspec, we should inform the user.
pub fn is_tree_submodule_active(repo: &'static Repository, treeish_name: Option<&ObjectId>, path: &[u8]) -> bool {
    // early return if there isn't a path->module mapping
    let Some(module) = submodule_from_path(repo, treeish_name, path) else { return false };

    // submodule.<name>.active is set
    let key = xstrfmt!("submodule.{}.active", b(&module.name));
    if let Some(active) = repo.config().get_last(&key) {
        return git_config_bool(&key, active.value.as_deref());
    }

    // submodule.active is set
    if let Ok(Some(args)) = repo.config_get_string_multi("submodule.active") {
        let ps = parse_pathspec(0, 0, None, &args);
        return match_pathspec(Some(&repo.index()), &ps, path, 0, None, true) != 0;
    }

    // fallback to checking if the URL is set
    submodule_config_string(repo, &module.name, "url").is_some()
}

pub fn is_submodule_active(repo: &'static Repository, path: &[u8]) -> bool {
    is_tree_submodule_active(repo, None, path)
}

/// Determine if a submodule has been populated at a given 'path' by checking if
/// the <path>/.git resolves to a valid git repository.
pub fn is_submodule_populated_gently(path: &[u8]) -> Result<(), GitfileError> {
    resolve_gitdir_gently(&[path, b"/.git"].concat()).map(drop)
}

/// Like [`is_submodule_populated_gently`], but dies on error.
pub fn is_submodule_populated(path: &[u8]) -> bool {
    is_submodule_populated_gently(path)
        .inspect_err(|&err| read_gitfile_error_die(err, &[path, b"/.git"].concat()))
        .is_ok()
}

/// The first of the paths that is inside a submodule, and the submodule. The
/// second argument tells whether it may be the submodule itself, with a slash.
fn in_submodule<'a>(istate: &IndexState, paths: &[&'a [u8]], allow_itself: bool) -> Option<(usize, Vec<u8>)> {
    let below = |path: &'a [u8], ce: &CacheEntry| path.strip_prefix(ce.name())?.strip_prefix(b"/");
    istate.entries().iter().filter(|ce| ce.is_gitlink()).find_map(|ce| {
        let inside = |path: &&'a [u8]| below(path, ce).is_some_and(|rest| !allow_itself || !rest.is_empty());
        paths.iter().position(inside).map(|i| (i, ce.name().to_vec()))
    })
}

/// Dies if the provided 'prefix' corresponds to an unpopulated submodule
pub fn die_in_unpopulated_submodule(istate: &IndexState, prefix: Option<&[u8]>) {
    if let Some((_, name)) = prefix.and_then(|prefix| in_submodule(istate, &[prefix], false)) {
        die!("in unpopulated submodule '{}'", b(&name));
    }
}

/// Dies if any paths in the provided pathspec descends into a submodule
pub fn die_path_inside_submodule(istate: &IndexState, ps: &Pathspec) {
    let paths: Vec<&[u8]> = ps.items.iter().map(|item| item.match_.as_slice()).collect();
    if let Some((i, name)) = in_submodule(istate, &paths, true) {
        die!("Pathspec '{}' is in submodule '{}'", b(&ps.items[i].original), b(&name));
    }
}

/// `parse_submodule_update_type()` and `parse_submodule_update_strategy()`:
/// `Unspecified` if the value is not valid.
pub fn parse_submodule_update_strategy(value: &[u8]) -> SubmoduleUpdateStrategy {
    match value {
        b"none" => SubmoduleUpdateStrategy::None,
        b"checkout" => SubmoduleUpdateStrategy::Checkout,
        b"rebase" => SubmoduleUpdateStrategy::Rebase,
        b"merge" => SubmoduleUpdateStrategy::Merge,
        [b'!', command @ ..] => SubmoduleUpdateStrategy::Command(command.to_vec()),
        _ => SubmoduleUpdateStrategy::Unspecified,
    }
}

impl SubmoduleUpdateStrategy {
    /// `submodule_update_type_to_string()`
    pub fn type_name(&self) -> &'static str {
        match self {
            SubmoduleUpdateStrategy::Checkout => "checkout",
            SubmoduleUpdateStrategy::Merge => "merge",
            SubmoduleUpdateStrategy::Rebase => "rebase",
            SubmoduleUpdateStrategy::None => "none",
            SubmoduleUpdateStrategy::Unspecified => BUG!("init_submodule() should handle type 0"),
            SubmoduleUpdateStrategy::Command(_) => BUG!("init_submodule() should handle type 5"),
        }
    }
}

/// Prepare the environment of a child process for executing
/// a submodule by clearing any repo-specific environment variables, but
/// retaining any config in the environment.
pub fn prepare_submodule_repo_env(out: &mut Vec<Vec<u8>>) {
    prepare_other_repo_env(out, b".git");
}

/// A git command to run in the submodule at `path`, without input.
fn git_in_submodule(path: &[u8]) -> ChildProcess {
    let mut cp = ChildProcess { git_cmd: true, no_stdin: true, dir: Some(path.to_vec()), ..Default::default() };
    prepare_submodule_repo_env(&mut cp.env);
    cp
}

/// The repository of the submodule at 'path', or `None` when the submodule is
/// not present.
pub fn open_submodule(path: &[u8]) -> Option<&'static Repository> {
    let out = Repository::open(&submodule_to_gitdir(the_repository(), path)?, None)?;
    // Mark it as a submodule
    out.submodule_prefix.set(Some(crate::repository::leak(path.to_vec())));
    Some(out)
}

/// What a submodule changed from and to, as shown in a diff.
struct SubmoduleChange {
    sub: Option<&'static Repository>,
    left: Option<CommitRef>,
    right: Option<CommitRef>,
    merge_bases: Vec<CommitRef>,
}

impl SubmoduleChange {
    fn release(self) {
        [self.left, self.right].into_iter().flatten().for_each(|commit| clear_commit_marks(commit, !0));
        if let Some(sub) = self.sub {
            sub.clear();
        }
    }
}

/// Helper function to display the submodule header line prior to the full
/// summary output.
///
/// If it can locate the submodule git directory it will create a repository
/// handle for the submodule and lookup both the left and right commits.
fn show_submodule_header(
    o: &mut DiffOptions,
    path: &[u8],
    one: &ObjectId,
    two: &ObjectId,
    dirty_submodule: u32,
) -> SubmoduleChange {
    let sub = open_submodule(path);
    if dirty_submodule & DIRTY_SUBMODULE_UNTRACKED != 0 {
        diff_emit_submodule_untracked(o, path);
    }
    if dirty_submodule & DIRTY_SUBMODULE_MODIFIED != 0 {
        diff_emit_submodule_modified(o, path);
    }

    let mut message = match () {
        _ if one.is_null() => Some("(new submodule)"),
        _ if two.is_null() => Some("(submodule deleted)"),
        _ if sub.is_none() => Some("(commits not present)"),
        _ => None,
    };
    let (mut left, mut right) = (None, None);
    let mut merge_bases = Vec::new();
    let (mut fast_forward, mut fast_backward) = (false, false);
    if let Some(sub) = sub {
        // Attempt to lookup the commit references, and determine if this is
        // a fast forward or fast backwards update.
        left = lookup_commit_reference(sub, one);
        right = lookup_commit_reference(sub, two);

        // Warn about missing commits in the submodule project, but only if
        // they aren't null.
        if !one.is_null() && left.is_none() || !two.is_null() && right.is_none() {
            message = Some("(commits not present)");
        }
        match (left, right) {
            (Some(left), Some(right)) => match repo_get_merge_bases(sub, left, right) {
                None => message = Some("(corrupt repository)"),
                Some(bases) => {
                    merge_bases = bases;
                    fast_forward = merge_bases.first() == Some(&left);
                    fast_backward = !fast_forward && merge_bases.first() == Some(&right);
                }
            },
            // Upstream finds that they are the same.
            (None, None) => fast_forward = true,
            // Reports a commit that cannot be parsed.
            (Some(left), None) if left.parse(sub) != 0 => {
                error!("could not parse commit {}", left.object.oid);
                message = Some("(corrupt repository)");
            }
            _ => {}
        }
    }
    let change = SubmoduleChange { sub, left, right, merge_bases };
    if sub.is_some() && one == two && message != Some("(corrupt repository)") {
        return change;
    }

    let repo = sub.unwrap_or(o.repo);
    let abbrev = |oid| repo_find_unique_abbrev(repo, oid, DEFAULT_ABBREV.get());
    let dots = if fast_backward || fast_forward { ".." } else { "..." };
    let mut sb = xstrfmt!("Submodule {} {}{}{}", b(path), abbrev(one), dots, abbrev(two));
    match message {
        Some(message) => addf!(sb, " {}\n", message),
        None => addf!(sb, "{}:\n", if fast_backward { " (rewind)" } else { "" }),
    }
    diff_emit_submodule_header(o, &sb);
    change
}

/// `prepare_submodule_diff_summary()`: the walk is `None` if it failed.
fn prepare_submodule_diff_summary(
    r: &'static Repository,
    path: &[u8],
    left: CommitRef,
    right: CommitRef,
    merge_bases: &[CommitRef],
) -> Option<RevInfo> {
    let mut rev = RevInfo::new(r, None);
    setup_revisions(Vec::new(), &mut rev, None);
    rev.left_right = true;
    rev.first_parent_only = true;
    left.object.set_flags(SYMMETRIC_LEFT);
    rev.add_pending_object(Some(left.obj()), path);
    rev.add_pending_object(Some(right.obj()), path);
    for base in merge_bases {
        base.object.set_flags(UNINTERESTING);
        rev.add_pending_object(Some(base.obj()), base.object.oid.to_string().as_bytes());
    }
    rev.prepare_walk().then_some(rev)
}

fn print_submodule_diff_summary(r: &'static Repository, rev: &mut RevInfo, o: &mut DiffOptions) {
    let ctx = PrettyPrintContext {
        date_mode: rev.date_mode.clone(),
        output_encoding: Some(get_log_output_encoding()),
        ..Default::default()
    };
    while let Some(commit) = rev.get_revision() {
        let mut sb = Vec::new();
        repo_format_commit_message(r, commit, b"  %m %s", &mut sb, &ctx);
        sb.push(b'\n');
        if commit.object.flags() & SYMMETRIC_LEFT != 0 {
            diff_emit_submodule_del(o, &sb);
        } else {
            diff_emit_submodule_add(o, &sb);
        }
    }
}

pub fn show_submodule_diff_summary(
    o: &mut DiffOptions,
    path: &[u8],
    one: &ObjectId,
    two: &ObjectId,
    dirty_submodule: u32,
) {
    let change = show_submodule_header(o, path, one, two, dirty_submodule);
    // If we don't have both a left and a right pointer, there is no
    // reason to try and display a summary. The header line should contain
    // all the information the user needs.
    if let SubmoduleChange { sub: Some(sub), left: Some(left), right: Some(right), ref merge_bases } = change {
        // Treat revision walker failure the same as missing commits
        match prepare_submodule_diff_summary(sub, path, left, right, merge_bases) {
            Some(mut rev) => print_submodule_diff_summary(sub, &mut rev, o),
            None => diff_emit_submodule_error(o, b"(revision walker failed)\n"),
        }
    }
    change.release();
}

pub fn show_submodule_inline_diff(
    o: &mut DiffOptions,
    path: &[u8],
    one: &ObjectId,
    two: &ObjectId,
    dirty_submodule: u32,
) {
    let change = show_submodule_header(o, path, one, two, dirty_submodule);
    // We need a valid left and right commit to display a difference
    if (change.left.is_some() || one.is_null()) && (change.right.is_some() || two.is_null()) {
        run_submodule_diff(o, path, [change.left.map(|_| one), change.right.map(|_| two)], dirty_submodule, change.sub);
    }
    change.release();
}

fn run_submodule_diff(
    o: &mut DiffOptions,
    path: &[u8],
    oids: [Option<&ObjectId>; 2],
    dirty_submodule: u32,
    sub: Option<&'static Repository>,
) {
    let empty_tree = the_repository().hash_algo().empty_tree();
    let [old_oid, new_oid] = oids.map(|oid| oid.unwrap_or(empty_tree).to_string());

    // TODO: other options may need to be passed here.
    let mut cp = git_in_submodule(path);
    cp.out = -1;
    cp.args(["diff", "--submodule=diff"]);
    cp.arg(if want_color(o.use_color) { "--color=always" } else { "--color=never" });
    let (mut src, mut dst) = (&o.a_prefix, &o.b_prefix);
    if o.flags.reverse_diff {
        (src, dst) = (dst, src);
    }
    for (option, prefix) in [("src", src), ("dst", dst)] {
        cp.arg(xstrfmt!("--{}-prefix={}{}/", option, b(prefix.as_deref().unwrap_or_default()), b(path)));
    }
    cp.arg(old_oid);
    // If the submodule has modified content, we will diff against the
    // work tree, under the assumption that the user has asked for the
    // diff format and wishes to actually see all differences even if they
    // haven't yet been committed to the submodule yet.
    if dirty_submodule & DIRTY_SUBMODULE_MODIFIED == 0 {
        cp.arg(new_oid);
    }

    if !is_directory(path) {
        // fall back to absorbed git dir, if any
        let Some(sub) = sub else { return };
        cp.dir = Some(sub.git_dir().to_vec());
        cp.env.extend([b"GIT_DIR=.".to_vec(), b"GIT_WORK_TREE=.".to_vec()]);
    }

    if start_command(&mut cp) != 0 {
        diff_emit_submodule_error(o, b"(diff failed)\n");
        return;
    }
    let mut fp = Stream::from_fd(cp.out);
    let mut line = Vec::new();
    while fp.read_until(b'\n', &mut line) {
        diff_emit_submodule_pipethrough(o, &line);
        line.clear();
    }
    fp.close();
    if finish_command(&mut cp) != 0 {
        diff_emit_submodule_error(o, b"(diff failed)\n");
    }
}

/// Check if we want to update any submodule.
pub fn should_update_submodules() -> bool {
    CONFIG_UPDATE_RECURSE_SUBMODULES.get() == SubmoduleRecurseMode::On
}

/// Returns the submodule if the given ce entry is a submodule
/// and it should be updated.
pub fn submodule_from_ce(ce: &CacheEntry) -> Option<Rc<Submodule>> {
    if !ce.is_gitlink() || !should_update_submodules() {
        return None;
    }
    submodule_from_path(the_repository(), None, ce.name())
}

/// The path of the submodule that is checked out, whose default name is the
/// same.
fn path_from_name(r: &'static Repository, name: &[u8]) -> Option<Vec<u8>> {
    match submodule_from_name(r, None, name) {
        Some(submodule) => submodule.path.clone(),
        None => is_submodule_populated_gently(name).is_ok().then(|| name.to_vec()),
    }
}

/// Holds relevant information for a changed submodule. Used as the .util
/// member of the changed submodule name string_list_item.
///
/// (super_oid, path) allows the submodule config to be read from _some_
/// .gitmodules file. We store this information the first time we find a
/// superproject commit that points to the submodule, but this is
/// arbitrary - we can choose any (super_oid, path) that matches the
/// submodule's name.
struct ChangedSubmoduleData {
    /// The first superproject commit in the rev walk that points to
    /// the submodule.
    super_oid: ObjectId,
    /// Path to the submodule in the superproject commit referenced
    /// by 'super_oid'.
    path: Vec<u8>,
    /// The submodule commits that have changed in the rev walk.
    new_commits: OidArray,
}

fn oid_args(oids: &mut OidArray) -> Vec<Vec<u8>> {
    oids.unique().map(|oid| oid.to_string().into_bytes()).collect()
}

/// `collect_changed_submodules_cb()`
fn collect_changed_submodules_in(
    r: &'static Repository,
    commit_oid: &ObjectId,
    q: &DiffQueue,
    changed: &mut StringList<ChangedSubmoduleData>,
) {
    for p in q {
        if p.two.mode.get() & S_IFMT != S_IFGITLINK {
            continue;
        }
        let path = &p.two.path.borrow().clone();
        let name = if let Some(submodule) = submodule_from_path(r, Some(commit_oid), path) {
            submodule.name.clone()
        } else if is_submodule_populated_gently(path).is_err() {
            continue;
        } else if submodule_from_name(r, Some(commit_oid), path).is_some() {
            // make sure name does not collide with existing one
            warning!(
                "Submodule in commit {} at path: '{}' collides with a submodule named the same. Skipping it.",
                commit_oid,
                b(path)
            );
            continue;
        } else {
            path.to_vec()
        };
        let data = changed.insert(name).util.get_or_insert_with(|| ChangedSubmoduleData {
            super_oid: *commit_oid,
            path: path.to_vec(),
            new_commits: OidArray::default(),
        });
        data.new_commits.append(p.two.oid.get());
    }
}

/// Collect the paths of submodules which have changed based on
/// the revisions as specified in 'argv'. Each entry will also
/// have a corresponding array of object names which lists
/// what the submodule pointers were updated to during the change.
fn collect_changed_submodules(r: &'static Repository, argv: &[Vec<u8>]) -> StringList<ChangedSubmoduleData> {
    let opt = SetupRevisionOpt { assume_dashdash: true, ..Default::default() };
    let warn = &the_repository().cfg().warn_on_object_refname_ambiguity;

    let save_warning = warn.replace(false);
    let mut rev = RevInfo::new(r, None);
    // The first argument will be ignored by setup_revisions
    let argv = [&[b"collect_changed_submodules".to_vec()][..], argv].concat();
    setup_revisions(argv, &mut rev, Some(&opt));
    warn.set(save_warning);
    if !rev.prepare_walk() {
        die!("revision walk setup failed");
    }

    let changed = Rc::new(RefCell::new(StringList::new()));
    while let Some(commit) = rev.get_revision() {
        let mut diff_rev = RevInfo::new(r, None);
        diff_rev.diffopt.output_format |= DIFF_FORMAT_CALLBACK;
        let sink = changed.clone();
        diff_rev.diffopt.format_callback =
            Some(Rc::new(move |q, _| collect_changed_submodules_in(r, &commit.object.oid, q, &mut sink.borrow_mut())));
        diff_rev.dense_combined_merges = true;
        diff_tree_combined_merge(commit, &mut diff_rev);
    }
    reset_revision_walk();
    changed.take()
}

fn validate_submodule_path_or_exit(path: &[u8]) {
    if !validate_submodule_path(path) {
        exit(128);
    }
}

fn submodule_has_commits(
    r: &'static Repository,
    path: &[u8],
    super_oid: Option<&ObjectId>,
    commits: &mut OidArray,
) -> bool {
    validate_submodule_path_or_exit(path);

    if !commits.is_empty() {
        let Some(subrepo) = Repository::submodule_init(r, path, super_oid) else { return false };
        let mut result = true;
        for oid in commits.unique() {
            match subrepo.objects().object_type(oid) {
                Some(ObjectType::Commit) => {}
                // Object is missing or invalid. If invalid, an error message
                // has already been printed.
                None => result = false,
                Some(type_) => die!("submodule entry '{}' ({}) is a {}, not a commit", b(path), oid, type_.name()),
            }
        }
        subrepo.clear();
        if !result {
            return false;
        }
    }

    // Even if the submodule is checked out and the commit is
    // present, make sure it exists in the submodule's object store
    // and that it is reachable from a ref.
    let mut cp = git_in_submodule(path);
    cp.args(["rev-list", "-n", "1"]).args(oid_args(commits)).args(["--not", "--all"]);
    let mut out = Vec::new();
    capture_command(&mut cp, &mut out, 65) == 0 && out.is_empty()
}

fn has_remote_refs(path: &[u8]) -> bool {
    let refs = repo_get_submodule_ref_store(the_repository(), path);
    refs.is_some_and(|refs| refs.for_each_remote_ref(&mut |_| 1) > 0)
}

fn submodule_needs_pushing(r: &'static Repository, path: &[u8], commits: &mut OidArray) -> bool {
    if !submodule_has_commits(r, path, None, commits) {
        // NOTE: We do consider it safe to return "no" here. The
        // correct answer would be "We do not know" instead of
        // "No push needed", but it is quite hard to change
        // the submodule pointer without having the submodule
        // around. If a user did however change the submodules
        // without having the submodule around, this indicates
        // an expert who knows what they are doing or a
        // maintainer integrating work from other people. In
        // both cases it should be safe to skip this check.
        return false;
    }
    if !has_remote_refs(path) {
        return false;
    }
    let mut cp = git_in_submodule(path);
    cp.arg("rev-list").args(oid_args(commits)).args(["--not", "--remotes", "-n", "1"]);
    cp.out = -1;
    if start_command(&mut cp) != 0 {
        die!("Could not run 'git rev-list <commits> --not --remotes -n 1' command in submodule {}", b(path));
    }
    let mut buf = Vec::new();
    let needs_pushing = strbuf::read(&mut buf, cp.out, 65) != 0;
    finish_command(&mut cp);
    close(cp.out);
    needs_pushing
}

pub fn find_unpushed_submodules(r: &'static Repository, commits: &mut OidArray, remotes_name: &[u8]) -> StringList {
    let mut argv = oid_args(commits);
    argv.push(b"--not".to_vec());
    argv.push(xstrfmt!("--remotes={}", b(remotes_name)));
    let mut needs_pushing = StringList::new();
    collect_changed_submodules(r, &argv).for_each(|name| {
        if let (Some(cs_data), Some(path)) = (&mut name.util, path_from_name(r, &name.string))
            && submodule_needs_pushing(r, &path, &mut cs_data.new_commits)
        {
            needs_pushing.insert(path);
        }
        0
    });
    needs_pushing
}

/// What `push_unpushed_submodules()` uses of a `struct remote`.
pub struct PushRemote<'a> {
    pub name: &'a [u8],
    /// Is it configured, or just a URL?
    pub configured: bool,
}

fn raw_refspecs(rs: &Refspec) -> impl Iterator<Item = &[u8]> {
    rs.items.iter().map(|item| item.raw.as_slice())
}

fn push_submodule(path: &[u8], remote: &PushRemote<'_>, rs: &Refspec, push_options: &[Vec<u8>], dry_run: bool) -> bool {
    validate_submodule_path_or_exit(path);
    if !has_remote_refs(path) {
        return true;
    }
    let mut cp = git_in_submodule(path);
    // When recursing into a submodule, treat any "only" configurations as "on-
    // demand", since "only" would not work (we need all submodules to be pushed
    // in order to be able to push the superproject).
    cp.args(["push", "--recurse-submodules=only-is-on-demand"]);
    if dry_run {
        cp.arg("--dry-run");
    }
    cp.args(push_options.iter().map(|option| xstrfmt!("--push-option={}", b(option))));
    if remote.configured {
        cp.arg(remote.name).args(raw_refspecs(rs));
    }
    run_command(&mut cp) == 0
}

/// Perform a check in the submodule to see if the remote and refspec work.
/// Die if the submodule can't be pushed.
fn submodule_push_check(path: &[u8], head: &[u8], remote: &PushRemote<'_>, rs: &Refspec) {
    validate_submodule_path_or_exit(path);
    let mut cp = git_in_submodule(path);
    cp.args(["submodule--helper", "push-check"]).arg(head).arg(remote.name).args(raw_refspecs(rs));
    cp.no_stdout = true;
    // Simply indicate if 'submodule--helper push-check' failed.
    // More detailed error information will be provided by the
    // child process.
    if run_command(&mut cp) != 0 {
        die!("process for submodule '{}' failed", b(path));
    }
}

/// Returns whether all submodules that need it have been pushed.
pub fn push_unpushed_submodules(
    r: &'static Repository,
    commits: &mut OidArray,
    remote: &PushRemote<'_>,
    rs: &Refspec,
    push_options: &[Vec<u8>],
    dry_run: bool,
) -> bool {
    let needs_pushing = find_unpushed_submodules(r, commits, remote.name);
    if needs_pushing.is_empty() {
        return true;
    }

    // Verify that the remote and refspec can be propagated to all
    // submodules.  This check can be skipped if the remote and refspec
    // won't be propagated due to the remote being unconfigured (e.g. a URL
    // instead of a remote name).
    if remote.configured {
        let Ok(head) = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0) else {
            die!("Failed to resolve HEAD as a valid ref.");
        };
        needs_pushing.strings().for_each(|path| submodule_push_check(path, &head.name, remote, rs));
    }

    // Actually push the submodules
    let mut ret = true;
    for path in needs_pushing.strings() {
        eprintf!(_("Pushing submodule '{}'\n"), b(path));
        if !push_submodule(path, remote, rs, push_options, dry_run) {
            eprintf!(_("Unable to push submodule '{}'\n"), b(path));
            ret = false;
        }
    }
    ret
}

/// Remembers a new value of a reference of the superproject for
/// [`fetch_submodules`]. To be called before the first one is stored.
pub fn check_for_new_submodule_commits(oid: &ObjectId) {
    if REF_TIPS_BEFORE_FETCH.with_borrow(Option::is_none) {
        let mut tips = OidArray::default();
        get_main_ref_store(the_repository()).for_each_ref(&mut |reference| {
            tips.append(reference.oid);
            0
        });
        REF_TIPS_BEFORE_FETCH.set(Some(tips));
    }
    REF_TIPS_AFTER_FETCH.with_borrow_mut(|tips| tips.append(*oid));
}

/// Is there at least one submodule gitdir in
/// $GIT_DIR/modules? This follows
/// submodule_name_to_gitdir(), which looks for submodules in
/// $GIT_DIR/modules, not $GIT_COMMON_DIR.
///
/// A submodule can be moved to $GIT_DIR/modules manually by running "git
/// submodule absorbgitdirs", or it may be initialized there by "git
/// submodule update".
fn repo_has_absorbed_submodules(r: &'static Repository) -> bool {
    let buf = repo_git_path(r, "modules/");
    file_exists(&buf) && !is_empty_dir(&buf)
}

fn calculate_changed_submodule_paths(r: &'static Repository) -> StringList<ChangedSubmoduleData> {
    // No need to check if no submodules would be fetched
    if !has_configured_submodules(r) && !repo_has_absorbed_submodules(r) {
        return StringList::new();
    }

    let mut argv = oid_args(&mut REF_TIPS_AFTER_FETCH.take());
    argv.push(b"--not".to_vec());
    argv.extend(oid_args(&mut REF_TIPS_BEFORE_FETCH.take().unwrap_or_default()));

    // Collect all submodules (whether checked out or not) for which new
    // commits have been recorded upstream in "changed_submodule_names".
    let mut changed_submodule_names = collect_changed_submodules(r, &argv);
    changed_submodule_names.filter(|name| {
        let (Some(cs_data), Some(path)) = (&mut name.util, path_from_name(r, &name.string)) else { return true };
        !submodule_has_commits(r, &path, None, &mut cs_data.new_commits)
    });
    changed_submodule_names
}

/// Checks if there are submodule changes in a..b. If a is null,
/// checks b and all its ancestors instead.
pub fn submodule_touches_in_range(r: &'static Repository, excl_oid: &ObjectId, incl_oid: &ObjectId) -> bool {
    // No need to check if there are no submodules configured
    if !has_configured_submodules(r) {
        return false;
    }
    let mut args = vec![incl_oid.to_string().into_bytes()];
    if !excl_oid.is_null() {
        args.extend([b"--not".to_vec(), excl_oid.to_string().into_bytes()]);
    }
    !collect_changed_submodules(r, &args).is_empty()
}

/// Fetch in progress (if callback data) or
/// pending (if in oid_fetch_tasks in [`SubmoduleParallelFetch`])
#[derive(Clone)]
struct FetchTask {
    repo: &'static Repository,
    sub: Rc<Submodule>,
    /// The default fetch mode.
    default_argv: &'static str,
    /// Args for the child git process.
    git_args: Vec<&'static str>,
    /// Ensure these commits are fetched
    commits: Option<Vec<Vec<u8>>>,
}

struct SubmoduleParallelFetch<'a> {
    /// The index of the last index entry processed by
    /// get_fetch_task_from_index().
    index_count: usize,
    /// The index of the last string_list entry processed by
    /// get_fetch_task_from_changed().
    changed_count: usize,
    args: Vec<Vec<u8>>,
    r: &'static Repository,
    prefix: &'a [u8],
    command_line_option: SubmoduleRecurseMode,
    default_option: SubmoduleRecurseMode,
    quiet: bool,
    result: i32,
    /// Names of submodules that have new commits. Generated by
    /// walking the newly fetched superproject commits.
    changed_submodule_names: StringList<ChangedSubmoduleData>,
    /// Names of submodules that have already been processed. Lets us
    /// avoid fetching the same submodule more than once.
    seen_submodule_names: StringList,
    /// Pending fetches by OIDs
    oid_fetch_tasks: Vec<FetchTask>,
    submodules_with_errors: Vec<u8>,
}

/// Why there is no task for a submodule.
enum NoTask {
    NotWanted,
    NoRepository,
}

impl SubmoduleParallelFetch<'_> {
    fn get_fetch_recurse_config(&self, submodule: &Submodule) -> SubmoduleRecurseMode {
        if self.command_line_option != SubmoduleRecurseMode::Default {
            return self.command_line_option;
        }
        let item = "fetchRecurseSubmodules";
        let fetch_recurse = match submodule_config_string(self.r, &submodule.name, item) {
            Some(value) => {
                let key = xstrfmt!("submodule.{}.{}", b(&submodule.name), item);
                parse_fetch_recurse_submodules_arg(&key, Some(&value))
            }
            None => submodule.fetch_recurse,
        };
        if fetch_recurse != SubmoduleRecurseMode::None {
            // local config overrules everything except commandline
            return fetch_recurse;
        }
        self.default_option
    }

    fn fetch_task_create(&self, path: &[u8], treeish_name: Option<&ObjectId>) -> Result<FetchTask, NoTask> {
        validate_submodule_path_or_exit(path);
        let sub = submodule_from_path(self.r, treeish_name, path).or_else(|| {
            // No entry in .gitmodules? Technically not a submodule,
            // but historically we supported repositories that happen to be
            // in-place where a gitlink is. Keep supporting them.
            is_submodule_populated_gently(path).ok()?;
            let mut sub = Submodule::new(path, &self.r.hash_algo().null_oid());
            sub.path = Some(path.to_vec());
            // As in a zeroed structure.
            sub.fetch_recurse = SubmoduleRecurseMode::Off;
            Some(Rc::new(sub))
        });
        let sub = sub.ok_or(NoTask::NotWanted)?;
        if self.seen_submodule_names.has_string(&sub.name) {
            return Err(NoTask::NotWanted);
        }
        let default_argv = match self.get_fetch_recurse_config(&sub) {
            SubmoduleRecurseMode::On => "yes",
            SubmoduleRecurseMode::Off => return Err(NoTask::NotWanted),
            _ if self.changed_submodule_names.has_string(&sub.name) => "on-demand",
            _ => return Err(NoTask::NotWanted),
        };
        let repo = Repository::submodule_init(self.r, path, treeish_name).ok_or(NoTask::NoRepository)?;
        Ok(FetchTask { repo, sub, default_argv, git_args: Vec::new(), commits: None })
    }

    fn get_fetch_task_from_index(&mut self, err: &mut Vec<u8>) -> Option<FetchTask> {
        let index = self.r.index();
        while let Some(ce) = index.get(self.index_count) {
            self.index_count += 1;
            if !ce.is_gitlink() {
                continue;
            }
            match self.fetch_task_create(ce.name(), None) {
                Ok(task) => {
                    if !self.quiet {
                        addf!(*err, _("Fetching submodule {}{}\n"), b(self.prefix), b(ce.name()));
                    }
                    return Some(task);
                }
                Err(NoTask::NotWanted) => {}
                Err(NoTask::NoRepository) => {
                    // An empty directory is normal,
                    // the submodule is not initialized
                    let work_tree = self.r.work_tree().unwrap_or_default();
                    if !is_empty_dir(&[work_tree, b"/", ce.name(), b"/"].concat()) {
                        self.result = 1;
                        addf!(*err, _("Could not access submodule '{}'\n"), b(ce.name()));
                    }
                }
            }
        }
        None
    }

    fn get_fetch_task_from_changed(&mut self, err: &mut Vec<u8>) -> Option<FetchTask> {
        while let Some(item) = self.changed_submodule_names.items.get(self.changed_count) {
            self.changed_count += 1;
            let Some(cs_data) = &item.util else { continue };
            if !is_tree_submodule_active(self.r, Some(&cs_data.super_oid), &cs_data.path) {
                continue;
            }
            let abbrev = || repo_find_unique_abbrev(the_repository(), &cs_data.super_oid, DEFAULT_ABBREV.get());
            match self.fetch_task_create(&cs_data.path, Some(&cs_data.super_oid)) {
                Err(NoTask::NotWanted) => {}
                Err(NoTask::NoRepository) => {
                    addf!(*err, _("Could not access submodule '{}' at commit {}\n"), b(&cs_data.path), abbrev());
                }
                Ok(mut task) => {
                    if !self.quiet {
                        let (prefix, path) = (b(self.prefix), b(task.sub.path()));
                        addf!(*err, _("Fetching submodule {}{} at commit {}\n"), prefix, path, abbrev());
                    }
                    // NEEDSWORK: Submodules set/unset a value for
                    // core.worktree when they are populated/unpopulated by
                    // "git checkout" (and similar commands, see
                    // submodule_move_head() and
                    // connect_work_tree_and_git_dir()), but if the
                    // submodule is unpopulated in another way (e.g. "git
                    // rm", "rm -r"), core.worktree will still be set even
                    // though the directory doesn't exist, and the child
                    // process will crash while trying to chdir into the
                    // nonexistent directory.
                    //
                    // In this case, we know that the submodule has no
                    // working tree, so we can work around this by
                    // setting "--work-tree=." (--bare does not work because
                    // worktree settings take precedence over bare-ness).
                    // However, this is not necessarily true in other cases,
                    // so a generalized solution is still necessary.
                    //
                    // Possible solutions:
                    // - teach "git [add|rm]" to unset core.worktree and
                    //   discourage users from removing submodules without
                    //   using a Git command.
                    // - teach submodule child processes to ignore stale
                    //   core.worktree values.
                    task.git_args.push("--work-tree=.");
                    return Some(task);
                }
            }
        }
        None
    }

    fn submodule_prefix(&self, task: &FetchTask) -> Vec<u8> {
        xstrfmt!("--submodule-prefix={}{}/", b(self.prefix), b(task.sub.path()))
    }
}

impl ParallelTasks for SubmoduleParallelFetch<'_> {
    type Task = FetchTask;

    fn get_next_task(&mut self, cp: &mut ChildProcess, out: Option<&mut Vec<u8>>) -> Option<FetchTask> {
        let mut unused = Vec::new();
        let err = out.unwrap_or(&mut unused);
        let task = self.get_fetch_task_from_index(err).or_else(|| self.get_fetch_task_from_changed(err));
        let by_oid = task.is_none();
        let task = task.or_else(|| self.oid_fetch_tasks.pop())?;

        cp.dir = Some(task.repo.git_dir().to_vec());
        prepare_other_repo_env(&mut cp.env, b".");
        cp.git_cmd = true;
        cp.args(&task.git_args[..if by_oid { 0 } else { task.git_args.len() }]).args(&self.args);
        cp.arg(if by_oid { "on-demand" } else { task.default_argv }).arg(self.submodule_prefix(&task));
        if !by_oid {
            self.seen_submodule_names.insert(task.sub.name.as_slice());
            return Some(task);
        }

        let mut cp_remote = ChildProcess { git_cmd: true, ..Default::default() };
        cp_remote.args(["submodule--helper", "get-default-remote"]).arg(task.sub.path());
        let mut remote_name = Vec::new();
        if capture_command(&mut cp_remote, &mut remote_name, 0) == 0 {
            strbuf::trim_trailing_newline(&mut remote_name);
        } else {
            // Fallback to "origin" if the helper fails
            remote_name = b"origin".to_vec();
        }
        cp.arg(remote_name).args(task.commits.iter().flatten());
        Some(task)
    }

    fn start_failure(&mut self, _out: Option<&mut Vec<u8>>, _task: &mut FetchTask) -> i32 {
        self.result = 1;
        0
    }

    fn task_finished(&mut self, retvalue: i32, _out: Option<&mut Vec<u8>>, task: &mut FetchTask) -> i32 {
        if retvalue != 0 {
            // NEEDSWORK: This indicates that the overall fetch
            // failed, even though there may be a subsequent fetch
            // by commit hash that might work. It may be a good
            // idea to not indicate failure in this case, and only
            // indicate failure if the subsequent fetch fails.
            self.result = 1;
            addf!(self.submodules_with_errors, "\t{}\n", b(&task.sub.name));
        }

        // Is this the second time we process this submodule?
        if task.commits.is_some() {
            return 0;
        }
        // Could be an unchanged submodule, not contained in the list
        let item = self.changed_submodule_names.lookup_mut(&task.sub.name);
        let Some(cs_data) = item.and_then(|item| item.util.as_mut()) else { return 0 };
        cs_data.new_commits.filter(|oid| task.repo.objects().object_type(oid) != Some(ObjectType::Commit));

        // Are there commits we want, but do not exist?
        if !cs_data.new_commits.is_empty() {
            task.commits = Some(oid_args(&mut cs_data.new_commits));
            self.oid_fetch_tasks.push(task.clone());
        }
        0
    }
}

/// How to fetch submodules.
pub struct FetchSubmodulesOpts<'a> {
    pub options: &'a [Vec<u8>],
    pub prefix: &'a [u8],
    pub command_line_option: SubmoduleRecurseMode,
    pub default_option: SubmoduleRecurseMode,
    pub quiet: bool,
    pub max_parallel_jobs: usize,
}

pub fn fetch_submodules(r: &'static Repository, o: &FetchSubmodulesOpts<'_>) -> i32 {
    if r.work_tree().is_none() {
        return 0;
    }
    r.read_index();

    let mut args = vec![b"fetch".to_vec()];
    args.extend_from_slice(o.options);
    args.push(b"--recurse-submodules-default".to_vec());
    // default value, "--submodule-prefix" and its value are added later

    let mut spf = SubmoduleParallelFetch {
        index_count: 0,
        changed_count: 0,
        args,
        r,
        prefix: o.prefix,
        command_line_option: o.command_line_option,
        default_option: o.default_option,
        quiet: o.quiet,
        result: 0,
        changed_submodule_names: calculate_changed_submodule_paths(r),
        seen_submodule_names: StringList::new(),
        oid_fetch_tasks: Vec::new(),
        submodules_with_errors: Vec::new(),
    };
    let opts = RunProcessParallelOpts {
        tr2_category: Some("submodule"),
        tr2_label: Some(b"parallel/fetch"),
        processes: o.max_parallel_jobs,
        ungroup: false,
    };
    run_processes_parallel(&opts, &mut spf);

    if !spf.submodules_with_errors.is_empty() {
        eprintf!(_("Errors during submodule fetch:\n{}"), b(&spf.submodules_with_errors));
    }
    spf.result
}

/// Returns `DIRTY_SUBMODULE_*` flags.
pub fn is_submodule_modified(path: &[u8], ignore_untracked: bool) -> u32 {
    validate_submodule_path_or_exit(path);
    let dot_git = [path, b"/.git"].concat();
    let git_dir = read_gitfile(&dot_git).unwrap_or(dot_git);
    if !is_git_directory(&git_dir) {
        if is_directory(&git_dir) {
            die!("'{}' not recognized as a git repository", b(&git_dir));
        }
        // The submodule is not checked out, so it is not modified
        return 0;
    }

    let mut cp = git_in_submodule(path);
    cp.args(["status", "--porcelain=2"]);
    if ignore_untracked {
        cp.arg("-uno");
    }
    cp.out = -1;
    if start_command(&mut cp) != 0 {
        die!("Could not run 'git status --porcelain=2' in submodule {}", b(path));
    }

    let mut dirty_submodule = 0;
    let mut ignore_cp_exit_code = false;
    let mut fp = Stream::from_fd(cp.out);
    let mut buf = Vec::new();
    while fp.read_until(b'\n', &mut buf) {
        // regular untracked files
        if buf[0] == b'?' {
            dirty_submodule |= DIRTY_SUBMODULE_UNTRACKED;
        }
        if matches!(buf[0], b'u' | b'1' | b'2') {
            // T = line type, XY = status, SSSS = submodule state
            if buf.len() < "T XY SSSS".len() {
                BUG!("invalid status --porcelain=2 line {}", b(&buf));
            }
            if buf[5] == b'S' && buf[8] == b'U' {
                // nested untracked file
                dirty_submodule |= DIRTY_SUBMODULE_UNTRACKED;
            }
            if buf[0] == b'u' || buf[0] == b'2' || &buf[5..9] != b"S..U" {
                // other change
                dirty_submodule |= DIRTY_SUBMODULE_MODIFIED;
            }
        }
        if dirty_submodule & DIRTY_SUBMODULE_MODIFIED != 0
            && (dirty_submodule & DIRTY_SUBMODULE_UNTRACKED != 0 || ignore_untracked)
        {
            // We're not interested in any further information from
            // the child any more, neither output nor its exit code.
            ignore_cp_exit_code = true;
            break;
        }
        buf.clear();
    }
    fp.close();

    if finish_command(&mut cp) != 0 && !ignore_cp_exit_code {
        die!("'git status --porcelain=2' failed in submodule {}", b(path));
    }
    dirty_submodule
}

pub fn submodule_uses_gitfile(path: &[u8]) -> bool {
    validate_submodule_path_or_exit(path);
    if read_gitfile(&[path, b"/.git"].concat()).is_none() {
        return false;
    }
    // Now test that all nested submodules use a gitfile too
    let mut cp = git_in_submodule(path);
    cp.args(["submodule", "foreach", "--quiet", "--recursive", "test -f .git"]);
    cp.no_stderr = true;
    cp.no_stdout = true;
    run_command(&mut cp) == 0
}

/// Check if it is a bad idea to remove a submodule, i.e. if we'd lose data
/// when doing so.
///
/// Return 1 if we'd lose data, return 0 if the removal is fine,
/// and negative values for errors.
pub fn bad_to_remove_submodule(path: &[u8], flags: u32) -> i32 {
    validate_submodule_path_or_exit(path);
    if !file_exists(path) || is_empty_dir(path) {
        return 0;
    }
    if !submodule_uses_gitfile(path) {
        return 1;
    }

    let mut cp = git_in_submodule(path);
    cp.args(["status", "--porcelain", "--ignore-submodules=none"]);
    cp.arg(if flags & SUBMODULE_REMOVAL_IGNORE_UNTRACKED != 0 { "-uno" } else { "-uall" });
    if flags & SUBMODULE_REMOVAL_IGNORE_IGNORED_UNTRACKED == 0 {
        cp.arg("--ignored");
    }
    cp.out = -1;
    let die_on_error = flags & SUBMODULE_REMOVAL_DIE_ON_ERROR != 0;
    if start_command(&mut cp) != 0 {
        if die_on_error {
            die!("could not start 'git status' in submodule '{}'", b(path));
        }
        return -1;
    }
    let mut buf = Vec::new();
    let len = strbuf::read(&mut buf, cp.out, 1024);
    close(cp.out);
    if finish_command(&mut cp) != 0 {
        if die_on_error {
            die!("could not run 'git status' in submodule '{}'", b(path));
        }
        return -1;
    }
    i32::from(len > 2)
}

pub fn submodule_unset_core_worktree(sub: &Submodule) {
    let r = the_repository();
    validate_submodule_path_or_exit(sub.path());
    let mut config_path = submodule_name_to_gitdir(r, &sub.name);
    config_path.extend_from_slice(b"/config");
    if repo_config_set_in_file_gently(r, Some(&config_path), b"core.worktree", None, None) != 0 {
        warning!("Could not unset core.worktree setting in submodule '{}'", b(sub.path()));
    }
}

fn submodule_has_dirty_index(sub: &Submodule) -> bool {
    validate_submodule_path_or_exit(sub.path());
    let mut cp = git_in_submodule(sub.path());
    cp.args(["diff-index", "--quiet", "--cached", "HEAD"]);
    cp.no_stdout = true;
    if start_command(&mut cp) != 0 {
        die!("could not recurse into submodule '{}'", b(sub.path()));
    }
    finish_command(&mut cp) != 0
}

fn super_prefix_arg(super_prefix: Option<&[u8]>, path: &[u8]) -> Vec<u8> {
    xstrfmt!("--super-prefix={}{}/", b(super_prefix.unwrap_or_default()), b(path))
}

fn submodule_reset_index(path: &[u8], super_prefix: Option<&[u8]>) {
    validate_submodule_path_or_exit(path);
    let mut cp = git_in_submodule(path);
    // TODO: determine if this might overwright untracked files
    cp.args(["read-tree", "-u", "--reset"]).arg(super_prefix_arg(super_prefix, path));
    cp.arg(the_repository().hash_algo().empty_tree().to_string());
    if run_command(&mut cp) != 0 {
        die!("could not reset submodule index");
    }
}

/// Moves a submodule at a given path from a given head to another new head.
/// For edge cases (a submodule coming into existence or removing a submodule)
/// pass `None` for old or new respectively.
pub fn submodule_move_head(
    path: &[u8],
    super_prefix: Option<&[u8]>,
    old_head: Option<&[u8]>,
    new_head: Option<&[u8]>,
    flags: u32,
) -> i32 {
    let r = the_repository();
    let force = flags & SUBMODULE_MOVE_HEAD_FORCE != 0;
    let dry_run = flags & SUBMODULE_MOVE_HEAD_DRY_RUN != 0;
    if !is_submodule_active(r, path) {
        return 0;
    }
    // Do not die in the force case. We'll use connect_work_tree_and_git_dir
    // to fixup the submodule later.
    let is_populated =
        || if force { is_submodule_populated_gently(path).is_ok() } else { is_submodule_populated(path) };
    if old_head.is_some() && !is_populated() {
        return 0;
    }
    let sub = submodule_from_path(r, None, path)
        .unwrap_or_else(|| BUG!("could not get submodule information for '{}'", b(path)));

    // Check if the submodule has a dirty index.
    if old_head.is_some() && !force && submodule_has_dirty_index(&sub) {
        return error!("submodule '{}' has dirty index", b(path));
    }

    if !dry_run {
        if old_head.is_some() {
            if !submodule_uses_gitfile(path) {
                absorb_git_dir_into_superproject(path, super_prefix);
            } else {
                let git_dir = read_gitfile(&[path, b"/.git"].concat()).unwrap_or_default();
                if !validate_submodule_git_dir(&git_dir, &sub.name) {
                    die!(
                        "refusing to create/use '{}' in another submodule's git dir. \
                         Enabling extensions.submodulePathConfig should fix this.",
                        b(&git_dir)
                    );
                }
            }
        } else {
            connect_work_tree_and_git_dir(path, &submodule_name_to_gitdir(r, &sub.name), false);
            // make sure the index is clean as well
            submodule_reset_index(path, super_prefix);
        }
        if old_head.is_some() && force {
            connect_work_tree_and_git_dir(path, &submodule_name_to_gitdir(r, &sub.name), true);
        }
    }

    let mut cp = git_in_submodule(path);
    let empty_tree = r.hash_algo().empty_tree().to_string();
    cp.args(["read-tree", "--recurse-submodules"]).arg(super_prefix_arg(super_prefix, path));
    cp.arg(if dry_run { "-n" } else { "-u" });
    cp.arg(if force { "--reset" } else { "-m" });
    if !force {
        cp.arg(old_head.unwrap_or(empty_tree.as_bytes()));
    }
    cp.arg(new_head.unwrap_or(empty_tree.as_bytes()));
    if run_command(&mut cp) != 0 {
        return error!("Submodule '{}' could not be updated.", b(path));
    }
    if dry_run {
        return 0;
    }

    if let Some(new_head) = new_head {
        // also set the HEAD accordingly
        let mut cp = git_in_submodule(path);
        cp.args(["update-ref", "HEAD", "--no-deref"]).arg(new_head);
        if run_command(&mut cp) != 0 {
            return -1;
        }
    } else {
        unlink_or_warn(&[path, b"/.git"].concat());
        if is_empty_dir(path) {
            rmdir_or_warn(path);
        }
        submodule_unset_core_worktree(&sub);
    }
    0
}

/// Check for another directory under .git/modules that differs only in case.
fn check_casefolding_conflict(git_dir: &[u8], submodule_name: &[u8], suffixes_match: bool) -> bool {
    let end = git_dir.iter().rposition(|&c| is_dir_sep(c)).unwrap_or(git_dir.len());
    let modules_dir = &git_dir[..end];
    // No conflict is possible if modules_dir doesn't exist (first clone)
    if !is_directory(modules_dir) {
        return true;
    }
    let Some(mut dir) = read_dir(modules_dir) else { return false };
    !dir.any(|de| {
        (suffixes_match || is_git_directory(git_dir))
            && de.name.eq_ignore_ascii_case(submodule_name)
            && de.name != submodule_name
    })
}

/// Find conflicts with existing repo gitdir configs
fn submodule_conflicts_with_existing(gitdir: &[u8], submodule_name: &[u8]) -> bool {
    let mut conflict_found = false;
    repo_config(Some(the_repository()), &mut |var, value, _| {
        let name = var.strip_prefix(b"submodule.").and_then(|rest| rest.strip_suffix(b".gitdir"));
        let Some(name) = name else { return 0 };
        // A conflict happens if:
        // 1. The submodule names are different and
        // 2. The gitdir paths resolve to the same absolute path
        //
        // Like upstream, only compares as much as the configured name has, and
        // the last configured name decides.
        if let Some(value) = value.filter(|_| !submodule_name.starts_with(name)) {
            conflict_found = absolute_path(gitdir) == absolute_path(value);
        }
        i32::from(conflict_found)
    });
    conflict_found
}

/// Encoded gitdir validation, only used when extensions.submodulePathConfig is enabled.
/// This does not print errors like the non-encoded version, because encoding is supposed
/// to mitigate / fix all these.
fn validate_submodule_encoded_git_dir(git_dir: &[u8], submodule_name: &[u8]) -> bool {
    let r = the_repository();
    // Find the last submodule name in the gitdir path (modules can be nested).
    let modules_marker = b"/modules/";
    let last_marker = git_dir.windows(modules_marker.len()).rposition(|w| w == modules_marker);
    let last_submodule_name = last_marker.map(|i| &git_dir[i + modules_marker.len()..]);

    // Prevent the use of '/' in encoded names
    let Some(last_submodule_name) = last_submodule_name.filter(|name| !name.contains(&b'/')) else { return false };

    // Prevent conflicts with existing submodule gitdirs
    if is_git_directory(git_dir) && submodule_conflicts_with_existing(git_dir, submodule_name) {
        return false;
    }

    // Prevent conflicts on case-folding filesystems
    if r.config_get_bool("core.ignorecase") == Some(true) || r.ignore_case() {
        return check_casefolding_conflict(git_dir, submodule_name, last_submodule_name == submodule_name);
    }
    true
}

fn validate_submodule_legacy_git_dir(git_dir: &[u8], submodule_name: &[u8]) -> bool {
    let start = git_dir.strip_suffix(submodule_name).filter(|dir| dir.last() == Some(&b'/')).map(<[u8]>::len);
    let Some(start) = start else {
        BUG!("submodule name '{}' not a suffix of git dir '{}'", b(submodule_name), b(git_dir));
    };

    // We prevent the contents of sibling submodules' git directories to
    // clash.
    //
    // Example: having a submodule named `hippo` and another one named
    // `hippo/hooks` would result in the git directories
    // `.git/modules/hippo/` and `.git/modules/hippo/hooks/`, respectively,
    // but the latter directory is already designated to contain the hooks
    // of the former.
    for i in (start..git_dir.len()).filter(|&i| is_dir_sep(git_dir[i])) {
        if is_git_directory(&git_dir[..i]) {
            error!("submodule git dir '{}' is inside git dir '{}'", b(git_dir), b(&git_dir[..i]));
            return false;
        }
    }
    true
}

/// Make sure that no submodule's git dir is nested in a sibling submodule's.
pub fn validate_submodule_git_dir(git_dir: &[u8], submodule_name: &[u8]) -> bool {
    if the_repository().repository_format_submodule_path_cfg.get() {
        validate_submodule_encoded_git_dir(git_dir, submodule_name)
    } else {
        validate_submodule_legacy_git_dir(git_dir, submodule_name)
    }
}

/// Make sure that the given submodule path does not follow symlinks.
pub fn validate_submodule_path(path: &[u8]) -> bool {
    let is_link = |p: &[u8]| lstat(p).is_some_and(|st| s_islnk(st.st_mode));
    // allow missing components, but no symlinks
    let link = (0..path.len()).filter(|&i| is_dir_sep(path[i])).map(|i| &path[..i]).find(|dir| is_link(dir));
    if let Some(link) = link {
        error!("expected '{}' in submodule path '{}' not to be a symbolic link", b(link), b(path));
    }
    if is_link(path) {
        error!("expected submodule path '{}' not to be a symbolic link", b(path));
        return false;
    }
    link.is_none()
}

/// Embeds a single submodules git directory into the superprojects git dir,
/// non recursively.
fn relocate_single_git_dir_into_superproject(path: &[u8], super_prefix: Option<&[u8]>) {
    let r = the_repository();
    validate_submodule_path_or_exit(path);
    if submodule_uses_worktrees(r, path) {
        die!("relocate_gitdir for submodule '{}' with more than one worktree not supported", b(path));
    }
    let old_git_dir = [path, b"/.git"].concat();
    if read_gitfile(&old_git_dir).is_some() {
        // If it is an actual gitfile, it doesn't need migration.
        return;
    }
    let real_old_git_dir = realpath(&old_git_dir);
    let Some(sub) = submodule_from_path(r, None, path) else {
        die!("could not lookup name for submodule '{}'", b(path));
    };
    let new_gitdir = submodule_name_to_gitdir(r, &sub.name);
    if safe_create_leading_directories(Some(r), &new_gitdir).is_err() {
        die!("could not create directory '{}'", b(&new_gitdir));
    }
    let real_new_git_dir = realpath(&new_gitdir);

    eprintf!(
        _("Migrating git directory of '{}{}' from\n'{}' to\n'{}'\n"),
        b(super_prefix.unwrap_or_default()),
        b(path),
        b(&real_old_git_dir),
        b(&real_new_git_dir)
    );
    relocate_gitdir(path, &real_old_git_dir, &real_new_git_dir);
}

fn absorb_git_dir_into_superproject_recurse(path: &[u8], super_prefix: Option<&[u8]>) {
    validate_submodule_path_or_exit(path);
    let mut cp = git_in_submodule(path);
    cp.args(["submodule--helper", "absorbgitdirs"]).arg(super_prefix_arg(super_prefix, path));
    if run_command(&mut cp) != 0 {
        die!("could not recurse into submodule '{}'", b(path));
    }
}

/// Migrate the git directory of the submodule given by path from
/// having its git directory within the working tree to the git dir nested
/// in its superprojects git dir under modules/.
pub fn absorb_git_dir_into_superproject(path: &[u8], super_prefix: Option<&[u8]>) {
    let r = the_repository();
    validate_submodule_path_or_exit(path);
    match resolve_gitdir_gently(&[path, b"/.git"].concat()) {
        // unpopulated as expected
        Err(GitfileError::Missing) => return,
        Err(err) => {
            if err != GitfileError::NotARepo {
                // We don't know what broke here.
                read_gitfile_error_die(err, path);
            }
            // Maybe populated, but no git directory was found?
            // This can happen if the superproject is a submodule
            // itself and was just absorbed. The absorption of the
            // superproject did not rewrite the git file links yet,
            // fix it now.
            let Some(sub) = submodule_from_path(r, None, path) else {
                die!("could not lookup name for submodule '{}'", b(path));
            };
            connect_work_tree_and_git_dir(path, &submodule_name_to_gitdir(r, &sub.name), false);
        }
        Ok(sub_git_dir) => {
            // Is it already absorbed into the superprojects git dir?
            if !realpath(&sub_git_dir).starts_with(&realpath(r.common_dir())) {
                relocate_single_git_dir_into_superproject(path, super_prefix);
            }
        }
    }
    absorb_git_dir_into_superproject_recurse(path, super_prefix);
}

/// Return the absolute path of the working tree of the superproject, which this
/// project is a submodule of, if there is one.
pub fn get_superproject_working_tree(r: &'static Repository) -> Option<Vec<u8>> {
    let target_wt = realpath_gently(r.work_tree()?)?;
    let one_up = realpath_gently(&[&target_wt[..], b"/.."].concat())?;
    let subpath = relative_path(&target_wt, Some(&one_up));

    let mut cp = ChildProcess { git_cmd: true, no_stdin: true, no_stderr: true, out: -1, ..Default::default() };
    prepare_submodule_repo_env(&mut cp.env);
    cp.env.pop();
    cp.args(["--literal-pathspecs", "-C"]).arg(&one_up);
    cp.args(["ls-files", "-z", "--stage", "--full-name", "--"]).arg(subpath);
    if start_command(&mut cp) != 0 {
        die!("could not start ls-files in {}", b(&one_up));
    }
    let mut sb = Vec::new();
    let len = strbuf::read(&mut sb, cp.out, libc::PATH_MAX as usize);
    close(cp.out);

    let mut superproject = None;
    if sb.starts_with(b"160000") {
        // There is a superproject having this repo as a submodule.
        // The format is <mode> SP <hash> SP <stage> TAB <full name> \0,
        // We're only interested in the name after the tab.
        let name = sb.splitn(2, |&c| c == b'\t').nth(1).unwrap_or_default();
        let super_sub = crate::cstdlib::c_str(name);
        let Some(super_wt) = target_wt.strip_suffix(super_sub) else {
            BUG!("returned path string doesn't match worktree?");
        };
        superproject = Some(realpath(super_wt));
    }

    match finish_command(&mut cp) {
        // parent directory is not a git repository
        128 => None,
        // There is an unrelated git repository at parent directory
        0 if len == 0 => None,
        0 => superproject,
        code => die!("ls-tree returned unexpected return code {}", code),
    }
}

/// Given a submodule path (as in the index), return the repository
/// path of that submodule. `None` on error or when the
/// submodule is not initialized.
pub fn submodule_to_gitdir(repo: &'static Repository, submodule: &[u8]) -> Option<Vec<u8>> {
    validate_submodule_path_or_exit(submodule);
    let mut buf = submodule.to_vec();
    strbuf::complete(&mut buf, b'/');
    buf.extend_from_slice(b".git");
    let git_dir = read_gitfile(&buf).unwrap_or(buf);
    if is_git_directory(&git_dir) {
        return Some(git_dir);
    }
    submodule_from_path(repo, None, submodule).map(|sub| submodule_name_to_gitdir(repo, &sub.name))
}

/// Given a submodule name, create a path to where the submodule's gitdir lives
/// inside of the provided repository's 'modules' directory.
pub fn submodule_name_to_gitdir(r: &'static Repository, submodule_name: &[u8]) -> Vec<u8> {
    let name = b(submodule_name);
    let buf = if r.repository_format_submodule_path_cfg.get() {
        // The extension is enabled, so use the gitdir config.
        submodule_config_string(r, submodule_name, "gitdir").unwrap_or_else(|| {
            die!(
                "the 'submodule.{}.gitdir' config does not exist for module '{}'. \
                 Please ensure it is set, for example by running something like: \
                 'git config submodule.{}.gitdir .git/modules/{}'. For details \
                 see the extensions.submodulePathConfig documentation.",
                name,
                name,
                name,
                name
            )
        })
    } else {
        // Continue to use the plain path.
        repo_git_path(r, xstrfmt!("modules/{}", name))
    };

    // validate because users might have modified the config
    if !validate_submodule_git_dir(&buf, submodule_name) {
        advise!(
            "enabling extensions.submodulePathConfig might fix the \
             following error, if it's not already enabled."
        );
        die!("refusing to create/use '{}' in another submodule's  git dir.", b(&buf));
    }
    buf
}
