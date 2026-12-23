//! Creating branches and setting up what they track. Ported from branch.c.

use crate::advice::{Advice, advice_enabled};
use crate::commit::lookup_commit_reference;
use crate::config::{
    ValuePattern, git_config_string, repo_config, repo_config_set_gently, repo_config_set_multivar_gently,
};
use crate::environment::{BranchTrack, RebaseSetup};
use crate::hash::ObjectId;
use crate::object_name::repo_get_oid_mb;
use crate::path::{file_exists, worktree_git_path};
use crate::refs::{
    REF_FORCE_CREATE_REFLOG, REF_NO_DEREF, RefValue, check_branch_ref, get_main_ref_store, repo_dwim_ref,
};
use crate::refspec::RefspecItem;
use crate::remote::{branch_get, for_each_remote};
use crate::repository::{
    Repository, git_path_merge_head, git_path_merge_labels, git_path_merge_mode, git_path_merge_msg, git_path_merge_rr,
    git_path_squash_msg, the_repository,
};
use crate::run_command::{ChildProcess, finish_command, prepare_other_repo_env, start_command};
use crate::stdio::exit;
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::{b, die_message_fmt};
use crate::worktree::{Worktree, get_worktrees};
use crate::wrapper::unlink;
use std::cell::OnceCell;

fn short_name(refname: &[u8]) -> &[u8] {
    refname.strip_prefix(b"refs/heads/").unwrap_or(refname)
}

fn should_setup_rebase(origin: Option<&[u8]>) -> bool {
    match the_repository().cfg().autorebase.get() {
        RebaseSetup::Never => false,
        RebaseSetup::Local => origin.is_none(),
        RebaseSetup::Remote => origin.is_some(),
        RebaseSetup::Always => true,
    }
}

/// `BRANCH_CONFIG_VERBOSE`
pub const BRANCH_CONFIG_VERBOSE: u32 = 1;

fn write_branch_config(local: &[u8], origin: Option<&[u8]>, remotes: &StringList, rebasing: bool) -> bool {
    let repo = the_repository();
    let key = |name: &str| xstrfmt!("branch.{}.{}", b(local), name);
    if repo_config_set_gently(repo, &key("remote"), Some(origin.unwrap_or(b"."))) < 0 {
        return false;
    }
    // We want to overwrite any existing config with all the branches in
    // "remotes". Override any existing config, then write our branches. If more
    // than one is provided, preserve what we've written so far.
    let merge = key("merge");
    repo_config_set_gently(repo, &merge, None) >= 0
        && remotes
            .strings()
            .all(|remote| repo_config_set_multivar_gently(repo, &merge, Some(remote), ValuePattern::Never, false) >= 0)
        && (!rebasing || repo_config_set_gently(repo, &key("rebase"), Some(b"true")) >= 0)
}

/// Installs upstream tracking configuration for a branch; specifically, adds
/// `branch.<name>.remote` and `branch.<name>.merge` entries.
///
/// `flag` contains flags for options; currently only `BRANCH_CONFIG_VERBOSE` is
/// checked.
///
/// `local` is the name of the branch whose configuration we're installing.
///
/// `origin` is the name of the remote owning the upstream branches. `None` means
/// the upstream branches are local to this repo.
///
/// `remotes` is a list of refs that are upstream of local.
fn install_branch_config_multiple_remotes(flag: u32, local: &[u8], origin: Option<&[u8]>, remotes: &StringList) -> i32 {
    let rebasing = should_setup_rebase(origin);
    if remotes.is_empty() {
        BUG!("must provide at least one remote for branch config");
    }
    if rebasing && remotes.len() > 1 {
        die!("cannot inherit upstream tracking configuration of multiple refs when rebasing is requested");
    }

    // If the new branch is trying to track itself, something has gone wrong. Warn
    // the user and don't proceed any further.
    if origin.is_none() && remotes.strings().any(|remote| remote.strip_prefix(b"refs/heads/") == Some(local)) {
        warning!("not setting branch '{}' as its own upstream", b(local));
        return 0;
    }

    let with_origin = |remote: &[u8]| match origin {
        Some(origin) => [origin, b"/", short_name(remote)].concat(),
        None => short_name(remote).to_vec(),
    };
    if !write_branch_config(local, origin, remotes, rebasing) {
        error!("unable to write upstream branch configuration");
        advise!(
            "\nAfter fixing the error cause you may try to fix up\n\
             the remote tracking information by invoking:"
        );
        if let [only] = remotes.items.as_slice() {
            advise!("  git branch --set-upstream-to={}", b(&with_origin(&only.string)));
        } else {
            advise!("  git config --add branch.\"{}\".remote {}", b(local), b(origin.unwrap_or(b".")));
            for remote in remotes.strings() {
                advise!("  git config --add branch.\"{}\".merge {}", b(local), b(remote));
            }
        }
        return -1;
    }

    if flag & BRANCH_CONFIG_VERBOSE != 0 {
        if let [only] = remotes.items.as_slice() {
            // Rebasing is only allowed in the case of a single upstream branch.
            let how = if rebasing { " by rebasing" } else { "" };
            printf!("branch '{}' set up to track '{}'{}.\n", b(local), b(&with_origin(&only.string)), how);
        } else {
            printf!("branch '{}' set up to track:\n", b(local));
            for remote in remotes.strings() {
                printf!("  {}\n", b(&with_origin(remote)));
            }
        }
    }
    0
}

