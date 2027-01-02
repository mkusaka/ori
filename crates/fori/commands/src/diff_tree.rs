//! Shared tree and index comparison driver. Only rename selection and aggregate
//! output require a complete queue; raw and patch output can drain by page.
mod batch;
mod binary;
mod check;
pub(crate) mod colour;
mod combined;
mod destination;
pub(crate) mod diff_pairs;
mod dirstat;
pub(crate) mod drivers;
mod gitlinks;
mod merge;
pub(crate) mod no_index;
pub(crate) mod options;
mod pickaxe;
pub(crate) mod queue;
mod remerge;
mod render;
mod rewrite;
pub(crate) mod stats;
mod stream;
pub(crate) use stream::date_mode;
mod words;
mod worktree;

use crate::{Context, ExitStatus, output_error, revision, stage};
use batch::Batches;
pub(crate) use destination::{Destination, OutputDirectory};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{Change, Intent, TreeIter, base_name_compare, staged, tree_to_tree_with_limit};
use fori_history::{Commit, Peel, peel};
use fori_odb::ObjectStore;
use fori_repo::Pathspec;
use options::{Detection, Names, Options};
pub(crate) use queue::Queue;
use render::Render;
use std::{cmp::Ordering, ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(crate) fn warn_rename_limit(setting: &str, needed: usize) {
    warn_limit(setting, queue::Limit { needed, ..Default::default() });
}

fn warn_limit(setting: &str, queue::Limit { needed, degraded, .. }: queue::Limit) {
    if degraded {
        eprintln!("warning: only found copies from modified paths due to too many files.");
    } else if needed != 0 {
        eprintln!("warning: exhaustive rename detection was skipped due to too many files.");
    }
    if needed != 0 {
        eprintln!("warning: you may want to set your {setting} variable to at least {needed} and retry the command.");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Tree,
    Pairs,
    Index,
    Files,
    Diff,
    Log,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    plumbing(b"diff-tree", options::arguments(args, false).and_then(|args| tree(ctx, &args)))
}

fn plumbing(name: &[u8], result: Result<ExitStatus>) -> Result<ExitStatus> {
    match result {
        Err(error) if matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("invalid option: ")) => {
            crate::help::usage_error(name)
        }
        result => result.or_else(option_error),
    }
}

fn tree(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let flags = args.iter().take_while(|s| !options::ends_options(s));
    if flags.clone().any(|s| {
        let name = s.as_bytes().split(|&b| b == b'=').next().unwrap_or_default();
        matches!(
            name,
            b"--stdin"
                | b"-m"
                | b"--dd"
                | b"-v"
                | b"--always"
                | b"--no-diff-merges"
                | b"--diff-merges"
                | b"--remerge-diff"
                | b"--pretty"
                | b"--format"
                | b"--oneline"
                | b"--parents"
                | b"--abbrev-commit"
                | b"--no-abbrev-commit"
                | b"--notes"
                | b"--no-notes"
                | b"--date"
                | b"--relative-date"
                | b"--encoding"
                | b"--expand-tabs"
                | b"--no-expand-tabs"
                | b"--encode-email-headers"
                | b"--no-encode-email-headers"
        )
    }) {
        return stream::run(ctx, args);
    }
    direct(ctx, args)
}

fn direct(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let flags = args.iter().take_while(|s| !options::ends_options(s));
    let suppress = flags.clone().any(|s| matches!(s.as_bytes(), b"-s" | b"--no-patch"));
    if let Some(pos) = flags.clone().position(|arg| {
        matches!(arg.as_bytes(), b"--pretty" | b"--pretty=medium" | b"--pretty=oneline")
            || arg.as_bytes().starts_with(b"--format=")
            || suppress && arg.as_bytes().starts_with(b"--pretty=")
    }) {
        let mut plain = args.to_vec();
        let format = plain.remove(pos);
        let mut notes = Vec::new();
        let mut paths_started = false;
        plain.retain(|arg| {
            paths_started |= options::ends_options(arg);
            if !paths_started
                && (matches!(arg.as_bytes(), b"--notes" | b"--no-notes") || arg.as_bytes().starts_with(b"--notes="))
            {
                notes.push(arg.clone());
                false
            } else {
                true
            }
        });
        let (mut options, revs, paths) = Options::parse(ctx, &plain, Command::Tree)?;
        options.replace_blobs(ctx)?;
        let [name] = revs.as_slice() else {
            return Err(Error::unsupported("pretty diff-tree requires a single commit"));
        };
        let probe = options.quiet;
        let exit = options.exit;
        let nul = options.z;
        if name.windows(2).any(|s| s == b"..") || nul && !probe {
            return Err(Error::unsupported("pretty diff-tree range or NUL separator"));
        }
        let prefix = options.line_prefix.clone();
        options.record_prefix = !prefix.is_empty();
        let header = !options.no_id;
        options.no_id = true;
        // A suppressed patch still needs the comparison to select its heading.
        options.exit |= probe;
        let full = options.full_raw;
        let abbrev = options.abbrev;
        let mut changes = Vec::new();
        let separator = options.patch && options.stat;
        let mut late_error = None;
        let (status, combined) = if options.combined_tree || options.remerge {
            let capture = Some((&mut changes, &mut late_error));
            match ctx.repo.layout.format {
                Format::Sha1 => merge::show::<Sha1>(ctx, options, paths, name, capture),
                Format::Sha256 => merge::show::<Sha256>(ctx, options, paths, name, capture),
            }
        } else {
            match ctx.repo.layout.format {
                Format::Sha1 => compare::<Sha1>(ctx, Command::Tree, &options, &revs, &paths, Some(&mut changes)),
                Format::Sha256 => compare::<Sha256>(ctx, Command::Tree, &options, &revs, &paths, Some(&mut changes)),
            }
            .map(|status| (status, false))
        }?;
        // Combined output retains the merge heading even when no path survives.
        if header && (combined || !changes.is_empty() || probe && status == ExitStatus::Failure) {
            let oneline = format == "--pretty=oneline";
            let empty = format == "--format=";
            // Plumbing verifies explicit %G fields only, regardless of log.showSignature.
            let mut show =
                vec![OsString::from("-s"), OsString::from("--no-abbrev-commit"), OsString::from("--no-show-signature")];
            if notes.is_empty() && !format.as_bytes().starts_with(b"--format=") {
                show.push("--no-notes".into());
            }
            show.extend(notes);
            if format == "--pretty=medium" || format == "--pretty" {
                if full {
                    show.push("--no-abbrev".into());
                } else if let Some(width) = abbrev.filter(|n| *n != 0) {
                    show.push(format!("--abbrev={width}").into());
                }
            }
            if nul && format.as_bytes().starts_with(b"--format=") {
                show.push("-z".into());
            }
            if !prefix.is_empty() {
                let mut arg = OsString::from("--line-prefix=");
                arg.push(std::ffi::OsStr::from_bytes(&prefix));
                show.push(arg);
            }
            show.push(format);
            show.push(std::ffi::OsStr::from_bytes(name).to_owned());
            let result = crate::log::show(ctx, &show)?;
            if !matches!(result, ExitStatus::Success) {
                return Ok(result);
            }
            // The pretty renderer already wrote the empty format's prefix.
            if !empty && !probe && (!oneline || combined) {
                ctx.out.write_all(&prefix).map_err(output_error)?;
                ctx.line(if separator && !combined { b"---" } else { b"" })?;
            }
        }
        ctx.out.write_all(&changes).map_err(output_error)?;
        if let Some(error) = late_error {
            return Err(error);
        }
        return Ok(if probe && !exit && status == ExitStatus::Failure { ExitStatus::Success } else { status });
    }
    dispatch(ctx, args, Command::Tree)
}
pub(crate) fn files(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    plumbing(b"diff-files", options::arguments(args, false).and_then(|args| dispatch(ctx, &args, Command::Files)))
}
pub(crate) fn index(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    plumbing(b"diff-index", options::arguments(args, false).and_then(|args| dispatch(ctx, &args, Command::Index)))
}

pub(crate) fn sourced_diff(ctx: &mut Context<'_>, args: &[OsString], source: &[u8]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => sourced_blobs::<Sha1>(ctx, args, source),
        Format::Sha256 => sourced_blobs::<Sha256>(ctx, args, source),
    }
}

fn sourced_blobs<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], source: &[u8]) -> Result<ExitStatus> {
    let unsupported = || Error::refused("--attr-source diff requires two named blobs in one directory");
    let [.., left, right] = args else { return Err(unsupported()) };
    let store = ctx.objects::<H>()?;
    let path = |arg: &[u8]| -> Result<usize> {
        if arg.starts_with(b"-") {
            return Err(unsupported());
        }
        let colon = memchr::memchr(b':', arg).ok_or_else(unsupported)?;
        let id = revision::resolve_in(ctx, arg, &store)?.id;
        if store.header(&id)?.0 != ObjectKind::Blob {
            return Err(unsupported());
        }
        Ok(colon + 1)
    };
    let (a, b) = (left.as_bytes(), right.as_bytes());
    let old = a.get(path(a)?..).ok_or_else(unsupported)?;
    let new = b.get(path(b)?..).ok_or_else(unsupported)?;
    let parent = |name: &[u8]| memchr::memrchr(b'/', name).unwrap_or(0);
    if old.get(..parent(old)) != new.get(..parent(new)) {
        return Err(unsupported());
    }
    let tree = revision::resolve_in(ctx, source, &store)
        .and_then(|rev| revision::tree(&store, rev.id, &mut Vec::new()))
        .map_err(|e| match e.reason() {
            fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_) => {
                Error::invalid("bad --attr-source or GIT_ATTR_SOURCE")
            }
            _ => e,
        })?;
    let mut snapshot = fori_work::SnapshotAttributes::from_tree(&ctx.repo, tree, |id, data| store.read(id, data))?;
    snapshot.query(old, false)?;
    snapshot.query(new, false)?;
    let (opts, revs, paths) = Options::configured_from(
        Some(ctx),
        &ctx.repo.config,
        &ctx.cwd,
        args,
        Command::Diff,
        Some(snapshot.into_active()),
    )?;
    if revs != [a, b] || opts.cached || paths.patterns().next().is_some() || opts.tree_levels.is_some() {
        return Err(unsupported());
    }
    if opts.check || opts.words.is_some() || !opts.line_prefix.is_empty() {
        return Err(Error::refused("--attr-source diff with --check, --word-diff or --line-prefix"));
    }
    compare::<H>(ctx, Command::Diff, &opts, &revs, &paths, None)
}

pub(crate) fn diff(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let args = match options::arguments(args, false) {
        Ok(args) => args,
        Err(error) => return option_error(error),
    };
    match diff_inner(ctx, &args) {
        Err(error) if matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("invalid option: ")) =>
        {
            let flags = args.iter().take_while(|a| !options::ends_options(a));
            // Only the files-to-index form identifies a leftover switch by name.
            if !flags.into_iter().any(|a| {
                matches!(a.as_bytes(), b"--cached" | b"--staged")
                    || !a.as_bytes().starts_with(b"-") && !ctx.cwd.join(a).exists()
            }) {
                eprintln!("error: {error}");
            }
            eprintln!("{}", include_str!("diff_tree/usage.txt"));
            Ok(ExitStatus::Usage)
        }
        result => result.or_else(option_error),
    }
}

