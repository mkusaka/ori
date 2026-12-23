//! `git worktree`. Ported from builtin/worktree.c, which carries no notice of
//! its own.

use crate::abspath::{absolute_path, is_absolute_path, is_dir_sep, is_directory, prefix_filename};
use crate::advice::{Advice, advice_enabled};
use crate::branch::{die_if_checked_out, validate_new_branchname};
use crate::checkout::unique_tracking_name;
use crate::commit::lookup_commit_reference_by_name;
use crate::config::{
    ConfigSet, ValuePattern, git_config_bool, repo_config, repo_config_set_in_file_gently,
    repo_config_set_multivar_in_file_gently,
};
use crate::copy::copy_file;
use crate::date::parse_expiry_date;
use crate::dir::{is_empty_dir, read_dir, remove_dir_recursively};
use crate::environment::{DEFAULT_ABBREV, fspathcmp, git_default_config};
use crate::hook::{RunHooksOpt, run_hooks_opt};
use crate::object::s_isgitlink;
use crate::object_name::repo_find_unique_abbrev;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::{
    file_exists, repo_common_path, repo_git_path, safe_create_dir, safe_create_leading_directories, worktree_git_path,
};
use crate::quote::{quote_path, write_name_quoted};
use crate::read_cache::IndexState;
use crate::refs::{
    ActionOnErr, REF_STORE_CREATE_ON_DISK_IS_WORKTREE, check_branch_ref, get_main_ref_store, get_worktree_ref_store,
    refs_create_refdir_stubs, sanitize_refname_component,
};
use crate::remote::remote_get;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, run_command, start_command};
use crate::sigchain;
use crate::stdio::{atexit, stdout};
use crate::strbuf;
use crate::submodule::is_submodule_populated_gently;
use crate::usage::{b, errno};
use crate::utf8::utf8_strwidth;
use crate::worktree::*;
use crate::wrapper::{close, mkdir, rename, rmdir, unlink, unlink_or_warn, write_file_buf, xread};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

const ADD_USAGE: &str = "git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]\n\
    \x20                [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]";
const LIST_USAGE: &str = "git worktree list [-v | --porcelain [-z]]";
const LOCK_USAGE: &str = "git worktree lock [--reason <string>] <worktree>";
const MOVE_USAGE: &str = "git worktree move <worktree> <new-path>";
const PRUNE_USAGE: &str = "git worktree prune [-n] [-v] [--expire <expire>]";
const REMOVE_USAGE: &str = "git worktree remove [-f] <worktree>";
const REPAIR_USAGE: &str = "git worktree repair [<path>...]";
const UNLOCK_USAGE: &str = "git worktree unlock <worktree>";
const USAGE: &[&str] =
    &[ADD_USAGE, LIST_USAGE, LOCK_USAGE, MOVE_USAGE, PRUNE_USAGE, REMOVE_USAGE, REPAIR_USAGE, UNLOCK_USAGE];

/// What the configuration says, and options can change.
#[derive(Default)]
struct Settings {
    guess_remote: Cell<bool>,
    use_relative_paths: Cell<bool>,
}

#[derive(Default)]
struct AddOpts {
    force: Cell<i32>,
    detach: Cell<bool>,
    quiet: Cell<i32>,
    checkout: Cell<bool>,
    orphan: Cell<bool>,
    guess_remote: bool,
    keep_locked: Option<Vec<u8>>,
}

/// Writes a line, or nothing if the text is empty.
fn write_line(path: &[u8], text: &[u8]) {
    let mut text = text.to_vec();
    strbuf::complete_line(&mut text);
    write_file_buf(path, &text);
}

fn delete_git_dir(id: &[u8]) -> i32 {
    let path = repo_common_path(the_repository(), [b"worktrees/", id].concat());
    let mut ret = remove_dir_recursively(&path, 0);
    if ret < 0 && errno() == libc::ENOTDIR {
        ret = unlink(&path);
    }
    if ret != 0 {
        error_errno!("failed to delete '{}'", b(&path));
    }
    ret
}

fn delete_worktrees_dir_if_empty() {
    rmdir(&repo_git_path(the_repository(), "worktrees")); // ignore failed removal
}

fn prune_worktree(id: &[u8], reason: &[u8], show_only: bool, verbose: bool) {
    if show_only || verbose {
        eprintf!("Removing {}/{}: {}\n", "worktrees", b(id), b(reason));
    }
    if !show_only {
        delete_git_dir(id);
    }
}

