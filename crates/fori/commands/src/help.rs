//! Command discovery and short usage never require a repository.
mod catalog;
use crate::{COMMANDS, Context, ExitStatus, Standalone, output_error};
use catalog::{BUILTINS, DEVELOPER, GUIDES, INTERFACES, SECTIONS};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
};

// Headings and group order from Git help.c and command-list.txt.
const GROUPS: &[(&str, &str)] = &[
    ("start a working area (see also: git help tutorial)", "clone init"),
    ("work on the current change (see also: git help everyday)", "add mv restore rm"),
    ("examine the history and state (see also: git help revisions)", "bisect diff grep log show status"),
    ("grow, mark and tweak your common history", "branch commit merge rebase reset switch tag"),
    ("collaborate (see also: git help workflows)", "fetch pull push"),
];
const TRAILER: &str = "'git help -a' and 'git help -g' list available subcommands and some\nconcept guides. See 'git help <command>' or 'git help <concept>'\nto read about a specific subcommand or concept.\nSee 'git help git' for an overview of the system.\n";
// Builtins which do not use parse-options, from Git git.c commands[].
const NO_PARSE: &str = "check-ref-format credential diff diff-files diff-index diff-tree fetch-pack get-tar-commit-id index-pack mailsplit merge-index merge-ours merge-recursive merge-recursive-ours merge-recursive-theirs merge-subtree pack-redundant remote-ext remote-fd rev-list rev-parse unpack-file unpack-objects upload-archive upload-archive--writer";

pub(super) fn list(out: &mut dyn Write, kind: &[u8]) -> Result<ExitStatus> {
    if kind == b"deprecated" {
        out.write_all(b"pack-redundant\nwhatchanged\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if !matches!(kind, b"builtins" | b"parseopt") {
        return Err(Error::unsupported("command list category"));
    }
    for name in BUILTINS.split_ascii_whitespace() {
        if kind == b"parseopt" {
            if !NO_PARSE.split_ascii_whitespace().any(|k| k == name) {
                write!(out, "{name} ").map_err(output_error)?;
            }
        } else {
            writeln!(out, "{name}").map_err(output_error)?;
        }
    }
    Ok(ExitStatus::Success)
}

// Reserved names have no executable fallback. Keep short usage available
// before discovery, independently of whether the driver is present yet.
pub(super) fn reserved_usage(name: &[u8]) -> Option<&'static str> {
    Some(match name {
        b"annotate" => "[<options>] [<rev-opts>] [<rev>] [--] <file>",
        b"backfill" => "[--min-batch-size=<n>] [--[no-]sparse]",
        b"bisect" => "<subcommand> [<options>]",
        b"bugreport" | b"diagnose" => "[--output-directory <path>] [--suffix <format>]",
        b"checkout--worker" => "[<options>]",
        b"credential-cache" => "[--timeout <seconds>] [--socket <path>] <action>",
        b"credential-cache--daemon" => "[--debug] <socket-path>",
        b"diff-pairs" => "[<options>]",
        b"difftool" => "[--tool=<tool>] [--dir-diff] [<diff-options>] [<commit>...] [--] [<path>...]",
        b"fast-export" => "[<options>] <rev-list-opts>",
        b"fast-import" => "[<options>] < <fast-import-stream>",
        b"filter-branch" => "[<options>] [--] [<rev-list-options>...]",
        b"fsmonitor--daemon" => "[<options>] <start|run|stop|status>",
        b"history" | b"repo" => "<subcommand> [<options>]",
        b"imap-send" => "[-v] [-q] [--[no-]curl] < <mbox>",
        b"last-modified" => "[<options>] [<revision>] [--] [<path>...]",
        b"merge-octopus"
        | b"merge-resolve"
        | b"merge-recursive"
        | b"merge-recursive-ours"
        | b"merge-recursive-theirs"
        | b"merge-subtree" => "[<base>...] -- <head> <remote>...",
        b"mergetool" => "[--tool=<tool>] [--no-prompt] [--] [<file>...]",
        b"pack-redundant" => "[--verbose] [--alt-odb] (--all | <pack-filename>...)",
        b"remote-ext" | b"remote-fd" => "<remote> <url>",
        b"receive-pack" | b"upload-pack" | b"upload-archive" | b"upload-archive--writer" => "[<options>] <directory>",
        b"replay" => "[<options>] <revision-range>",
        b"show-branch" => "[<options>] [<rev>...]",
        b"web--browse" => "[--browser=<browser>] <url-or-file>...",
        _ => return None,
    })
}