pub(crate) fn option_error(error: Error) -> Result<ExitStatus> {
    let fori_core::Reason::Invalid(message) = error.reason() else { return Err(error) };
    if message == "-n requires an argument" {
        eprintln!("error: {message}");
        return Ok(ExitStatus::Fatal);
    }
    if message.ends_with(" from command-line config or configuration file") {
        return Err(error);
    }
    if [
        "option `",
        "switch `",
        "option diff-algorithm ",
        "invalid value for '--max-depth': ",
        "unknown color-moved-ws mode ",
        "color-moved-ws: ",
        "color moved setting must ",
        "invalid regex given to -I:",
        "-S requires a non-empty argument",
        "-G requires a non-empty argument",
        "unable to resolve '",
        "--unified expects ",
        "stat-",
        "invalid --stat value:",
        "unknown change class ",
        "invalid argument to find-renames",
        "invalid argument to find-copies",
        "break-rewrites expects ",
        "bad --word-diff argument:",
        "failed to parse --submodule option parameter:",
        "output-indicator-",
    ]
    .iter()
    .any(|s| message.starts_with(s))
        || message.contains(" for option `inter-hunk-context' not in range ")
        || message.contains(" for switch `l' not in range ")
    {
        eprintln!("error: {message}");
    } else {
        return Err(error);
    }
    Ok(ExitStatus::Usage)
}
fn diff_inner(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let Some(status) = no_index::repository(ctx, args)? {
        return Ok(status);
    }
    if args.iter().any(|a| matches!(a.as_bytes(), b"--cached" | b"--staged"))
        && args.iter().all(|a| {
            matches!(
                a.as_bytes(),
                b"--cached"
                    | b"--staged"
                    | b"--raw"
                    | b"--name-only"
                    | b"--name-status"
                    | b"-z"
                    | b"--no-abbrev"
                    | b"--quiet"
                    | b"--exit-code"
            )
        })
        && args.iter().any(|a| matches!(a.as_bytes(), b"--raw" | b"--name-only" | b"--name-status" | b"--quiet"))
        && !ctx.repo.config.entries().any(|(_, k, v)| {
            matches!(k, b"diff.ignoresubmodules" | b"diff.relative" | b"diff.orderfile")
                || k == b"diff.renames" && v == Some(b"copies")
                || k.starts_with(b"submodule.") && k.ends_with(b".ignore")
        })
        // Silent and record-only exit checks can still compare converted contents.
        && !(args.iter().any(|a| matches!(a.as_bytes(), b"--quiet" | b"--exit-code"))
            && (drivers::Drivers::configured_textconv(&ctx.repo.config) || drivers::Drivers::configured_external(&ctx.repo.config)))
        // The short staged walk never checks for populated sparse boundaries.
        && !ctx.repo.config.boolean("index.sparse", false)?
        && !ctx.repo.layout.worktree.as_ref().is_some_and(|root| root.join(".gitmodules").is_file())
    {
        // The short staged path buffers all output until the walk finishes.
        // A deletion plus addition needs the full rename queue instead.
        match crate::diff::run(ctx, args) {
            Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(reason) if reason == "staged rename detection") =>
                {}
            result => return result,
        }
    }
    dispatch(ctx, args, Command::Diff)
}

pub(crate) fn capture_diff(ctx: &mut Context<'_>, args: &[OsString], dest: &mut Vec<u8>) -> Result<ExitStatus> {
    capture(ctx, args, dest, false, false)
}

pub(crate) fn capture_tool_diff(ctx: &mut Context<'_>, args: &[OsString], dest: &mut Vec<u8>) -> Result<ExitStatus> {
    capture(ctx, args, dest, false, true)
}

pub(crate) fn verify_diff(ctx: &mut Context<'_>, args: &[OsString], dest: &mut Vec<u8>) -> Result<ExitStatus> {
    capture(ctx, args, dest, true, false)
}

fn capture(
    ctx: &mut Context<'_>,
    args: &[OsString],
    dest: &mut Vec<u8>,
    verify_worktree: bool,
    tool_raw: bool,
) -> Result<ExitStatus> {
    let (mut opts, mut revs, paths) = Options::parse(ctx, args, Command::Diff)?;
    opts.verify_worktree = verify_worktree;
    opts.tool_raw = tool_raw;
    let expanded;
    if tool_raw
        && let [arg] = revs.as_slice()
        && !arg.contains(&b':')
    {
        if arg.ends_with(b"^!") || arg.ends_with(b"^@") || crate::ranges::parent_range(arg)?.is_some() {
            expanded = match ctx.repo.layout.format {
                Format::Sha1 => parent_revisions::<Sha1>(ctx, Command::Diff, arg, false)?,
                Format::Sha256 => parent_revisions::<Sha256>(ctx, Command::Diff, arg, false)?,
            };
            revs = expanded.iter().map(String::as_bytes).collect();
        } else if let Some(name) = arg.strip_prefix(b"^")
            && !name.is_empty()
        {
            revs[0] = name;
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, Command::Diff, &opts, &revs, &paths, Some(dest)),
        Format::Sha256 => compare::<Sha256>(ctx, Command::Diff, &opts, &revs, &paths, Some(dest)),
    }
}

fn parent_revisions<H: HashKind>(
    ctx: &Context<'_>,
    command: Command,
    arg: &[u8],
    after_other: bool,
) -> Result<Vec<String>> {
    let store = ctx.objects::<H>()?;
    let mut range = crate::ranges::Range::default();
    range.add(ctx, &store, &mut crate::ranges::history(ctx, &store)?, arg)?;
    if after_other {
        // The preceding operand is the combined result; preserve B^!'s pending order.
        return Ok(range.negative.into_iter().chain(range.tips).map(|id| id.to_string()).collect());
    }
    match range.negative.as_slice() {
        [] => (),
        [parent] => range.tips.insert(0, *parent),
        // diff-tree treats a merge exclusion as the single merge commit.
        parents if command != Command::Tree => range.tips.extend_from_slice(parents),
        _ => (),
    }
    Ok(range.tips.iter().map(ToString::to_string).collect())
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString], command: Command) -> Result<ExitStatus> {
    let (mut args, dest) = if command == Command::Diff {
        destination::Outputs::extract(Some(ctx), &ctx.cwd, args)?
    } else {
        (std::borrow::Cow::Borrowed(args), None)
    };
    let (stage, files_quiet) = if matches!(command, Command::Diff | Command::Files) {
        worktree::stage_args(&mut args)?
    } else {
        (None, false)
    };
    let (mut opts, mut revs, paths) = Options::configured(Some(ctx), &ctx.repo.config, &ctx.cwd, &args, command)?;
    opts.worktree_stage = stage;
    if matches!(command, Command::Diff | Command::Tree) && !revs.is_empty() {
        opts.replace_blobs(ctx)?;
    }
    let expanded;
    if matches!(command, Command::Diff | Command::Tree)
        && !opts.merge_base
        && let [first, arg] = revs.as_slice()
        && !crate::ranges::object_path(arg)
        && arg.ends_with(b"^!")
        && !first.starts_with(b"^")
        && crate::ranges::dots(first).is_none()
    {
        expanded = match ctx.repo.layout.format {
            Format::Sha1 => parent_revisions::<Sha1>(ctx, command, arg, true)?,
            Format::Sha256 => parent_revisions::<Sha256>(ctx, command, arg, true)?,
        };
        revs = std::iter::once(*first).chain(expanded.iter().map(String::as_bytes)).collect();
    } else if matches!(command, Command::Diff | Command::Tree | Command::Index)
        && let [arg] = revs.as_slice()
        && !arg.contains(&b':')
        && (arg.ends_with(b"^!") || arg.ends_with(b"^@") || crate::ranges::parent_range(arg)?.is_some())
    {
        expanded = match ctx.repo.layout.format {
            Format::Sha1 => parent_revisions::<Sha1>(ctx, command, arg, false)?,
            Format::Sha256 => parent_revisions::<Sha256>(ctx, command, arg, false)?,
        };
        revs = expanded.iter().map(String::as_bytes).collect();
        if opts.tree_levels.is_some() && command == Command::Diff {
            match revs.len() {
                0 => return Err(Error::invalid("max-depth is not supported for worktree diffs")),
                1 => return Err(Error::invalid("max-depth is not supported for index diffs")),
                2 => (),
                _ => return Err(Error::refused("--max-depth in a combined diff")),
            }
        }
        if opts.prefixes == Some((b"c/", b"w/")) && revs.len() != 1 {
            opts.prefixes = revs.is_empty().then_some((b"i/", b"w/"));
        }
    } else {
        opts.direct_revisions = command == Command::Diff && !opts.merge_base;
    }
    // Resolve invalid arities too: an unknown name is fatal before the usage check.
    let validate = |ctx: &Context<'_>, names: &[&[u8]]| {
        let explicit = args.iter().any(|a| a == "--");
        match ctx.repo.layout.format {
            Format::Sha1 => stream::validate_revisions::<Sha1>(ctx, names, explicit),
            Format::Sha256 => stream::validate_revisions::<Sha256>(ctx, names, explicit),
        }
    };
    if command == Command::Diff
        && ((stage.is_some() || files_quiet) && (opts.cached || !revs.is_empty()) || opts.cached && revs.len() == 2)
    {
        validate(ctx, &revs)?;
        return crate::help::repository_diff_usage(false);
    }
    if command == Command::Files && (!revs.is_empty() || stage.is_some_and(|s| s > 3)) {
        if !revs.is_empty() {
            validate(ctx, &revs)?;
        }
        return crate::help::usage_error(b"diff-files");
    }
    if command == Command::Index
        && (revs.len() != 1
            || revs.iter().any(|rev| !crate::ranges::object_path(rev) && crate::ranges::dots(rev).is_some()))
    {
        if !revs.is_empty() {
            validate(ctx, &revs)?;
        }
        return crate::help::usage_error(b"diff-index");
    }
    if command == Command::Tree && revs.is_empty() && !opts.merge_base {
        return crate::help::usage_error(b"diff-tree");
    }
    if opts.merge_base {
        if revs.iter().any(|rev| rev.windows(2).any(|p| p == b"..")) {
            return Err(Error::invalid("--merge-base does not work with ranges"));
        }
        if command == Command::Tree && revs.len() != 2 {
            return Err(Error::invalid("--merge-base only works with two commits"));
        }
        if revs.is_empty() || revs.len() > 2 || (opts.cached || command == Command::Index) && revs.len() != 1 {
            eprintln!("usage: git diff --merge-base <commit> [<commit>]");
            return Ok(ExitStatus::Usage);
        }
    }
    if command == Command::Tree
        && (revs.len() > 2
            || revs.len() == 2
                && revs.iter().any(|arg| !crate::ranges::object_path(arg) && crate::ranges::dots(arg).is_some()))
        && validate(ctx, &revs)? > 2
    {
        return Ok(ExitStatus::Success);
    }
    if command == Command::Diff && !opts.cached {
        if revs.len() > 1 && revs.iter().any(|arg| !arg.contains(&b':') && arg.windows(2).any(|w| w == b"..")) {
            eprintln!("usage: git diff [<options>] <commit>..<commit> [--] [<path>...]");
            return Ok(ExitStatus::Usage);
        }
        // Split a two-dot pair before asking the commit walker to peel it:
        // both ends can name blobs, complete with their tree modes.
        if let [arg] = revs.as_slice()
            && let Some(at) = arg.windows(2).position(|w| w == b"..")
        {
            let (left, tail) = arg.split_at(at);
            if let Some(right) = tail.strip_prefix(b"..")
                && !left.is_empty()
                && !right.is_empty()
                && !right.starts_with(b".")
                && (!left.contains(&b':') || right.contains(&b':'))
            {
                revs = vec![left, right];
            }
        }
    }
    opts.record_prefix = !opts.line_prefix.is_empty()
        && (command == Command::Tree
            || opts.patch
                && (command != Command::Diff
                    || revs.len() <= 1
                    || opts.drivers.as_ref().is_some_and(|d| d.has_external()))
            || opts.z
            || opts.check
            || opts.words.is_some()
            || opts.combined_tree
            || revs.len() >= 3);
    if command == Command::Tree
        && (opts.combined_tree || opts.separate || opts.remerge)
        && let [name] = revs.as_slice()
        && !name.windows(2).any(|w| w == b"..")
    {
        return match ctx.repo.layout.format {
            Format::Sha1 => merge::show::<Sha1>(ctx, opts, paths, name, None),
            Format::Sha256 => merge::show::<Sha256>(ctx, opts, paths, name, None),
        }
        .map(|(status, _)| status);
    }
    let diagnose = |ctx: &Context<'_>, error| {
        if revision::is_missing(&error) && !revs.is_empty() {
            validate(ctx, &revs)?;
        }
        Err(error)
    };
    if command == Command::Diff && opts.combined_paths && revs.len() < 3 {
        return Err(Error::unsupported("combined paths require a merge comparison"));
    }
    opts.prepare_quick();
    if command == Command::Diff && revs.len() >= 3 {
        if dest.is_some() || !opts.anchors.is_empty() || opts.remerge {
            return Err(Error::unsupported("combined diff options"));
        }
        let diff =
            LogDiff { opts, paths, high: ctx.repo.config.boolean("core.quotepath", true)?, status: Default::default() };
        return match ctx.repo.layout.format {
            Format::Sha1 => diff.multi::<Sha1>(ctx, &revs),
            Format::Sha256 => diff.multi::<Sha256>(ctx, &revs),
        }
        .or_else(|error| diagnose(ctx, error));
    }
    // A later child can refuse. Keep recursive output private and skip the
    // optional index refresh until every nested comparison has succeeded.
    opts.refresh_children =
        command == Command::Diff && dest.is_none() && opts.patch && opts.submodule == options::Submodule::Diff;
    let mut buffered =
        (dest.is_some() || !opts.line_prefix.is_empty() || opts.patch && opts.submodule == options::Submodule::Diff)
            .then(Vec::new);
    let status = match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, command, &opts, &revs, &paths, buffered.as_mut()),
        Format::Sha256 => compare::<Sha256>(ctx, command, &opts, &revs, &paths, buffered.as_mut()),
    }
    .or_else(|error| diagnose(ctx, error))?;
    if let Some(bytes) = buffered {
        if let Some(dest) = dest {
            if opts.record_prefix || opts.line_prefix.is_empty() {
                dest.publish(&bytes)?;
            } else {
                dest.publish_with(|file| opts.write_output(file, &bytes))?;
            }
        } else if opts.record_prefix {
            ctx.out.write_all(&bytes).map_err(output_error)?;
        } else {
            opts.write_output(ctx.out, &bytes)?;
        }
    }
    Ok(status)
}