/// Removes all but the first worktree entry having the same path, so sorts the
/// main worktree (without ID) above linked worktrees since it can't be removed.
fn prune_dups(mut list: Vec<(Vec<u8>, Option<Vec<u8>>)>, show_only: bool, verbose: bool) {
    list.sort_by(|a, b| fspathcmp(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
    for pair in list.windows(2) {
        if let (path, Some(id)) = &pair[1]
            && fspathcmp(path, &pair[0].0) == Ordering::Equal
        {
            prune_worktree(id, b"duplicate entry", show_only, verbose);
        }
    }
}

fn prune_worktrees(show_only: bool, verbose: bool, expire: u64) {
    let repo = the_repository();
    let Some(dir) = read_dir(&repo_git_path(repo, "worktrees")) else { return };
    let mut kept = Vec::new();
    for d in dir {
        match should_prune_worktree(repo, &d.name, expire) {
            Err(reason) => prune_worktree(&d.name, &reason, show_only, verbose),
            Ok(Some(path)) => kept.push((path, Some(d.name))),
            Ok(None) => {}
        }
    }

    let mut main_path = absolute_path(repo.common_dir());
    // massage main worktree absolute path to match 'gitdir' content
    if main_path.ends_with(b"/.") {
        main_path.truncate(main_path.len() - 2);
    }
    kept.push((main_path, None));
    prune_dups(kept, show_only, verbose);

    if !show_only {
        delete_worktrees_dir_if_empty();
    }
}

fn prune(mut args: Args, prefix: Prefix, _settings: &Settings) -> i32 {
    let [show_only, verbose] = [const { Cell::new(0) }; 2];
    let expire = Cell::new(u64::MAX);
    let options = [
        opt_dry_run(&show_only, "do not remove, show only"),
        opt_verbose(&verbose, "report pruned working trees"),
        opt_expiry_date(0, "expire", &expire, "prune missing working trees older than <time>", parse_expiry_date),
    ];
    parse_options(&mut args, prefix, &options, &[PRUNE_USAGE], 0);
    if !args.is_empty() {
        usage_with_options(&[PRUNE_USAGE], &options);
    }
    prune_worktrees(show_only.get() != 0, verbose.get() != 0, expire.get());
    0
}

/// The directories that a failure removes.
struct Junk {
    git_dir: Vec<u8>,
    work_tree: Option<Vec<u8>>,
    pid: u32,
}

static JUNK: Mutex<Option<Junk>> = Mutex::new(None);
static JUNK_SIGNAL: AtomicI32 = AtomicI32::new(0);

fn remove_junk() {
    let junk = JUNK.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(junk) = junk.filter(|junk| junk.pid == std::process::id()) {
        remove_dir_recursively(&junk.git_dir, 0);
        if let Some(work_tree) = &junk.work_tree {
            remove_dir_recursively(work_tree, 0);
        }
    }
}

/// C removes the directories in the handler, which is not async-signal-safe.
/// This leaves it to [`handle_junk_signal`].
extern "C" fn remove_junk_on_signal(signo: i32) {
    JUNK_SIGNAL.store(signo, SeqCst);
}

fn handle_junk_signal() {
    let signo = JUNK_SIGNAL.load(SeqCst);
    if signo != 0 {
        remove_junk();
        sigchain::pop_and_raise(signo);
    }
}

fn worktree_basename(path: &[u8]) -> &[u8] {
    let len = path.iter().rposition(|&c| !is_dir_sep(c)).map_or(0, |i| i + 1);
    let start = path[..len].iter().rposition(|&c| is_dir_sep(c)).map_or(0, |i| i + 1);
    &path[start..len]
}

/// check that path is viable location for worktree
fn check_candidate_path(path: &[u8], force: i32, worktrees: &[Worktree], cmd: &str) {
    if file_exists(path) && !is_empty_dir(path) {
        die!("'{}' already exists", b(path));
    }
    let Some(wt) = find_worktree_by_path(worktrees, path) else { return };

    let locked = wt.lock_reason().is_some();
    if force > i32::from(locked) {
        let Some(id) = &wt.id else { die!("unusable worktree destination '{}'", b(path)) };
        if delete_git_dir(id) != 0 {
            die!("unusable worktree destination '{}'", b(path));
        }
        return;
    }

    if locked {
        die!(
            "'{}' is a missing but locked worktree;\nuse '{} -f -f' to override, or 'unlock' and 'prune' or 'remove' to clear",
            b(path),
            cmd
        );
    }
    die!(
        "'{}' is a missing but already registered worktree;\nuse '{} -f' to override, or 'prune' or 'remove' to clear",
        b(path),
        cmd
    );
}

fn copy_with_directories(to: &[u8], from: &[u8]) -> bool {
    let repo = the_repository();
    safe_create_leading_directories(Some(repo), to).is_ok() && copy_file(repo, to, from, 0o666)
}

fn copy_sparse_checkout(worktree_git_dir: &[u8]) {
    let from_file = repo_git_path(the_repository(), "info/sparse-checkout");
    let to_file = [worktree_git_dir, b"/info/sparse-checkout"].concat();
    if file_exists(&from_file) && !copy_with_directories(&to_file, &from_file) {
        error!("failed to copy '{}' to '{}'; sparse-checkout may not work correctly", b(&from_file), b(&to_file));
    }
}

fn copy_filtered_worktree_config(worktree_git_dir: &[u8]) {
    let repo = the_repository();
    let from_file = repo_git_path(repo, "config.worktree");
    let to_file = [worktree_git_dir, b"/config.worktree"].concat();
    if !file_exists(&from_file) {
        return;
    }
    if !copy_with_directories(&to_file, &from_file) {
        error!("failed to copy worktree config from '{}' to '{}'", b(&from_file), b(&to_file));
        return;
    }

    let mut cs = ConfigSet::new();
    cs.add_file(&from_file);

    if cs.get_bool("core.bare") == Some(true) {
        let pattern = ValuePattern::Regex(b"true");
        if repo_config_set_multivar_in_file_gently(repo, Some(&to_file), b"core.bare", None, pattern, None, false) != 0
        {
            error!("failed to unset '{}' in '{}'", "core.bare", b(&to_file));
        }
    }
    if cs.get_value("core.worktree").is_some()
        && repo_config_set_in_file_gently(repo, Some(&to_file), b"core.worktree", None, None) != 0
    {
        error!("failed to unset '{}' in '{}'", "core.worktree", b(&to_file));
    }
}

fn checkout_worktree(opts: &AddOpts, child_env: &[Vec<u8>]) -> i32 {
    let mut cp = ChildProcess::new();
    cp.git_cmd = true;
    cp.args(["reset", "--hard", "--no-recurse-submodules"]);
    if opts.quiet.get() != 0 {
        cp.arg("--quiet");
    }
    cp.env = child_env.to_vec();
    run_command(&mut cp)
}

fn make_worktree_orphan(ref_: &[u8], opts: &AddOpts, child_env: &[Vec<u8>]) -> i32 {
    let mut symref = Vec::new();
    validate_new_branchname(ref_, &mut symref, false);
    let mut cp = ChildProcess::new();
    cp.git_cmd = true;
    cp.args(["symbolic-ref", "HEAD"]).arg(&symref);
    if opts.quiet.get() != 0 {
        cp.arg("--quiet");
    }
    cp.env = child_env.to_vec();
    run_command(&mut cp)
}

/// References for worktrees are generally stored in '$GIT_DIR/worktrees/<wt_id>'.
/// But when using alternate reference directories, we want to store the worktree
/// references in '$ALTERNATE_REFERENCE_DIR/worktrees/<wt_id>'.
///
/// Create the necessary folder structure to facilitate the same. But to ensure
/// that the former path is still considered a Git directory, add stubs.
fn setup_alternate_ref_dir(wt: &Worktree, id: &[u8], wt_git_path: &[u8]) {
    let Some(path) = wt.repo.ref_storage_payload.get() else { return };
    let mut dir = Vec::new();
    if !is_absolute_path(path) {
        dir.extend_from_slice(wt.repo.common_dir());
        dir.push(b'/');
    }
    dir.extend_from_slice(path);
    dir.extend_from_slice(b"/worktrees");
    safe_create_dir(wt.repo, &dir, true);
    dir.push(b'/');
    dir.extend_from_slice(id);
    safe_create_dir(wt.repo, &dir, true);

    let msg = xstrfmt!("this worktree stores references in {}/worktrees/{}", b(path), b(id));
    refs_create_refdir_stubs(wt.repo, wt_git_path, Some(&msg));
}

fn add_worktree(path: &[u8], refname: &[u8], opts: &AddOpts, use_relative_paths: bool) -> i32 {
    let repo = the_repository();
    check_candidate_path(path, opts.force.get(), &get_worktrees(repo), "add");

    // is 'refname' a branch or commit?
    let mut symref = Vec::new();
    let is_branch = !opts.detach.get()
        && check_branch_ref(repo, &mut symref, refname)
        && get_main_ref_store(repo).ref_exists(&symref);
    if is_branch && opts.force.get() == 0 {
        die_if_checked_out(&symref, false);
    }
    let commit = lookup_commit_reference_by_name(refname);
    if commit.is_none() && !opts.orphan.get() {
        die!("invalid reference: {}", b(refname));
    }

    let name = worktree_basename(path);
    if name.is_empty() {
        die!("invalid path '{}'", b(path));
    }
    let mut sb_name = Vec::new();
    sanitize_refname_component(name, &mut sb_name);
    if sb_name.is_empty() {
        BUG!("How come '{}' becomes empty after sanitization?", b(name));
    }
    let mut git_dir = repo_git_path(repo, [b"worktrees/", &sb_name[..]].concat());
    let len = git_dir.len();
    if safe_create_leading_directories(Some(repo), &git_dir).is_err() {
        die_errno!("could not create leading directories of '{}'", b(&git_dir));
    }

    let mut counter = 0u32;
    while mkdir(&git_dir, 0o777) != 0 {
        counter = counter.wrapping_add(1);
        if errno() != libc::EEXIST || counter == 0 {
            die_errno!("could not create directory of '{}'", b(&git_dir));
        }
        git_dir.truncate(len);
        addf!(git_dir, "{}", counter);
    }
    let id = worktree_basename(&git_dir).to_vec();

    atexit(remove_junk);
    sigchain::push_common(remove_junk_on_signal);
    let set_junk = |work_tree: Option<Vec<u8>>| {
        let junk = Junk { git_dir: git_dir.clone(), work_tree, pid: std::process::id() };
        *JUNK.lock().unwrap_or_else(|e| e.into_inner()) = Some(junk);
        handle_junk_signal();
    };
    set_junk(None);

    // lock the incomplete repo so prune won't delete it, unlock
    // after the preparation is over.
    let locked = [&git_dir[..], b"/locked"].concat();
    write_line(&locked, opts.keep_locked.as_deref().unwrap_or(b"initializing"));

    let dotgit = [path, b"/.git"].concat();
    if safe_create_leading_directories(Some(repo), &dotgit).is_err() {
        die_errno!("could not create leading directories of '{}'", b(&dotgit));
    }
    set_junk(Some(path.to_vec()));

    write_worktree_linking_files(repo, &dotgit, &[&git_dir[..], b"/gitdir"].concat(), use_relative_paths);
    write_line(&[&git_dir[..], b"/commondir"].concat(), b"../..");

    let fill = || {
        // Set up the ref store of the worktree and create the HEAD reference.
        let Some(wt) = get_linked_worktree(repo, &id, true) else {
            return error!("could not find created worktree '{}'", b(&id));
        };
        setup_alternate_ref_dir(&wt, &id, &git_dir);
        let wt_refs = get_worktree_ref_store(&wt);

        let ret = wt_refs.create_on_disk(REF_STORE_CREATE_ON_DISK_IS_WORKTREE, &mut Vec::new());
        if ret != 0 {
            return ret;
        }

        let ret = match &commit {
            Some(commit) if !is_branch => {
                wt_refs.update_ref(None, b"HEAD", &commit.object.oid, None, 0, ActionOnErr::Msg)
            }
            _ => wt_refs.update_symref(b"HEAD", &symref, None),
        };
        if ret != 0 {
            return ret;
        }

        // If the current worktree has sparse-checkout enabled, then copy
        // the sparse-checkout patterns from the current worktree.
        if repo.cfg().apply_sparse_checkout.get() {
            copy_sparse_checkout(&git_dir);
        }

        // If we are using worktree config, then copy all current config
        // values from the current worktree into the new one, that way the
        // new worktree behaves the same as this one.
        if repo.repository_format_worktree_config.get() {
            copy_filtered_worktree_config(&git_dir);
        }

        let child_env = [xstrfmt!("GIT_DIR={}", b(&dotgit)), xstrfmt!("GIT_WORK_TREE={}", b(path))];
        if opts.orphan.get() {
            let ret = make_worktree_orphan(refname, opts, &child_env);
            if ret != 0 {
                return ret;
            }
        }
        if opts.checkout.get() { checkout_worktree(opts, &child_env) } else { 0 }
    };
    let ret = fill();
    handle_junk_signal();
    if ret == 0 {
        JUNK.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    sigchain::pop_common();

    if ret != 0 || opts.keep_locked.is_none() {
        unlink_or_warn(&locked);
    }

    // Hook failure does not warrant worktree deletion, so run hook after
    // the junk is cleared, but do return appropriate code when hook fails.
    if let Some(commit) = &commit
        && ret == 0
        && opts.checkout.get()
        && !opts.orphan.get()
    {
        let mut opt = RunHooksOpt::force_serial();
        opt.env = vec![b"GIT_DIR".to_vec(), b"GIT_WORK_TREE".to_vec()];
        opt.args =
            vec![repo.null_oid().to_string().into_bytes(), commit.object.oid.to_string().into_bytes(), b"1".to_vec()];
        opt.dir = Some(path.to_vec());
        return run_hooks_opt(Some(repo), "post-checkout", opt);
    }
    ret
}

fn print_preparing_worktree_line(detach: bool, branch: &[u8], new_branch: Option<&[u8]>, force_new_branch: bool) {
    let repo = the_repository();
    if let Some(new_branch) = new_branch {
        match lookup_commit_reference_by_name(new_branch).filter(|_| force_new_branch) {
            None => eprintf!("Preparing worktree (new branch '{}')\n", b(new_branch)),
            Some(commit) => eprintf!(
                "Preparing worktree (resetting branch '{}'; was at {})\n",
                b(new_branch),
                repo_find_unique_abbrev(repo, &commit.object.oid, DEFAULT_ABBREV.get())
            ),
        }
        return;
    }
    let mut s = Vec::new();
    if !detach && check_branch_ref(repo, &mut s, branch) && get_main_ref_store(repo).ref_exists(&s) {
        eprintf!("Preparing worktree (checking out '{}')\n", b(branch));
        return;
    }
    let Some(commit) = lookup_commit_reference_by_name(branch) else {
        BUG!("unreachable: invalid reference: {}", b(branch));
    };
    eprintf!(
        "Preparing worktree (detached HEAD {})\n",
        repo_find_unique_abbrev(repo, &commit.object.oid, DEFAULT_ABBREV.get())
    );
}

/// Verifies HEAD and determines whether there exist any valid local references.
///
/// - Checks whether HEAD points to a valid reference.
///
/// - Checks whether any valid local branches exist.
///
/// - Emits a warning if there exist any valid branches but HEAD does not point
///   to a valid reference.
///
/// Returns whether any of the previous checks are true.
fn can_use_local_refs(opts: &AddOpts) -> bool {
    let refs = get_main_ref_store(the_repository());
    if refs.head_ref(&mut |_| 1) != 0 {
        return true;
    }
    if refs.for_each_branch_ref(&mut |_| 1) != 0 {
        if opts.quiet.get() == 0 {
            warning!("HEAD points to an invalid (or orphaned) reference.\n");
        }
        return true;
    }
    false
}

/// Reports whether the necessary flags were set and whether the repository has
/// remote references to attempt DWIM tracking of upstream branches.
///
/// 1. Checks that `--guess-remote` was used or `worktree.guessRemote = true`.
///
/// 2. Checks whether any valid remote branches exist.
///
/// 3. Checks that there exists at least one remote and dies if both checks 1.
///    and 2. are false (can be bypassed with `--force`).
///
/// Returns whether checks 1. and 2. are true.
fn can_use_remote_refs(opts: &AddOpts) -> bool {
    if !opts.guess_remote {
        return false;
    }
    if get_main_ref_store(the_repository()).for_each_remote_ref(&mut |_| 1) != 0 {
        return true;
    }
    if opts.force.get() == 0 && remote_get(None).is_some() {
        die!(
            "No local or remote refs exist despite at least one remote\n\
             present, stopping; use 'add -f' to override or fetch a remote first"
        );
    }
    false
}

/// Determines whether `--orphan` should be inferred in the evaluation of
/// `worktree add path/` or `worktree add -b branch path/` and dies if the
/// supplied arguments would produce an illegal combination when the
/// `--orphan` flag is included.
///
/// `remote` determines whether to check `can_use_remote_refs()` or not. This
/// is primarily to differentiate between the basic `add` DWIM and `add -b`.
fn dwim_orphan(opts: &AddOpts, opt_track: bool, remote: bool) -> bool {
    if can_use_local_refs(opts) || remote && can_use_remote_refs(opts) {
        return false;
    }
    if opts.quiet.get() == 0 {
        eprintf!("No possible source branch, inferring '--orphan'\n");
    }

    if opt_track {
        die!("options '{}' and '{}' cannot be used together", "--orphan", "--track");
    }
    if !opts.checkout.get() {
        die!("options '{}' and '{}' cannot be used together", "--orphan", "--no-checkout");
    }
    true
}

fn advise_disambiguating_remotes(path: &[u8], branch: &[u8], matched_remote_names: &[Vec<u8>]) {
    advise!("Branch name '{}' appears in multiple remotes:", b(branch));
    for name in matched_remote_names {
        advise!("  {}", b(name));
    }
    advise!(
        "If you meant to create a worktree from a remote tracking branch on\n\
         <remote>, you can do so by:\n\
         \n\
         \x20   git worktree add -b {0} {1} <remote>/{0}\n\
         \n\
         If you'd like to always prefer some remote, e.g. 'origin',\n\
         consider setting checkout.defaultRemote=origin in your config.",
        b(branch),
        b(path)
    );
}

/// The remote-tracking branch for `branch`, if any. Dies if there are several.
fn dwim_remote_branch(opts: &AddOpts, path: &[u8], branch: &[u8]) -> Option<Vec<u8>> {
    let found = unique_tracking_name(the_repository(), branch);
    if found.unique.is_none() && found.remote_names.len() > 1 {
        if opts.quiet.get() == 0 && advice_enabled(Advice::CheckoutAmbiguousRemoteBranchName) {
            advise_disambiguating_remotes(path, branch, &found.remote_names);
        }
        die!("'{}' matched multiple ({}) remote tracking branches", b(branch), found.remote_names.len());
    }
    found.unique.map(|(name, _)| name)
}

/// Returns the branch to start from, if found, and the name of the new branch,
/// if one is needed.
fn dwim_branch(opts: &AddOpts, path: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let repo = the_repository();
    let branchname = worktree_basename(path).to_vec();
    let mut ref_ = Vec::new();
    if check_branch_ref(repo, &mut ref_, &branchname) && get_main_ref_store(repo).ref_exists(&ref_) {
        return (Some(branchname), None);
    }
    let remote = if opts.guess_remote { dwim_remote_branch(opts, path, &branchname) } else { None };
    (remote, Some(branchname))
}

fn add(mut args: Args, prefix: Prefix, settings: &Settings) -> i32 {
    let mut opts = AddOpts { checkout: Cell::new(true), ..AddOpts::default() };
    let [new_branch, new_branch_force, opt_track, lock_reason] = [const { RefCell::<OptString>::new(None) }; 4];
    let keep_locked = Cell::new(false);
    let options = [
        opt_force(&opts.force, "checkout <branch> even if already checked out in other worktree", PARSE_OPT_NOCOMPLETE),
        opt_string(b'b', "", &new_branch, "branch", "create a new branch"),
        opt_string(b'B', "", &new_branch_force, "branch", "create or reset a branch"),
        opt_bool(0, "orphan", &opts.orphan, "create unborn branch"),
        opt_bool(b'd', "detach", &opts.detach, "detach HEAD at named commit"),
        opt_bool(0, "checkout", &opts.checkout, "populate the new working tree"),
        opt_bool(0, "lock", &keep_locked, "keep the new working tree locked"),
        opt_string(0, "reason", &lock_reason, "string", "reason for locking"),
        opt_quiet(&opts.quiet, "suppress progress reporting"),
        opt_passthru(
            0,
            "track",
            &opt_track,
            "",
            "set up tracking mode (see git-branch(1))",
            PARSE_OPT_NOARG | PARSE_OPT_OPTARG,
        ),
        opt_bool(
            0,
            "guess-remote",
            &settings.guess_remote,
            "try to match the new branch name with a remote-tracking branch",
        ),
        opt_bool(0, "relative-paths", &settings.use_relative_paths, "use relative paths for worktrees"),
    ];
    parse_options(&mut args, prefix, &options, &[ADD_USAGE], 0);
    let ac = args.len();
    let [mut new_branch, new_branch_force, opt_track, lock_reason] =
        [&new_branch, &new_branch_force, &opt_track, &lock_reason].map(|slot| slot.borrow().clone());

    if i32::from(opts.detach.get()) + i32::from(new_branch.is_some()) + i32::from(new_branch_force.is_some()) > 1 {
        die!("options '{}', '{}', and '{}' cannot be used together", "-b", "-B", "--detach");
    }
    for (given, other) in
        [(opts.detach.get(), "--detach"), (opt_track.is_some(), "--track"), (!opts.checkout.get(), "--no-checkout")]
    {
        if opts.orphan.get() && given {
            die!("options '{}' and '{}' cannot be used together", "--orphan", other);
        }
    }
    if opts.orphan.get() && ac == 2 {
        die!("option '{}' and commit-ish cannot be used together", "--orphan");
    }
    if lock_reason.is_some() && !keep_locked.get() {
        die!("the option '{}' requires '{}'", "--reason", "--lock");
    }
    if !(1..=2).contains(&ac) {
        usage_with_options(&[ADD_USAGE], &options);
    }
    drop(options);
    opts.keep_locked = lock_reason.or_else(|| keep_locked.get().then(|| b"added with --lock".to_vec()));
    opts.guess_remote = settings.guess_remote.get();

    let repo = the_repository();
    let path = prefix_filename(prefix, &args[0]);
    let mut branch = args.get(1).cloned().unwrap_or_else(|| b"HEAD".to_vec());
    let used_new_branch_options = new_branch.is_some() || new_branch_force.is_some();

    if branch == b"-" {
        branch = b"@{-1}".to_vec();
    }

    if let Some(name) = &new_branch_force {
        new_branch = Some(name.clone());

        let mut symref = Vec::new();
        if opts.force.get() == 0
            && check_branch_ref(repo, &mut symref, name)
            && get_main_ref_store(repo).ref_exists(&symref)
        {
            die_if_checked_out(&symref, false);
        }
    }

    if opts.orphan.get() {
        new_branch.get_or_insert_with(|| worktree_basename(&path).to_vec());
    } else if opts.detach.get() {
        // Check HEAD
        if branch == b"HEAD" {
            can_use_local_refs(&opts);
        }
    } else if ac < 2 && new_branch.is_some() {
        // DWIM: Infer --orphan when repo has no refs.
        opts.orphan.set(dwim_orphan(&opts, opt_track.is_some(), false));
    } else if ac < 2 {
        // DWIM: Guess branch name from path.
        let (start, name) = dwim_branch(&opts, &path);
        new_branch = name;
        match start {
            Some(start) => branch = start,
            // DWIM: Infer --orphan when repo has no refs.
            None => opts.orphan.set(dwim_orphan(&opts, opt_track.is_some(), true)),
        }
    } else {
        if new_branch.is_none()
            && lookup_commit_reference_by_name(&branch).is_none()
            && let Some(remote) = dwim_remote_branch(&opts, &path, &branch)
        {
            new_branch = Some(std::mem::replace(&mut branch, remote));
        }
        if branch == b"HEAD" {
            can_use_local_refs(&opts);
        }
    }

    if !opts.orphan.get() && lookup_commit_reference_by_name(&branch).is_none() {
        if opts.quiet.get() == 0 && ac < 2 {
            let command = match &new_branch {
                Some(name) if used_new_branch_options => xstrfmt!("-b {} {}", b(name), b(&path)),
                _ => path.clone(),
            };
            advise_if_enabled!(
                Advice::WorktreeAddOrphan,
                "If you meant to create a worktree containing a new unborn branch\n\
                 (branch with no commits) for this repository, you can do so\n\
                 using the --orphan flag:\n\
                 \n\
                 \x20   git worktree add --orphan {}\n",
                b(&command)
            );
        }
        die!("invalid reference: {}", b(&branch));
    }

    if opts.quiet.get() == 0 {
        print_preparing_worktree_line(opts.detach.get(), &branch, new_branch.as_deref(), new_branch_force.is_some());
    }

    if let Some(new_branch) = new_branch {
        if !opts.orphan.get() {
            let mut cp = ChildProcess::new();
            cp.git_cmd = true;
            cp.arg("branch");
            if new_branch_force.is_some() {
                cp.arg("--force");
            }
            if opts.quiet.get() != 0 {
                cp.arg("--quiet");
            }
            cp.arg(&new_branch).arg(&branch);
            if let Some(opt_track) = &opt_track {
                cp.arg(opt_track);
            }
            if run_command(&mut cp) != 0 {
                return -1;
            }
        }
        branch = new_branch;
    } else if opt_track.is_some() {
        die!("--[no-]track can only be used if a new branch is created");
    }

    add_worktree(&path, &branch, &opts, settings.use_relative_paths.get())
}

fn show_worktree_porcelain(wt: &Worktree, line_terminator: u8, expire: u64) {
    let eol = char::from(line_terminator);
    printf!("worktree {}{}", b(&wt.path), eol);
    if wt.is_bare {
        printf!("bare{}", eol);
    } else {
        printf!("HEAD {}{}", wt.head_oid, eol);
        if wt.is_detached {
            printf!("detached{}", eol);
        } else if let Some(head_ref) = &wt.head_ref {
            printf!("branch {}{}", b(head_ref), eol);
        }
    }

    match wt.lock_reason() {
        Some([]) => printf!("locked{}", eol),
        Some(reason) => {
            printf!("locked ");
            write_name_quoted(reason, &mut stdout(), line_terminator);
        }
        None => {}
    }

    if let Some(reason) = wt.prune_reason(expire) {
        printf!("prunable {}{}", b(reason), eol);
    }
    printf!("{}", eol);
}

struct WorktreeDisplay {
    path: Vec<u8>,
    width: i32,
}

fn show_worktree(
    wt: &Worktree,
    display: &WorktreeDisplay,
    path_maxwidth: i32,
    abbrev_len: usize,
    verbose: bool,
    expire: u64,
) {
    let repo = the_repository();
    let mut sb = display.path.clone();
    strbuf::addchars(&mut sb, b' ', 1 + path_maxwidth - display.width);
    if wt.is_bare {
        addf!(sb, "(bare)");
    } else {
        addf!(sb, "{:<abbrev_len$} ", repo_find_unique_abbrev(repo, &wt.head_oid, DEFAULT_ABBREV.get()));
        if wt.is_detached {
            addf!(sb, "(detached HEAD)");
        } else if let Some(head_ref) = &wt.head_ref {
            addf!(sb, "[{}]", b(&get_main_ref_store(repo).shorten_unambiguous_ref(head_ref, false)));
        } else {
            addf!(sb, "(error)");
        }
    }

    match wt.lock_reason() {
        Some(reason) if verbose && !reason.is_empty() => addf!(sb, "\n\tlocked: {}", b(reason)),
        Some(_) => addf!(sb, " locked"),
        None => {}
    }
    match wt.prune_reason(expire) {
        Some(reason) if verbose => addf!(sb, "\n\tprunable: {}", b(reason)),
        Some(_) => addf!(sb, " prunable"),
        None => {}
    }
    printf!("{}\n", b(&sb));
}

fn list(mut args: Args, prefix: Prefix, _settings: &Settings) -> i32 {
    let porcelain = Cell::new(false);
    let nul = Cell::new(false);
    let verbose = Cell::new(0);
    let expire = Cell::new(u64::MAX);
    let options = [
        opt_bool(0, "porcelain", &porcelain, "machine-readable output"),
        opt_verbose(&verbose, "show extended annotations and reasons, if available"),
        opt_expiry_date(
            0,
            "expire",
            &expire,
            "add 'prunable' annotation to missing worktrees older than <time>",
            parse_expiry_date,
        ),
        opt_bool(b'z', "", &nul, "terminate records with a NUL character"),
    ];
    parse_options(&mut args, prefix, &options, &[LIST_USAGE], 0);
    let (porcelain, verbose, expire) = (porcelain.get(), verbose.get() != 0, expire.get());
    if !args.is_empty() {
        usage_with_options(&[LIST_USAGE], &options);
    }
    if verbose && porcelain {
        die!("options '{}' and '{}' cannot be used together", "--verbose", "--porcelain");
    }
    if nul.get() && !porcelain {
        die!("the option '{}' requires '{}'", "-z", "--porcelain");
    }

    let mut worktrees = get_worktrees(the_repository());
    // sort worktrees by path but keep main worktree at top
    worktrees[1..].sort_by(|a, b| fspathcmp(&a.path, &b.path));

    if porcelain {
        for wt in &worktrees {
            show_worktree_porcelain(wt, if nul.get() { 0 } else { b'\n' }, expire);
        }
        return 0;
    }

    let mut abbrev = DEFAULT_ABBREV.get();
    let mut display = Vec::new();
    for wt in &worktrees {
        let path = quote_path(&wt.path, None, 0);
        display.push(WorktreeDisplay { width: utf8_strwidth(&path), path });
        abbrev = abbrev.max(repo_find_unique_abbrev(the_repository(), &wt.head_oid, abbrev).len() as i32);
    }
    let path_maxwidth = display.iter().map(|d| d.width).max().unwrap_or(0).max(0);
    for (wt, display) in worktrees.iter().zip(&display) {
        show_worktree(wt, display, path_maxwidth, abbrev.max(0) as usize, verbose, expire);
    }
    0
}

/// The worktree that an argument is about.
fn require_worktree<'a>(worktrees: &'a [Worktree], prefix: Prefix, arg: &[u8]) -> &'a Worktree {
    find_worktree(worktrees, prefix, arg).unwrap_or_else(|| die!("'{}' is not a working tree", b(arg)))
}

fn require_linked_worktree<'a>(worktrees: &'a [Worktree], prefix: Prefix, arg: &[u8]) -> (&'a Worktree, &'a [u8]) {
    let wt = require_worktree(worktrees, prefix, arg);
    let Some(id) = &wt.id else { die!("The main working tree cannot be locked or unlocked") };
    (wt, id)
}

