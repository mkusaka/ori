//! The Scalar command-line interface. Ported from scalar.c.

use crate::abspath::{absolute_path, is_dir_sep, is_directory, offset_1st_component, realpath_forgiving};
use crate::config::{
    ValuePattern, config_error_nonbool, git_config_push_parameter, repo_config, repo_config_set_gently,
    repo_config_set_multivar_in_file_gently,
};
use crate::dir::{dir_inside_of, remove_dir_recursively};
use crate::fsmonitor_ipc;
use crate::fsmonitor_settings::FsmonitorReason;
use crate::help::get_version_info;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::opt_verbose;
use crate::path::repo_git_path;
use crate::refs::repo_default_branch_name;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, pipe_command, run_command};
use crate::setup::{DiscoveryResult, discover_git_directory_reason, is_nonbare_repository_dir, setup_git_directory};
use crate::simple_ipc::IpcActiveState;
use crate::strbuf;
use crate::trace2;
use crate::usage::{b, errno};
use crate::wrapper::{chdir, getcwd, xgetcwd};
use std::cell::{Cell, RefCell};

fn chdir_or_die(path: &[u8]) {
    if chdir(path) < 0 {
        die_errno!("could not switch to '{}'", b(path));
    }
}

/// Enters the worktree of the enlistment in `args`, by default the current
/// directory, and sets up its repository. Returns the root of the enlistment.
fn setup_enlistment_directory(args: &[Vec<u8>], usage: &[impl AsRef<[u8]>], options: &[Opt<'_>]) -> Vec<u8> {
    let r = the_repository();
    if r.has_git_dir() {
        BUG!("gitdir already set up?!?");
    }

    if args.len() > 1 {
        usage_with_options(usage, options);
    }

    // find the worktree, determine its corresponding root
    let mut path = if let Some(arg) = args.first() {
        let path = absolute_path(arg);
        if !is_directory(&path) {
            die!("'{}' does not exist", b(&path));
        }
        chdir_or_die(&path);
        path
    } else {
        getcwd().unwrap_or_else(|| die!("need a working directory"))
    };

    strbuf::trim_trailing_dir_sep(&mut path);

    // check if currently in enlistment root with src/ workdir
    let src = [&path[..], b"/src"].concat();
    let enlistment_is_repo_parent = is_nonbare_repository_dir(&src);
    if enlistment_is_repo_parent {
        chdir_or_die(&src);
    }

    setup_git_directory(r);

    let worktree = worktree_or_die();
    if enlistment_is_repo_parent { path } else { worktree.to_vec() }
}

fn worktree_or_die() -> &'static [u8] {
    the_repository().work_tree().unwrap_or_else(|| die!("Scalar enlistments require a worktree"))
}

fn run_git(args: &[&[u8]]) -> i32 {
    let mut cmd = ChildProcess::new();
    cmd.args(args);
    cmd.git_cmd = true;
    run_command(&mut cmd)
}

fn set_scalar_config(r: &'static Repository, key: &str, value: &str) -> i32 {
    let file = repo_git_path(r, "config");
    repo_config_set_multivar_in_file_gently(
        r,
        Some(&file),
        key.as_bytes(),
        Some(value.as_bytes()),
        ValuePattern::Any,
        Some(b" # set by scalar"),
        false,
    )
}

fn set_config_if_missing(r: &'static Repository, key: &str, value: &str, overwrite: bool) -> i32 {
    if overwrite || r.config_get_string(key).is_none() {
        trace2::data_string("scalar", Some(r), key, "created");
        set_scalar_config(r, key, value)
    } else {
        trace2::data_string("scalar", Some(r), key, "exists");
        0
    }
}

/// The systems with a listener; see fsmonitor_daemon.
const FSMONITOR_IS_SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

fn have_fsmonitor_support(r: &'static Repository) -> bool {
    FSMONITOR_IS_SUPPORTED && r.fsmonitor_reason() == FsmonitorReason::Ok
}