enum Header<H: HashKind> {
    Deferred,
    Id(Id<H>, bool),
    Pretty { bytes: Vec<u8>, separator: bool, gap: &'static [u8], term: Option<u8> },
}

struct Output<'a, 'w, H: HashKind> {
    store: &'a ObjectStore<H>,
    opts: &'a Options,
    paths: &'a Pathspec,
    batches: Batches<'a, H>,
    links: Option<gitlinks::Links<'a>>,
    queue: Queue<H>,
    render: Render,
    out: &'w mut dyn Write,
    header: Option<Header<H>>,
    changed: bool,
}
impl Options {
    fn top_sources(&self) -> bool {
        !self.recursive && self.harder && self.detection == Detection::Copies
    }

    fn walk<H: HashKind>(
        &self,
        store: &impl fori_diff::ReadTrees<H>,
        before: Option<Id<H>>,
        after: Option<Id<H>>,
        mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
    ) -> Result<()> {
        if !self.show_trees && self.find_objects.is_empty() {
            return tree_to_tree_with_limit(store, before, after, self.max_depth, emit);
        }
        fori_diff::tree_to_tree_with_directories(store, before, after, self.max_depth, |c| {
            if c.before.or(c.after).is_some_and(|i| i.mode == fori_diff::DIRECTORY)
                && !self.find_objects.is_empty()
                && ![c.before, c.after].into_iter().flatten().any(|item| self.find_objects.contains(item.id.as_bytes()))
            {
                return Ok(());
            }
            emit(c)
        })
    }
}
impl<H: HashKind> Output<'_, '_, H> {
    fn push(&mut self, c: Change<'_, H>) -> Result<()> {
        self.push_with_attrs(c, None)
    }
    fn tree_entry<F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
        &mut self,
        c: Change<'_, H>,
        walk: AttrWalk,
        source: Option<&mut crate::check_attr::PathAttributes<'_, H, F>>,
    ) -> Result<()> {
        let resolved = match source {
            Some(s) => walk.resolve(s, self.paths, c.path)?,
            None => None,
        };
        let attrs = resolved.as_ref();
        if !c.unmerged && c.before == c.after {
            if self.opts.top_sources()
                && let Some(item) = c.before
                && self.paths.matches(c.path, attrs)?
            {
                self.queue.copy_source(c.path, item);
            }
            return Ok(());
        }
        self.push_with_attrs(c, attrs)
    }
    fn unchanged<F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
        &mut self,
        before: Option<Id<H>>,
        after: Option<Id<H>>,
        walk: AttrWalk,
        mut source: Option<&mut crate::check_attr::PathAttributes<'_, H, F>>,
    ) -> Result<()> {
        // Nonrecursive copies already saw exactly the entries at this level.
        if self.opts.top_sources() {
            return Ok(());
        }
        let tree = if self.opts.reverse { after.or(before) } else { before };
        self.queue.unchanged(
            &stage::Store(self.store),
            tree,
            |path| {
                let attrs = match &mut source {
                    Some(s) => walk.resolve(s, self.paths, path)?,
                    None => None,
                };
                self.paths.matches(path, attrs.as_ref())
            },
            self.opts,
        )
    }
    fn matches_entry(&self, c: &Change<'_, H>, attrs: Option<&fori_repo::Resolved<'_>>) -> Result<bool> {
        let directory = c.before.is_some_and(|i| i.mode == 0o040000) || c.after.is_some_and(|i| i.mode == 0o040000);
        if directory && attrs.is_some() {
            Ok(self.paths.matches_tree_directory(c.path, self.opts.recursive))
        } else if (directory || c.gitlink()) && attrs.is_none() {
            self.paths.matches_directory(c.path, directory)
        } else {
            self.paths.matches_entry(c.path, c.gitlink(), attrs)
        }
    }
    fn push_with_attrs(&mut self, c: Change<'_, H>, attrs: Option<&fori_repo::Resolved<'_>>) -> Result<()> {
        if !self.matches_entry(&c, attrs)? {
            return Ok(());
        }
        self.push_matched(c, c.gitlink())
    }
    fn push_matched(&mut self, c: Change<'_, H>, gitlink: bool) -> Result<()> {
        if gitlink
            && let Some(links) = &mut self.links
            && links.policy(c.path, self.opts)? == crate::status::submodules::Ignore::All
        {
            return Ok(());
        }
        self.selected(c, false)
    }
    fn selected(&mut self, c: Change<'_, H>, unknown: bool) -> Result<()> {
        self.with_dirty(c, unknown, *b"..")
    }
    fn with_dirty(&mut self, c: Change<'_, H>, unknown: bool, dirty: [u8; 2]) -> Result<()> {
        // The unmerged marker is not a comparison against the selected stage.
        self.queue.add(c, self.opts.reverse && !c.unmerged);
        if let Some(p) = self.queue.pairs.last_mut() {
            p.unknown = unknown;
            p.dirty = dirty;
        }
        if self.opts.detection == Detection::Off
            && self.opts.order.is_none()
            && self.opts.rotate.is_none()
            && !self.opts.summary()
            && self.opts.drivers.is_none()
            && !self.opts.moved.active()
            && !self.opts.pickaxe_all
            && !self.opts.statuses.all_or_none()
            && !(self.opts.patch && self.opts.names != Names::None)
            && !self.batches.defer
            && self.queue.pairs.len() >= 64
        {
            self.flush()?;
        }
        Ok(())
    }
    fn heading(&mut self, with_diff: bool) -> Result<()> {
        let Some(header) = self.header.take() else { return Ok(()) };
        let opts = self.opts;
        match header {
            // Consuming the marker selects a signed heading without starting a verifier yet.
            Header::Deferred => (),
            Header::Id(id, excluded) => {
                self.out.write_all(&opts.line_prefix).map_err(output_error)?;
                if excluded {
                    self.out.write_all(b"^ ").map_err(output_error)?;
                }
                self.out
                    .write_all(id.hex().as_bytes())
                    .and_then(|()| self.out.write_all(&[opts.term()]))
                    .map_err(output_error)?;
            }
            Header::Pretty { bytes, separator, gap, term } => {
                if separator && let Some(newline) = self.render.previous_heading {
                    if newline && !opts.z {
                        self.out.write_all(&opts.line_prefix).map_err(output_error)?;
                    }
                    self.out.write_all(&[opts.term()]).map_err(output_error)?;
                }
                self.render.previous_heading = Some(bytes.ends_with(b"\n"));
                // graph_show_strbuf scans for line breaks up to the first NUL,
                // then writes the remaining bytes as one field.
                let (lines, tail) = bytes.split_at(memchr::memchr(0, &bytes).unwrap_or(bytes.len()));
                if lines.is_empty() {
                    self.out.write_all(&opts.line_prefix).map_err(output_error)?;
                } else {
                    opts.write_output(self.out, lines)?;
                }
                self.out.write_all(tail).map_err(output_error)?;
                if let Some(term) = term {
                    if bytes.ends_with(b"\n") {
                        self.out.write_all(&opts.line_prefix).map_err(output_error)?;
                    }
                    self.out.write_all(&[term]).map_err(output_error)?;
                }
                if with_diff && !opts.quiet && !gap.is_empty() {
                    opts.write_output(self.out, gap)?;
                }
            }
        }
        Ok(())
    }
    fn receipt(&self) -> Receipt {
        Receipt {
            changed: self.changed,
            checked: self.render.check_failed,
            selected: self.render.selected,
            patch_start: self.render.patch_start,
        }
    }

    // Batch after path selection, before similarity scoring reads any blobs.
    fn finish(mut self, ctx: Option<&Context<'_>>) -> Result<Receipt> {
        if let Some(ctx) = ctx {
            let opts = self.opts;
            let mut ids = Vec::new();
            let mut moves = std::collections::BTreeMap::new();
            for pair in &self.queue.pairs {
                if !queue::name(&self.queue.paths, pair.path.clone())?.starts_with(&opts.relative) {
                    continue;
                }
                if pair.old.id == pair.new.id {
                    if batch::unchanged_blob_body(opts, pair) {
                        ids.push(pair.old.id);
                    }
                    continue;
                }
                for (item, delta) in [(pair.old, -1i64), (pair.new, 1)] {
                    if matches!(item.mode, 0 | 0o160000 | 0o040000) || item.id.is_null() {
                        continue;
                    }
                    if opts.detection != Detection::Off && matches!(pair.status, b'A' | b'D') {
                        *moves.entry(item.id).or_insert(0) += delta;
                    } else if opts.bodies() {
                        ids.push(item.id);
                    }
                }
            }
            // Exact moves need no content except for binary-aware statistics.
            let similarity = moves.values().any(|n| *n < 0) && moves.values().any(|n| *n > 0);
            ids.extend(moves.into_iter().filter_map(|(id, n)| {
                (opts.stat || opts.numstat || n != 0 && (opts.bodies() || similarity)).then_some(id)
            }));
            ids.retain(|id| self.queue.content(*id).is_none());
            opts.blob_ids(&mut ids)?;
            if crate::transfer::promisor::ensure(ctx, self.store, ids)? {
                let store = ctx.objects::<H>()?;
                let mut batches = Batches::new(&store, self.batches.minimum()?, self.batches.high);
                batches.display_only = self.batches.display_only;
                let mut output = Output {
                    store: &store,
                    batches,
                    opts,
                    paths: self.paths,
                    links: self.links,
                    queue: self.queue,
                    render: self.render,
                    out: self.out,
                    header: self.header,
                    changed: self.changed,
                };
                output.flush().map_err(|e| match e.reason() {
                    fori_core::Reason::Unsupported(_) => Error::invalid(e.to_string()),
                    _ => e,
                })?;
                return Ok(output.receipt());
            }
        }
        self.flush()?;
        Ok(self.receipt())
    }

    fn accept_tree_pair(&self) -> bool {
        // A quick tree walk stops before pickaxe and rotation, not after them.
        self.queue.pairs.is_empty() || !self.opts.quick || self.opts.statuses.active() || self.opts.content_filter()
    }

    fn begin_comparison(&mut self) -> bool {
        // Quick mode tests the previous result before walking the next tree.
        let skip = self.opts.quick && !self.opts.statuses.active() && self.changed;
        if !self.opts.content_filter() {
            self.changed = false;
        }
        !skip
    }

    fn flush_request(&mut self) -> Result<()> {
        // Discarding a failed --pickaxe-all selection can replace the renderer.
        let checked = self.render.check_failed;
        self.flush()?;
        self.render.check_failed |= checked;
        self.render.next_request();
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.queue.pairs.is_empty() && self.render.conflicts.is_empty() {
            return Ok(());
        }
        let opts = self.opts;
        if !opts.relative.is_empty() {
            let paths = &self.queue.paths;
            self.queue.pairs.retain(|p| paths.get(p.path.clone()).is_some_and(|path| path.starts_with(&opts.relative)));
            if self.queue.pairs.is_empty() {
                self.queue.clear();
                return Ok(());
            }
        }
        let needed = self.queue.detect_changes(self.store, opts)?;
        if !opts.quiet_rename_limit {
            if let Some(limit) = &opts.walk_limit {
                let mut total = limit.take();
                // A log walk takes the maximum. A diff-tree request keeps the
                // last matrix check, including any pending command-line comparison.
                if !opts.separate && !opts.stream {
                    total.needed = total.needed.max(needed.needed);
                } else if needed.checked {
                    total.needed = needed.needed;
                }
                total.degraded |= needed.degraded;
                limit.set(total);
            } else {
                warn_limit("diff.renameLimit", needed);
            }
        }
        // Pickaxe converts before ordering and status filtering. Patch output converts the survivors separately.
        self.render.preselected = opts.order.is_some()
            || opts.rotate.is_some()
            || opts.pickaxe.is_some() && opts.drivers.is_some()
            || opts.detection == Detection::Copies && (opts.pickaxe.is_some() || !opts.find_objects.is_empty());
        if self.render.preselected {
            self.queue.select_ordered(opts, &mut self.batches, self.render.request, false)?;
        } else {
            self.queue.filter_objects(opts);
        }
        // A delete/add pair can become a rename, and an unchanged source a copy.
        // Only final pair statuses participate in --diff-filter.
        if opts.statuses.active() {
            if self.render.preselected {
                self.queue.filter_status(opts);
            } else {
                self.queue.filter(opts);
            }
            if self.queue.pairs.is_empty() && self.render.conflicts.is_empty() {
                self.queue.clear();
                return Ok(());
            }
        }
        if !self.render.conflicts.is_empty() {
            self.conflict_headers()?;
        }
        if self.render.remerge_order
            && (opts.names == Names::None && !opts.summary() || opts.words.is_some() || opts.moved.active())
        {
            let paths = &self.queue.paths;
            self.queue.pairs.sort_by_key(|p| paths.get(p.from.clone().unwrap_or_else(|| p.path.clone())));
            self.render.remerge_order = false;
        }
        self.emit()?;
        self.queue.clear();
        self.render.raw.clear();
        self.render.clear_patch();
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Request {
    #[default]
    Direct,
    AutoRefresh,
    Input,
    InputAfterInitial,
}

impl Request {
    fn strict_rotation(self, opts: &Options) -> bool {
        matches!(self, Self::Direct | Self::AutoRefresh) && matches!(opts.rotate, Some((_, _, true)))
    }
}

impl<H: HashKind> Queue<H> {
    fn select_ordered(
        &mut self,
        opts: &Options,
        batches: &mut Batches<'_, H>,
        request: Request,
        parent: bool,
    ) -> Result<()> {
        // A deleted source becomes a rename only on its last use. Skipped destinations
        // still count towards the original total, but do not consume a use.
        let mut uses = std::collections::HashMap::new();
        if opts.detection == Detection::Copies {
            for p in &self.pairs {
                if let Some(from) = &p.from {
                    let (count, deleted) = uses.entry(from.start).or_insert((0usize, false));
                    *count += 1;
                    *deleted |= p.status == b'R';
                }
            }
        }
        self.filter_objects(opts);
        if opts.pickaxe.is_some() {
            batches.select(self, opts)?;
        }
        // Combined walks defer the order file until after parent-local diffcore.
        if !parent {
            self.order(opts, request);
        }
        self.rotate(opts, request)?;
        if !uses.is_empty() {
            for p in &mut self.pairs {
                if let Some(from) = &p.from
                    && let Some((count, true)) = uses.get_mut(&from.start)
                {
                    *count -= 1;
                    p.status = if *count == 0 { b'R' } else { b'C' };
                }
            }
        }
        Ok(())
    }

    fn order(&mut self, opts: &Options, request: Request) {
        if opts.order.is_some() && request != Request::InputAfterInitial {
            self.pairs.sort_by_cached_key(|p| opts.rank(self.paths.get(p.path.clone()).unwrap_or_default()));
        }
    }

    fn rotate(&mut self, opts: &Options, request: Request) -> Result<()> {
        if let Some((path, skip, _)) = &opts.rotate
            && !self.pairs.is_empty()
        {
            let strict = request.strict_rotation(opts);
            let pos = self.pairs.iter().position(|p| {
                let name = self.paths.get(p.path.clone()).unwrap_or_default();
                name == path || !strict && name > path.as_slice()
            });
            let pos = match pos {
                Some(pos) => pos,
                None if strict => {
                    return Err(Error::invalid(format!(
                        "No such path '{}' in the diff",
                        String::from_utf8_lossy(path)
                    )));
                }
                // A non-strict target beyond the last path leaves even --skip-to unchanged.
                None => 0,
            };
            if *skip {
                self.pairs.drain(..pos);
            } else {
                self.pairs.rotate_left(pos);
            }
        }
        Ok(())
    }
}

impl<H: HashKind> Output<'_, '_, H> {
    // Render an already selected queue. Combined stats still need these pairs
    // afterwards for the intersection with the remaining parents.
    fn emit(&mut self) -> Result<()> {
        let opts = self.opts;
        if !self.render.preselected {
            self.queue.order(opts, self.render.request);
            self.queue.rotate(opts, self.render.request)?;
        }
        if let Some(drivers) = &opts.drivers {
            drivers.total.set(self.queue.pairs.len());
        }
        let changed = match self.batches.render(&self.queue, opts, &mut self.render, self.links.as_ref()) {
            Err(error) if self.render.external_failed => {
                self.out.write_all(&self.render.patch).map_err(output_error)?;
                return Err(error);
            }
            result => result?,
        };
        if self.render.discard(opts) {
            let previous = self.render.previous_heading;
            self.render = Render::default();
            self.render.previous_heading = previous;
            return Ok(());
        }
        self.render.finish_patch(opts);
        // A selected pair still introduces a heading and stat separator when -I hides every hunk.
        let suppressed = std::mem::take(&mut self.render.suppressed);
        if (changed || suppressed || opts.pickaxe.is_none() && opts.find_objects.is_empty())
            && !self.queue.pairs.is_empty()
            && !opts.no_id
        {
            self.heading(true)?;
        }
        // Git's compute_diffstat replaces found_changes for a nonempty selection.
        if opts.stream && opts.content_filter() && opts.line_stats() && (changed || suppressed) {
            self.changed = changed;
        } else {
            self.changed |= changed || opts.stream && suppressed && !opts.content_filter();
        }
        self.render.selected |= changed || suppressed;
        if !opts.quiet {
            let records = self.render.framed_len(opts);
            let mut separator = opts.names == Names::Raw || opts.line_stats();
            if opts.summary() {
                self.render.stats.render(opts, &mut self.render.raw)?;
                if let Some(settings) = opts.dirstat {
                    self.render.directories.render(settings, &mut self.render.raw)?;
                }
                if let Some(quote) = opts.merge_summary {
                    if !self.render.conflicts.is_empty() {
                        self.queue.pairs.retain(|p| p.status != b'U');
                    }
                    if !self.render.omitted.is_empty() {
                        self.queue.pairs.retain(|p| !self.render.omitted.contains(&p.path.start));
                    }
                    let before = self.render.raw.len();
                    crate::merge::stat::summary(&self.queue, &mut self.render.raw, quote)?;
                    separator |= self.render.raw.len() != before;
                }
            }
            // Git separates requested raw/stat sections even when the selected
            // pairs have no printable hunks or line counts.
            if separator && (!self.render.patch.is_empty() || suppressed && opts.patch) {
                self.render.raw.push(opts.term());
                // Mail has no line prefix and queues all stats before the first hunk.
                self.render.patch_start = Some(self.render.raw.len());
            }
            if opts.record_prefix {
                self.render.write(opts, self.out, records)?;
            } else {
                self.out
                    .write_all(&self.render.raw)
                    .and_then(|()| self.out.write_all(&self.render.patch))
                    .map_err(output_error)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn status_patch<H: HashKind>(
    ctx: &mut Context<'_>,
    cached: bool,
    mnemonic: bool,
    baseline: Option<Id<H>>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let args = [OsString::from("--cached")];
    let (mut opts, _, paths) = Options::parse(ctx, if cached { &args } else { &[] }, Command::Diff)?;
    if mnemonic {
        // A commit -a preview reads the worktree as the proposed index.
        opts.prefixes = Some(if cached || baseline.is_some() { (b"c/", b"i/") } else { (b"i/", b"w/") });
    }
    let hex = baseline.map(|id| id.hex());
    let rev = hex.as_ref().map(|s| s.as_bytes());
    compare::<H>(ctx, Command::Diff, &opts, rev.as_slice(), &paths, Some(out))?;
    Ok(())
}

// A tree-to-tree display can represent duplicate records. Never enable
// this on the shared staging reader used to construct an index.
struct DisplayTrees<'r, 'a, H: HashKind, const DUPLICATES: bool> {
    reader: &'r std::cell::RefCell<fori_odb::Reader<'a, H>>,
    visit_equal: bool,
}
impl<H: HashKind, const DUPLICATES: bool> fori_diff::ReadTrees<H> for DisplayTrees<'_, '_, H, DUPLICATES> {
    const DISPLAY_DUPLICATES: bool = DUPLICATES;

    fn visit_equal_leaves(&self) -> bool {
        self.visit_equal
    }

    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        let mut reader = self.reader.try_borrow_mut().map_err(|_| Error::invalid("recursive tree read"))?;
        if reader.read(&id, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum AttrWalk {
    Index,
    DiffTree,
    TwoTrees,
}

type WorktreeAttrs<'a> = (&'a fori_repo::Repository, &'a [OsString]);

impl AttrWalk {
    fn rules<'a, H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
        self,
        cleaner: &'a mut fori_work::Cleaner<'_, H, F>,
        path: &[u8],
    ) -> Result<fori_repo::Resolved<'a>> {
        // Only plain two-tree diff stops at the nearest present ancestor.
        match self {
            Self::TwoTrees => cleaner.checkout_attributes(path),
            _ => cleaner.indexed_attributes(path),
        }
    }

    fn resolve<'a, H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
        self,
        source: &'a mut crate::check_attr::PathAttributes<'_, H, F>,
        paths: &Pathspec,
        path: &[u8],
    ) -> Result<Option<fori_repo::Resolved<'a>>> {
        if !paths.needs_attributes() {
            return Ok(None);
        }
        let mode = if paths.has_object_mode() {
            let rules = (paths.has_exclusions() && !paths.only_negative())
                .then(|| self.rules(&mut source.cleaner, path))
                .transpose()?;
            if paths.diff_needs_object_mode(path, !matches!(self, Self::Index), rules.as_ref())? {
                Some(source.work_mode(path)?)
            } else {
                None
            }
        } else {
            None
        };
        Ok(Some(self.rules(&mut source.cleaner, path)?.with_object_mode(mode)))
    }
}

// Git tree-diff.c checks the last applicable pathspec first. A later
// parent path can therefore shorten the budget for a nested argument.
fn descend(paths: &Pathspec, path: &[u8], levels: usize) -> bool {
    let within = |tail: &[u8]| memchr::memchr_iter(b'/', tail).count() < levels;
    if paths.patterns().next().is_none() {
        return within(path);
    }
    for root in paths.patterns().rev() {
        if root.strip_prefix(path).is_some_and(|rest| rest.starts_with(b"/")) {
            return true;
        }
        if let Some(rest) = path.strip_prefix(root)
            && (rest.is_empty() || rest.starts_with(b"/"))
        {
            return within(rest);
        }
    }
    false
}

fn compare<H: HashKind>(
    ctx: &mut Context<'_>,
    command: Command,
    opts: &Options,
    revs: &[&[u8]],
    paths: &Pathspec,
    destination: Option<&mut Vec<u8>>,
) -> Result<ExitStatus> {
    compare_with_ancestry::<H>(ctx, command, opts, revs, paths, destination, None)
}

fn compare_with_ancestry<H: HashKind>(
    ctx: &mut Context<'_>,
    command: Command,
    opts: &Options,
    revs: &[&[u8]],
    paths: &Pathspec,
    destination: Option<&mut Vec<u8>>,
    ancestry: Option<&fori_history::Overrides<H>>,
) -> Result<ExitStatus> {
    let mut store = if destination.is_some() { ctx.objects::<H>()? } else { ctx.display_objects::<H>()? };
    if command == Command::Tree && destination.is_none() {
        store.prefer_nearby_tree_blocks();
    }
    let mut buf = Vec::new();
    let resolve = |name: &[u8]| revision::resolve_in(ctx, name, &store).map(|r| r.id);
    let mut tree = |id, map: &fori_history::Overrides<H>| {
        // A tag still names the logical commit; only its comparison reads the replacement.
        let target = if map.has_replacements() { map.resolve(peel(&store, id, Peel::Tags, &mut buf)?.0)? } else { id };
        peel(&store, target, Peel::To(ObjectKind::Tree), &mut buf).map(|r| r.0)
    };
    let mut header = None;
    let mut blobs = None;
    // Prepare direct revisions only after resolving the first operand. Ranges
    // and parent expansions already have a walk; worktree-only diffs have none.
    let prepare = || {
        if opts.direct_revisions {
            Ok(crate::ranges::display_history(ctx, &store)?.into_overrides())
        } else {
            crate::ranges::display_overrides(ctx)
        }
    };
    let mut work_blob = None;
    let one;
    let two;
    let revs = match revs {
        [name] if let Some(plain) = name.strip_prefix(b"^") => {
            one = [plain];
            one.as_slice()
        }
        [a, b] if a.starts_with(b"^") || b.starts_with(b"^") => {
            let left = a.strip_prefix(b"^");
            let right = b.strip_prefix(b"^");
            two = match (left, right) {
                (None, Some(right)) => [right, *a],
                (left, right) => [left.unwrap_or(a), right.unwrap_or(b)],
            };
            two.as_slice()
        }
        _ => revs,
    };
    let (before, after) = match (command, revs, opts.cached) {
        (_, [first, rest @ ..], _) if opts.merge_base => {
            let mut scratch = Vec::new();
            let mut commit = |name: &[u8]| {
                let id = resolve(name)?;
                let (peeled, kind) = peel(&store, id, Peel::Tags, &mut scratch)?;
                match kind {
                    ObjectKind::Commit => Ok(Some(peeled)),
                    ObjectKind::Blob if command == Command::Diff => Ok(None),
                    ObjectKind::Tree if peeled == id => {
                        Err(Error::invalid(format!("{} is a tree, not a commit", id.hex().as_str())))
                    }
                    _ => Err(Error::invalid("unexpected object type")),
                }
            };
            let left = commit(first)?;
            let right = commit(rest.first().copied().unwrap_or(b"HEAD"))?;
            let (Some(left), Some(right)) = (left, right) else {
                return crate::help::repository_diff_usage(false);
            };
            let mut history = crate::ranges::history(ctx, &store)?;
            let bases = history.merge_bases(left, &[right])?;
            let map = history.into_overrides();
            let base = match bases.as_slice() {
                [base] => *base,
                [] => return Err(Error::invalid("no merge base found")),
                _ => return Err(Error::invalid("multiple merge bases found")),
            };
            (Some(tree(base, &map)?), if rest.is_empty() { None } else { Some(tree(right, &map)?) })
        }
        (Command::Tree, [name], _) if crate::ranges::object_path(name) || crate::ranges::dots(name).is_none() => {
            let id = peel(&store, resolve(name)?, Peel::To(ObjectKind::Commit), &mut Vec::new())?.0;
            let mut local;
            let ancestry = match ancestry {
                Some(known) => known,
                None => {
                    local = crate::ranges::display_overrides(ctx)?;
                    crate::ranges::read_ancestry(ctx, &mut local)?;
                    &local
                }
            };
            let mut data = Vec::new();
            store.read(&ancestry.resolve(id)?, &mut data)?;
            let commit = Commit::<H>::parse(&data)?;
            let mut parents = crate::pretty::display_parents(&commit, ancestry.parents(id));
            let parent = parents.next();
            if parents.next().is_some() {
                // Direct-only options cannot use the formatted parent loop.
                if opts.separate {
                    return Err(Error::unsupported("formatted separate merge with direct-only options"));
                }
                return Ok(ExitStatus::Success);
            }
            if parent.is_none() && !opts.root {
                return Ok(ExitStatus::Success);
            }
            if !opts.no_id {
                header = Some(Header::Id(id, false));
            }
            (parent.map(|p| tree(p, ancestry)).transpose()?, Some(commit.tree))
        }
        (Command::Tree | Command::Diff, [old, new], false) => {
            let empty = fori_core::hash_object::<H>(ObjectKind::Tree, b"")?;
            let left = revision::resolve_in(ctx, old, &store)?;
            let local;
            let map = match ancestry {
                Some(known) => known,
                None => {
                    local = prepare()?;
                    &local
                }
            };
            let right = revision::resolve_in(ctx, new, &store)?;
            if command == Command::Diff && left.id != empty && store.header(&left.id)?.0 == ObjectKind::Blob {
                if right.id == empty
                    || store.header(&right.id)?.0 != ObjectKind::Blob
                    || paths.patterns().next().is_some()
                {
                    return crate::help::repository_diff_usage(false);
                }
                let item =
                    |rev: revision::Revision<H>| fori_diff::Item { id: rev.id, mode: rev.mode.unwrap_or(0o100644) };
                let (a, b) = (item(left), item(right));
                if a == b {
                    return Ok(ExitStatus::Success);
                }
                blobs = Some(((*old, a), (*new, b)));
                (None, None)
            } else {
                if command == Command::Diff && right.id != empty && store.header(&right.id)?.0 == ObjectKind::Blob {
                    return crate::help::repository_diff_usage(false);
                }
                (
                    (left.id != empty).then(|| tree(left.id, map)).transpose()?,
                    (right.id != empty).then(|| tree(right.id, map)).transpose()?,
                )
            }
        }
        (Command::Diff | Command::Tree, [arg], false)
            if !crate::ranges::object_path(arg) && crate::ranges::dots(arg).is_some() =>
        {
            let mut range = crate::ranges::Range::default();
            let mut history = crate::ranges::history(ctx, &store)?;
            range.add(ctx, &store, &mut history, arg)?;
            let (old, new) = match (range.negative.as_slice(), range.tips.as_slice()) {
                // diff-tree only compares two pending objects. A symmetric range adds every merge base.
                ([], [a, b]) if command == Command::Tree => (*a, *b),
                ([_, ..], [_, _]) if command == Command::Tree => return Ok(ExitStatus::Success),
                ([a], [b]) | ([a], [_, b]) => (*a, *b),
                ([], [_, _]) => return Err(Error::invalid(format!("{}: no merge base", String::from_utf8_lossy(arg)))),
                ([a, ..], [_, b]) => {
                    eprintln!("warning: {}: multiple merge bases, using {a}", String::from_utf8_lossy(arg));
                    (*a, *b)
                }
                _ => return Err(Error::unsupported("diff range without unique merge base")),
            };
            let map = history.into_overrides();
            (Some(tree(old, &map)?), Some(tree(new, &map)?))
        }
        (Command::Index | Command::Diff, [old], cached)
            if let Some(id) = Id::<H>::from_hex(old)
                && id == fori_core::hash_object(ObjectKind::Tree, b"")? =>
        {
            // The worktree comparison distinguishes an empty tree from
            // no tree (use the index). Neither requires a stored object.
            ((!cached).then_some(id), None)
        }
        (Command::Diff, [old], false) if paths.patterns().next().is_some() => {
            let left = revision::resolve_in(ctx, old, &store)?;
            let map = prepare()?;
            if store.header(&left.id)?.0 == ObjectKind::Blob {
                let mut files = paths.patterns();
                let Some(path) = files.next() else { return Ok(ExitStatus::Usage) };
                if opts.reverse {
                    return Err(Error::unsupported("reverse blob-worktree comparison"));
                }
                if files.next().is_some() || paths.only_negative() || paths.needs_attributes() || opts.harder {
                    return Err(Error::unsupported("blob comparison needs one worktree file"));
                }
                let (new, bytes, initial_mode) = worktree::blob(ctx, &store, path)?;
                let mode = if new.mode == 0 { initial_mode } else { new.mode };
                let item = fori_diff::Item { id: left.id, mode: left.mode.unwrap_or(mode) };
                if item == new {
                    return Ok(ExitStatus::Success);
                }
                let from = if left.mode.is_some() { *old } else { path };
                work_blob = (new.mode != 0).then_some((new.id, bytes));
                blobs = Some(((from, item), (path, new)));
                (None, None)
            } else {
                (Some(tree(left.id, &map)?), None)
            }
        }
        (Command::Index | Command::Diff, [old], _) => {
            let id = resolve(old)?;
            if command == Command::Diff && peel(&store, id, Peel::Tags, &mut Vec::new())?.1 == ObjectKind::Blob {
                return crate::help::repository_diff_usage(false);
            }
            let map = prepare()?;
            (Some(tree(id, &map)?), None)
        }
        (Command::Diff, [], true) => {
            let head = revision::initial_head(ctx, &*revision::refs::<H>(&ctx.repo.layout)?)?;
            (head.id.map(|id| tree(id, &prepare()?)).transpose()?, None)
        }
        (Command::Files | Command::Diff, [], false) => (None, None),
        _ => return Ok(ExitStatus::Usage),
    };
    if blobs.is_some() && paths.needs_attributes() {
        return Err(Error::unsupported("attribute pathspec for a blob comparison"));
    }
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let policy = if !opts.cached && blobs.is_none() && after.is_none() && revs.len() < 2 && command != Command::Tree {
        Some(crate::working::policy(ctx)?)
    } else {
        None
    };
    if opts.harder
        && opts.detection == Detection::Copies
        && command != Command::Files
        && (blobs.is_some() || !opts.recursive && command != Command::Tree)
    {
        return Err(Error::unsupported("unchanged copies require a recursive tree or staged comparison"));
    }
    let standalone = destination.is_none();
    // Status previews and inline submodule diffs must stay read-only.
    let partial = standalone && command == Command::Diff && crate::submodule::children::partial(&ctx.repo);
    let index = if policy.is_some() || opts.cached {
        let base = crate::ls_files::snapshot(&ctx.repo)?;
        // Staged comparisons already walk changed directory IDs. Only a populated
        // boundary or the special empty-tree worktree walk needs logical rows.
        let mut expand = false;
        let collapsed = base.index.has_sparse_directories();
        let reveal =
            collapsed && standalone && !ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?;
        if collapsed
            && (policy.is_some() || reveal)
            && let Some(root) = &ctx.repo.layout.worktree
        {
            expand = policy.is_some() && before == Some(fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?);
            let work = fori_work::checkout::Worktree::open(root, &ctx.repo.config)?;
            for slot in base.index.slots() {
                if let Some(dir) = base.index.path(slot)?.strip_suffix(b"/")
                    && work.stat(fori_core::RepoPath::new(dir)?)?.is_some()
                {
                    if reveal && ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
                        crate::sparse_checkout::expansion_advice(ctx);
                    }
                    expand = true;
                    break;
                }
            }
        }
        Some(if expand { crate::sparse_checkout::expand_snapshot(ctx, base)? } else { (base, false) })
    } else {
        None
    };
    let refresh = command == Command::Diff && standalone;
    let mut pending = worktree::Plans { parent: None, children: Vec::new() };
    let mut buffered = Vec::new();
    let (promisor, out): (_, &mut dyn Write) = match destination {
        Some(buf) => (None, buf),
        None if partial => (Some(&*ctx), &mut buffered),
        None => (None, ctx.out),
    };
    let mut output = Output {
        store: &store,
        opts,
        paths,
        batches: Batches::new(&store, opts.width(), high),
        links: Some(gitlinks::Links::new(&ctx.repo, &ctx.overrides, command)),
        queue: Queue::default(),
        render: Render::default(),
        out,
        header,
        changed: false,
    };
    output.batches.defer = partial || paths.has_object_mode();
    if let Some((left, right)) = blobs {
        let ((from, old), (to, new)) = if opts.reverse { (right, left) } else { (left, right) };
        output.queue.blobs(from, old, to, new);
        if let Some((id, data)) = work_blob {
            output.queue.remember(id, &data);
            if let Some(pair) = output.queue.pairs.last_mut() {
                pair.unknown = true;
            }
        }
    } else if let Some(policy) = policy {
        let (index, expanded) = index.ok_or_else(|| Error::corrupt("missing worktree index"))?;
        pending = worktree::compare(
            &mut output,
            &ctx.repo,
            &ctx.overrides,
            policy,
            (command, refresh && !expanded),
            before,
            index,
        )?;
    } else {
        let walk = if index.is_some() {
            AttrWalk::Index
        } else if command == Command::Tree {
            AttrWalk::DiffTree
        } else {
            AttrWalk::TwoTrees
        };
        let reader = std::cell::RefCell::new(store.sequential_reader());
        let trees = DisplayTrees::<_, true> { reader: &reader, visit_equal: paths.has_object_mode() };
        let snapshot;
        let mut source = if paths.needs_attributes() {
            let base = if let Some((base, _)) = &index {
                base
            } else {
                snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
                &snapshot
            };
            Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, |id, buf| {
                store.read(id, buf).map(drop)
            })?)
        } else {
            None
        };
        if let Some((base, _)) = &index
            && let Some(links) = &mut output.links
        {
            links.check_index(&base.index)?;
        }
        let emit = |c: Change<'_, H>| {
            if output.accept_tree_pair() {
                output.tree_entry(c, walk, source.as_mut())?;
            }
            Ok(())
        };
        if let Some((base, _)) = &index {
            let intent = if opts.hide_intent { Intent::Hide } else { Intent::Show };
            let strict = DisplayTrees::<_, false> { reader: &reader, visit_equal: trees.visit_equal };
            staged(&strict, before, &base.index, intent, emit)?;
        } else if let Some(levels) = opts.tree_levels {
            fori_diff::tree_to_tree_bounded(
                &trees,
                before,
                after,
                opts.max_depth,
                |dir| descend(paths, dir, levels),
                emit,
            )?;
        } else if opts.recursive {
            opts.walk(&trees, before, after, emit)?;
        } else {
            top_level(&trees, before, after, opts.top_sources(), emit)?;
        }
        output.unchanged(before, after, walk, source.as_mut())?;
        if let Some(drivers) = &opts.drivers {
            drivers.prepare_tree_paths::<H>(
                &ctx.repo,
                output.queue.pairs.iter().map(|pair| queue::name(&output.queue.paths, pair.path.clone())),
            )?;
        }
    }
    let receipt = output.finish(promisor)?;
    if partial {
        ctx.out.write_all(&buffered).map_err(output_error)?;
    }
    // A status preview uses the same renderer but must not refresh. Only
    // publish a validated stat plan after all diff drivers have succeeded.
    if standalone || opts.refresh_children {
        for child in pending.children {
            child.publish(&ctx.overrides)?;
        }
    }
    if let Some(plan) = pending.parent
        && crate::working::check_write_config(ctx).is_ok()
        // Unlike status, diff attempts the refresh even with GIT_OPTIONAL_LOCKS=0.
        && let Ok(locked) = crate::working::LockedIndex::after_preflight(ctx, plan.base)
    {
        let checked = if opts.verify_worktree {
            locked.check(ctx, plan.updates)?
        } else {
            locked.check_observed(ctx, plan.updates)?
        };
        checked.refresh(ctx)?;
    }
    if let Some(drivers) = &opts.drivers {
        drivers.publish(ctx);
    }
    Ok(receipt.result_code(opts.exit))
}