fn lock_worktree(mut args: Args, prefix: Prefix, _settings: &Settings) -> i32 {
    let reason = RefCell::<OptString>::new(Some(Vec::new()));
    let options = [opt_string(0, "reason", &reason, "string", "reason for locking")];
    parse_options(&mut args, prefix, &options, &[LOCK_USAGE], 0);
    let [arg] = &args[..] else { usage_with_options(&[LOCK_USAGE], &options) };

    let worktrees = get_worktrees(the_repository());
    let (wt, id) = require_linked_worktree(&worktrees, prefix, arg);

    match wt.lock_reason() {
        Some([]) => die!("'{}' is already locked", b(arg)),
        Some(old_reason) => die!("'{}' is already locked, reason: {}", b(arg), b(old_reason)),
        None => {}
    }

    let path = repo_common_path(the_repository(), xstrfmt!("worktrees/{}/locked", b(id)));
    // "--no-reason" is a null pointer in C.
    write_line(&path, reason.borrow().as_deref().unwrap_or(b"(null)"));
    0
}

fn unlock_worktree(mut args: Args, prefix: Prefix, _settings: &Settings) -> i32 {
    parse_options(&mut args, prefix, &[], &[UNLOCK_USAGE], 0);
    let [arg] = &args[..] else { usage_with_options(&[UNLOCK_USAGE], &[]) };

    let worktrees = get_worktrees(the_repository());
    let (wt, id) = require_linked_worktree(&worktrees, prefix, arg);
    if wt.lock_reason().is_none() {
        die!("'{}' is not locked", b(arg));
    }

    unlink_or_warn(&repo_common_path(the_repository(), xstrfmt!("worktrees/{}/locked", b(id))))
}