/// Configures local branch `local` as downstream to branch `remote` from remote
/// `origin`. Returns 0 on success.
pub fn install_branch_config(flag: u32, local: &[u8], origin: Option<&[u8]>, remote: &[u8]) -> i32 {
    let mut remotes = StringList::new();
    remotes.append(remote);
    install_branch_config_multiple_remotes(flag, local, origin, &remotes)
}

/// The remote and the refs that `orig_ref` tracks.
fn inherit_tracking(orig_ref: &[u8]) -> Option<(Vec<u8>, StringList)> {
    let bare_ref = short_name(orig_ref);
    let branch = branch_get(Some(bare_ref));
    let Some(remote) = branch.and_then(|branch| branch.remote_name.borrow().clone()) else {
        warning!("asked to inherit tracking from '{}', but no remote is set", b(bare_ref));
        return None;
    };
    let mut srcs = StringList::new();
    for src in branch.iter().flat_map(|branch| branch.merge.borrow().clone()).filter_map(|merge| merge.src) {
        srcs.append(src);
    }
    if srcs.is_empty() {
        warning!("asked to inherit tracking from '{}', but no merge configuration is set", b(bare_ref));
        return None;
    }
    Some((remote, srcs))
}

/// The remotes that store something in `orig_ref`, and what that is for the
/// first one.
fn find_tracked_branch(orig_ref: &[u8]) -> (Vec<&'static [u8]>, Vec<u8>) {
    let mut remotes = Vec::new();
    let mut src = Vec::new();
    for_each_remote(&mut |remote| {
        let mut query = RefspecItem { dst: Some(orig_ref.to_vec()), ..Default::default() };
        if remote.find_tracking(&mut query) {
            if remotes.is_empty() {
                src = query.src.unwrap_or_default();
            }
            remotes.push(remote.name);
        }
        0
    });
    (remotes, src)
}