pub(super) fn usage(out: &mut dyn Write, name: &[u8]) -> Result<ExitStatus> {
    let args = match name {
        b"add" | b"stage" => "[--all | --update] [--force] [--dry-run] [--] [<pathspec>...]",
        b"commit" => {
            "[-a | --only | --include] [-m <message> | -F <file> | -C <commit>] [--amend] [--] [<pathspec>...]"
        }
        b"status" => "[--short | --long | --porcelain[=<version>]] [-b] [-z] [-u[<mode>]]",
        b"rm" => "[-f] [-n] [-r] [--cached] [--] <pathspec>...",
        b"mv" => "[-f] [-n] [-v] <source> <destination>",
        b"clean" => "[-d] [-f] [-i] [-n] [-q] [-e <pattern>] [-x | -X] [--] [<pathspec>...]",
        b"stash" => {
            "list [<log-options>]\n   or: git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]\n   or: git stash drop [-q | --quiet] [<stash>]\n   or: git stash pop [--index] [-q | --quiet] [<stash>]\n   or: git stash apply [--index] [-q | --quiet] [<stash>]\n   or: git stash branch <branchname> [<stash>]\n   or: git stash [push] [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]\n                 [-u | --include-untracked] [-a | --all] [(-m | --message) <message>]\n                 [--] [<pathspec>...]\n   or: git stash clear\n   or: git stash create [<message>]\n   or: git stash store [(-m | --message) <message>] [-q | --quiet] <commit>\n   or: git stash export (--print | --to-ref <ref>) [<stash>...]\n   or: git stash import <commit>"
        }
        b"maintenance" => "<subcommand> [<options>]\n",
        b"rev-parse" => "[<options>] <args>...",
        b"update-index" => "[--add] [--remove] [--refresh] [--] [<file>...]",
        b"var" => "[-z] (-l | <variable>...)",
        b"help" => "[-a | -g | -c] [<command> | <guide>]",
        b"version" => "[--build-options]",
        // Usage lines from Git's corresponding shell commands.
        b"instaweb" => "[options] (--start | --stop | --restart)",
        b"request-pull" => "[options] start url [end]",
        b"quiltimport" => "[options]",
        _ => reserved_usage(name).unwrap_or("[<options>] [<args>...]"),
    };
    writeln!(out, "usage: git {} {args}", String::from_utf8_lossy(name)).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
// Git 2.98 config-list.h vocabulary, with advice, color and fsck names
// expanded as in builtin/help.c. These are documented keys, not defaults.
const CONFIG_KEYS: &str = include_str!("help/config-keys.txt");

fn completions(out: &mut dyn Write, sections: bool) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for key in CONFIG_KEYS.lines() {
        let split = if sections { key.find('.') } else { key.find(['*', '<']) };
        names.insert(split.map_or(key, |at| &key[..at]));
    }
    for name in names {
        writeln!(out, "{name}").map_err(output_error)?;
    }
    Ok(())
}