fn validate_no_submodules(wt: &Worktree) {
    let repo = the_repository();
    let id = wt.id.as_deref();
    let istate = IndexState::new(repo);

    // There could be false positives, e.g. the "modules"
    // directory exists but is empty. But it's a rare case and
    // this simpler check is probably good enough for now.
    let found_submodules = is_directory(&worktree_git_path(repo, id, "modules"))
        || istate.read_from(&worktree_git_path(repo, id, "index"), &wt.git_dir()) > 0
            && (0..istate.nr()).map(|i| istate.ce(i)).any(|ce| {
                s_isgitlink(ce.mode())
                    && is_submodule_populated_gently(&[&wt.path[..], b"/", ce.name()].concat()).is_ok()
            });

    if found_submodules {
        die!("working trees containing submodules cannot be moved or removed");
    }
}

fn move_worktree(mut args: Args, prefix: Prefix, settings: &Settings) -> i32 {
    let force = Cell::new(0);
    let options = [
        opt_force(&force, "force move even if worktree is dirty or locked", PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "relative-paths", &settings.use_relative_paths, "use relative paths for worktrees"),
    ];
    parse_options(&mut args, prefix, &options, &[MOVE_USAGE], 0);
    let [arg, dst] = &args[..] else { usage_with_options(&[MOVE_USAGE], &options) };

    let mut dst = prefix_filename(prefix, dst);

    let mut worktrees = get_worktrees(the_repository());
    let wt = require_worktree(&worktrees, prefix, arg);
    if wt.is_main() {
        die!("'{}' is a main working tree", b(arg));
    }
    if is_directory(&dst) {
        let Some(sep) = wt.path.iter().rposition(|&c| is_dir_sep(c)) else {
            die!("could not figure out destination name from '{}'", b(&wt.path));
        };
        strbuf::trim_trailing_dir_sep(&mut dst);
        dst.extend_from_slice(&wt.path[sep..]);
    }
    check_candidate_path(&dst, force.get(), &worktrees, "move");

    validate_no_submodules(wt);

    match wt.lock_reason().filter(|_| force.get() < 2) {
        Some([]) => {
            die!("cannot move a locked working tree;\nuse 'move -f -f' to override or unlock first")
        }
        Some(reason) => die!(
            "cannot move a locked working tree, lock reason: {}\nuse 'move -f -f' to override or unlock first",
            b(reason)
        ),
        None => {}
    }
    if let Err(errmsg) = wt.validate(0) {
        die!("validation failed, cannot move working tree: {}", b(&errmsg));
    }

    if rename(&wt.path, &dst) == -1 {
        die_errno!("failed to move '{}' to '{}'", b(&wt.path), b(&dst));
    }

    let pos = worktrees.iter().position(|w| std::ptr::eq(w, wt));
    if let Some(wt) = pos.map(|pos| &mut worktrees[pos]) {
        wt.update_location(&dst, settings.use_relative_paths.get());
    }
    0
}