/// Used internally to set the branch.<new_ref>.{remote,merge} config
/// settings so that branch 'new_ref' tracks 'orig_ref'. Unlike
/// `dwim_and_setup_tracking()`, this does not do DWIM, i.e. "origin/main"
/// will not be expanded to "refs/remotes/origin/main", so it is not safe
/// for 'orig_ref' to be raw user input.
fn setup_tracking(new_ref: &[u8], orig_ref: &[u8], track: BranchTrack, quiet: bool) -> i32 {
    let config_flags = if quiet { 0 } else { BRANCH_CONFIG_VERBOSE };
    if track == BranchTrack::Never {
        BUG!("asked to set up tracking, but tracking is disallowed");
    }
    if track == BranchTrack::Inherit {
        let Some((remote, srcs)) = inherit_tracking(orig_ref) else { return 0 };
        return install_branch_config_multiple_remotes(config_flags, new_ref, Some(&remote), &srcs);
    }

    let (remotes, src) = find_tracked_branch(orig_ref);
    match remotes.as_slice() {
        // If ref is not remote, still use local. Otherwise, if no remote don't
        // track.
        [] => match track {
            BranchTrack::Always | BranchTrack::Explicit | BranchTrack::Override => {
                install_branch_config(config_flags, new_ref, None, orig_ref)
            }
            _ => 0,
        },
        // Only track if remote branch name matches.
        [_] if track == BranchTrack::Simple && src.strip_prefix(b"refs/heads/") != Some(new_ref) => 0,
        [remote] => install_branch_config(config_flags, new_ref, Some(remote), &src),
        _ => {
            let status = die_message_fmt(format_args!("not tracking: ambiguous information for ref '{}'", b(orig_ref)));
            if advice_enabled(Advice::AmbiguousFetchRefspec) {
                let mut remotes_advice = Vec::new();
                for remote in &remotes {
                    // TRANSLATORS: This is a line listing a remote with duplicate
                    // refspecs in the advice message below. For RTL languages
                    // you'll probably want to swap the "%s" and leading "  "
                    // space around.
                    addf!(remotes_advice, "  {}\n", b(remote));
                }
                // TRANSLATORS: The second argument is a \n-delimited list of
                // duplicate refspecs, composed above.
                advise!(
                    "There are multiple remotes whose fetch refspecs map to the remote\n\
                     tracking ref '{}':\n\
                     {}\n\
                     This is typically a configuration error.\n\
                     \n\
                     To support setting up tracking branches, ensure that\n\
                     different remotes' fetch refspecs map into different\n\
                     tracking namespaces.",
                    b(orig_ref),
                    b(&remotes_advice)
                );
            }
            exit(status)
        }
    }
}

/// `read_branch_desc()`: the configured description of a branch.
pub fn read_branch_desc(branch_name: &[u8]) -> Option<Vec<u8>> {
    let key = [b"branch.", branch_name, b".description"].concat();
    if let Ok(key) = std::str::from_utf8(&key) {
        return the_repository().config_get_string(key);
    }
    // The lookup only takes UTF-8, so go through all of it.
    let mut description = None;
    repo_config(Some(the_repository()), &mut |var, value, _| {
        if var == key {
            return git_config_string(&mut description, var, value);
        }
        0
    });
    description
}