/// Key and value of the recommended settings.
///
/// Be sure to update Documentation/scalar.adoc if you add, update,
/// or remove any of these recommended settings.
const RECOMMENDED_CONFIG: &[(&str, &str)] = &[
    ("am.keepCR", "true"),
    ("commitGraph.changedPaths", "true"),
    ("commitGraph.generationVersion", "1"),
    ("core.autoCRLF", "false"),
    ("core.logAllRefUpdates", "true"),
    ("core.safeCRLF", "false"),
    ("credential.https://dev.azure.com.useHttpPath", "true"),
    ("feature.experimental", "false"),
    ("feature.manyFiles", "false"),
    ("fetch.showForcedUpdates", "false"),
    ("fetch.unpackLimit", "1"),
    ("fetch.writeCommitGraph", "false"),
    ("gc.auto", "0"),
    ("gui.GCWarning", "false"),
    ("index.skipHash", "true"),
    ("index.threads", "true"),
    ("index.version", "4"),
    ("merge.renames", "true"),
    ("merge.stat", "false"),
    ("pack.useBitmaps", "false"),
    ("pack.usePathWalk", "true"),
    ("receive.autoGC", "false"),
    ("status.aheadBehind", "false"),
    // platform-specific
    ("core.untrackedCache", "true"),
];

/// `overwrite_on_reconfigure`: fix a previous setting.
const OVERWRITE_ON_RECONFIGURE: &str = "index.skipHash";

fn set_recommended_config(r: &'static Repository, reconfigure: bool) -> i32 {
    let fsmonitor = std::iter::once_with(|| have_fsmonitor_support(r).then_some(("core.fsmonitor", "true"))).flatten();
    for (key, value) in RECOMMENDED_CONFIG.iter().copied().chain(fsmonitor) {
        if set_config_if_missing(r, key, value, reconfigure && key == OVERWRITE_ON_RECONFIGURE) != 0 {
            return error!("could not configure {}={}", key, value);
        }
    }

    // The `log.excludeDecoration` setting is special because it allows
    // for multiple values.
    if set_config_if_missing(r, "log.excludeDecoration", "refs/prefetch/*", false) != 0 {
        return error!("could not configure log.excludeDecoration");
    }
    0
}

/// Enable or disable the maintenance mode for the current repository:
///
/// * If 'enable' is true, run 'git maintenance start'.
/// * If 'enable' is false, run 'git maintenance unregister --force'.
fn toggle_maintenance(enable: bool) -> i32 {
    if enable { run_git(&[b"maintenance", b"start"]) } else { run_git(&[b"maintenance", b"unregister", b"--force"]) }
}

fn add_or_remove_enlistment(add: bool) -> i32 {
    let worktree = worktree_or_die();
    let res = run_git(&[b"config", b"--global", b"--get", b"--fixed-value", b"scalar.repo", worktree]);

    // If we want to add and the setting is already there, then do nothing.
    // If we want to remove and the setting is not there, then do nothing.
    if add == (res == 0) {
        return 0;
    }

    let (action, fixed): (&[u8], &[u8]) =
        if add { (b"--add", b"--no-fixed-value") } else { (b"--unset", b"--fixed-value") };
    run_git(&[b"config", b"--global", action, fixed, b"scalar.repo", worktree])
}

fn start_fsmonitor_daemon() -> i32 {
    if fsmonitor_ipc::get_state() != IpcActiveState::Listening {
        return run_git(&[b"fsmonitor--daemon", b"start"]);
    }
    0
}

fn stop_fsmonitor_daemon() -> i32 {
    if fsmonitor_ipc::get_state() == IpcActiveState::Listening {
        return run_git(&[b"fsmonitor--daemon", b"stop"]);
    }
    0
}

/// Register the current directory as a Scalar enlistment, and set the
/// recommended configuration.
///
/// * If 'maintenance' is true, then enable background maintenance.
/// * If 'maintenance' is false, then leave background maintenance as it is
///   currently configured.
fn register_dir(maintenance: bool) -> i32 {
    let r = the_repository();
    if add_or_remove_enlistment(true) != 0 {
        return error!("could not add enlistment");
    }

    if set_recommended_config(r, false) != 0 {
        return error!("could not set recommended config");
    }

    if maintenance && toggle_maintenance(true) != 0 {
        warning!("could not toggle maintenance");
    }

    if have_fsmonitor_support(r) && start_fsmonitor_daemon() != 0 {
        return error!("could not start the FSMonitor daemon");
    }
    0
}

fn unregister_dir() -> i32 {
    let mut res = 0;

    if toggle_maintenance(false) != 0 {
        res = error!("could not turn off maintenance");
    }

    if add_or_remove_enlistment(false) != 0 {
        res = error!("could not remove enlistment");
    }
    res
}