/// Note, "git status --porcelain" is used to determine if it's safe to
/// delete a whole worktree. "git status" does not ignore user
/// configuration, so if a normal "git status" shows "clean" for the
/// user, then it's ok to remove it.
///
/// This assumption may be a bad one. We may want to ignore
/// (potentially bad) user settings and only delete a worktree when
/// it's absolutely safe to do so from _our_ point of view because we
/// know better.
fn check_clean_worktree(wt: &Worktree, original_path: &[u8]) {
    // Until we sort this out, all submodules are "dirty" and
    // will abort this function.
    validate_no_submodules(wt);

    let mut cp = ChildProcess::new();
    cp.env(xstrfmt!("GIT_DIR={}/.git", b(&wt.path)));
    cp.env(xstrfmt!("GIT_WORK_TREE={}", b(&wt.path)));
    cp.args(["status", "--porcelain", "--ignore-submodules=none"]);
    cp.git_cmd = true;
    cp.dir = Some(wt.path.clone());
    cp.out = -1;
    if start_command(&mut cp) != 0 {
        die_errno!("failed to run 'git status' on '{}'", b(original_path));
    }
    if xread(cp.out, &mut [0]) != 0 {
        die!("'{}' contains modified or untracked files, use --force to delete it", b(original_path));
    }
    close(cp.out);
    let ret = finish_command(&mut cp);
    if ret != 0 {
        die_errno!("failed to run 'git status' on '{}', code {}", b(original_path), ret);
    }
}