#[derive(Default)]
struct Receipt {
    changed: bool,
    checked: bool,
    selected: bool,
    patch_start: Option<usize>,
}

impl Receipt {
    fn result_code(self, exit: bool) -> ExitStatus {
        let Self { changed, checked, .. } = self;
        if checked {
            ExitStatus::Code(2 + u8::from(exit && changed))
        } else if exit && changed {
            ExitStatus::Failure
        } else {
            ExitStatus::Success
        }
    }
}

pub(crate) struct LogDiff {
    opts: Options,
    paths: Pathspec,
    high: bool,
    status: std::cell::Cell<(bool, bool)>,
}
impl LogDiff {
    fn output<'a, 'w, H: HashKind>(
        &'a self,
        store: &'a ObjectStore<H>,
        minimum: usize,
        out: &'w mut dyn Write,
    ) -> Output<'a, 'w, H> {
        Output {
            store,
            opts: &self.opts,
            paths: &self.paths,
            batches: Batches::new(store, self.minimum(minimum), self.high),
            links: None,
            queue: Queue::default(),
            render: Render::default(),
            out,
            header: None,
            changed: false,
        }
    }
    fn minimum(&self, inherited: usize) -> usize {
        if self.opts.abbrev.is_some() { self.opts.width() } else { inherited }
    }

