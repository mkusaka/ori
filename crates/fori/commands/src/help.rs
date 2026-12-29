//! Command discovery and short usage never require a repository.
use crate::{COMMANDS, Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

// Headings and group order from Git help.c and command-list.txt.
const GROUPS: &[(&str, &str)] = &[
    ("start a working area (see also: git help tutorial)", "clone init"),
    ("work on the current change (see also: git help everyday)", "add mv restore rm"),
    ("examine the history and state (see also: git help revisions)", "bisect diff grep log show status"),
    ("grow, mark and tweak your common history", "branch commit merge rebase reset switch tag"),
    ("collaborate (see also: git help workflows)", "fetch pull push"),
];
const GUIDES: &str = "attributes cli core-tutorial credentials cvs-migration diffcore everyday faq glossary hooks ignore modules namespaces remote-helpers revisions submodules tutorial tutorial-2 workflows";
const INTERFACES: &str =
    "attributes cli credentials hooks ignore mailmap modules namespaces repository-layout revisions submodules";
const TRAILER: &str = "'git help -a' and 'git help -g' list available subcommands and some\nconcept guides. See 'git help <command>' or 'git help <concept>'\nto read about a specific subcommand or concept.\nSee 'git help git' for an overview of the system.\n";
// Builtins which do not use parse-options, from Git git.c commands[].
const NO_PARSE: &str = "check-ref-format credential diff diff-files diff-index diff-tree fetch-pack get-tar-commit-id index-pack mailsplit merge-index merge-ours merge-recursive merge-recursive-ours merge-recursive-theirs merge-subtree pack-redundant remote-ext remote-fd rev-list rev-parse unpack-file unpack-objects upload-archive upload-archive--writer";

pub(super) fn list(out: &mut dyn Write, kind: &[u8]) -> Result<ExitStatus> {
    if !matches!(kind, b"builtins" | b"parseopt") {
        return Err(Error::unsupported("command list category"));
    }
    let mut names: Vec<_> = COMMANDS.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    for name in names {
        if kind == b"parseopt" && NO_PARSE.split_ascii_whitespace().any(|k| k.as_bytes() == name) {
            continue;
        }
        out.write_all(name).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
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
        b"clean" => "[-d] [-f] [-n] [-q] [-x | -X] [--] [<pathspec>...]",
        b"rev-parse" => "[<options>] <args>...",
        b"update-index" => "[--add] [--remove] [--refresh] [--] [<file>...]",
        b"var" => "[-z] (-l | <variable>...)",
        b"help" => "[-a | -g | -c] [<command> | <guide>]",
        b"version" => "[--build-options]",
        // Usage lines from Git's corresponding shell commands.
        b"instaweb" => "[options] (--start | --stop | --restart)",
        b"request-pull" => "[options] start url [end]",
        b"quiltimport" => "[options]",
        _ => "[<options>] [<args>...]",
    };
    writeln!(out, "usage: git {} {args}", String::from_utf8_lossy(name)).map_err(output_error)?;
    Ok(ExitStatus::Success)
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
            b"--no-verbose" | b"--verbose" | b"--no-aliases" | b"--no-external-commands" => modifiers = true,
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
                writeln!(out, "See 'git help <command>' to read about a specific subcommand\n\nAvailable commands\n")
                    .map_err(output_error)?;
                return list(out, b"builtins");
            }
            b"-g" | b"--guides" => {
                writeln!(out, "The Git concept guides are:\n").map_err(output_error)?;
                entries(out, GUIDES)?;
                writeln!(out, "\n{TRAILER}").map_err(output_error)?;
            }
            b"--user-interfaces" => entries(out, INTERFACES)?,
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
            let key = [b"browser.".as_slice(), browser, b".cmd"].concat();
            let program = config
                .entries()
                .rev()
                .find_map(|(_, k, v)| (k == key).then_some(v).flatten())
                .ok_or_else(|| Error::unsupported("unconfigured browser"))?;
            let mut script = OsStr::from_bytes(program).to_owned();
            script.push(" \"$@\"");
            let status = Command::new("/bin/sh")
                .current_dir(cwd)
                .arg("-c")
                .arg(script)
                .arg(OsStr::from_bytes(program))
                .arg(path)
                .status()
                .map_err(|e| Error::io("run browser", path, e))?;
            Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))
        }
        _ => Err(Error::unsupported("manual viewer")),
    }
}
