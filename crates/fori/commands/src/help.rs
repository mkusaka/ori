//! Command discovery and short usage never require a repository.
mod catalog;
pub(super) mod listing;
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
const GROUPS: &[(&str, &str, &str)] = &[
    ("init", "start a working area (see also: git help tutorial)", "clone init"),
    ("worktree", "work on the current change (see also: git help everyday)", "add mv restore rm"),
    ("info", "examine the history and state (see also: git help revisions)", "bisect diff grep log show status"),
    (
        "history",
        "grow, mark and tweak your common history",
        "backfill branch commit history merge rebase reset switch tag",
    ),
    ("remote", "collaborate (see also: git help workflows)", "fetch pull push"),
];
const TRAILER: &str = "'git help -a' and 'git help -g' list available subcommands and some\nconcept guides. See 'git help <command>' or 'git help <concept>'\nto read about a specific subcommand or concept.\nSee 'git help git' for an overview of the system.\n";
// Builtins which do not use parse-options, from Git git.c commands[].
const NO_PARSE: &str = "check-ref-format credential diff diff-files diff-index diff-tree fetch-pack get-tar-commit-id index-pack mailsplit merge-index merge-ours merge-recursive merge-recursive-ours merge-recursive-theirs merge-subtree pack-redundant remote-ext remote-fd rev-list rev-parse unpack-file unpack-objects upload-archive upload-archive--writer";