    pub(crate) fn has_output(&self) -> bool {
        !self.opts.quiet
            && (self.opts.patch || self.opts.check || self.opts.summary() || self.opts.names != Names::None)
    }

    pub(crate) fn has_stats(&self) -> bool {
        self.opts.stat || self.opts.numstat || self.opts.shortstat || self.opts.dirstat.is_some()
    }

    pub(crate) fn validate_log_status(&self, other_comparison: bool, exit: bool) -> Result<()> {
        if exit && self.opts.content_filter() {
            return Err(Error::unsupported("log exit status with content filtering"));
        }
        if self.opts.check
            && (other_comparison || self.opts.patch || self.opts.summary() || self.opts.names != Names::None)
        {
            return Err(Error::unsupported("log whitespace check with other diff output"));
        }
        Ok(())
    }

    pub(crate) fn reverse(&self) -> bool {
        self.opts.reverse
    }

    pub(crate) fn terminator(&self) -> u8 {
        self.opts.term()
    }

    /// Whether these options can leave a commit with nothing to show.
    pub(crate) fn selects(&self) -> bool {
        self.opts.pickaxe.is_some() || !self.opts.find_objects.is_empty() || self.opts.statuses.active()
    }

    pub(crate) fn detects_renames(&self) -> bool {
        self.opts.detection != options::Detection::Off
    }

