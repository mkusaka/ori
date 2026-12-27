//! `git submodule`: add, init, update or list git submodules. Ported from
//! git-submodule.sh and the parts of git-sh-setup.sh that it uses.
//!
//! Copyright (c) 2007 Lars Hjemli

use crate::exec_cmd::git_exec_path;
use crate::merge_programs::{die_without_work_tree, sh_absolute_dir, sh_cd};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, capture_command, run_command};
use crate::sh_i18n::{eval_gettext, sh_gettext, sh_i18n};
use crate::stdio::exit;
use crate::strbuf;
use crate::usage::b;
use crate::wrapper::{cstr, getenv, setenv};
use std::collections::HashMap;
use std::ffi::CStr;

const USAGE: &str = "[--quiet] [--cached]
   or: git submodule [--quiet] add [-b <branch>] [-f|--force] [--name <name>] [--reference <repository>] [--] <repository> [<path>]
   or: git submodule [--quiet] status [--cached] [--recursive] [--] [<path>...]
   or: git submodule [--quiet] init [--] [<path>...]
   or: git submodule [--quiet] deinit [-f|--force] (--all| [--] <path>...)
   or: git submodule [--quiet] update [--init [--filter=<filter-spec>]] [--remote] [-N|--no-fetch] [-f|--force] [--checkout|--merge|--rebase] [--[no-]recommend-shallow] [--reference <repository>] [--recursive] [--[no-]single-branch] [--] [<path>...]
   or: git submodule [--quiet] set-branch (--default|--branch <branch>) [--] <path>
   or: git submodule [--quiet] set-url [--] <path> <newurl>
   or: git submodule [--quiet] summary [--cached|--files] [--summary-limit <n>] [commit] [--] [<path>...]
   or: git submodule [--quiet] foreach [--recursive] <command>
   or: git submodule [--quiet] sync [--recursive] [--] [<path>...]
   or: git submodule [--quiet] absorbgitdirs [--] [<path>...]";

fn usage_text() -> Vec<u8> {
    eval_gettext("usage: $dashless $USAGE", &[("dashless", b"git submodule"), ("USAGE", USAGE.as_bytes())])
}

/// `usage` of git-sh-setup.
fn usage() -> ! {
    eprintf!("{}\n", b(&usage_text()));
    exit(1)
}

/// What an option of a subcommand does with the shell variable `var`.
enum Action {
    /// The variable is set to the option.
    Flag,
    /// The variable is cleared.
    Clear,
    /// Nothing happens.
    Accept,
    /// The variable is set to this and the next argument, which must not be empty.
    /// If the argument starts with one of the prefixes, it is set to that.
    Value(&'static str, &'static [&'static str]),
}
use Action::*;

struct Opt {
    names: &'static [&'static str],
    var: &'static str,
    action: Action,
}

const fn flag(names: &'static [&'static str], var: &'static str) -> Opt {
    Opt { names, var, action: Flag }
}

const fn value(
    names: &'static [&'static str],
    var: &'static str,
    long: &'static str,
    prefixes: &'static [&'static str],
) -> Opt {
    Opt { names, var, action: Value(long, prefixes) }
}

const QUIET: Opt = flag(&["-q", "--quiet"], "quiet");
const FORCE: Opt = flag(&["-f", "--force"], "force");
const PROGRESS: Opt = flag(&["--progress"], "progress");
const DISSOCIATE: Opt = flag(&["--dissociate"], "dissociate");
const RECURSIVE: Opt = flag(&["--recursive"], "recursive");
const CACHED: Opt = flag(&["--cached"], "cached");
const BRANCH: Opt = value(&["-b", "--branch"], "branch", "--branch=", &["-b", "--branch="]);
const REFERENCE: Opt = value(&["--reference"], "reference", "--reference=", &["--reference="]);
const REF_STORAGE_FORMAT: Opt = value(
    &["--ref-format", "--ref-storage-format"],
    "ref_storage_format",
    "--ref-storage-format=",
    &["--ref-format=", "--ref-storage-format="],
);
const OBJECT_STORAGE_FORMAT: Opt = value(
    &["--object-storage-format"],
    "object_storage_format",
    "--object-storage-format=",
    &["--object-storage-format="],
);
const DEPTH: Opt = value(&["--depth"], "depth", "--depth=", &["--depth="]);