/// Expects a `<key>=<value>` argument; without a value the setting is removed.
fn set_config(setting: &[u8]) -> i32 {
    let mut parts = setting.splitn(2, |&c| c == b'=');
    let key = parts.next().unwrap_or_default();
    repo_config_set_gently(the_repository(), key, parts.next())
}

fn git_output(args: &[&[u8]]) -> Option<Vec<u8>> {
    let mut cp = ChildProcess::new();
    cp.git_cmd = true;
    cp.args(args);
    let mut out = Vec::new();
    (pipe_command(&mut cp, None, Some((&mut out, 0)), None) == 0).then_some(out)
}

fn remote_default_branch(url: &[u8]) -> Option<Vec<u8>> {
    if let Some(out) = git_output(&[b"ls-remote", b"--symref", url, b"HEAD"]) {
        let head = out
            .split(|&c| c == b'\n')
            .find_map(|line| line.strip_prefix(b"ref: ").and_then(|line| line.strip_suffix(b"\tHEAD")));
        if let Some(head) = head {
            let branch = head.strip_prefix(b"refs/heads/");
            if branch.is_none() {
                error!("remote HEAD is not a branch: '{}'", b(head));
            }
            return branch.map(<[u8]>::to_vec);
        }
    }
    warning!("failed to get default branch name from remote; using local default");

    if let Some(mut out) = git_output(&[b"symbolic-ref", b"--short", b"HEAD"]) {
        strbuf::trim(&mut out);
        return Some(out);
    }

    error!("failed to get default branch name");
    None
}

fn delete_enlistment(enlistment: &[u8]) -> i32 {
    if unregister_dir() != 0 {
        return error!("failed to unregister repository");
    }

    // Change the current directory to one outside of the enlistment so
    // that we may delete everything underneath it.
    let offset = offset_1st_component(enlistment);
    let sep = enlistment[offset..].iter().rposition(|&c| is_dir_sep(c));
    let parent = &enlistment[..offset + sep.unwrap_or(0)];
    if chdir(parent) < 0 {
        return error_errno!("could not switch to '{}'", b(parent));
    }

    if have_fsmonitor_support(the_repository()) && stop_fsmonitor_daemon() != 0 {
        return error!("failed to stop the FSMonitor daemon");
    }

    if remove_dir_recursively(enlistment, 0) != 0 {
        return error!("failed to delete enlistment directory");
    }
    0
}