    pub(crate) fn detect<H: HashKind>(&self, store: &ObjectStore<H>, queue: &mut Queue<H>) -> Result<()> {
        queue.detect_configured(store, self.opts.detection, &self.opts)?;
        Ok(())
    }

    /// Render line history's pairs, each clipped to its ranges.
    pub(crate) fn ranges<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        minimum: usize,
        queue: Queue<H>,
        lines: std::collections::HashMap<usize, Vec<std::ops::Range<usize>>>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let mut render = Render::default();
        render.lines = lines;
        let mut output = Output { queue, render, ..self.output(store, minimum, out) };
        output.flush()?;
        // Whether Git's queue kept a pair, though it may print nothing.
        Ok(output.render.selected || output.changed)
    }

    pub(crate) fn converted<'a>(&self, path: &[u8], bytes: &'a [u8], mode: u32) -> Result<std::borrow::Cow<'a, [u8]>> {
        if let Some(drivers) = &self.opts.drivers {
            drivers.choose(path, mode).convert(path, bytes, mode, false)
        } else {
            Ok(std::borrow::Cow::Borrowed(bytes))
        }
    }
    pub(crate) fn publish_cache(&self, ctx: &Context<'_>) {
        if let Some(drivers) = &self.opts.drivers {
            drivers.publish(ctx);
        }
    }
    pub(crate) fn child_patches(&self) -> bool {
        self.opts.patch && self.opts.submodule != options::Submodule::Short
    }

    pub(crate) fn collect_rename_limit(mut self) -> Self {
        self.opts.walk_limit = Some(Default::default());
        self
    }

    pub(crate) fn report_rename_limit(&self) {
        if let Some(limit) = &self.opts.walk_limit {
            warn_limit("diff.renameLimit", limit.take());
        }
    }

    pub(crate) fn non_dense(mut self, enabled: bool) -> Self {
        self.opts.non_dense = enabled;
        self
    }

    pub(crate) fn record_prefix(&mut self, prefix: &[u8]) {
        self.opts.record_prefix = !prefix.is_empty();
        self.opts.line_prefix.clear();
        self.opts.line_prefix.extend_from_slice(prefix);
    }

    pub(crate) fn stat_indent(&mut self, width: usize) {
        self.opts.stat_indent = width;
    }
    pub(crate) fn stat_patch(&self) -> bool {
        self.opts.stat && self.opts.patch
    }

    pub(crate) fn mail(ctx: &Context<'_>, args: &[OsString], binary: bool, stat: bool) -> Result<Self> {
        let args = options::arguments(args, false)?;
        let mut diff = Self::parse(ctx, &args)?.with_blob_replacements(ctx)?;
        // Mail sets widths even when only the cover letter needs stats.
        diff.opts.stat = stat;
        // Unlike log and diff, format-patch does not report the final rename limit advice.
        diff.opts.quiet_rename_limit = true;
        if diff.opts.stat_width == 0 {
            diff.opts.stat_width = 72;
        }
        if binary && !diff.opts.unified.force_text {
            diff.opts.binary_level = Some(options::binary_level(&ctx.repo.config)?);
        }
        Ok(diff)
    }

    pub(crate) fn needs_attributes(&self) -> bool {
        self.paths.needs_attributes()
    }

    pub(crate) fn render_mail<H: HashKind>(
        &self,
        ctx: Option<&Context<'_>>,
        store: &ObjectStore<H>,
        minimum: usize,
        parent: Option<Id<H>>,
        tree: Id<H>,
        out: &mut Vec<u8>,
    ) -> Result<(bool, Option<usize>)> {
        let receipt = self.render_receipt(ctx, &crate::show::Trees::new(store), minimum, (parent, tree), out, None)?;
        Ok((receipt.selected, receipt.patch_start))
    }

    pub(crate) fn mail_combined<H: HashKind, I: Iterator<Item = Id<H>>>(
        &mut self,
        all_paths: bool,
        store: &ObjectStore<H>,
        minimum: usize,
        tree: Id<H>,
        parents: impl Fn() -> I,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.opts.combined_paths = all_paths;
        self.combined(store, minimum, tree, parents, (Request::Direct, None, None), out)
    }

    // Reuse the same path selection, order file and diff rules for the whole series.
    pub(crate) fn mail_comparison(&mut self, cover_stat: bool) {
        self.opts.patch = !cover_stat;
        self.opts.stat = cover_stat;
        self.opts.merge_summary = cover_stat.then_some(self.high);
        self.opts.numstat = false;
        self.opts.shortstat = false;
        self.opts.dirstat = None;
        self.opts.names = Names::None;
        self.opts.compact_summary = false;
    }

    pub(crate) fn with_merge_summary(mut self) -> Self {
        self.opts.merge_summary = Some(self.high);
        self
    }
    pub(crate) fn parse(ctx: &Context<'_>, args: &[OsString]) -> Result<Self> {
        let (opts, _, paths) = Options::parse(ctx, args, Command::Log)?;
        Ok(Self { opts, paths, high: ctx.repo.config.boolean("core.quotepath", true)?, status: Default::default() })
    }
    pub(crate) fn set_paths(&mut self, paths: Pathspec) {
        self.paths = paths;
    }
    pub(crate) fn with_blob_replacements(mut self, ctx: &Context<'_>) -> Result<Self> {
        self.opts.replace_blobs(ctx)?;
        Ok(self)
    }

    pub(crate) fn reuse_blob_replacements<H: HashKind>(&mut self, map: &fori_history::Overrides<H>) {
        if map.has_replacements() {
            self.opts.set_blob_replacements(map.clone());
        }
    }

    pub(crate) fn render<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        minimum: usize,
        parent: Option<Id<H>>,
        tree: Id<H>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.render_follow(None, &crate::show::Trees::new(store), minimum, (parent, tree), out, None).map(|_| ())
    }
    /// A stash with a third parent presents one virtual worktree, not two
    /// diffs. Merge the changed paths before rename detection and stats;
    /// never materialize the union in the index or write a tree to the ODB.
    pub(crate) fn render_stash<H: HashKind>(
        mut self,
        store: &ObjectStore<H>,
        minimum: usize,
        trees: (Option<Id<H>>, Id<H>, Option<Id<H>>),
        prefix: &[u8],
        out: &mut dyn Write,
    ) -> Result<ExitStatus> {
        // Stash uses a fixed default stat width, independent of terminal and prefix.
        if !self.opts.explicit_width {
            self.opts.stat_width = 80;
            self.opts.explicit_width = true;
        }
        self.opts.record_prefix = !prefix.is_empty();
        self.opts.line_prefix.extend_from_slice(prefix);
        // A later batch or external driver can fail after the first flush.
        let mut pending = Vec::new();
        let status = self.stash_trees(store, minimum, trees, &mut pending)?;
        out.write_all(&pending).map_err(output_error)?;
        Ok(status)
    }

    fn stash_trees<H: HashKind>(
        &self,
        store: &ObjectStore<H>,
        minimum: usize,
        (base, work, extra): (Option<Id<H>>, Id<H>, Option<Id<H>>),
        out: &mut Vec<u8>,
    ) -> Result<ExitStatus> {
        let reader = stage::Store(store);
        let mut changes = std::collections::BTreeMap::new();
        if let Some(extra) = extra {
            fori_diff::tree_to_tree(&reader, None, Some(extra), |c| {
                changes.insert(c.path.to_vec(), (None, c.after));
                Ok(())
            })?;
        }
        if changes.is_empty() {
            let trees = crate::show::Trees::new(store);
            return Ok(self
                .render_receipt(None, &trees, minimum, (base, work), out, None)?
                .result_code(self.opts.exit));
        }
        fori_diff::tree_to_tree(&reader, None, Some(work), |c| {
            if changes.contains_key(c.path) {
                return Err(Error::invalid(format!(
                    "worktree and untracked commit have duplicate entries: {}",
                    String::from_utf8_lossy(c.path)
                )));
            }
            Ok(())
        })?;
        let before = base.map(|id| revision::tree(store, id, &mut Vec::new())).transpose()?;
        fori_diff::tree_to_tree(&reader, before, Some(work), |c| {
            changes.entry(c.path.to_vec()).and_modify(|(old, _)| *old = c.before).or_insert((c.before, c.after));
            Ok(())
        })?;
        let mut output = self.output(store, minimum, out);
        for (path, (before, after)) in changes {
            if before != after {
                output.push(Change { path: &path, before, after, unmerged: false })?;
            }
        }
        Ok(output.finish(None)?.result_code(self.opts.exit))
    }
    fn multi<H: HashKind>(&self, ctx: &mut Context<'_>, revs: &[&[u8]]) -> Result<ExitStatus> {
        let store = ctx.objects::<H>()?;
        // Even suppressed output must validate every operand before a walk can stop early.
        let mut ids = Vec::with_capacity(revs.len());
        let mut data = Vec::new();
        let mut blobs = 0;
        let overrides = crate::ranges::display_overrides(ctx)?;
        for &name in revs {
            let rev = revision::strict_in(ctx, name, &store)?;
            let (id, kind) = peel(&store, rev.id, Peel::Tags, &mut data)?;
            if kind == ObjectKind::Blob {
                blobs += 1;
                if blobs > 2 {
                    return Err(Error::invalid(format!(
                        "more than two blobs given: '{}'",
                        String::from_utf8_lossy(name)
                    )));
                }
            }
            ids.push(overrides.resolve(id)?);
        }
        if blobs != 0 || self.opts.cached {
            eprintln!("{}", include_str!("diff_tree/usage.txt"));
            return Ok(ExitStatus::Usage);
        }
        if self.opts.reverse && self.opts.drivers.as_ref().is_some_and(|d| d.has_external()) {
            return Err(Error::unsupported("reverse combined diff with external drivers"));
        }
        // Exit probes and reversed parents can change which inputs reach textconv.
        if (self.opts.exit || self.opts.reverse)
            && self.opts.textconv
            && drivers::Drivers::configured_textconv(&ctx.repo.config)
        {
            return Err(Error::unsupported(if self.opts.exit {
                "combined exit checks with textconv"
            } else {
                "reverse combined diff with textconv"
            }));
        }
        let (&result, parents) = ids.split_first().ok_or_else(|| Error::invalid("missing result tree"))?;
        let tree = revision::tree(&store, result, &mut data)?;
        let mut patch = Vec::new();
        let request = if ctx.repo.config.boolean("diff.autorefreshindex", true)? {
            Request::AutoRefresh
        } else {
            Request::Direct
        };
        let late_error = merge::defer_rotation(self.combined(
            &store,
            self.opts.width(),
            tree,
            || parents.iter().copied(),
            (request, None, Some((&ctx.repo, &ctx.overrides))),
            &mut patch,
        ))?;
        ctx.out.write_all(&patch).map_err(output_error)?;
        if let Some(error) = late_error {
            return Err(error);
        }
        Ok(ExitStatus::Success)
    }
    /// A combined diff includes only paths changed against every parent.
    /// The stat, unlike the patch, is always relative to the first parent.
    pub(crate) fn merge<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        commit: &Commit<'_, H>,
        follow: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.combined(
            store,
            minimum,
            commit.tree,
            || commit.parents(),
            (Request::Direct, follow, Some((&ctx.repo, &ctx.overrides))),
            out,
        )
    }

    pub(crate) fn merge_parents<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        minimum: usize,
        (tree, parents): (Id<H>, &[Id<H>]),
        follow: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.combined(
            store,
            minimum,
            tree,
            || parents.iter().copied(),
            (Request::Direct, follow, Some((&ctx.repo, &ctx.overrides))),
            out,
        )
    }

    fn combined_stats(&self) -> Options {
        Options {
            patch: false,
            names: Names::None,
            pickaxe: None,
            pickaxe_all: false,
            find_objects: self.opts.find_objects.clone(),
            ignored: self.opts.ignored.clone(),
            order: self.opts.order.clone(),
            rotate: None,
            anchors: self.opts.anchors.clone(),
            relative: self.opts.relative.clone(),
            line_prefix: self.opts.line_prefix.clone(),
            drivers: None,
            words: None,
            whitespace: None,
            source: None,
            destination: None,
            colour: self.opts.colour.clone(),
            submodule_prefix: self.opts.submodule_prefix.clone(),
            walk_limit: self.opts.walk_limit.clone(),
            replacements: self.opts.replacements.clone(),
            ..self.opts
        }
    }
    fn combined<H: HashKind, I: Iterator<Item = Id<H>>>(
        &self,
        store: &ObjectStore<H>,
        minimum: usize,
        tree: Id<H>,
        parents: impl Fn() -> I,
        (request, follow, attrs): (Request, Option<&[u8]>, Option<WorktreeAttrs<'_>>),
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let mut follow = follow.map(<[u8]>::to_vec);
        let mut candidates = Queue::default();
        let mut others = Vec::new();
        let mut data = Vec::new();
        if !self.opts.ignored.is_empty() {
            return Err(Error::invalid("combined diff and '--ignore-matching-lines' cannot be used together"));
        }
        // Combined walks use private parent comparisons. Neither their change
        // bits nor whitespace checks become the outer command's result.
        let display = !self.opts.quiet && !self.opts.check;
        let paths = display && (self.opts.patch || self.opts.names != Names::None);
        let stats = display && self.opts.summary();
        // Generic combined walks run diffcore on each parent. Only the fast
        // multi-tree walk can select a path by an object on any one side.
        let per_parent = request == Request::AutoRefresh
            || follow.is_some()
            || self.opts.pickaxe.is_some()
            || self.opts.detection != Detection::Off
            || self.opts.statuses.active()
            || self.opts.break_rewrites;
        // Only diffcore reverses pairs. The fast multi-tree walk keeps its
        // original orientation, even when the separate first-parent stat reverses.
        let reverse = per_parent && self.opts.reverse;
        // Generic walks flush first-parent statistics from the processed queue.
        // Its rename limit belongs to the private comparison, not the outer walk.
        let parent_stats = stats && per_parent;
        let check_all = per_parent && request.strict_rotation(&self.opts);
        let snapshot;
        let mut attributes = if self.paths.needs_attributes() {
            if self.paths.has_object_mode() || follow.is_some() {
                return Err(Error::unsupported("combined diff attributes with object modes or follow"));
            }
            let (repo, config) =
                attrs.ok_or_else(|| Error::unsupported("combined diff attributes without a worktree"))?;
            snapshot = crate::ls_files::snapshot::<H>(repo)?;
            Some(crate::check_attr::PathAttributes::new(repo, config, &snapshot.index, |id, buf| {
                store.read(id, buf).map(drop)
            })?)
        } else {
            None
        };
        let mut includes = |path: &[u8]| -> Result<bool> {
            if !path.starts_with(&self.opts.relative) {
                return Ok(false);
            }
            let resolved = attributes
                .as_mut()
                .map(|attrs| AttrWalk::TwoTrees.resolve(attrs, &self.paths, path))
                .transpose()?
                .flatten();
            self.paths.matches(path, resolved.as_ref())
        };
        if paths || parent_stats || check_all {
            let select = self.opts.pickaxe.is_some()
                || per_parent && self.opts.rotate.is_some()
                || self.opts.detection == Detection::Copies && !self.opts.find_objects.is_empty();
            let mut batches = select.then(|| Batches::new(store, minimum, self.high));
            for (ordinal, parent) in parents().enumerate() {
                let done = ordinal != 0 && (!paths || candidates.pairs.is_empty());
                if done && !check_all {
                    break;
                }
                let base = revision::tree(store, parent, &mut data)?;
                let mut side = Queue::default();
                if let Some(path) = &mut follow {
                    self.follow_pair(&stage::Store(store), store, (Some(base), tree), path, &mut side)?;
                } else {
                    self.opts.walk(&stage::Store(store), Some(base), Some(tree), |c| {
                        if includes(c.path)? {
                            if self.opts.patch && c.before.or(c.after).is_some_and(|i| i.mode == fori_diff::DIRECTORY) {
                                return Err(Error::unsupported("combined directory patch"));
                            }
                            side.add(c, reverse);
                        }
                        Ok(())
                    })?;
                }
                // Each parent has its own copy sources, even for the same result path.
                side.unchanged(
                    &stage::Store(store),
                    Some(if reverse { tree } else { base }),
                    &mut includes,
                    &self.opts,
                )?;
                side.detect_changes(store, &self.opts)?;
                if let Some(batches) = &mut batches {
                    side.select_ordered(&self.opts, batches, request, true)?;
                } else if per_parent {
                    side.filter_objects(&self.opts);
                }
                side.filter_status(&self.opts);
                if parent_stats && ordinal == 0 {
                    let opts = self.combined_stats();
                    let mut output = Output { opts: &opts, queue: side, ..self.output(store, minimum, out) };
                    output.render.request = request;
                    output.emit()?;
                    side = output.queue;
                }
                // Strict targets still need validation after the intersection is empty,
                // but no more parent queues need to be sorted or retained.
                if !paths || done {
                    continue;
                }
                // The first parent fixes output order. Only later sides need a lookup index.
                if ordinal == 0 {
                    candidates = side;
                } else {
                    side.pairs
                        .sort_unstable_by(|a, b| side.paths.get(a.path.clone()).cmp(&side.paths.get(b.path.clone())));
                    candidates.pairs.retain(|p| {
                        side.pairs
                            .binary_search_by(|q| {
                                side.paths.get(q.path.clone()).cmp(&candidates.paths.get(p.path.clone()))
                            })
                            .is_ok()
                    });
                    others.push(side);
                }
            }
        }
        if !parent_stats && stats {
            let opts = self.combined_stats();
            let base = parents().next().map(|id| revision::tree(store, id, &mut data)).transpose()?;
            let mut output = Output { opts: &opts, ..self.output(store, minimum, out) };
            output.render.request = request;
            tree_to_tree_with_limit(&stage::Store(store), base, Some(tree), self.opts.max_depth, |c| {
                if includes(c.path)? {
                    output.push_matched(c, c.gitlink())?;
                }
                Ok(())
            })?;
            // The fast walk runs ordinary diffcore only for the stat, then reapplies
            // the order file for display. Its combined paths do not rotate.
            output.queue.filter_objects(&opts);
            if self.opts.rotate.is_some() {
                output.queue.order(&opts, request);
                output.queue.rotate(&self.opts, request)?;
            }
            output.emit()?;
        }
        if candidates.pairs.is_empty() || self.opts.quiet {
            return Ok(());
        }
        if !parent_stats {
            candidates.order(&self.opts, request);
        }
        let mut items = Vec::new();
        let mut sources = Vec::new();
        let mut render = |names, width, out: &mut Vec<u8>| -> Result<()> {
            let mut separate = names == Names::None && (self.opts.names != Names::None || self.opts.summary());
            for pair in &candidates.pairs {
                let path = queue::name(&candidates.paths, pair.path.clone())?;
                items.clear();
                sources.clear();
                let rest = others.iter().map(|side| -> Result<_> {
                    let i = side
                        .pairs
                        .binary_search_by(|p| side.paths.get(p.path.clone()).cmp(&Some(path)))
                        .map_err(|_| Error::corrupt("missing combined path"))?;
                    Ok((side, &side.pairs[i]))
                });
                for parent in std::iter::once(Ok((&candidates, pair))).chain(rest) {
                    let (side, parent) = parent?;
                    items.push(parent.old);
                    if per_parent || self.opts.combined_paths {
                        let source =
                            queue::name(&side.paths, parent.from.clone().unwrap_or_else(|| parent.path.clone()))?;
                        // The fast tree walk reports type changes as modifications.
                        let status = if !per_parent && parent.status == b'T' { b'M' } else { parent.status };
                        sources.push((status, source));
                    }
                }
                if !per_parent
                    && !self.opts.find_objects.is_empty()
                    && !items
                        .iter()
                        .chain([&pair.new])
                        .any(|item| item.mode != 0 && self.opts.find_objects.contains(item.id.as_bytes()))
                {
                    continue;
                }
                // Combined records keep repository paths; only the first-parent stat is relative.
                if separate {
                    out.extend_from_slice(&self.opts.line_prefix);
                    out.push(self.opts.term());
                    separate = false;
                }
                combined::Combined { path, parents: &items, sources: &sources, result: pair.new, work: None }
                    .render(store, &self.opts, self.high, width, names, out)?;
            }
            Ok(())
        };
        // Emit all records before any patch, without buffering a second copy of the patches.
        let width = |n| if n == 0 { revision::auto_minimum(store) } else { Ok(n) };
        if self.opts.names != Names::None {
            render(self.opts.names, width(self.minimum(minimum))?, out)?;
        }
        if self.opts.patch {
            return render(Names::None, width(self.opts.default_abbrev)?, out);
        }
        Ok(())
    }
    pub(crate) fn result_code(&self, exit: bool) -> ExitStatus {
        let (changed, checked) = self.status.get();
        // Log reports check failures instead of combining both status bits.
        Receipt { changed, checked, ..Default::default() }.result_code(exit && !checked)
    }

    pub(crate) fn render_follow<H: HashKind>(
        &self,
        ctx: Option<&Context<'_>>,
        trees: &crate::show::Trees<'_, H>,
        minimum: usize,
        pair: (Option<Id<H>>, Id<H>),
        out: &mut Vec<u8>,
        follow: Option<&mut Vec<u8>>,
    ) -> Result<bool> {
        // A file pair that was selected opens the diff section, even when -I or
        // -w hides all of its hunks.
        self.render_receipt(ctx, trees, minimum, pair, out, follow).map(|r| self.selected(r))
    }

    pub(crate) fn render_follow_tree<H: HashKind>(
        &self,
        ctx: Option<&Context<'_>>,
        trees: &crate::show::Trees<'_, H>,
        minimum: usize,
        pair: (Option<Id<H>>, Id<H>),
        out: &mut Vec<u8>,
        follow: Option<&mut Vec<u8>>,
    ) -> Result<bool> {
        self.render_tree_receipt(ctx, trees, minimum, pair, out, follow).map(|r| self.selected(r))
    }

    fn selected(&self, receipt: Receipt) -> bool {
        if self.opts.exit || self.opts.check {
            let (_, checked) = self.status.get();
            // Each comparison replaces the change bit; check failures persist.
            self.status.set((receipt.changed, checked || receipt.checked));
        }
        receipt.selected
    }

    fn render_receipt<H: HashKind>(
        &self,
        ctx: Option<&Context<'_>>,
        trees: &crate::show::Trees<'_, H>,
        minimum: usize,
        (parent, tree): (Option<Id<H>>, Id<H>),
        out: &mut Vec<u8>,
        follow: Option<&mut Vec<u8>>,
    ) -> Result<Receipt> {
        let before = parent.map(|p| trees.parent_tree(p)).transpose()?;
        self.render_tree_receipt(ctx, trees, minimum, (before, tree), out, follow)
    }

    fn render_tree_receipt<H: HashKind>(
        &self,
        ctx: Option<&Context<'_>>,
        trees: &crate::show::Trees<'_, H>,
        minimum: usize,
        (before, tree): (Option<Id<H>>, Id<H>),
        out: &mut Vec<u8>,
        follow: Option<&mut Vec<u8>>,
    ) -> Result<Receipt> {
        let store = trees.store;
        let mut output = self.output(store, minimum, out);
        output.links = ctx.map(|ctx| gitlinks::Links::new(&ctx.repo, &ctx.overrides, Command::Log));
        output.batches.display_only = trees.display_only;
        let promisor = ctx.filter(|ctx| trees.display_only && crate::submodule::children::partial(&ctx.repo));
        output.batches.defer = promisor.is_some();
        let snapshot;
        let mut attributes = if self.paths.needs_attributes() {
            let ctx = ctx.ok_or_else(|| Error::unsupported("history diff attributes without a worktree"))?;
            snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
            Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &snapshot.index, |id, buf| {
                store.read(id, buf).map(drop)
            })?)
        } else {
            None
        };
        if let Some(path) = follow {
            if !self.follow_pair(trees, store, (before, tree), path, &mut output.queue)? {
                return Ok(Receipt::default());
            }
        } else {
            self.opts
                .walk(trees, before, Some(tree), |c| output.tree_entry(c, AttrWalk::TwoTrees, attributes.as_mut()))?;
        }
        if trees.single && !output.changed && self.opts.bodies() && !output.queue.pairs.is_empty() {
            output.batches.reader = trees.take_reader()?;
        }
        output.unchanged(before, Some(tree), AttrWalk::TwoTrees, attributes.as_mut())?;
        output.finish(promisor)
    }

    fn follow_pair<H: HashKind>(
        &self,
        trees: &impl fori_diff::ReadTrees<H>,
        store: &ObjectStore<H>,
        (before, tree): (Option<Id<H>>, Id<H>),
        path: &mut Vec<u8>,
        q: &mut Queue<H>,
    ) -> Result<bool> {
        // Most commits leave the path alone or only edit it. Look for possible
        // sources elsewhere in the tree when it is new or gone.
        let mut kept = true;
        let above = |dir: &[u8]| path.strip_prefix(dir).is_some_and(|rest| rest.starts_with(b"/"));
        fori_diff::tree_to_tree_bounded(trees, before, Some(tree), self.opts.max_depth, above, |c| {
            if c.path == path {
                let file = |item: Option<fori_diff::Item<H>>| item.is_some_and(|item| item.mode != 0o040000);
                kept = file(c.before) && file(c.after);
                if kept {
                    q.add(c, false);
                }
            }
            Ok(())
        })?;
        if kept && q.pairs.is_empty() {
            return Ok(false);
        }
        if !kept {
            tree_to_tree_with_limit(trees, before, Some(tree), self.opts.max_depth, |c| {
                if c.path == path || c.after.is_none() {
                    q.add(c, false);
                }
                Ok(())
            })?;
        }
        q.copy_sources(&stage::Store(store), before, |_| Ok(true), self.opts.max_depth)?;
        q.detect_configured(store, Detection::Copies, &self.opts)?;
        let Some(i) = q.pairs.iter().position(|p| q.paths.get(p.path.clone()) == Some(path.as_slice())) else {
            q.clear();
            return Ok(false);
        };
        let selected = q.pairs.swap_remove(i);
        if let Some(span) = &selected.from {
            path.clear();
            path.extend_from_slice(queue::name(&q.paths, span.clone())?);
        }
        q.pairs.clear();
        q.pairs.push(selected);
        Ok(true)
    }
}