struct Command {
    name: &'static str,
    options: &'static [Opt],
    /// The variables passed on to `git submodule--helper`, in this order.
    passed: &'static [&'static str],
}

const COMMANDS: &[Command] = &[
    // Add a new submodule to the working tree, .gitmodules and the index
    Command {
        name: "add",
        options: &[
            BRANCH,
            FORCE,
            QUIET,
            PROGRESS,
            REFERENCE,
            REF_STORAGE_FORMAT,
            OBJECT_STORAGE_FORMAT,
            DISSOCIATE,
            value(&["--name"], "name", "--name=", &["--name="]),
            DEPTH,
        ],
        passed: &[
            "quiet",
            "force",
            "progress",
            "branch",
            "reference",
            "ref_storage_format",
            "object_storage_format",
            "dissociate",
            "name",
            "depth",
        ],
    },
    // Execute an arbitrary command sequence in each checked out submodule
    Command { name: "foreach", options: &[QUIET, RECURSIVE], passed: &["quiet", "recursive"] },
    // Register submodules in .git/config
    Command { name: "init", options: &[QUIET], passed: &["quiet"] },
    // Unregister submodules from .git/config and remove their work tree
    Command { name: "deinit", options: &[FORCE, QUIET, flag(&["--all"], "all")], passed: &["quiet", "force", "all"] },
    // Update each submodule path to correct revision, using clone and checkout as needed
    Command {
        name: "update",
        options: &[
            QUIET,
            Opt { names: &["-v", "--verbose"], var: "quiet", action: Clear },
            PROGRESS,
            flag(&["-i", "--init"], "init"),
            flag(&["--require-init"], "require_init"),
            flag(&["--remote"], "remote"),
            flag(&["-N", "--no-fetch"], "no_fetch"),
            FORCE,
            flag(&["-r", "--rebase"], "rebase"),
            REF_STORAGE_FORMAT,
            OBJECT_STORAGE_FORMAT,
            REFERENCE,
            DISSOCIATE,
            flag(&["-m", "--merge"], "merge"),
            RECURSIVE,
            flag(&["--checkout"], "checkout"),
            flag(&["--recommend-shallow", "--no-recommend-shallow"], "recommend_shallow"),
            DEPTH,
            value(&["-j", "--jobs"], "jobs", "--jobs=", &["-j", "--jobs="]),
            flag(&["--single-branch", "--no-single-branch"], "single_branch"),
            value(&["--filter"], "filter", "--filter=", &["--filter="]),
        ],
        passed: &[
            "quiet",
            "force",
            "progress",
            "remote",
            "recursive",
            "init",
            "no_fetch",
            "rebase",
            "merge",
            "checkout",
            "ref_storage_format",
            "object_storage_format",
            "reference",
            "dissociate",
            "depth",
            "require_init",
            "single_branch",
            "recommend_shallow",
            "jobs",
            "filter",
        ],
    },
    // Configures a submodule's default branch
    Command {
        name: "set-branch",
        options: &[
            // we don't do anything with this but we need to accept it
            Opt { names: &["-q", "--quiet"], var: "quiet", action: Accept },
            flag(&["-d", "--default"], "default"),
            BRANCH,
        ],
        passed: &["quiet", "branch", "default"],
    },
    // Configures a submodule's remote url
    Command { name: "set-url", options: &[QUIET], passed: &["quiet"] },
    // Show commit summary for submodules in index or working tree
    Command {
        name: "summary",
        options: &[
            CACHED,
            flag(&["--files"], "files"),
            flag(&["--for-status"], "for_status"),
            value(&["-n", "--summary-limit"], "summary_limit", "--summary-limit=", &["-n", "--summary-limit="]),
        ],
        passed: &["files", "cached", "for_status", "summary_limit"],
    },
    // List all submodules, prefixed with:
    //  - submodule not initialized
    //  + different revision checked out
    //
    // If --cached was specified the revision in the index will be printed
    // instead of the currently checked out revision.
    Command { name: "status", options: &[QUIET, CACHED, RECURSIVE], passed: &["quiet", "cached", "recursive"] },
    // Sync remote urls for submodules
    // This makes the value for remote.$remote.url match the value
    // specified in .gitmodules.
    Command { name: "sync", options: &[QUIET, RECURSIVE], passed: &["quiet", "recursive"] },
];