fn entries(out: &mut dyn Write, names: &str) -> Result<()> {
    for word in names.split_ascii_whitespace() {
        let about = match word {
            "clone" => "Copy a repository into a new directory",
            "init" => "Initialize a repository",
            "add" => "Stage worktree contents",
            "commit" => "Record the staged snapshot",
            "log" => "Show commit history",
            "fetch" => "Download objects and refs",
            "status" => "Show staged and worktree changes",
            "diff" => "Compare snapshots and files",
            "rm" => "Remove tracked files",
            "mv" => "Move tracked files",
            "push" => "Update remote refs",
            "pull" => "Fetch and integrate changes",
            "branch" => "List or change branch names",
            "tag" => "List or change tags",
            "switch" => "Change branches",
            "merge" => "Join histories",
            "rebase" => "Replay commits on a new base",
            "grep" => "Search tracked contents",
            "reset" => "Reset the current branch or index",
            "restore" => "Restore paths",
            "show" => "Show objects",
            "bisect" => "Find a change by binary search",
            _ => "",
        };
        writeln!(out, "   {word:<20} {about}").map_err(output_error)?;
    }
    Ok(())
}
pub(super) fn overview(out: &mut dyn Write) -> Result<ExitStatus> {
    writeln!(out,"usage: git [-v | --version] [-h | --help] [-C <path>] [-c <name>=<value>]\n           [--git-dir=<path>] [--work-tree=<path>] <command> [<args>]\n\nThese are common Git commands used in various situations:\n").map_err(output_error)?;
    for &(title, names) in GROUPS {
        writeln!(out, "{title}").map_err(output_error)?;
        entries(out, names)?;
        writeln!(out).map_err(output_error)?;
    }
    out.write_all(TRAILER.as_bytes()).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, &ctx.cwd, ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, ctx.out, args)
}
fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let mut topic = None;
    let mut category = None;
    let mut format = None;
    let mut exclude = false;
    let mut modifiers = false;
    let mut aliases = true;
    let mut verbose = true;
    for arg in args {
        match arg.as_bytes() {
            k @ (b"-a"
            | b"--all"
            | b"-g"
            | b"--guides"
            | b"-c"
            | b"--config"
            | b"--config-for-completion"
            | b"--config-sections-for-completion"
            | b"--user-interfaces"
            | b"--developer-interfaces") => {
                if category.replace(k).is_some() {
                    return Ok(ExitStatus::Usage);
                }
            }
            b"-w" | b"--web" => format = Some(b"html".as_slice()),
            b"-i" | b"--info" => format = Some(b"info"),
            b"-m" | b"--man" => format = Some(b"man"),
            b"--exclude-guides" => exclude = true,
            b"--aliases" | b"--no-aliases" => {
                modifiers = true;
                aliases = arg == "--aliases";
            }
            b"--no-verbose" | b"--verbose" => {
                modifiers = true;
                verbose = arg == "--verbose";
            }
            b"--no-external-commands" | b"--external-commands" => modifiers = true,
            k if k.starts_with(b"-") => return Err(Error::unsupported("help option")),
            k => {
                if topic.replace(k).is_some() {
                    return Ok(ExitStatus::Usage);
                }
            }
        }
    }
    if modifiers && !matches!(category, Some(b"-a" | b"--all")) {
        return Ok(ExitStatus::Usage);
    }
    if let Some(kind) = category {
        if topic.is_some() || format.is_some() {
            return Ok(ExitStatus::Usage);
        }
        match kind {
            b"-a" | b"--all" => {
                if verbose {
                    writeln!(out, "See 'git help <command>' to read about a specific subcommand")
                        .map_err(output_error)?;
                    for &(heading, topics) in SECTIONS {
                        writeln!(out, "\n{heading}").map_err(output_error)?;
                        entries(out, topics)?;
                    }
                } else {
                    list(out, b"builtins")?;
                }
                if aliases && verbose {
                    let mut names = std::collections::BTreeMap::new();
                    for (_, key, value) in config.entries() {
                        let Some(raw) = key.strip_prefix(b"alias.") else { continue };
                        let name = raw
                            .strip_suffix(b".command")
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| raw.strip_prefix(b".").unwrap_or(raw));
                        names.insert(name, value.unwrap_or_default());
                    }
                    if !names.is_empty() {
                        out.write_all(b"\nCommand aliases\n").map_err(output_error)?;
                    }
                    for (name, value) in names {
                        write!(out, "   {:23} ", String::from_utf8_lossy(name)).map_err(output_error)?;
                        out.write_all(value).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
                    }
                }
            }
            b"-g" | b"--guides" => {
                writeln!(out, "The Git concept guides are:").map_err(output_error)?;
                entries(out, GUIDES)?;
                write!(out, "\n{TRAILER}").map_err(output_error)?;
            }
            b"--user-interfaces" => entries(out, INTERFACES)?,
            b"--developer-interfaces" => entries(out, DEVELOPER)?,
            b"-c" | b"--config" => {
                writeln!(out, "{CONFIG_KEYS}\n'git help config' for more information").map_err(output_error)?;
            }
            b"--config-for-completion" => completions(out, false)?,
            b"--config-sections-for-completion" => completions(out, true)?,
            _ => return Err(Error::unsupported("help reference catalog")),
        }
        return Ok(ExitStatus::Success);
    }
    let Some(topic) = topic else { return overview(out) };
    let builtin = COMMANDS.iter().any(|(name, _)| *name == topic);
    if !builtin
        && (exclude
            || !GUIDES
                .split_ascii_whitespace()
                .chain(INTERFACES.split_ascii_whitespace())
                .chain(DEVELOPER.split_ascii_whitespace())
                .any(|s| s.as_bytes() == topic))
    {
        return Ok(ExitStatus::Failure);
    }
    let page = [if builtin { b"git-".as_slice() } else { b"git" }, topic].concat();
    match format.or_else(|| config.get("help.format")).unwrap_or(b"man") {
        b"web" | b"html" => {
            let root = config.get("help.htmlpath").ok_or_else(|| Error::unsupported("installed HTML documentation"))?;
            let file = [root, b"/", &page, b".html"].concat();
            let path = OsStr::from_bytes(&file);
            if !root.windows(3).any(|w| w == b"://") && !cwd.join(path).is_file() {
                return Err(Error::invalid("missing HTML manual"));
            }
            let browser = config
                .get("help.browser")
                .or_else(|| config.get("web.browser"))
                .ok_or_else(|| Error::unsupported("default help browser"))?;
            crate::web_browse::launch(config, cwd, browser, &[path.to_owned()])
        }
        _ => Err(Error::unsupported("manual viewer")),
    }
}