fn cmd_clone(mut args: Vec<Vec<u8>>) -> i32 {
    let branch: RefCell<OptString> = RefCell::default();
    let [full_clone, single_branch] = [const { Cell::new(false) }; 2];
    let [src, tags, maintenance] = [const { Cell::new(true) }; 3];
    let show_progress: &[u8] = if isatty(2) { b"--progress" } else { b"--no-progress" };
    let options = [
        opt_string(b'b', "branch", &branch, "<branch>", "branch to checkout after clone"),
        opt_bool(0, "full-clone", &full_clone, "when cloning, create full working directory"),
        opt_bool(0, "single-branch", &single_branch, "only download metadata for the branch that will be checked out"),
        opt_bool(0, "src", &src, "create repository within 'src' directory"),
        opt_bool(0, "tags", &tags, "specify if tags should be fetched during clone"),
        opt_bool(0, "maintenance", &maintenance, "specify if background maintenance should be enabled"),
    ];
    let usage = ["scalar clone [--single-branch] [--branch <main-branch>] [--full-clone]\n\
         \t[--[no-]src] [--[no-]tags] [--[no-]maintenance] <url> [<enlistment>]"];

    parse_options(&mut args, None, &options, &usage, 0);

    let (url, enlistment) = match &args[..] {
        [url, enlistment] => (url, &enlistment[..]),
        [url] => {
            // Strip trailing slashes, if any
            let mut name = &url[..];
            while let Some(stripped) = name.strip_suffix(b"/") {
                name = stripped;
            }
            // Strip suffix `.git`, if any
            name = name.strip_suffix(b".git").unwrap_or(name);

            let Some(sep) = name.iter().rposition(|&c| is_dir_sep(c)) else {
                die!("cannot deduce worktree name from '{}'", b(url));
            };
            (url, &name[sep + 1..])
        }
        _ => usage_msg_opt(format_args!("You must specify a repository to clone."), &usage, &options),
    };

    if is_directory(enlistment) {
        die!("directory '{}' exists already", b(enlistment));
    }

    let dir = if src.get() { [enlistment, b"/src"].concat() } else { enlistment.to_vec() };

    let r = the_repository();
    let branch = branch.take();
    let initial = branch.clone().unwrap_or_else(|| repo_default_branch_name(r, true));
    let res = run_git(&[b"-c", &[b"init.defaultBranch=", &initial[..]].concat(), b"init", b"--", &dir]);
    if res != 0 {
        return res;
    }

    if chdir(&dir) < 0 {
        return error_errno!("could not switch to '{}'", b(&dir));
    }

    setup_git_directory(r);

    // common-main already logs `argv`
    trace2::def_repo(r);

    let Some(branch) = branch.or_else(|| remote_default_branch(url)) else {
        return error!("failed to get default branch for '{}'", b(url));
    };

    let fetched = if single_branch.get() { &branch[..] } else { b"*" };
    if set_config(&[b"remote.origin.url=", &url[..]].concat()) != 0
        || set_config(&xstrfmt!("remote.origin.fetch=+refs/heads/{0}:refs/remotes/origin/{0}", b(fetched))) != 0
        || set_config(b"remote.origin.promisor=true") != 0
        || set_config(b"remote.origin.partialCloneFilter=blob:none") != 0
    {
        return error!("could not configure remote in '{}'", b(&dir));
    }

    if !tags.get() && set_config(b"remote.origin.tagOpt=--no-tags") != 0 {
        return error!("could not disable tags in '{}'", b(&dir));
    }

    if !full_clone.get() {
        let res = run_git(&[b"sparse-checkout", b"init", b"--cone"]);
        if res != 0 {
            return res;
        }
    }

    if set_recommended_config(r, false) != 0 {
        return error!("could not configure '{}'", b(&dir));
    }

    let fetch: [&[u8]; 5] = [b"fetch", b"--quiet", show_progress, b"origin", b"--no-tags"];
    if run_git(&fetch[..if tags.get() { 4 } else { 5 }]) != 0 {
        warning!("partial clone failed; attempting full clone");

        if set_config(b"remote.origin.promisor") != 0 || set_config(b"remote.origin.partialCloneFilter") != 0 {
            return error!("could not configure for full clone");
        }

        let res = run_git(&fetch[..4]);
        if res != 0 {
            return res;
        }
    }

    let res = set_config(&xstrfmt!("branch.{}.remote=origin", b(&branch)));
    if res != 0 {
        return res;
    }
    let res = set_config(&xstrfmt!("branch.{0}.merge=refs/heads/{0}", b(&branch)));
    if res != 0 {
        return res;
    }

    let res = run_git(&[b"checkout", b"-f", b"-t", &[b"origin/", &branch[..]].concat()]);
    if res != 0 {
        return res;
    }

    // If --no-maintenance, then skip maintenance command entirely.
    register_dir(maintenance.get())
}

fn cmd_diagnose(mut args: Vec<Vec<u8>>) -> i32 {
    let usage = ["scalar diagnose [<enlistment>]"];
    parse_options(&mut args, None, &[], &usage, 0);

    let mut diagnostics_root = setup_enlistment_directory(&args, &usage, &[]);
    diagnostics_root.extend_from_slice(b"/.scalarDiagnostics");

    run_git(&[b"diagnose", b"--mode=all", b"-s", b"%Y%m%d_%H%M%S", b"-o", &diagnostics_root])
}

fn cmd_list(args: Vec<Vec<u8>>) -> i32 {
    if args.len() != 1 {
        die!("`scalar list` does not take arguments");
    }

    if run_git(&[b"config", b"--global", b"--get-all", b"scalar.repo"]) < 0 {
        return -1;
    }
    0
}

fn cmd_register(mut args: Vec<Vec<u8>>) -> i32 {
    let maintenance = Cell::new(true);
    let options = [opt_bool(0, "maintenance", &maintenance, "specify if background maintenance should be enabled")];
    let usage = ["scalar register [--[no-]maintenance] [<enlistment>]"];

    parse_options(&mut args, None, &options, &usage, 0);

    setup_enlistment_directory(&args, &usage, &options);

    // If --no-maintenance, then leave maintenance as-is.
    register_dir(maintenance.get())
}

fn get_scalar_repos() -> Vec<Vec<u8>> {
    let mut list = Vec::new();
    repo_config(Some(the_repository()), &mut |key, value, _| {
        if key == b"scalar.repo" {
            let Some(value) = value else { return config_error_nonbool(key) };
            list.push(value.to_vec());
        }
        0
    });
    list
}