type Vars = HashMap<&'static str, Vec<u8>>;

/// Parses the arguments after "submodule ... <command>" and returns the rest.
fn parse_args<'a>(command: &Command, mut args: &'a [Vec<u8>], vars: &mut Vars) -> &'a [Vec<u8>] {
    while let [arg, rest @ ..] = args {
        // The first option that has the argument as its name or as one of its
        // prefixes decides.
        let found = command.options.iter().find_map(|opt| {
            if opt.names.iter().any(|name| name.as_bytes() == arg) {
                return Some((opt, true));
            }
            let Value(_, prefixes) = opt.action else { return None };
            prefixes.iter().any(|prefix| arg.starts_with(prefix.as_bytes())).then_some((opt, false))
        });
        let mut rest = rest;
        match found {
            Some((Opt { var, action: Value(long, _), .. }, true)) => {
                let Some((next, after)) = rest.split_first().filter(|(next, _)| !next.is_empty()) else { usage() };
                vars.insert(var, [long.as_bytes(), next].concat());
                rest = after;
            }
            Some((Opt { action: Accept, .. }, _)) => {}
            Some((Opt { var, action: Clear, .. }, _)) => drop(vars.remove(var)),
            Some((opt, _)) => drop(vars.insert(opt.var, arg.clone())),
            None if arg == b"--" && command.name != "foreach" => return rest,
            None if arg.starts_with(b"-") => usage(),
            None => break,
        }
        args = rest;
    }
    args
}

/// The output of `git rev-parse`, without the last newlines.
fn rev_parse(args: &[&str], no_stderr: bool) -> Result<Vec<u8>, i32> {
    let mut cp = ChildProcess { git_cmd: true, no_stderr, ..Default::default() };
    cp.arg("rev-parse").args(args);
    let mut out = Vec::new();
    match capture_command(&mut cp, &mut out, 0) {
        0 => {
            strbuf::trim_trailing_newline(&mut out);
            Ok(out)
        }
        code => Err(code),
    }
}

/// Goes to the top of the work tree and returns the prefix.
fn sh_setup() -> Vec<u8> {
    let git_dir = rev_parse(&["--git-dir"], false).unwrap_or_else(|code| exit(code));
    // An exported variable stays exported, and becomes absolute.
    if getenv("GIT_DIR").is_some() {
        setenv("GIT_DIR", &sh_absolute_dir(&git_dir).unwrap_or(git_dir));
    }
    // require_work_tree
    if rev_parse(&["--is-inside-work-tree"], true).is_ok_and(|out| out == b"true") {
        let wt_prefix = rev_parse(&["--show-prefix"], false).unwrap_or_default();
        // cd_to_toplevel
        if rev_parse(&["--show-toplevel"], false).is_ok_and(|cdup| sh_cd(&cdup)) {
            return wt_prefix;
        }
        eprintf!("{}\n", b(&sh_gettext("Cannot chdir to $cdup, the toplevel of the working tree")));
        exit(1);
    }
    die_without_work_tree(&[&git_exec_path()[..], b"/git-submodule"].concat())
}