/// Checks if `name` can be a valid name for a branch; dies otherwise. Returns
/// true if the named branch already exists. Fills `ref_` with the full refname
/// for the branch.
pub fn validate_branchname(name: &[u8], ref_: &mut Vec<u8>) -> bool {
    if !check_branch_ref(the_repository(), ref_, name) {
        let code = die_message_fmt(format_args!("'{}' is not a valid branch name", b(name)));
        advise_if_enabled!(Advice::RefSyntax, "See 'git help check-ref-format'");
        exit(code);
    }
    get_main_ref_store(the_repository()).ref_exists(ref_)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchCheckoutKind {
    Checkout,
    Rebase,
    Bisect,
    UpdateRef,
}

struct CheckedOutBranch {
    refname: Vec<u8>,
    path: Vec<u8>,
    kind: BranchCheckoutKind,
}

/// `wt_status_check_rebase()`, `wt_status_check_bisect()` and
/// `sequencer_get_update_refs_state()`, until wt-status.c and sequencer.c are
/// ported: without these files there is nothing to report.
fn branches_in_progress(wt: &Worktree) -> Vec<(Vec<u8>, BranchCheckoutKind)> {
    const STATES: [(&str, BranchCheckoutKind); 4] = [
        ("rebase-apply", BranchCheckoutKind::Rebase),
        ("rebase-merge", BranchCheckoutKind::Rebase),
        ("BISECT_LOG", BranchCheckoutKind::Bisect),
        ("rebase-merge/update-refs", BranchCheckoutKind::UpdateRef),
    ];
    for (file, _) in STATES {
        if file_exists(&worktree_git_path(wt.repo, wt.id.as_deref(), file)) {
            die!("not ported: finding the branches in use by an operation in progress ({})", file);
        }
    }
    Vec::new()
}

fn with_checked_out_branches<T>(f: impl FnOnce(&[CheckedOutBranch]) -> T) -> T {
    thread_local!(static CHECKED_OUT: OnceCell<Vec<CheckedOutBranch>> = const { OnceCell::new() });
    CHECKED_OUT.with(|cell| {
        f(cell.get_or_init(|| {
            let mut branches = Vec::new();
            for wt in get_worktrees(the_repository()).iter().filter(|wt| !wt.is_bare) {
                let head = wt.head_ref.clone().map(|head| (head, BranchCheckoutKind::Checkout));
                for (refname, kind) in head.into_iter().chain(branches_in_progress(wt)) {
                    branches.push(CheckedOutBranch { refname, path: wt.path.clone(), kind });
                }
            }
            branches
        }))
    })
}

/// If the branch at `refname` is currently checked out in a worktree, then
/// returns the path to that worktree.
pub fn branch_checked_out(refname: &[u8]) -> Option<Vec<u8>> {
    // Later entries win.
    with_checked_out_branches(|all| all.iter().rfind(|branch| branch.refname == refname).map(|br| br.path.clone()))
}

/// If the branch at `refname` is currently used for bisecting in a worktree,
/// then returns the path to that worktree.
pub fn branch_bisecting(refname: &[u8]) -> Option<Vec<u8>> {
    with_checked_out_branches(|all| {
        let mut bisecting = all.iter().filter(|branch| branch.kind == BranchCheckoutKind::Bisect);
        bisecting.find(|branch| branch.refname == refname).map(|branch| branch.path.clone())
    })
}

/// Checks if a branch `name` can be created as a new branch; dies otherwise.
/// `force` can be used when it is OK for the named branch already exists.
/// Returns true if the named branch already exists. Fills `ref_` with the full
/// refname for the branch.
pub fn validate_new_branchname(name: &[u8], ref_: &mut Vec<u8>, force: bool) -> bool {
    if !validate_branchname(name, ref_) {
        return false;
    }
    let short = b(short_name(ref_));
    if !force {
        die!("a branch named '{}' already exists", short);
    }
    if let Some(path) = branch_checked_out(ref_) {
        die!("cannot force update the branch '{}' used by worktree at '{}'", short, b(&path));
    }
    true
}

fn is_remote_tracking_branch(refname: &[u8]) -> bool {
    for_each_remote(&mut |remote| {
        let mut query = RefspecItem { dst: Some(refname.to_vec()), ..Default::default() };
        i32::from(remote.find_tracking(&mut query))
    }) != 0
}

const UPSTREAM_ADVICE: &str = "\n\
    If you are planning on basing your work on an upstream\n\
    branch that already exists at the remote, you may need to\n\
    run \"git fetch\" to retrieve it.\n\
    \n\
    If you are planning to push out a new local branch that\n\
    will track its remote counterpart, you may want to use\n\
    \"git push -u\" to set the upstream config as you push.";

/// DWIMs a user-provided ref to determine the starting point for a branch and
/// validates it, where:
///
///   - `r` is the repository to validate the branch for
///
///   - `start_name` is the ref that we would like to test. This is expanded with
///     DWIM and returned.
///
///   - `track` is the tracking mode of the new branch. If tracking is explicitly
///     requested, `start_name` must be a branch (because otherwise `start_name`
///     cannot be tracked)
///
/// Returns the object name of `start_name`, and its full, 'real' form e.g.
/// refs/heads/main instead of main, if it is a branch.
fn dwim_branch_start(r: &'static Repository, start_name: &[u8], track: BranchTrack) -> (ObjectId, Option<Vec<u8>>) {
    let explicit_tracking = matches!(track, BranchTrack::Explicit | BranchTrack::Override);
    let not_branch = || {
        die!("cannot set up tracking information; starting point '{}' is not a branch", b(start_name));
    };
    let Some(mut oid) = repo_get_oid_mb(r, start_name) else {
        if explicit_tracking {
            let code =
                die_message_fmt(format_args!("the requested upstream branch '{}' does not exist", b(start_name)));
            advise_if_enabled!(Advice::SetUpstreamFailure, "{}", UPSTREAM_ADVICE);
            exit(code);
        }
        die!("not a valid object name: '{}'", b(start_name));
    };

    let mut real_ref = None;
    match repo_dwim_ref(r, start_name, false) {
        // Not branching from any existing branch
        (0, _) if explicit_tracking => not_branch(),
        (0, _) => {}
        (1, found) => {
            // Unique completion -- good, only if it is a real branch
            if let Some((found_oid, name)) = found {
                oid = found_oid;
                if name.starts_with(b"refs/heads/") || is_remote_tracking_branch(&name) {
                    real_ref = Some(name);
                } else if explicit_tracking {
                    not_branch();
                }
            }
        }
        _ => die!("ambiguous object name: '{}'", b(start_name)),
    }

    match lookup_commit_reference(r, &oid) {
        Some(commit) => (commit.object.oid, real_ref),
        None => die!("not a valid branch point: '{}'", b(start_name)),
    }
}

/// How to create a branch; the arguments of `create_branch()`.
#[derive(Clone, Copy, Debug)]
pub struct CreateBranch {
    /// Enables overwriting an existing (non-head) branch.
    pub force: bool,
    /// When enabled with `force`, allows the currently checked out (head) branch
    /// to be overwritten.
    pub clobber_head_ok: bool,
    /// Creates a reflog for the branch.
    pub reflog: bool,
    /// Suppresses tracking information.
    pub quiet: bool,
    /// Causes the new branch to be configured to merge the remote branch that
    /// the starting point is a tracking branch for (if any).
    pub track: BranchTrack,
    /// Causes the branch to be validated but not created.
    pub dry_run: bool,
}

/// Creates the branch `name` that starts from `start_name`.
///
/// Returns 0 on success, or -1 if the tracking configuration could not be
/// written.
pub fn create_branch(r: &'static Repository, name: &[u8], start_name: &[u8], o: &CreateBranch) -> i32 {
    if o.track == BranchTrack::Override {
        BUG!("'track' cannot be BRANCH_TRACK_OVERRIDE. Did you mean to call dwim_and_setup_tracking()?");
    }
    if o.clobber_head_ok && !o.force {
        BUG!("'clobber_head_ok' can only be used with 'force'");
    }
    let mut ref_ = Vec::new();
    let forcing = if o.clobber_head_ok {
        validate_branchname(name, &mut ref_)
    } else {
        validate_new_branchname(name, &mut ref_, o.force)
    };

    let (oid, real_ref) = dwim_branch_start(r, start_name, o.track);
    if o.dry_run {
        return 0;
    }

    let flags = if o.reflog { REF_FORCE_CREATE_REFLOG } else { 0 };
    let what = if forcing { "Reset to" } else { "Created from" };
    let msg = xstrfmt!("branch: {} {}", what, b(start_name));
    let null = oid.algo().null_oid();
    let old = (!forcing).then_some(RefValue::Oid(&null));
    let mut err = Vec::new();
    let mut transaction = get_main_ref_store(the_repository()).transaction_begin(0);
    if transaction.update(&ref_, Some(RefValue::Oid(&oid)), old, flags, Some(&msg), &mut err).is_err()
        || transaction.commit(&mut err).is_err()
    {
        die!("{}", b(&err));
    }

    match real_ref {
        Some(real_ref) if o.track != BranchTrack::Never => {
            setup_tracking(short_name(&ref_), &real_ref, o.track, o.quiet)
        }
        _ => 0,
    }
}

/// Sets branch.<new_ref>.{remote,merge} config settings such that `new_ref`
/// tracks `orig_ref` according to the specified tracking mode. `orig_ref` will be
/// expanded with DWIM so that the config settings are in the correct format e.g.
/// "refs/remotes/origin/main" instead of "origin/main".
///
/// Returns 0 on success, or -1 if the tracking configuration could not be
/// written.
pub fn dwim_and_setup_tracking(
    r: &'static Repository,
    new_ref: &[u8],
    orig_ref: &[u8],
    track: BranchTrack,
    quiet: bool,
) -> i32 {
    let (_, real_orig_ref) = dwim_branch_start(r, orig_ref, track);
    setup_tracking(new_ref, &real_orig_ref.unwrap_or_default(), track, quiet)
}

/// `struct submodule_tree_entry`: a submodule recorded in a tree.
struct SubmoduleTreeEntry {
    name: Vec<u8>,
    oid: ObjectId,
    /// `None` if it is not there.
    repo: Option<&'static Repository>,
}

/// `submodules_of_tree()` of submodule-config.c, which is not ported yet.
fn submodules_of_tree(_r: &'static Repository, treeish: &ObjectId) -> Vec<SubmoduleTreeEntry> {
    die!("not ported: finding the active submodules of the tree {}", treeish);
}

/// Creates a branch in a submodule by calling `create_branches_recursively()` in
/// a child process. The child process is necessary because
/// `install_branch_config_multiple_remotes()` (which is called by
/// `setup_tracking()`) does not support writing configs to submodules.
fn submodule_create_branch(
    repo: &'static Repository,
    submodule: &SubmoduleTreeEntry,
    name: &[u8],
    tracking_name: Option<&[u8]>,
    o: &CreateBranch,
) -> i32 {
    let mut child = ChildProcess { git_cmd: true, err: -1, stdout_to_stderr: true, ..Default::default() };
    prepare_other_repo_env(&mut child.env, repo.git_dir());
    // This is indirectly invoked by "git branch", but we cannot invoke "git
    // branch" in the child process. "git branch" accepts a branch name and start
    // point, where the start point is assumed to provide both the OID and the
    // branch to use for tracking. But when recursing through submodules, they
    // need to be specified separately (see create_branches_recursively()).
    let mut push = |arg: &[u8]| child.args.push(arg.to_vec());
    push(b"submodule--helper");
    push(b"create-branch");
    for (set, arg) in
        [(o.dry_run, "--dry-run"), (o.force, "--force"), (o.quiet, "--quiet"), (o.reflog, "--create-reflog")]
    {
        if set {
            push(arg.as_bytes());
        }
    }
    match o.track {
        BranchTrack::Never => push(b"--no-track"),
        BranchTrack::Always | BranchTrack::Explicit => push(b"--track=direct"),
        BranchTrack::Override => BUG!("BRANCH_TRACK_OVERRIDE cannot be used when creating a branch."),
        BranchTrack::Inherit => push(b"--track=inherit"),
        // The defaults for "git checkout" and "git branch", and the one that is
        // config-driven only. Do not pass --track.
        BranchTrack::Unspecified | BranchTrack::Remote | BranchTrack::Simple => {}
    }
    push(name);
    push(submodule.oid.to_string().as_bytes());
    if let Some(tracking_name) = tracking_name {
        push(tracking_name);
    }

    let ret = start_command(&mut child);
    if ret != 0 {
        return ret;
    }
    let ret = finish_command(&mut child);
    let mut child_err = Vec::new();
    strbuf::read(&mut child_err, child.err, 0);
    let mut out = Vec::new();
    strbuf::add_lines(&mut out, &xstrfmt!("submodule '{}': ", b(&submodule.name)), &child_err);
    if ret != 0 {
        eprintf!("{}", b(&out));
    } else {
        printf!("{}", b(&out));
    }
    ret
}

/// Creates a new branch in a repository and its submodules (and its
/// submodules, recursively). The parameters are mostly analogous to
/// those of `create_branch()` except for `start_name`, which is represented
/// by two different parameters:
///
/// - `start_committish` is the commit-ish, in repository `r`, that determines
///   which commits the branches will point to. The superproject branch
///   will point to the commit of `start_committish` and the submodule
///   branches will point to the gitlink commit oids in `start_committish`'s
///   tree.
///
/// - `tracking_name` is the name of the ref, in repository `r`, that will be
///   used to set up tracking information. This value is propagated to
///   all submodules, which will evaluate the ref using their own ref
///   stores. If `None`, this defaults to `start_committish`.
///
/// When this function is called on the superproject, `start_committish`
/// can be any user-provided ref and `tracking_name` can be `None` (similar
/// to `create_branch()`). But when recursing through submodules,
/// `start_committish` is the plain gitlink commit oid. Since the oid cannot
/// be used for tracking information, `tracking_name` is propagated and
/// used for tracking instead.
pub fn create_branches_recursively(
    r: &'static Repository,
    name: &[u8],
    start_committish: &[u8],
    tracking_name: Option<&[u8]>,
    o: &CreateBranch,
) {
    // Perform dwim on start_committish to get super_oid and branch_point.
    let (super_oid, branch_point) = dwim_branch_start(r, start_committish, BranchTrack::Never);
    // If we were not given an explicit name to track, then assume we are at the
    // top level and, just like the non-recursive case, the tracking name is the
    // branch point.
    let tracking_name = tracking_name.or(branch_point.as_deref());

    let submodules = submodules_of_tree(r, &super_oid);
    let create_in_submodules = |dry_run| {
        for submodule in &submodules {
            let Some(repo) = submodule.repo else {
                let code =
                    die_message_fmt(format_args!("submodule '{}': unable to find submodule", b(&submodule.name)));
                if advice_enabled(Advice::SubmodulesNotUpdated) {
                    advise!(
                        "You may try updating the submodules using 'git checkout --no-recurse-submodules {} && git submodule update --init'",
                        b(start_committish)
                    );
                }
                exit(code);
            };
            if submodule_create_branch(repo, submodule, name, tracking_name, &CreateBranch { dry_run, ..*o }) != 0 {
                die!("submodule '{}': cannot create branch '{}'", b(&submodule.name), b(name));
            }
        }
    };
    // Before creating any branches, first check that the branch can be created in
    // every submodule.
    create_in_submodules(true);

    let here = CreateBranch { clobber_head_ok: false, track: BranchTrack::Never, ..*o };
    create_branch(r, name, start_committish, &here);
    if o.dry_run {
        return;
    }
    // NEEDSWORK If tracking was set up in the superproject but not the submodule,
    // users might expect "git branch --recurse-submodules" to fail or give a
    // warning, but this is not yet implemented because it is tedious to determine
    // whether or not tracking was set up in the superproject.
    if o.track != BranchTrack::Never && setup_tracking(name, tracking_name.unwrap_or_default(), o.track, o.quiet) != 0 {
        exit(1);
    }
    create_in_submodules(false);
}

/// `sequencer_post_commit_cleanup()` and `save_autostash_ref()`, until
/// sequencer.c is ported: they only act if these refs exist.
fn require_no_sequencer_refs(r: &'static Repository, names: &[&str]) {
    for name in names {
        if get_main_ref_store(r).ref_exists(name.as_bytes()) {
            die!("not ported: cleaning up the state of the sequencer ({})", name);
        }
    }
}

fn do_remove_merge_branch_state(r: &'static Repository, flags: u32) {
    unlink(git_path_merge_head(r));
    if flags & REMOVE_BRANCH_STATE_PRESERVE_CONFLICT_LABELS == 0 {
        unlink(git_path_merge_labels(r));
    }
    unlink(git_path_merge_rr(r));
    unlink(git_path_merge_msg(r));
    unlink(git_path_merge_mode(r));
    get_main_ref_store(r).delete_ref(Some(b""), b"AUTO_MERGE", None, REF_NO_DEREF);
}

/// Removes information about the merge state on the current branch. (E.g.,
/// MERGE_HEAD)
pub fn remove_merge_branch_state(r: &'static Repository) {
    require_no_sequencer_refs(r, &["MERGE_AUTOSTASH"]);
    do_remove_merge_branch_state(r, 0);
}

pub const REMOVE_BRANCH_STATE_VERBOSE: u32 = 1 << 0;
pub const REMOVE_BRANCH_STATE_PRESERVE_CONFLICT_LABELS: u32 = 1 << 1;

/// Removes information about the state of working on the current branch. (E.g.,
/// MERGE_HEAD)
pub fn remove_branch_state(r: &'static Repository, flags: u32) {
    require_no_sequencer_refs(r, &["CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_AUTOSTASH"]);
    unlink(git_path_squash_msg(r));
    do_remove_merge_branch_state(r, flags);
}

/// Checks if a branch is checked out in the main worktree or any linked worktree
/// and dies (with a message describing its checkout location) if it is.
pub fn die_if_checked_out(branch: &[u8], ignore_current_worktree: bool) {
    for wt in get_worktrees(the_repository()) {
        if !(wt.is_current && ignore_current_worktree) && wt.is_shared_symref(b"HEAD", branch) {
            die!("'{}' is already used by worktree at '{}'", b(short_name(branch)), b(&wt.path));
        }
    }
}