fn remove_deleted_enlistment(path: &[u8]) -> i32 {
    let path = realpath_forgiving(path);
    let mut res = 0;
    for key in [&b"scalar.repo"[..], b"maintenance.repo"] {
        if run_git(&[b"config", b"--global", b"--unset", b"--fixed-value", key, &path]) < 0 {
            res = -1;
        }
    }
    res
}

/// Configures the enlistment in the current directory, `dir`, again. Returns
/// whether that worked.
fn reconfigure(dir: &[u8], maintenance: Option<bool>) -> bool {
    let (reason, commondir, gitdir) = discover_git_directory_reason();
    let mut succeeded = false;
    match reason {
        DiscoveryResult::InvalidOwnership => {
            warning!("repository at '{}' has different owner", b(dir));
            return false;
        }
        DiscoveryResult::InvalidGitfile | DiscoveryResult::InvalidFormat => {
            warning!("repository at '{}' has a format issue", b(dir));
            return false;
        }
        DiscoveryResult::Discovered => succeeded = true,
        _ => warning!("repository not found in '{}'", b(dir)),
    }

    the_repository().config_clear();

    let r = Repository::alloc();
    if !r.init(&gitdir, Some(&commondir)) {
        return succeeded;
    }

    // Any result that is not negative counts.
    succeeded |= set_recommended_config(r, true) >= 0;
    if let Some(maintenance) = maintenance {
        succeeded |= toggle_maintenance(maintenance) >= 0;
    }
    succeeded
}

fn cmd_reconfigure(mut args: Vec<Vec<u8>>) -> i32 {
    let all = Cell::new(false);
    let maintenance_str: RefCell<OptString> = RefCell::default();
    let options = [
        opt_bool(b'a', "all", &all, "reconfigure all registered enlistments"),
        opt_string(
            0,
            "maintenance",
            &maintenance_str,
            "(enable|disable|keep)",
            "signal how to adjust background maintenance",
        ),
    ];
    let usage = ["scalar reconfigure [--maintenance=(enable|disable|keep)] [--all | <enlistment>]"];

    parse_options(&mut args, None, &options, &usage, 0);

    if !all.get() {
        setup_enlistment_directory(&args, &usage, &options);
        return set_recommended_config(the_repository(), true);
    }

    if !args.is_empty() {
        usage_msg_opt(format_args!("--all or <enlistment>, but not both"), &usage, &options);
    }

    // Enable maintenance by default.
    let maintenance = match maintenance_str.borrow().as_deref() {
        None | Some(b"enable") => Some(true),
        Some(b"disable") => Some(false),
        Some(b"keep") => None,
        Some(mode) => die!("unknown mode for --maintenance option: {}", b(mode)),
    };

    let mut res = 0;
    for dir in get_scalar_repos() {
        let succeeded = if chdir(&dir) == 0 {
            reconfigure(&dir, maintenance)
        } else if errno() != libc::ENOENT {
            warning_errno!("could not switch to '{}'", b(&dir));
            false
        } else if remove_deleted_enlistment(&dir) != 0 {
            error!("could not remove stale scalar.repo '{}'", b(&dir));
            false
        } else {
            warning!("removed stale scalar.repo '{}'", b(&dir));
            true
        };

        if !succeeded {
            res = -1;
            warning!(
                "to unregister this repository from Scalar, run\n\
                 \tgit config --global --unset --fixed-value scalar.repo \"{}\"",
                b(&dir)
            );
        }
    }
    res
}

fn cmd_run(mut args: Vec<Vec<u8>>) -> i32 {
    const TASKS: [(&str, &str); 4] = [
        ("commit-graph", "commit-graph"),
        ("fetch", "prefetch"),
        ("loose-objects", "loose-objects"),
        ("pack-files", "incremental-repack"),
    ];
    let mut usage = String::from("scalar run <task> [<enlistment>]\nTasks:\n\tconfig\n");
    for (name, _) in TASKS {
        usage.push_str(&format!("\t{name}\n"));
    }
    let usage = [usage];

    parse_options(&mut args, None, &[], &usage, 0);

    let Some((name, args)) = args.split_first() else { usage_with_options(&usage, &[]) };
    let config = name == b"all" || name == b"config";
    let tasks = if name == b"all" {
        &TASKS[..]
    } else if config {
        &[]
    } else if let Some(i) = TASKS.iter().position(|(task, _)| task.as_bytes() == name) {
        &TASKS[i..=i]
    } else {
        error!("no such task: '{}'", b(name));
        usage_with_options(&usage, &[]);
    };

    setup_enlistment_directory(args, &usage, &[]);

    if config && register_dir(true) != 0 {
        return -1;
    }
    for (_, task) in tasks {
        if run_git(&[b"maintenance", b"run", b"--task", task.as_bytes()]) != 0 {
            return -1;
        }
    }
    0
}