/// Pathname expansion of the shell: the names that match, or the word itself.
fn expand_pathname(word: &[u8]) -> Vec<Vec<u8>> {
    if !word.iter().any(|c| b"*?[".contains(c)) {
        return vec![word.to_vec()];
    }
    // SAFETY: glob_t is a C structure for which all zeroes is a valid value.
    let mut found: libc::glob_t = unsafe { std::mem::zeroed() };
    // SAFETY: the pattern is NUL-terminated and `found` outlives the call.
    let ret = unsafe { libc::glob(cstr(word).as_ptr(), 0, None, &mut found) };
    let words = if ret == 0 {
        // SAFETY: glob() succeeded, so `gl_pathv` has `gl_pathc` strings.
        (0..found.gl_pathc as usize)
            .map(|i| unsafe { CStr::from_ptr(*found.gl_pathv.add(i)) }.to_bytes().to_vec())
            .collect()
    } else {
        vec![word.to_vec()]
    };
    // SAFETY: `found` was initialized above and is not used anymore.
    unsafe { libc::globfree(&mut found) };
    words
}

/// What a shell makes of a variable without quotes.
pub fn shell_words(value: &[u8]) -> Vec<Vec<u8>> {
    let words = value.split(|c| b" \t\n".contains(c)).filter(|word| !word.is_empty());
    words.flat_map(expand_pathname).collect()
}

pub fn cmd_submodule(args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let mut args = &args[1..];
    sh_i18n();
    if args.first().is_some_and(|arg| arg == b"-h") {
        printf!("{}\n", b(&usage_text()));
        return 0;
    }
    let wt_prefix = sh_setup();

    // Tell the rest of git that any URLs we get don't come
    // directly from the user, so it can apply policy as appropriate.
    setenv("GIT_PROTOCOL_FROM_USER", b"0");

    // This loop parses the command line arguments to find the
    // subcommand name to dispatch.  Parsing of the subcommand specific
    // options are primarily done by the subcommand implementations.
    // Subcommand specific options such as --branch and --cached are
    // parsed here as well, for backward compatibility.
    //
    // The script does not reset these variables, so they are taken from the
    // environment.
    let mut vars: Vars = ["ref_storage_format", "object_storage_format"]
        .into_iter()
        .filter_map(|var| Some((var, getenv(var).filter(|value| !value.is_empty())?)))
        .collect();
    let mut command = None;
    while let ([arg, rest @ ..], None) = (args, command) {
        match arg.as_slice() {
            b"-q" | b"--quiet" => drop(vars.insert("quiet", arg.clone())),
            b"--cached" => drop(vars.insert("cached", arg.clone())),
            b"absorbgitdirs" => command = Some("absorbgitdirs"),
            b"--" => break,
            _ if arg.starts_with(b"-") => usage(),
            _ => match COMMANDS.iter().find(|command| command.name.as_bytes() == arg) {
                Some(found) => command = Some(found.name),
                None => break,
            },
        }
        args = rest;
    }

    // No command word defaults to "status"
    let command = command.unwrap_or_else(|| if args.is_empty() { "status" } else { usage() });

    // "--cached" is accepted only by "status" and "summary"
    if vars.contains_key("cached") && command != "status" && command != "summary" {
        usage();
    }

    let mut cp = ChildProcess { git_cmd: true, ..Default::default() };
    if !wt_prefix.is_empty() {
        cp.arg("-C").arg(&wt_prefix);
    }
    cp.args(["submodule--helper", command]);
    if let Some(command) = COMMANDS.iter().find(|spec| spec.name == command) {
        args = parse_args(command, args, &mut vars);
        if command.name == "add" && args.first().is_none_or(Vec::is_empty) {
            usage();
        }
        for var in command.passed {
            let Some(value) = vars.get(var) else { continue };
            if matches!(*var, "jobs" | "filter") {
                // These are not quoted.
                cp.args(shell_words(value));
            } else {
                cp.arg(value);
            }
        }
        cp.arg("--");
    }
    cp.args(args);
    run_command(&mut cp)
}