fn builtins(out: &mut dyn Write, parseopt: bool) -> Result<ExitStatus> {
    for name in BUILTINS.split_ascii_whitespace() {
        if parseopt {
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

pub(super) fn help_usage(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let synopsis = reserved_usage(b"help").expect("help synopsis");
    let exclude = if all { "    --[no-]exclude-guides exclude guides\n" } else { "" };
    let completion = if all {
        "    --config-for-completion\n    --config-sections-for-completion\n    --aliases-for-completion\n"
    } else {
        ""
    };
    writeln!(
        out,
        "{synopsis}

    -a, --all             print all available commands
    --[no-]external-commands
                          show external commands in --all
    --[no-]aliases        show aliases in --all
{exclude}    -m, --[no-]man        show man page
    -w, --[no-]web        show manual in web browser
    -i, --[no-]info       show info page
    -v, --[no-]verbose    print command description
    -g, --guides          print list of useful guides
    --user-interfaces     print list of user-facing repository, command and file interfaces
    --developer-interfaces
                          print list of file formats, protocols and other developer interfaces
    -c, --config          print all configuration variable names
{completion}"
    )
    .map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(super) fn usage(out: &mut dyn Write, name: &[u8]) -> Result<ExitStatus> {
    if name == b"help" {
        return help_usage(out, false);
    }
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
            "core-tutorial" => "A Git core tutorial for developers",
            "credentials" => "Providing usernames and passwords to Git",
            "cvs-migration" => "Git for CVS users",
            "datamodel" => "Git's core data model",
            "diffcore" => "Tweaking diff output",
            "everyday" => "A useful minimum set of commands for Everyday Git",
            "faq" => "Frequently asked questions about using Git",
            "glossary" => "A Git Glossary",
            "mergeconflicts" => "Guide to handling merge conflicts",
            "namespaces" => "Git namespaces",
            "remote-helpers" => "Helper programs to interact with remote repositories",
            "securityboundary" => "Git's security boundary",
            "submodules" => "Mounting one repository inside another",
            "tutorial" => "Introduction to Git for beginners",
            "workflows" => "An overview of recommended workflows with Git",
            "attributes" => "Defining attributes per path",
            "cli" => "Git command-line interface and conventions",
            "hooks" => "Hooks used by Git",
            "ignore" => "Specifies intentionally untracked files to ignore",
            "mailmap" => "Map author/committer names and/or E-Mail addresses",
            "modules" => "Defining submodule properties",
            "repository-layout" => "Git Repository Layout",
            "revisions" => "Specifying revisions and ranges for Git",
            "format-bundle" => "The bundle file format",
            "format-chunk" => "Chunk-based file formats",
            "format-commit-graph" => "Git commit-graph format",
            "format-index" => "Git index format",
            "format-pack" => "Git pack format",
            "format-signature" => "Git cryptographic signature formats",
            "protocol-capabilities" => "Protocol v0 and v1 capabilities",
            "protocol-common" => "Things common to various protocols",
            "protocol-http" => "Git HTTP-based protocols",
            "protocol-pack" => "How packs are transferred over-the-wire",
            "protocol-v2" => "Git Wire Protocol, Version 2",
            _ => catalog::description(word),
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
    for &(_, title, names) in GROUPS {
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

fn negatable() -> &'static [&'static [u8]] {
    // Only the modifiers between --all and --guides accept negation.
    &NAMES[1..8]
}

// Option table order determines which two names Git reports for ambiguous prefixes.
const NAMES: &[&[u8]] = &[
    b"all",
    b"external-commands",
    b"aliases",
    b"exclude-guides",
    b"man",
    b"web",
    b"info",
    b"verbose",
    b"guides",
    b"user-interfaces",
    b"developer-interfaces",
    b"config",
    b"config-for-completion",
    b"config-sections-for-completion",
    b"aliases-for-completion",
];

fn option_names(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let mut words = Vec::new();
    let mut negative = Vec::new();
    for &name in NAMES {
        if !all && (name == b"exclude-guides" || name.ends_with(b"-for-completion")) {
            continue;
        }
        let text = String::from_utf8_lossy(name);
        words.push(format!("--{text}"));
        if negatable().contains(&name) {
            negative.push(format!("--no-{text}"));
            // The completion protocol places the separator after the first negation.
            if negative.len() == 1 {
                negative.push("--".into());
            }
        }
    }
    writeln!(out, "{} {}", words.join(" "), negative.join(" ")).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn columns(config: &Config) -> Result<crate::column::Mode> {
    let mut mode = crate::column::Mode::default();
    // Git reads the column layout before repository setup, unlike early alias discovery.
    for (index, (source, key, value)) in config.entries().enumerate() {
        if !matches!(key, b"column.ui" | b"column.help")
            || matches!(source.scope, fori_repo::Scope::Local | fori_repo::Scope::Worktree)
        {
            continue;
        }
        let name = String::from_utf8_lossy(key);
        if let Some(value) = value {
            let Err(rest) = mode.reference(value, false) else { continue };
            eprintln!("error: unsupported option '{}'", String::from_utf8_lossy(rest));
            eprintln!("error: invalid {name} mode {}", String::from_utf8_lossy(value));
        } else {
            eprintln!("error: missing value for '{name}'");
        }
        if let (Some(path), Some(line)) = (&source.file, config.entry_line(index)) {
            return Err(Error::invalid(format!(
                "bad config variable '{name}' in file '{}' at line {line}",
                path.display()
            )));
        }
        return Err(Error::invalid(format!("unable to parse '{name}' from command-line config")));
    }
    Ok(mode)
}

fn compact(config: &Config, cwd: &Path, out: &mut dyn Write) -> Result<ExitStatus> {
    let exec = crate::options::executable_dir(None)?;
    let commands = listing::commands(cwd, Path::new(&exec), true, &mut crate::bounded::Budget::new(64 << 20))?;
    writeln!(out, "{GLOBAL_USAGE}\n").map_err(output_error)?;
    let mode = columns(config)?;
    out.write_all(b"available git commands in '")
        .and_then(|()| out.write_all(exec.as_bytes()))
        .and_then(|()| out.write_all(b"'\n\n"))
        .map_err(output_error)?;
    mode.print_help(&commands.main, out)?;
    if !commands.others.is_empty() {
        writeln!(out, "\ngit commands available from elsewhere on your $PATH\n").map_err(output_error)?;
        mode.print_help(&commands.others, out)?;
    }
    write!(out, "\n{TRAILER}").map_err(output_error)?;
    // Git's nonverbose mode continues into the ordinary no-topic overview.
    overview(out)
}

fn verbose_list(config: &Config, cwd: &Path, out: &mut dyn Write, external: bool, aliases: bool) -> Result<()> {
    let longest = SECTIONS
        .iter()
        .flat_map(|(_, _, names)| names.split_ascii_whitespace())
        .map(str::len)
        .max()
        .unwrap_or_default();
    writeln!(out, "See 'git help <command>' to read about a specific subcommand").map_err(output_error)?;
    for &(_, heading, topics) in SECTIONS {
        writeln!(out, "\n{heading}").map_err(output_error)?;
        entries(out, topics, longest + 2)?;
    }
    let mut budget = crate::bounded::Budget::new(64 << 20);
    if external {
        let exec = crate::options::executable_dir(None)?;
        let commands = listing::commands(cwd, Path::new(&exec), true, &mut budget)?;
        if !commands.others.is_empty() {
            writeln!(out, "\nExternal commands").map_err(output_error)?;
            for name in commands.others {
                out.write_all(b"   ")
                    .and_then(|()| out.write_all(&name))
                    .and_then(|()| writeln!(out))
                    .map_err(output_error)?;
            }
        }
    }
    if aliases {
        let mut names =
            listing::aliases(config, cwd, |name, value| (name, value, crate::shortlog::wrap::columns(name, true)))?;
        names.sort_by_key(|&(name, _, _)| name);
        if !names.is_empty() {
            let width = names.iter().map(|entry| entry.2).max().unwrap_or_default().max(longest);
            // A single long alias can otherwise amplify every other row's padding.
            budget.charge(width.saturating_mul(names.len()))?;
            writeln!(out, "\nCommand aliases").map_err(output_error)?;
            for (name, value, cells) in names {
                out.write_all(b"   ")
                    .and_then(|()| out.write_all(name))
                    .and_then(|()| write!(out, "{:gap$}", "", gap = width - cells + 3))
                    .and_then(|()| out.write_all(value))
                    .and_then(|()| writeln!(out))
                    .map_err(output_error)?;
            }
        }
    }
    Ok(())
}

fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    if let [arg] = args
        && matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
    {
        return option_names(out, arg == "--git-completion-helper-all");
    }
    let mut topic = None;
    let mut category = None;
    let mut format = None;
    let mut exclude = false;
    let mut modifiers = false;
    let mut aliases = true;
    let mut external = true;
    let mut verbose = true;
    let mut operands = false;
    let mut extra = false;
    for arg in args {
        let word = arg.as_bytes();
        if operands || !word.starts_with(b"-") || word == b"-" {
            extra |= topic.replace(word).is_some();
            continue;
        }
        if matches!(word, b"--" | b"--end-of-options") {
            operands = true;
            continue;
        }
        if matches!(word, b"--help" | b"--help-all") {
            return help_usage(out, word == b"--help-all");
        }
        let mut short = &word[1..];
        if !short.starts_with(b"-") && crate::options::short_typo(word, NAMES) {
            return Ok(ExitStatus::Usage);
        }
        while let Some((&flag, rest)) = short.split_first() {
            short = rest;
            let (name, positive) = if flag == b'-' && word.starts_with(b"--") {
                short = &[];
                let candidates =
                    if rest.starts_with(b"no-") || matches!(rest, b"n" | b"no") { negatable() } else { NAMES };
                let key = rest.split(|&b| b == b'=').next().unwrap_or_default();
                if rest.contains(&b'=') {
                    let prefix = key.strip_prefix(b"no-").unwrap_or(key);
                    if !candidates.iter().any(|name| name.starts_with(prefix)) {
                        return Err(Error::refused_option("help", word));
                    }
                }
                // Exact names win over longer completion options with the same prefix.
                let resolved = if let Some(&name) = candidates.iter().find(|&&n| n == key) {
                    (name, true)
                } else if let Some(option) = crate::options::long_option(key, candidates)? {
                    option
                } else {
                    return usage_error(b"help");
                };
                if rest.contains(&b'=') {
                    return crate::options::no_value(resolved.0, resolved.1);
                }
                resolved
            } else {
                let name: &[u8] = match flag {
                    b'h' => return help_usage(out, false),
                    b'g' => b"guides",
                    b'a' => b"all",
                    b'c' => b"config",
                    b'm' => b"man",
                    b'w' => b"web",
                    b'i' => b"info",
                    b'v' => b"verbose",
                    _ => {
                        eprintln!("error: unknown switch `{}'", char::from(flag));
                        return usage_error(b"help");
                    }
                };
                (name, true)
            };
            match name {
                b"man" | b"web" | b"info" => format = positive.then_some(name),
                b"exclude-guides" => exclude = positive,
                b"verbose" => verbose = positive,
                b"aliases" | b"external-commands" => {
                    modifiers = true;
                    if name == b"aliases" {
                        aliases = positive;
                    } else {
                        external = positive;
                    }
                }
                _ => {
                    let spelling = if flag == b'-' {
                        format!("--{}", String::from_utf8_lossy(name))
                    } else {
                        format!("-{}", char::from(flag))
                    };
                    if let Some((previous, first)) = &category {
                        if *previous != name {
                            eprintln!("error: options '{spelling}' and '{first}' cannot be used together");
                            return Ok(ExitStatus::Usage);
                        }
                    } else {
                        category = Some((name, spelling));
                    }
                }
            }
        }
    }
    if modifiers && !matches!(category, Some((b"all", _))) {
        eprintln!("fatal: the '--no-[external-commands|aliases]' options can only be used with '--all'\n");
        return usage_error(b"help");
    }
    if let Some((kind, _)) = category {
        let mode = String::from_utf8_lossy(kind);
        if topic.is_some() {
            eprintln!("fatal: the '--{mode}' option doesn't take any non-option arguments\n");
            return usage_error(b"help");
        }
        if let Some(fmt) = format {
            eprintln!("fatal: options '--{mode}' and '--{}' cannot be used together\n", String::from_utf8_lossy(fmt));
            return usage_error(b"help");
        }
        match kind {
            b"all" if !verbose => return compact(config, cwd, out),
            b"all" => verbose_list(config, cwd, out, external, aliases)?,
            b"guides" | b"user-interfaces" | b"developer-interfaces" => {
                let (heading, topics) = match kind {
                    b"guides" => ("The Git concept guides are", GUIDES),
                    b"user-interfaces" => ("User-facing repository, command and file interfaces", INTERFACES),
                    _ => ("File formats, protocols and other developer interfaces", DEVELOPER),
                };
                writeln!(out, "{heading}:").map_err(output_error)?;
                let width = topics.split_ascii_whitespace().map(str::len).max().unwrap_or_default() + 2;
                entries(out, topics, width)?;
                writeln!(out).map_err(output_error)?;
                if kind == b"guides" {
                    out.write_all(TRAILER.as_bytes()).map_err(output_error)?;
                }
            }
            b"config" => {
                writeln!(out, "{CONFIG_KEYS}\n'git help config' for more information").map_err(output_error)?;
            }
            b"config-for-completion" => completions(out, false)?,
            b"config-sections-for-completion" => completions(out, true)?,
            b"aliases-for-completion" => {
                for (name, value) in listing::aliases(config, cwd, |name, value| (name, value))? {
                    for bytes in [name, b"\n", value, b"\0"] {
                        out.write_all(bytes).map_err(output_error)?;
                    }
                }
            }
            _ => return Err(Error::refused_option("help", kind)),
        }
        return Ok(ExitStatus::Success);
    }
    if extra {
        return Ok(ExitStatus::Usage);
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