fn delete_git_work_tree(wt: &Worktree) -> i32 {
    if remove_dir_recursively(&wt.path, 0) != 0 {
        return error_errno!("failed to delete '{}'", b(&wt.path));
    }
    0
}

fn remove_worktree(mut args: Args, prefix: Prefix, _settings: &Settings) -> i32 {
    let force = Cell::new(0);
    let options = [opt_force(&force, "force removal even if worktree is dirty or locked", PARSE_OPT_NOCOMPLETE)];
    parse_options(&mut args, prefix, &options, &[REMOVE_USAGE], 0);
    let [arg] = &args[..] else { usage_with_options(&[REMOVE_USAGE], &options) };

    let worktrees = get_worktrees(the_repository());
    let wt = require_worktree(&worktrees, prefix, arg);
    let Some(id) = &wt.id else { die!("'{}' is a main working tree", b(arg)) };
    match wt.lock_reason().filter(|_| force.get() < 2) {
        Some([]) => {
            die!("cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first")
        }
        Some(reason) => die!(
            "cannot remove a locked working tree, lock reason: {}\nuse 'remove -f -f' to override or unlock first",
            b(reason)
        ),
        None => {}
    }
    if let Err(errmsg) = wt.validate(WT_VALIDATE_WORKTREE_MISSING_OK) {
        die!("validation failed, cannot remove working tree: {}", b(&errmsg));
    }

    let mut ret = 0;
    if file_exists(&wt.path) {
        if force.get() == 0 {
            check_clean_worktree(wt, arg);
        }
        ret |= delete_git_work_tree(wt);
    }
    // continue on even if ret is non-zero, there's no going back
    // from here.
    ret |= delete_git_dir(id);
    delete_worktrees_dir_if_empty();
    ret
}