fn top_level<H: HashKind>(
    store: &impl fori_diff::ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    visit_equal: bool,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    let mut a = Vec::new();
    let mut b = Vec::new();
    if let Some(id) = old {
        store.read_tree(id, &mut a)?;
    }
    if let Some(id) = new {
        store.read_tree(id, &mut b)?;
    }
    let mut left = TreeIter::<H>::new(&a);
    let mut right = TreeIter::<H>::new(&b);
    let mut x = left.next().transpose()?;
    let mut y = right.next().transpose()?;
    while let Some(item) = x.or(y) {
        let order = match (x, y) {
            (Some(a), Some(b)) => base_name_compare(a.name, a.item.mode, b.name, b.item.mode),
            (None, _) => Ordering::Greater,
            _ => Ordering::Less,
        };
        let mut path = item.name;
        let before = if order != Ordering::Greater {
            let entry = x.take();
            x = left.next().transpose()?;
            entry.map(|e| e.item)
        } else {
            None
        };
        let after = if order != Ordering::Less {
            let entry = y.take();
            y = right.next().transpose()?;
            entry.map(|e| {
                path = e.name;
                e.item
            })
        } else {
            None
        };
        if visit_equal || before != after {
            emit(Change { path, before, after, unmerged: false })?;
        }
    }
    Ok(())
}