fn cmd_unregister(mut args: Vec<Vec<u8>>) -> i32 {
    let usage = ["scalar unregister [<enlistment>]"];
    parse_options(&mut args, None, &[], &usage, 0);

    // Be forgiving when the enlistment or worktree does not even exist any
    // longer; This can be the case if a user deleted the worktree by
    // mistake and _still_ wants to unregister the thing.
    if let [dir] = &args[..] {
        let paths = [[&dir[..], b"/src"].concat(), dir.clone()];
        if !paths.iter().any(|path| is_directory(&[&path[..], b"/.git"].concat())) {
            // remove possible matching registrations
            let failed = paths.map(|path| remove_deleted_enlistment(&path) != 0);
            return i32::from(failed == [true; 2]);
        }
    }

    setup_enlistment_directory(&args, &usage, &[]);

    unregister_dir()
}

fn cmd_delete(mut args: Vec<Vec<u8>>) -> i32 {
    let cwd = xgetcwd();
    let usage = ["scalar delete <enlistment>"];
    parse_options(&mut args, None, &[], &usage, 0);

    if args.len() != 1 {
        usage_with_options(&usage, &[]);
    }

    let enlistment = setup_enlistment_directory(&args, &usage, &[]);

    if dir_inside_of(&cwd, &enlistment).is_some() {
        return error!("refusing to delete current working directory");
    }
    the_repository().objects().close();
    delete_enlistment(&enlistment)
}

fn cmd_help(mut args: Vec<Vec<u8>>) -> i32 {
    let usage = ["scalar help"];
    parse_options(&mut args, None, &[], &usage, 0);

    if !args.is_empty() {
        usage_with_options(&usage, &[]);
    }

    run_git(&[b"help", b"scalar"])
}

fn cmd_version(mut args: Vec<Vec<u8>>) -> i32 {
    let verbose = Cell::new(0);
    let build_options = Cell::new(false);
    let options = [
        opt_verbose(&verbose, "include Git version"),
        opt_bool(0, "build-options", &build_options, "include Git's build options"),
    ];
    let usage = ["scalar verbose [-v | --verbose] [--build-options]"];
    parse_options(&mut args, None, &options, &usage, 0);

    if !args.is_empty() {
        usage_with_options(&usage, &options);
    }

    let mut buf = Vec::new();
    get_version_info(&mut buf, build_options.get());
    eprintf!("{}\n", b(&buf));
    0
}

type Command = fn(Vec<Vec<u8>>) -> i32;

const BUILTINS: [(&str, Command); 10] = [
    ("clone", cmd_clone),
    ("list", cmd_list),
    ("register", cmd_register),
    ("unregister", cmd_unregister),
    ("run", cmd_run),
    ("reconfigure", cmd_reconfigure),
    ("delete", cmd_delete),
    ("help", cmd_help),
    ("version", cmd_version),
    ("diagnose", cmd_diagnose),
];

pub fn cmd_main(mut argv: Vec<Vec<u8>>) -> i32 {
    while let Some(arg) = argv.get(1).filter(|arg| arg.starts_with(b"-")) {
        if arg == b"-C" {
            let Some(dir) = argv.get(2) else { die!("-C requires a <directory>") };
            if chdir(dir) < 0 {
                die_errno!("could not change to '{}'", b(dir));
            }
        } else if arg == b"-c" {
            let Some(setting) = argv.get(2) else { die!("-c requires a <key>=<value> argument") };
            git_config_push_parameter(setting);
        } else {
            break;
        }
        argv.drain(1..3);
    }

    if argv.len() > 1 {
        argv.remove(0);
        if let Some((_, command)) = BUILTINS.iter().find(|(name, _)| name.as_bytes() == argv[0]) {
            return i32::from(command(argv) != 0);
        }
    }

    let mut usage = String::from("scalar [-C <directory>] [-c <key>=<value>] <command> [<options>]\n\nCommands:\n");
    for (name, _) in BUILTINS {
        usage.push_str(&format!("\t{name}\n"));
    }
    usagef!("{}", usage)
}