fn repair(mut args: Args, prefix: Prefix, settings: &Settings) -> i32 {
    let options = [opt_bool(0, "relative-paths", &settings.use_relative_paths, "use relative paths for worktrees")];
    parse_options(&mut args, prefix, &options, &[REPAIR_USAGE], 0);
    if args.is_empty() {
        args.push(b".".to_vec());
    }

    let mut rc = 0;
    let mut report_repair = |iserr: bool, path: &[u8], msg: &str| {
        eprintf!("{}: {}: {}\n", if iserr { "error" } else { "repair" }, msg, b(path));
        rc |= i32::from(iserr);
    };
    let use_relative_paths = settings.use_relative_paths.get();
    for path in &args {
        repair_worktree_at_path(the_repository(), path, &mut report_repair, use_relative_paths);
    }
    repair_worktrees(the_repository(), &mut report_repair, use_relative_paths);
    rc
}

pub fn cmd_worktree(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    type SubcommandFn = fn(Args, Prefix, &Settings) -> i32;
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let options = [
        opt_subcommand("add", &func, add as SubcommandFn),
        opt_subcommand("prune", &func, prune),
        opt_subcommand("list", &func, list),
        opt_subcommand("lock", &func, lock_worktree),
        opt_subcommand("unlock", &func, unlock_worktree),
        opt_subcommand("move", &func, move_worktree),
        opt_subcommand("remove", &func, remove_worktree),
        opt_subcommand("repair", &func, repair),
    ];

    let settings = Settings::default();
    repo_config(Some(the_repository()), &mut |var, value, kvi| {
        let setting = match var {
            b"worktree.guessremote" => &settings.guess_remote,
            b"worktree.userelativepaths" => &settings.use_relative_paths,
            _ => return git_default_config(var, value, kvi),
        };
        setting.set(git_config_bool(var, value));
        0
    });

    let prefix = prefix.or(Some(b""));
    parse_options(&mut args, prefix, &options, USAGE, 0);
    the_repository().settings_mut().command_requires_full_index = false;

    let Some(func) = func.get() else { BUG!("parse_options() requires a subcommand") };
    func(args, prefix, &settings)
}
