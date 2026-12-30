//! Command discovery and short usage never require a repository.
mod catalog;
mod options;
mod synopsis;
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
    ("grow, mark and tweak your common history", "backfill branch commit history merge rebase reset switch tag"),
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
        return Err(Error::refused("--list-cmds category"));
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
        b"filter-branch" => "usage: git filter-branch [<options>] [--] [<rev-list-options>...]",
        b"imap-send" => "usage: git imap-send [-v] [-q] [--[no-]curl] < <mbox>",
        b"merge-octopus" => "usage: git merge-octopus [<base>...] -- <head> <remote>...",
        b"merge-resolve" => "usage: git merge-resolve [<base>...] -- <head> <remote>...",
        b"mergetool" => "usage: git mergetool [--tool=<tool>] [--no-prompt] [--] [<file>...]",
        b"web--browse" => "usage: git web--browse [--browser=<browser>] <url-or-file>...",
        _ => return synopsis::lookup(name),
    })
}

pub(super) fn repository_diff_usage(all: bool) -> Result<ExitStatus> {
    if all {
        eprintln!("error: invalid option: --help-all");
    }
    writeln!(std::io::stderr().lock(), "{}", options::REPOSITORY_DIFF).map_err(output_error)?;
    Ok(ExitStatus::Usage)
}

pub(super) fn no_index_diff_usage(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    writeln!(out, "{}", reserved_usage(b"diff").expect("diff synopsis")).map_err(output_error)?;
    options::no_index(out, all).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(super) fn usage_error(name: &[u8]) -> Result<ExitStatus> {
    usage(&mut std::io::stderr().lock(), name)?;
    Ok(ExitStatus::Usage)
}

pub(super) fn write_verify_options(out: &mut dyn Write, tag: bool) -> std::io::Result<()> {
    let object = if tag { "tag" } else { "commit" };
    writeln!(out, "\n    -v, --[no-]verbose    print {object} contents")?;
    writeln!(out, "    --[no-]raw            print raw gpg status output")?;
    if tag {
        writeln!(out, "    --[no-]format <format>\n                          format to use for the output")?;
    }
    writeln!(out)
}

pub(super) fn usage(out: &mut dyn Write, name: &[u8]) -> Result<ExitStatus> {
    if name == b"for-each-ref" {
        return crate::for_each_ref::usage(out, "for-each-ref");
    }
    if let Some(text) = reserved_usage(name) {
        writeln!(out, "{text}").map_err(output_error)?;
        match name {
            b"push" | b"send-pack" => crate::push::write_options(out, name == b"send-pack"),
            b"verify-tag" | b"verify-commit" => write_verify_options(out, name == b"verify-tag"),
            _ => options::write(out, name),
        }
        .map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let args = match name {
        // Usage lines from Git's corresponding shell commands.
        b"instaweb" => "[options] (--start | --stop | --restart)",
        b"request-pull" => "[options] start url [end]",
        b"quiltimport" => "[options]",
        _ => "[<options>] [<args>...]",
    };
    writeln!(out, "usage: git {} {args}", String::from_utf8_lossy(name)).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
// Git 2.98 config-list.h vocabulary, with advice, color and fsck names
// expanded as in builtin/help.c. These are documented keys, not defaults.
pub(super) const CONFIG_KEYS: &str = include_str!("help/config-keys.txt");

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

fn entries(out: &mut dyn Write, names: &str, width: usize) -> Result<()> {
    for word in names.split_ascii_whitespace() {
        let about = match word {
            "clone" => "Clone a repository into a new directory",
            "init" => "Create an empty Git repository or reinitialize an existing one",
            "add" => "Add file contents to the index",
            "mv" => "Move or rename a file, a directory, or a symlink",
            "restore" => "Restore working tree files",
            "rm" => "Remove files from the working tree and from the index",
            "bisect" => "Use binary search to find the commit that introduced a bug",
            "diff" => "Show changes between commits, commit and working tree, etc",
            "grep" => "Print lines matching a pattern",
            "log" => "Show commit logs",
            "show" => "Show various types of objects",
            "status" => "Show the working tree status",
            "backfill" => "Download missing objects in a partial clone",
            "branch" => "List, create, or delete branches",
            "commit" => "Record changes to the repository",
            "history" => "EXPERIMENTAL: Rewrite history",
            "merge" => "Join two or more development histories together",
            "rebase" => "Reapply commits on top of another base tip",
            "reset" => "Set `HEAD` or the index to a known state",
            "switch" => "Switch branches",
            "tag" => "Create, list, delete or verify tags",
            "fetch" => "Download objects and refs from another repository",
            "pull" => "Fetch from and integrate with another repository or a local branch",
            "push" => "Update remote refs along with associated objects",
            _ => "",
        };
        writeln!(out, "   {word:<width$} {about}").map_err(output_error)?;
    }
    Ok(())
}
// Git git.c: git_usage_string, shared by the overview and global parse errors.
const GLOBAL_USAGE: &str = "usage: git [-v | --version] [-h | --help] [-C <path>] [-c <name>=<value>]
           [--exec-path[=<path>]] [--html-path] [--man-path] [--info-path]
           [-p | --paginate | -P | --no-pager] [--no-replace-objects] [--no-lazy-fetch]
           [--no-optional-locks] [--no-advice] [--bare] [--git-dir=<path>]
           [--work-tree=<path>] [--namespace=<name>] [--config-env=<name>=<envvar>]
           <command> [<args>]";

pub(super) fn global_error(reason: &str) -> Result<ExitStatus> {
    writeln!(std::io::stderr().lock(), "{reason}\n{GLOBAL_USAGE}").map_err(output_error)?;
    Ok(ExitStatus::Usage)
}

pub(super) fn overview(out: &mut dyn Write) -> Result<ExitStatus> {
    writeln!(out, "{GLOBAL_USAGE}\n\nThese are common Git commands used in various situations:\n")
        .map_err(output_error)?;
    for &(title, names) in GROUPS {
        writeln!(out, "{title}").map_err(output_error)?;
        entries(out, names, 10)?;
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
            k if k.starts_with(b"-") => return Err(Error::refused_option("help", k)),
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
                        entries(out, topics, 20)?;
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
                entries(out, GUIDES, 20)?;
                write!(out, "\n{TRAILER}").map_err(output_error)?;
            }
            b"--user-interfaces" => entries(out, INTERFACES, 20)?,
            b"--developer-interfaces" => entries(out, DEVELOPER, 20)?,
            b"-c" | b"--config" => {
                writeln!(out, "{CONFIG_KEYS}\n'git help config' for more information").map_err(output_error)?;
            }
            b"--config-for-completion" => completions(out, false)?,
            b"--config-sections-for-completion" => completions(out, true)?,
            _ => return Err(Error::refused_option("help", kind)),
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
            let root = config
                .get("help.htmlpath")
                .ok_or_else(|| Error::refused("help --web: help.htmlPath is not configured"))?;
            let file = [root, b"/", &page, b".html"].concat();
            let path = OsStr::from_bytes(&file);
            if !root.windows(3).any(|w| w == b"://") && !cwd.join(path).is_file() {
                return Err(Error::invalid("missing HTML manual"));
            }
            let browser = config
                .get("help.browser")
                .or_else(|| config.get("web.browser"))
                .ok_or_else(|| Error::refused("help --web: set help.browser or web.browser"))?;
            crate::web_browse::launch(config, cwd, browser, &[path.to_owned()])
        }
        _ => Err(Error::refused("help --man, --info or help.format: manual viewer")),
    }
}
