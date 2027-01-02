pub(crate) mod boundaries;
mod encoding;
pub(crate) mod graph;
mod lines;
pub(crate) mod notes;
mod reflog;
mod search;
pub(crate) use search::{Filter as MessageFilter, Query as MessageQuery};
pub(crate) mod signatures;
use crate::{
    Context, ExitStatus,
    diff_tree::LogDiff,
    format_patch::Mode as MergeDiff,
    output_error,
    pretty::{Entry, Format},
    ranges,
    rev_list::Listing,
    revision,
};
pub(crate) use encoding::Encoding;
use fori_core::{Error, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Page, Peel, peel};
use fori_odb::ObjectStore;
pub(crate) use reflog::{show as show_reflog, show_stash};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

// Rename modifiers are validated even without patch output. Bind -l before its
// operand can be mistaken for a revision, path or another option.
pub(crate) fn rename_option<'a>(arg: &[u8], next: impl FnOnce() -> Option<&'a [u8]>) -> Option<Result<OsString>> {
    use crate::diff_tree::options;
    use std::ffi::OsStr;
    let flag = || OsStr::from_bytes(arg).to_owned();
    match arg {
        [b'-', b'l', limit @ ..] => {
            let value = if limit.is_empty() {
                let Some(value) = next().filter(|s| *s != b"--") else {
                    return Some(Err(Error::invalid("switch `l' requires a value")));
                };
                value
            } else {
                limit
            };
            Some(options::rename_limit(value, 0).map(|_| {
                let mut bound = OsString::from("-l");
                bound.push(OsStr::from_bytes(value));
                bound
            }))
        }
        b"--no-renames"
        | b"--find-copies-harder"
        | b"--no-find-copies-harder"
        | b"--rename-empty"
        | b"--no-rename-empty"
        | b"-D"
        | b"--irreversible-delete" => Some(Ok(flag())),
        _ => options::similarity(arg, true).map(|result| result.map(|_| flag())),
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    // A detached operand can itself be spelled -g or --walk-reflogs.
    let mut operand = false;
    if args.iter().take_while(|arg| *arg != "--").any(|arg| {
        if operand {
            operand = false;
            return false;
        }
        operand = matches!(
            arg.as_bytes(),
            b"-S"
                | b"-G"
                | b"--find-object"
                | b"--line-prefix"
                | b"--grep"
                | b"--author"
                | b"--committer"
                | b"--glob"
                | b"--diff-merges"
                | b"--grep-reflog"
                | b"--encoding"
        );
        matches!(arg.as_bytes(), b"-g" | b"--walk-reflogs")
    }) {
        return match ctx.repo.layout.format {
            fori_core::Format::Sha1 => reflog::show_log(ctx, &*revision::display_refs::<Sha1>(&ctx.repo.layout)?, args),
            fori_core::Format::Sha256 => {
                reflog::show_log(ctx, &*revision::display_refs::<Sha256>(&ctx.repo.layout)?, args)
            }
        };
    }
    dispatch(ctx, args, Mode::Log)
}

// Built-in styles that return before the normal notes trailer in pretty.
fn finish_notes(style: &[u8], notes: &[u8], out: &mut Vec<u8>) {
    match style {
        b"email" | b"mboxrd" if !notes.is_empty() => {
            out.extend_from_slice(b"---\n");
            out.extend_from_slice(notes);
        }
        b"raw" | b"oneline" => out.extend_from_slice(notes),
        _ => (),
    }
}

fn patch_separator(diff: &LogDiff, style: &[u8], notes: &[u8]) -> &'static [u8] {
    // Email notes already opened the patch section (log-tree.c:show_log).
    if diff.stat_patch() && (notes.is_empty() || !matches!(style, b"email" | b"mboxrd")) { b"---\n" } else { b"\n" }
}

fn mail_options(ctx: &Context<'_>, fmt: &mut Format, encoding: &[u8], encode_headers: Option<bool>) -> Result<()> {
    if matches!(fmt.style.as_slice(), b"email" | b"mboxrd") {
        let charset = if encoding.eq_ignore_ascii_case(b"none") { b"".as_slice() } else { encoding };
        // The label is a MIME token repeated in every encoded word (RFC 2978, section 2.3).
        if charset.len() > 40 || !charset.iter().all(|c| c.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(c)) {
            return Err(Error::invalid("invalid mail encoding name"));
        }
        fmt.mail_charset = Some(charset.to_vec());
        fmt.raw_mail_headers = !encode_headers.unwrap_or(ctx.repo.config.boolean("format.encodeemailheaders", true)?);
    }
    Ok(())
}

pub(crate) fn show(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Mode::Show)
}

// Keep the full refname as a revision argument so %S can paint descendants
// with the nearest bad tip rather than a single synthetic --bisect label.
pub(crate) fn bisect_refs<H: HashKind>(ctx: &Context<'_>, walk: &mut Vec<OsString>) -> Result<()> {
    let terms = ranges::optional(&ctx.repo.layout.git_dir.join("BISECT_TERMS"))?;
    let (bad, good) = if terms.is_empty() {
        (b"bad".as_slice(), b"good".as_slice())
    } else {
        let mut lines = terms.split(|&b| b == b'\n');
        let bad = lines.next().unwrap_or_default();
        let good = lines.next().unwrap_or_default();
        if bad.is_empty() || good.is_empty() {
            return Err(Error::invalid("missing bisection terms"));
        }
        (bad, good)
    };
    let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
    for (term, negate) in [(bad, false), (good, true)] {
        let prefix = [b"refs/bisect/".as_slice(), term].concat();
        ranges::ref_pages(&*refs, &prefix, |page| {
            for row in page.rows() {
                let mut arg = OsString::new();
                if negate {
                    arg.push("^");
                }
                arg.push(std::ffi::OsStr::from_bytes(row.name));
                walk.push(arg);
            }
            Ok(())
        })?;
    }
    Ok(())
}

// --merge selects both sides since their common bases. Only unresolved
// paths matching the caller's pathspec prune history. Once all conflicts
// are staged the empty prune list means unrestricted history again.
fn merge_selection<H: HashKind>(ctx: &Context<'_>, list: &mut Listing<'_>) -> Result<Vec<u8>> {
    if !list.revs.is_empty() || list.has_paths() && list.walk.paths.is_empty() {
        return Err(Error::unsupported("--merge with revisions or pathspec magic"));
    }
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"] {
        let raw = ranges::optional(&ctx.repo.layout.git_dir.join(name))?;
        if raw.is_empty() {
            continue;
        }
        let id = Id::<H>::from_hex(raw.trim_ascii_end())
            .ok_or_else(|| Error::unsupported("multiple or symbolic merge heads"))?;
        let snapshot = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let mut conflicts = Vec::new();
        for slot in snapshot.index.slots() {
            let entry = snapshot.index.entry(slot)?;
            if entry.stage == 0 || conflicts.last().is_some_and(|last: &Vec<u8>| last == entry.path) {
                continue;
            }
            if list.walk.paths.is_empty()
                || list.walk.paths.iter().any(|p| {
                    p.is_empty()
                        || entry.path == p
                        || entry.path.strip_prefix(p.as_slice()).is_some_and(|tail| tail.starts_with(b"/"))
                })
            {
                conflicts.push(entry.path.to_vec());
            }
        }
        list.walk.paths = conflicts;
        return Ok([b"HEAD...".as_slice(), id.hex().as_bytes()].concat());
    }
    Err(Error::invalid("--merge requires an ongoing merge, cherry-pick, revert or rebase"))
}

pub(super) enum Mode {
    Log,
    Show,
    WhatChanged,
}

pub(super) fn dispatch(ctx: &mut Context<'_>, args: &[OsString], mode: Mode) -> Result<ExitStatus> {
    crate::refs::default_config(ctx)?;
    let show = matches!(mode, Mode::Show);
    let mut walk = Vec::new();
    let mut stdin = None;
    let mut end_options = false;
    let mut ignore_missing = false;
    let mut merge_selection_requested = false;
    let mut diff = Vec::new();
    let mut renames = Vec::new();
    let colour = ctx.colour("diff")?;
    let auto = colour.interactive();
    let mut fmt =
        Format { colour, decorate: auto, use_map: ctx.repo.config.boolean("log.mailmap", true)?, ..Default::default() };
    fmt.abbrev = ctx.repo.config.boolean("log.abbrevcommit", false)?;
    let mut only_left = None;
    let mut cherry_pick = false;
    let mut cherry_mark = false;
    if let Some(setting) = ctx.repo.config.all("log.decorate").last() {
        let value = setting.unwrap_or(b"true");
        fmt.decorate = match value {
            b"auto" => auto,
            b"short" | b"full" => true,
            _ => fori_repo::config_boolean(Some(value))?,
        };
        fmt.full = value == b"full";
    }
    let mut encode_headers = None;
    let mut encoding = ctx
        .repo
        .config
        .get("i18n.logoutputencoding")
        .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
        .unwrap_or(b"UTF-8");
    let mut minimum = None;
    let mut notes = notes::Options::default();
    let mut full_diff = false;
    let default_merge =
        MergeDiff::parse(ctx.repo.config.get("log.diffmerges").unwrap_or(b"separate"), MergeDiff::Separate)
            .map_err(|_| Error::invalid("bad config variable 'log.diffmerges'"))?;
    let mut root = ctx.repo.config.boolean("log.showroot", true)?;
    let mut merge_diff = None;
    let mut per_parent = false;
    let mut full_merge_history = false;
    let mut blob_textconv = false;
    let mut verify = ctx.repo.config.boolean("log.showsignature", false)?;
    let mut log_size = false;
    let mut refs =
        DecorationRefs { all: ctx.repo.config.get("log.initialdecorationset") == Some(b"all"), ..Default::default() };
    for setting in ctx.repo.config.all("log.excludedecoration") {
        if let Some(value) = setting {
            refs.config.push(ref_pattern(value));
        } else {
            eprintln!("error: missing value for 'log.excludeDecoration'");
        }
    }
    let mut explicit_abbrev = false;
    let mut explicit_decorate = false;
    let mut simplify = false;
    let mut quiet = false;
    let mut suppress_diff = None;
    let mut names = false;
    let mut formats = Vec::new();
    let mut line_specs = Vec::new();
    let mut follow = None;
    let mut follow_merges = false;
    let mut output = false;
    let mut implicit_patch = false;
    let mut destination = None;
    let mut zero = false;
    let mut fallback = None;
    let mut children = false;
    let mut grep = search::Query::default();
    let mut graph =
        graph::Settings { no_indent: !ctx.repo.config.boolean("log.graphindent", true)?, ..Default::default() };
    let mut pickaxe = false;
    let mut status_filter = false;
    let mut exit_code = false;
    let mut source_header = false;
    let mut all = false;
    let mut object_search = false;
    let mut show_trees = false;
    let mut show_walk = false;
    let mut show_reflog = false;
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        let arg = a.as_bytes();
        match arg {
            [b'-', b'L', rest @ ..] if !show => {
                let spec = if rest.is_empty() {
                    iter.next().ok_or_else(|| Error::invalid("switch `L' requires a value"))?.as_bytes()
                } else {
                    rest
                };
                line_specs.push(spec.to_vec());
            }
            b"--" => {
                walk.push(a.clone());
                walk.extend_from_slice(iter.as_slice());
                break;
            }
            _ if end_options => {
                if arg.starts_with(b"-") {
                    let name = match ctx.repo.layout.format {
                        fori_core::Format::Sha1 => revision::resolve::<Sha1>(ctx, arg)?.id.to_string(),
                        fori_core::Format::Sha256 => revision::resolve::<Sha256>(ctx, arg)?.id.to_string(),
                    };
                    walk.push(name.into());
                } else {
                    walk.push(a.clone());
                }
            }
            b"--end-of-options" => end_options = true,
            b"--exclude-promisor-objects" => {
                return Err(Error::invalid("unrecognized argument: --exclude-promisor-objects"));
            }
            b"--do-walk" if show => {
                show_walk = true;
                walk.push(a.clone());
            }
            b"--ignore-missing" if !show => ignore_missing = true,
            b"--merge" => merge_selection_requested = true,
            b"--stdin" if !show => {
                if stdin.replace(walk.len()).is_some() {
                    return Err(Error::invalid("duplicate --stdin"));
                }
            }
            [b'-', b'O', path @ ..] => {
                diff.push(a.clone());
                if path.is_empty() {
                    diff.push(iter.next().ok_or_else(|| Error::invalid("missing orderfile"))?.clone());
                }
            }
            b"--walk-reflogs" | b"-g" if show => show_reflog = true,
            b"--show-signature" => verify = true,
            b"--log-size" => log_size = true,
            b"--no-show-signature" => verify = false,
            b"--graph-indent" | b"--no-graph-indent" => graph.no_indent = arg == b"--no-graph-indent",
            b"--graph" => graph.enabled = true,
            b"--no-graph" => graph.enabled = false,
            b"--boundary" => graph.boundary = true,
            b"--show-linear-break" => graph.linear = Some(b"                    ..........".to_vec()),
            _ if arg.starts_with(b"--show-linear-break=") => {
                graph.linear = arg.strip_prefix(b"--show-linear-break=").map(<[u8]>::to_vec)
            }
            b"--line-prefix" => {
                let Some(prefix) = iter.next().filter(|s| *s != "--") else {
                    return crate::diff_tree::option_error(Error::invalid("option `line-prefix' requires a value"));
                };
                graph.prefix = prefix.as_bytes().to_vec();
            }
            _ if let Some(prefix) = arg.strip_prefix(b"--line-prefix=") => graph.prefix = prefix.to_vec(),
            _ if arg.starts_with(b"--graph-lane-limit=") => {
                graph.limit = revision::number(arg.strip_prefix(b"--graph-lane-limit=").unwrap_or_default())?
            }
            _ if arg.starts_with(b"--max-count-oldest=") => {
                graph.oldest = Some(revision::number(arg.strip_prefix(b"--max-count-oldest=").unwrap_or_default())?)
            }
            _ if arg == b"--grep-reflog" || arg.starts_with(b"--grep-reflog=") => {
                return Err(Error::invalid("the option '--grep-reflog' requires '--walk-reflogs'"));
            }
            _ if grep.option(arg) => (),
            b"--source" | b"--no-source" => source_header = arg == b"--source",
            b"--bisect" if !show => match ctx.repo.layout.format {
                fori_core::Format::Sha1 => bisect_refs::<Sha1>(ctx, &mut walk)?,
                fori_core::Format::Sha256 => bisect_refs::<Sha256>(ctx, &mut walk)?,
            },
            b"--grep" | b"--author" | b"--committer" => {
                let field = match arg {
                    b"--author" => search::Field::Author,
                    b"--committer" => search::Field::Committer,
                    _ => search::Field::Message,
                };
                let Some(needle) = iter.next() else { return Ok(ExitStatus::Usage) };
                grep.terms.push((field, needle.as_bytes()));
            }
            _ if matches!(arg, [b'-', b'S' | b'G', ..] | b"--find-object") || arg.starts_with(b"--find-object=") => {
                pickaxe = true;
                object_search |= arg.starts_with(b"--find-object");
                diff.push(a.clone());
                // Leave binding, missing values and conflicts to the shared diff parser.
                if matches!(arg, b"-S" | b"-G" | b"--find-object") {
                    let Some(value) = iter.next().filter(|value| *value != "--") else { break };
                    diff.push(value.clone());
                }
            }
            _ if arg == b"--diff-filter" || arg.starts_with(b"--diff-filter=") => {
                status_filter = true;
                if arg == b"--diff-filter" {
                    let mut option = OsString::from("--diff-filter=");
                    option.push(iter.next().ok_or_else(|| Error::invalid("missing diff-filter value"))?);
                    diff.push(option);
                } else {
                    diff.push(a.clone());
                }
            }
            b"--pickaxe-regex" => diff.push(a.clone()),
            b"-t" => show_trees = true,
            b"--no-pickaxe-regex" => return Err(Error::invalid("unrecognized argument: --no-pickaxe-regex")),
            b"--pickaxe-all" => all = true,
            b"--default" => {
                fallback = Some(iter.next().ok_or_else(|| Error::invalid("missing default revision"))?.as_bytes());
            }
            b"--oneline" => {
                fmt.style = b"oneline".to_vec();
                fmt.abbrev = true;
            }
            b"--expand-tabs" => fmt.tabs = Some(8),
            b"--no-expand-tabs" => fmt.tabs = Some(0),
            _ if arg.starts_with(b"--expand-tabs=") => {
                let width = revision::number(arg.strip_prefix(b"--expand-tabs=").unwrap_or_default())?;
                if width > 16_384 {
                    return Err(Error::invalid("tab width too large"));
                }
                fmt.tabs = Some(width);
            }
            b"--parents" => fmt.show_parents = true,
            b"--children" => children = true,
            b"--abbrev-commit" | b"--no-abbrev-commit" => {
                explicit_abbrev = true;
                fmt.abbrev = arg == b"--abbrev-commit";
            }
            b"--abbrev" | b"--no-abbrev" => {
                minimum = (arg == b"--no-abbrev").then_some(usize::MAX);
                diff.push(a.clone());
            }
            b"--clear-decorations" => refs = DecorationRefs { all: true, ..Default::default() },
            b"--no-decorate-refs" => refs.include.clear(),
            b"--no-decorate-refs-exclude" => refs.exclude.clear(),
            b"--decorate-refs" | b"--decorate-refs-exclude" => {
                let value = iter.next().ok_or_else(|| Error::invalid("missing decoration pattern"))?;
                let patterns = if arg == b"--decorate-refs" { &mut refs.include } else { &mut refs.exclude };
                patterns.push(ref_pattern(value.as_bytes()));
            }
            _ if arg.starts_with(b"--decorate-refs=") => {
                refs.include.push(ref_pattern(arg.strip_prefix(b"--decorate-refs=").unwrap_or_default()))
            }
            _ if arg.starts_with(b"--decorate-refs-exclude=") => {
                refs.exclude.push(ref_pattern(arg.strip_prefix(b"--decorate-refs-exclude=").unwrap_or_default()))
            }
            b"--simplify-by-decoration" => simplify = true,
            b"--no-decorate" | b"--decorate=" | b"--decorate=no" | b"--decorate=auto" => {
                explicit_decorate = true;
                fmt.decorate = arg == b"--decorate=auto" && auto;
            }
            b"--decorate" | b"--decorate=short" | b"--decorate=full" => {
                explicit_decorate = true;
                fmt.decorate = true;
                fmt.full = arg == b"--decorate=full";
            }
            _ if let Some(mode) = arg.strip_prefix(b"--decorate=") => {
                return Err(Error::invalid(format!("invalid --decorate option: {}", String::from_utf8_lossy(mode))));
            }
            b"--encode-email-headers" | b"--no-encode-email-headers" => {
                encode_headers = Some(arg == b"--encode-email-headers")
            }
            b"--encoding" => {
                encoding = iter
                    .next()
                    .filter(|s| *s != "--")
                    .ok_or_else(|| Error::invalid("Option '--encoding' requires a value"))?
                    .as_bytes();
            }
            _ if let Some(value) = arg.strip_prefix(b"--encoding=") => encoding = value,
            b"--follow" | b"--follow=merges" | b"--no-follow" if !show => {
                follow = Some(arg != b"--no-follow");
                follow_merges = arg == b"--follow=merges";
            }
            _ if !show && arg.starts_with(b"--follow=") => {
                let value = arg.strip_prefix(b"--follow=").unwrap_or_default();
                return Err(Error::invalid(format!(
                    "invalid argument to --follow: '{}'",
                    String::from_utf8_lossy(value)
                )));
            }
            b"--full-diff" => full_diff = true,
            _ if notes.parse(arg) => (),
            b"--mailmap" | b"--use-mailmap" => fmt.use_map = true,
            b"--no-mailmap" | b"--no-use-mailmap" => fmt.use_map = false,
            b"--no-color" | b"--color=never" | b"--color=auto" | b"--color" | b"--color=always" => {
                fmt.colour = match arg {
                    b"--color=auto" => fmt.colour.auto(),
                    _ => fmt.colour.force(matches!(arg, b"--color" | b"--color=always")),
                };
                diff.push(a.clone());
            }
            b"-z" => {
                zero = true;
                diff.push(a.clone());
            }
            b"--submodule"
            | b"--submodule=log"
            | b"--submodule=short"
            | b"--submodule=diff"
            | b"--ignore-submodules"
            | b"--ignore-submodules=none"
            | b"--ignore-submodules=untracked"
            | b"--ignore-submodules=dirty"
            | b"--ignore-submodules=all" => diff.push(a.clone()),
            _ if let Some(mode) = merge_option(arg, default_merge, || iter.next().map(|s| s.as_bytes())) => {
                // diff-merges.c resets the implied patch on each mode change.
                // Explicit output formats survive; only supply a missing default later.
                let mode = mode?;
                // Git diff-merges.c disables simplification for separate and remerge comparisons.
                full_merge_history |= matches!(mode, MergeDiff::Separate | MergeDiff::First | MergeDiff::Remerge);
                per_parent = arg == b"-m";
                implicit_patch = matches!(arg, b"-c" | b"--cc" | b"--dd" | b"--remerge-diff");
                merge_diff = (!per_parent || mode != MergeDiff::Separate).then_some(mode);
            }
            b"--root" => root = true,
            b"--no-root" => root = false,
            b"-s" | b"--no-patch" => {
                suppress_diff = Some(true);
                names = false;
                output = false;
                // Keep non-format arguments, including option values that look like flags.
                if !formats.is_empty() {
                    let mut remove = formats.drain(..).peekable();
                    let mut i = 0;
                    diff.retain(|_| {
                        let keep = remove.next_if_eq(&i).is_none();
                        i += 1;
                        keep
                    });
                }
            }
            b"--exit-code" | b"--no-exit-code" => exit_code = arg == b"--exit-code",
            b"-q" | b"--quiet" | b"--no-quiet" => quiet = arg != b"--no-quiet",
            b"-p"
            | b"-u"
            | b"--patch"
            | b"--patch-with-stat"
            | b"--patch-with-raw"
            | b"--stat"
            | b"--summary"
            | b"--numstat"
            | b"--shortstat"
            | b"--dirstat"
            | b"--dirstat-by-file"
            | b"--compact-summary"
            | b"--binary"
            | b"--cumulative"
            | [b'-', b'X', ..]
            | b"--raw"
            | b"--check"
            | b"--name-only"
            | b"--name-status"
            | b"--unified"
            | [b'-', b'U', ..] => {
                if matches!(arg, b"--name-only" | b"--name-status" | b"--check") {
                    names = true;
                } else {
                    suppress_diff = Some(false);
                }
                output = true;
                formats.push(diff.len());
                diff.push(a.clone());
            }
            _ if let Some(lines) = arg.strip_prefix(b"--unified=") => {
                suppress_diff = Some(false);
                output = true;
                formats.push(diff.len());
                diff.push(OsString::from_vec([b"-U".as_slice(), lines].concat()));
            }
            b"--output" => {
                destination = Some(iter.next().ok_or_else(|| Error::invalid("missing output path"))?.as_bytes());
            }
            _ if let Some(path) = arg.strip_prefix(b"--output=") => destination = Some(path),
            b"--output-indicator-new" | b"--output-indicator-old" | b"--output-indicator-context" => {
                diff.push(a.clone());
                diff.push(iter.next().ok_or_else(|| Error::invalid("missing output indicator"))?.clone());
            }
            _ if arg.starts_with(b"--output-indicator-")
                || arg.starts_with(b"--rotate-to=")
                || arg.starts_with(b"--skip-to=")
                || arg.starts_with(b"--anchored=")
                || arg.starts_with(b"--diff-algorithm=")
                || matches!(arg, b"--patience" | b"--histogram" | b"--minimal")
                || arg.starts_with(b"--color-moved")
                || arg.starts_with(b"--no-color-moved")
                || arg.starts_with(b"--ws-error-highlight=") =>
            {
                diff.push(a.clone())
            }
            b"--anchored"
            | b"--word-diff-regex"
            | b"--diff-algorithm"
            | b"--src-prefix"
            | b"--dst-prefix"
            | b"--inter-hunk-context"
            | b"--rotate-to"
            | b"--skip-to" => {
                let Some(value) = iter.next() else {
                    return crate::diff_tree::option_error(Error::invalid(format!(
                        "option `{}' requires a value",
                        String::from_utf8_lossy(&arg[2..])
                    )));
                };
                diff.push(OsString::from_vec([arg, b"=", value.as_bytes()].concat()));
            }
            _ if arg.starts_with(b"--word-diff") || arg.starts_with(b"--color-words") => {
                if arg.starts_with(b"--color-words") || arg == b"--word-diff=color" {
                    fmt.colour = fmt.colour.force(true);
                }
                diff.push(a.clone());
            }
            b"-I" | b"--ignore-matching-lines" => {
                diff.push(a.clone());
                diff.push(iter.next().ok_or_else(|| Error::invalid("missing regex for -I"))?.clone());
            }
            _ if arg.starts_with(b"-I")
                || arg.starts_with(b"--ignore-matching-lines=")
                || matches!(
                    arg,
                    b"-W" | b"--function-context" | b"--no-function-context" | b"--ignore-blank-lines"
                ) =>
            {
                diff.push(a.clone())
            }
            b"--ext-diff" | b"--no-ext-diff" => diff.push(a.clone()),
            b"--textconv" | b"--no-textconv" => {
                blob_textconv = arg == b"--textconv";
                diff.push(a.clone());
            }
            _ if let Some(option) = rename_option(arg, || {
                // The log-level quiet switches are consumed before diff parsing.
                iter.by_ref().map(|a| a.as_bytes()).find(|&s| match s {
                    b"-q" | b"--quiet" | b"--no-quiet" => {
                        quiet = s != b"--no-quiet";
                        false
                    }
                    _ => true,
                })
            }) =>
            {
                match option {
                    Ok(flag) => renames.push(flag),
                    Err(err) => return crate::diff_tree::option_error(err),
                }
            }
            b"-w"
            | b"-R"
            | b"-a"
            | b"--text"
            | b"--no-text"
            | b"-b"
            | b"--ignore-space-change"
            | b"--ignore-space-at-eol"
            | b"--ignore-cr-at-eol"
            | b"--ignore-all-space"
            | b"--no-prefix"
            | b"--default-prefix"
            | b"--indent-heuristic"
            | b"--no-indent-heuristic"
            | b"--no-binary"
            | b"--full-index"
            | b"--no-full-index"
            | b"--no-compact-summary"
            | b"--relative"
            | b"--no-relative" => diff.push(a.clone()),
            _ if arg.starts_with(b"--relative=") => diff.push(a.clone()),
            _ if arg.starts_with(b"--src-prefix=") || arg.starts_with(b"--dst-prefix=") => diff.push(a.clone()),
            _ if arg.starts_with(b"--inter-hunk-context=")
                || arg.starts_with(b"--stat=")
                || arg.starts_with(b"--stat-")
                || arg.starts_with(b"--dirstat=")
                || arg.starts_with(b"--dirstat-by-file=") =>
            {
                if !arg.starts_with(b"--inter-hunk-context=") {
                    output = true;
                    suppress_diff = Some(false);
                }
                diff.push(a.clone())
            }
            _ if let Some(value) = arg.strip_prefix(b"--abbrev=") => {
                let width = revision::abbreviation_value(value).max(4) as usize;
                minimum = Some(width);
                diff.push(format!("--abbrev={width}").into());
            }
            b"--cherry-pick" if !show => cherry_pick = true,
            b"--cherry-mark" if !show => cherry_mark = true,
            b"--left-only" | b"--right-only" | b"--cherry" if !show => {
                if arg == b"--cherry" {
                    cherry_mark = true;
                    walk.push("--no-merges".into());
                }
                let left = arg == b"--left-only";
                if only_left.replace(left).is_some_and(|previous| previous != left) {
                    return Err(Error::invalid("incompatible side options"));
                }
            }
            b"--date" => {
                fmt.date = iter.next().ok_or_else(|| Error::invalid("missing date mode"))?.as_bytes().to_vec();
            }
            _ if arg.starts_with(b"--date=") => fmt.date = arg.strip_prefix(b"--date=").unwrap_or_default().to_vec(),
            b"--relative-date" => fmt.date = b"relative".to_vec(),
            // History is compared between commits, so the index never takes part.
            b"--ita-invisible-in-index" | b"--ita-visible-in-index" => (),
            b"--pretty" => {
                fmt.style = b"medium".to_vec();
                fmt.separator = false;
            }
            _ if arg.starts_with(b"--pretty=") || arg.starts_with(b"--format=") => {
                let value = arg.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                fmt.select(&ctx.repo.config, value)?;
            }
            _ => walk.push(a.clone()),
        }
    }
    // Git parses quiet before diff options, regardless of its position in argv.
    let no_patch = suppress_diff.unwrap_or(quiet);
    if names && no_patch {
        return Err(Error::invalid(
            "options '--name-only', '--name-status', '--check', and '-s' cannot be used together",
        ));
    }
    let destination =
        destination.map(|name| crate::diff_tree::Destination::prepare(Some(ctx), &ctx.cwd, name)).transpose()?;
    if let Some(at) = stdin {
        // Bind even a later --output before reading, but keep --not scoped to the original position.
        let tail = walk.split_off(at);
        let paths = crate::rev_list::input::read(ctx, &mut walk)?;
        walk.extend(tail);
        crate::rev_list::input::append_paths(&mut walk, &paths);
    }
    mail_options(ctx, &mut fmt, encoding, encode_headers)?;
    if fmt.date.is_empty() && fmt.style != b"reference" {
        fmt.date = ctx.repo.config.get("log.date").unwrap_or_default().to_vec();
    }
    if fmt.style == b"raw" && !explicit_decorate {
        fmt.decorate = false;
    }
    if fmt.style == b"raw" && !explicit_abbrev {
        fmt.abbrev = false;
    }
    // Object searches already include matching tree entries (Git diff_opt_find_object).
    if all && pickaxe {
        diff.insert(0, "--pickaxe-all".into());
    }
    let fold = grep.fold;
    let filter = grep.compile(ctx, fmt.colour.enabled())?;
    if implicit_patch && !output {
        diff.insert(0, "-p".into());
        output = true;
    }
    let mut list = Listing::parse_log(ctx, &walk, true)?;
    if graph.enabled && (graph.linear.is_some() || list.walk.reverse) {
        return Err(Error::invalid("incompatible log options cannot be used together"));
    }
    if cherry_pick && cherry_mark {
        return Err(Error::invalid("incompatible cherry options"));
    }
    let merge_range;
    if merge_selection_requested {
        if show && matches!(list.revs.as_slice(), [b"HEAD"]) {
            list.revs.clear();
        }
        if stdin.is_some() || output || source_header || follow == Some(true) {
            return Err(Error::unsupported("--merge with stdin, diff, source or follow"));
        }
        merge_range = match ctx.repo.layout.format {
            fori_core::Format::Sha1 => merge_selection::<Sha1>(ctx, &mut list)?,
            fori_core::Format::Sha256 => merge_selection::<Sha256>(ctx, &mut list)?,
        };
        list.revs.push(&merge_range);
    }
    list.walk.simplify_merges |= simplify;
    list.walk.full_history |= full_merge_history;
    list.walk.rewrite_parents = fmt.show_parents || graph.enabled;
    if list.walk.rewrite_parents && children {
        return Err(Error::invalid("options '--parents' and '--children' cannot be used together"));
    }
    if graph.enabled && list.walk.order == fori_history::Order::Default {
        list.walk.order = fori_history::Order::Topo;
    }
    if graph.oldest.is_some() && (list.walk.max_count.is_some() || list.walk.skip != 0) {
        return Err(Error::invalid("log limits cannot be used together"));
    }
    if list.revs.is_empty()
        && let Some(name) = fallback
    {
        let valid = match ctx.repo.layout.format {
            fori_core::Format::Sha1 => revision::resolve::<Sha1>(ctx, name).map(|_| ()),
            fori_core::Format::Sha256 => revision::resolve::<Sha256>(ctx, name).map(|_| ()),
        };
        valid.map_err(|_| Error::invalid("your current branch appears to be broken"))?;
        list.revs.push(name);
    }
    let default_follow = match ctx.repo.config.get("log.follow") {
        Some(b"merges") => {
            follow_merges |= follow.is_none();
            true
        }
        Some(value) => ctx.repo.config.boolean("log.follow", false).map_err(|_| {
            Error::invalid(format!("invalid value for 'log.follow': '{}'", String::from_utf8_lossy(value)))
        })?,
        None => ctx.repo.config.boolean("log.follow", false)?,
    };
    let follow = follow.unwrap_or(!show && list.walk.paths.len() == 1 && !list.walk.reverse && default_follow);
    fmt.source_header = source_header;
    if source_header
        || fmt.custom().is_some_and(|s| {
            s.windows(2).any(|w| w == b"%S") || s.windows(3).any(|w| matches!(w, [b'%', b'+' | b'-' | b' ', b'S']))
        })
    {
        let source = list.revs.first().copied().unwrap_or(b"HEAD");
        let source = source
            .windows(2)
            .rposition(|s| s == b"..")
            .and_then(|i| source.get(i.saturating_add(2)..))
            .unwrap_or(source);
        fmt.source.extend_from_slice(if source.is_empty() { b"HEAD" } else { source });
    }
    if fmt.use_map
        && (show || list.walk.max_count == Some(1))
        && matches!(fmt.style.as_slice(), b"" | b"medium" | b"short" | b"email" | b"mboxrd")
    {
        fmt.map.load_once(ctx)?;
    } else if fmt.mapped_identities() || fmt.use_map && filter.as_ref().is_some_and(search::Filter::identities) {
        fmt.map.load(ctx)?;
    }
    if follow && list.has_paths() {
        for arg in &walk {
            let Some(magic) = arg.as_bytes().strip_prefix(b":(").and_then(|rest| rest.split(|&b| b == b')').next())
            else {
                continue;
            };
            let rejected = ["glob", "icase", "exclude", "attr"]
                .into_iter()
                .filter(|key| {
                    magic.split(|&b| b == b',').any(|part| part.split(|&c| c == b':').next() == Some(key.as_bytes()))
                })
                .map(|key| format!("'{key}'"))
                .collect::<Vec<_>>();
            if !rejected.is_empty() {
                return Err(Error::invalid(format!(
                    "pathspec magic not supported by --follow: {}",
                    rejected.join(", ")
                )));
            }
        }
    }
    if follow && !line_specs.is_empty() {
        return Err(Error::invalid("-L cannot be used with --follow"));
    }
    // Rename following compares a destination to the literal pattern. An
    // ordinary wildcard still filters history, but never becomes a filename.
    let wildcard = list.patterns.as_ref().is_some_and(|spec| spec.single_wildcard());
    if follow && (full_diff || !wildcard && list.walk.paths.len() != 1) {
        return Err(Error::invalid("--follow requires exactly one pathspec"));
    }
    let follow = follow && !wildcard;
    if follow && list.walk.reverse {
        return Err(Error::unsupported("follow requires forward order"));
    }
    let pickaxe = pickaxe || status_filter;
    if follow && follow_merges && (filter.is_some() || pickaxe) {
        return Err(Error::unsupported("log search with follow"));
    }
    // `show` defaults to no walk, but an explicit count or a range
    // asks for ordinary history traversal with show's patch defaults.
    let revision_only = |arg: &[u8]| arg.starts_with(b":/") || revision::split_path(arg).1.is_none();
    let parents_only = matches!(list.revs.as_slice(), [arg] if revision_only(arg) && arg.ends_with(b"^@"));
    let pending = show && list.walk.max_count.is_none() && (!show_walk || list.no_walk.is_some());
    if pending && parents_only {
        list.no_walk = Some(false);
    }
    let mut objects_only = pending && !parents_only && !list.revs.contains(&b"--not".as_slice());
    if objects_only {
        for &rev in &list.revs {
            if rev.starts_with(b"^")
                || revision_only(rev) && (rev.ends_with(b"^!") || ranges::parent_range(rev)?.is_some())
            {
                objects_only = false;
                break;
            }
            let name = if rev.starts_with(b":/") { rev } else { revision::split_path(rev).0 };
            if let Some((left, right, _)) = ranges::dots(name) {
                // A search containing two wildcard dots still shows just one commit.
                if revision::message_search(rev)
                    && ((!right.is_empty() && !crate::rev_list::resolves(ctx, right)?)
                        || (!left.is_empty() && !crate::rev_list::resolves(ctx, left)?))
                {
                    continue;
                }
                objects_only = false;
                break;
            }
        }
    }
    if show_reflog && !objects_only {
        return Err(Error::unsupported("show reflog walk"));
    }
    if objects_only && graph.enabled {
        return Err(Error::invalid("options '--no-walk' and '--graph' cannot be used together"));
    }
    if children && (list.walk.simplify_merges || follow) {
        return Err(Error::unsupported("log child headers with simplified merges or follow"));
    }
    // An explicit show bypasses the walk; a custom format has no child header.
    let child_headers = children && !objects_only && fmt.custom().is_none();
    list.walk.rewrite_parents |= child_headers && list.has_paths();
    // Explicit show objects bypass the walk, but still need its path selection.
    if objects_only && list.patterns.is_none() && !list.path_args.is_empty() {
        list.patterns = Some(ctx.repo.config.pathspec(&ctx.repo.layout.prefix, list.path_args)?.into());
    }
    let require_change = objects_only && list.has_paths() && !children
        || matches!(mode, Mode::WhatChanged) && !follow && line_specs.is_empty();
    // Git diff-merges.c supplies patch output for explicit merge comparisons.
    // A search also requires diffs for ordinary commits (revision.c).
    let merge_patch = !per_parent && merge_diff.is_some_and(|mode| mode != MergeDiff::Off);
    let quiet_search = (!output && !show && !merge_patch || no_patch) && line_specs.is_empty();
    if pickaxe || require_change && no_patch {
        if fold && pickaxe {
            diff.insert(0, "-i".into());
        }
        if quiet_search {
            diff.insert(0, "--quiet".into());
            if !output {
                diff.insert(0, "--name-only".into());
            }
        }
    }
    let merge_only = !show && !output && !no_patch && !pickaxe && !full_diff && merge_patch;
    if !line_specs.is_empty() {
        if list.has_paths() || follow {
            return Err(Error::invalid("-L cannot be used with pathspec or --follow"));
        }
        // Tracing needs the walk to load parents.
        if list.no_walk.is_some() {
            return Err(Error::unsupported("line history without a walk"));
        }
    }
    if follow {
        // Git tree-diff.c:try_to_follow_renames copies scores but starts with a fresh limit.
        renames.retain(|flag| !flag.as_bytes().starts_with(b"-l"));
    }
    let status_only = exit_code && (no_patch || !output && !show && !merge_patch);
    if exit_code && (merge_only || follow_merges || !line_specs.is_empty() || merge_diff == Some(MergeDiff::Remerge)) {
        return Err(Error::unsupported("exit status with this history comparison"));
    }
    let silent_parents = full_diff && per_parent && list.has_paths() && (!output || no_patch);
    let diff = if exit_code
        || !line_specs.is_empty()
        || pickaxe
        || require_change
        || silent_parents
        || !no_patch && (output || show || merge_patch)
    {
        if silent_parents {
            diff.insert(0, "-s".into());
        }
        if exit_code {
            diff.insert(0, "--exit-code".into());
            if status_only && !pickaxe {
                diff.insert(0, "-s".into());
            }
        }
        if show_trees && !object_search {
            if show && list.has_paths() || follow || merge_patch || per_parent || !line_specs.is_empty() {
                return Err(Error::unsupported("tree entries in this history comparison"));
            }
            diff.insert(0, "-t".into());
        }
        diff.splice(..0, renames);
        let attribute_diff = !full_diff && list.patterns.as_ref().is_some_and(|spec| spec.needs_attributes());
        if attribute_diff
            && (show_trees || object_search || list.patterns.as_ref().is_some_and(|spec| spec.has_object_mode()))
        {
            return Err(Error::unsupported("attribute pathspec with this history comparison"));
        }
        if !full_diff && !attribute_diff && !list.path_args.is_empty() {
            diff.push("--".into());
            diff.extend_from_slice(list.path_args);
        }
        let bound = match crate::diff_tree::options::arguments(&diff, false) {
            Ok(args) => args,
            Err(err) => return crate::diff_tree::option_error(err),
        };
        let mut parsed = match LogDiff::parse(ctx, &bound) {
            Ok(diff) => diff
                .non_dense(matches!(merge_diff, Some(MergeDiff::Combined { dense: false, .. })))
                .collect_rename_limit(),
            Err(err) => return crate::diff_tree::option_error(err),
        };
        if attribute_diff {
            parsed.set_paths(ctx.repo.config.pathspec(&ctx.repo.layout.prefix, list.path_args)?);
        }
        parsed
            .validate_log_status(matches!(merge_diff, Some(MergeDiff::Remerge)) || !line_specs.is_empty(), exit_code)?;
        if !line_specs.is_empty() && (full_diff || parsed.has_stats() && !no_patch) {
            return Err(Error::invalid("-L does not yet support the requested diff format"));
        }
        Some(parsed)
    } else if follow {
        if show_trees && !object_search {
            return Err(Error::unsupported("tree entries in this history comparison"));
        }
        renames.extend([OsString::from("--name-only"), "--quiet".into()]);
        Some(LogDiff::parse(ctx, &renames)?)
    } else {
        None
    };
    if log_size && show && children && list.has_paths() {
        return Err(Error::unsupported("log size with path-limited show children"));
    }
    if log_size && filter.is_some() && fmt.colour.enabled() {
        return Err(Error::unsupported("log size with highlighting"));
    }
    let notes = notes.finish(&mut fmt);
    let opts = Options {
        line_specs,
        no_patch: no_patch || pickaxe && quiet_search || status_only,
        exit_code,
        graph,
        full_diff,
        merge_only: merge_only && !follow,
        blob_textconv,
        show_reflog,
        verify,
        log_size,
        merge_diff: merge_diff.unwrap_or(if list.walk.first_parent {
            MergeDiff::First
        } else if per_parent {
            MergeDiff::Separate
        } else if show {
            MergeDiff::Combined { dense: true, all_paths: false }
        } else {
            MergeDiff::Off
        }),
        refs,
        simplify,
        root,
        filter,
        pickaxe,
        only_left,
        cherry_pick,
        cherry_mark,
        require_change,
        ignore_missing,
        follow,
        follow_merges,
        encoding: Encoding::parse(encoding)?,
        show: objects_only,
        child_headers,
        minimum,
        diff,
        notes,
        fmt,
        term: if zero { 0 } else { b'\n' },
    };
    let run = |ctx: &mut Context<'_>, output: Option<&mut dyn Write>| match ctx.repo.layout.format {
        fori_core::Format::Sha1 => print::<Sha1>(ctx, list, opts, output),
        fori_core::Format::Sha256 => print::<Sha256>(ctx, list, opts, output),
    };
    if let Some(destination) = destination {
        let mut status = ExitStatus::Success;
        destination.publish_with(|file| {
            let mut buffered = std::io::BufWriter::new(file);
            status = run(ctx, Some(&mut buffered))?;
            buffered.flush().map_err(output_error)
        })?;
        Ok(status)
    } else {
        run(ctx, None)
    }
}
fn merge_option<'a>(
    arg: &[u8],
    default: MergeDiff,
    next: impl FnOnce() -> Option<&'a [u8]>,
) -> Option<Result<MergeDiff>> {
    let value = match arg {
        b"-m" => return Some(Ok(default)),
        b"-c" => b"c".as_slice(),
        b"--cc" => b"cc",
        b"--dd" => b"1",
        b"--remerge-diff" => b"r",
        b"--no-diff-merges" => b"off",
        b"--diff-merges" => {
            let Some(value) = next().filter(|s| *s != b"--") else {
                return Some(Err(Error::invalid("Option '--diff-merges' requires a value")));
            };
            value
        }
        _ => arg.strip_prefix(b"--diff-merges=")?,
    };
    Some(MergeDiff::parse(value, default))
}

struct Options {
    line_specs: Vec<Vec<u8>>,
    no_patch: bool,
    exit_code: bool,
    graph: graph::Settings,
    full_diff: bool,
    merge_only: bool,
    blob_textconv: bool,
    show_reflog: bool,
    verify: bool,
    log_size: bool,
    merge_diff: MergeDiff,
    refs: DecorationRefs,
    simplify: bool,
    root: bool,
    filter: Option<search::Filter>,
    pickaxe: bool,
    only_left: Option<bool>,
    cherry_pick: bool,
    cherry_mark: bool,
    require_change: bool,
    ignore_missing: bool,
    follow: bool,
    follow_merges: bool,
    encoding: Encoding,
    show: bool,
    child_headers: bool,
    minimum: Option<usize>,
    diff: Option<LogDiff>,
    notes: notes::Selection,
    fmt: Format,
    term: u8,
}

#[derive(Default)]
struct DecorationRefs {
    all: bool,
    include: Vec<RefPattern>,
    exclude: Vec<RefPattern>,
    config: Vec<RefPattern>,
}

enum RefPattern {
    Literal(Vec<u8>),
    Glob(fori_repo::Pattern),
}

impl RefPattern {
    fn matches(&self, name: &[u8]) -> bool {
        match self {
            Self::Glob(pattern) => pattern.matches(name),
            Self::Literal(prefix) => {
                name.strip_prefix(prefix.as_slice()).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"))
            }
        }
    }
}

fn ref_pattern(value: &[u8]) -> RefPattern {
    let mut name = Vec::new();
    if !value.starts_with(b"refs/") && value != b"HEAD" {
        name.extend_from_slice(b"refs/");
    }
    name.extend_from_slice(value);
    if value.iter().any(|b| b"*?[".contains(b)) {
        RefPattern::Glob(fori_repo::Pattern::new(&name, false, false))
    } else {
        if name.ends_with(b"/") {
            name.pop();
        }
        RefPattern::Literal(name)
    }
}

impl DecorationRefs {
    fn accepts(&self, name: &[u8]) -> bool {
        if self.exclude.iter().any(|p| p.matches(name)) {
            return false;
        }
        if !self.include.is_empty() {
            return self.include.iter().any(|p| p.matches(name));
        }
        !self.config.iter().any(|p| p.matches(name))
    }
}

pub(crate) fn bisect_labels<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>) -> Result<HashMap<Id<H>, Vec<u8>>> {
    revision_labels(ctx, store, &Format::default(), false, None)
}

pub(crate) fn cover_labels<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: &[Id<H>],
) -> Result<HashMap<Id<H>, Vec<u8>>> {
    revision_labels(ctx, store, &Format::default(), true, Some(&ids.iter().copied().collect()))
}

pub(super) fn revision_labels<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    fmt: &Format,
    all: bool,
    selected: Option<&HashSet<Id<H>>>,
) -> Result<HashMap<Id<H>, Vec<u8>>> {
    let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
    let head = revision::initial_head(ctx, &*refs)?;
    // Covers and rev-list load names without the default log namespace filter.
    let filter = DecorationRefs { all, ..Default::default() };
    decorations(ctx, store, fmt, &filter, (&*refs, &head), None, selected)
}

fn decorations<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    fmt: &Format,
    filter: &DecorationRefs,
    (refs, head): (&dyn fori_refs::RefStore<H>, &fori_refs::Resolved<H>),
    history: Option<&fori_history::History<'_, H>>,
    selected: Option<&HashSet<Id<H>>>,
) -> Result<HashMap<Id<H>, Vec<u8>>> {
    let mut map = HashMap::<Id<H>, Vec<u8>>::new();
    let wanted = |id: &Id<H>| selected.is_none_or(|ids| ids.contains(id));
    let show_head = filter.accepts(b"HEAD");
    let paint = fmt.colour.enabled() && fmt.custom().is_none_or(|s| s.windows(8).any(|w| w == b"%C(auto)"));
    let colours = ctx.colour("decorate")?.force(paint);
    let punctuation = if paint { fmt.colour.slot("commit", b"\x1b[33m") } else { b"" };
    let reset = colours.reset();
    let separator = [punctuation, b", ", reset].concat();
    // Git prepends each decoration. Append reversed bytes and reverse each list
    // once instead of copying the growing list for every ref on the same tip.
    let mut prepend = |id, label: &[u8]| {
        let names = map.entry(id).or_default();
        if !names.is_empty() {
            names.extend(separator.iter().rev());
        }
        names.extend(label.iter().rev());
    };
    let mut current = Vec::new();
    let mut label = Vec::new();
    let mut buf = Vec::new();
    let replace_base = ctx.repo.local_env("GIT_REPLACE_REF_BASE");
    let replace_prefix = replace_base.as_deref().map(OsStrExt::as_bytes).unwrap_or(b"refs/replace/");
    let replacements =
        ctx.repo.config.boolean("core.usereplacerefs", true)? && ctx.repo.local_env("GIT_NO_REPLACE_OBJECTS").is_none();
    ranges::ref_pages(refs, b"refs/", |page| {
        for row in page.rows() {
            let local = row.name.starts_with(b"refs/heads/");
            let remote = row.name.starts_with(b"refs/remotes/");
            let mut tag = row.name.starts_with(b"refs/tags/");
            if !filter.accepts(row.name) {
                continue;
            }
            // A replacement names the original object in its refname, not
            // in its target. Decorate the visible original ID only.
            let replaced = if let Some(hex) = row.name.strip_prefix(replace_prefix) {
                let Some(id) = Id::<H>::from_hex(hex).filter(|_| replacements) else { continue };
                Some(id)
            } else {
                None
            };
            if !filter.all
                && filter.include.is_empty()
                && filter.exclude.is_empty()
                && filter.config.is_empty()
                && !tag
                && row.name != b"refs/stash"
                && !local
                && !remote
                && replaced.is_none()
            {
                continue;
            }
            // A remote or custom ref can point to an annotated tag too. Git
            // log-tree.c:add_ref_decoration labels its target as a tag.
            let id = if let Some(id) = replaced {
                id
            } else if local && row.symbolic.is_none()
                || !tag && matches!(row.peel, fori_refs::Peel::NotTag)
                || selected.is_some_and(|ids| ids.contains(&row.id))
            {
                row.id
            } else {
                // A cached peel is not evidence that the tag is still readable.
                match peel(store, row.id, Peel::Tags, &mut buf) {
                    Ok((id, _)) => id,
                    Err(err) if !tag && matches!(err.reason(), fori_core::Reason::Missing(_)) => continue,
                    Err(err) => return Err(err),
                }
            };
            if !wanted(&id) {
                continue;
            }
            tag |= replaced.is_none() && id != row.id;
            let short = if replaced.is_some() {
                b"replaced".as_slice()
            } else if fmt.full {
                row.name
            } else {
                row.name
                    .strip_prefix(b"refs/heads/")
                    .or_else(|| row.name.strip_prefix(b"refs/remotes/"))
                    .or_else(|| row.name.strip_prefix(b"refs/tags/"))
                    .unwrap_or(row.name)
            };
            let colour = if replaced.is_some() {
                colours.slot("grafted", b"\x1b[1;34m")
            } else if tag {
                colours.slot("tag", b"\x1b[1;33m")
            } else if row.name == b"refs/stash" {
                colours.slot("stash", b"\x1b[1;35m")
            } else if remote {
                colours.slot("remotebranch", b"\x1b[1;31m")
            } else if local {
                colours.slot("branch", b"\x1b[1;32m")
            } else {
                reset
            };
            label.clear();
            if tag {
                label.extend_from_slice(colour);
                label.extend_from_slice(b"tag: ");
                label.extend_from_slice(reset);
            }
            label.extend_from_slice(colour);
            label.extend_from_slice(short);
            label.extend_from_slice(reset);
            if show_head && local && !tag && head.name == row.name && head.id == Some(id) {
                current.clone_from(&label);
            } else {
                prepend(id, &label);
            }
        }
        Ok(())
    })?;
    if show_head && let Some(id) = head.id.filter(wanted) {
        let mut new = [colours.slot("head", b"\x1b[1;36m"), b"HEAD", reset].concat();
        if !current.is_empty() {
            new.extend_from_slice(punctuation);
            new.extend_from_slice(b" -> ");
            new.extend_from_slice(reset);
            new.extend_from_slice(&current);
        }
        prepend(id, &new);
    }
    if let Some(history) = history {
        let graft = [colours.slot("grafted", b"\x1b[1;34m"), b"grafted", reset].concat();
        for id in history.graft_ids().filter(wanted) {
            prepend(id, &graft);
        }
    }
    #[expect(clippy::iter_over_hash_type)] // Each value has its own ref order; commits are emitted by the walk.
    for names in map.values_mut() {
        names.reverse();
    }
    Ok(map)
}

/// Whether the parent limits and the search leave this parent in the output.
fn drawn<H: HashKind>(
    store: &ObjectStore<H>,
    overrides: Option<&fori_history::Overrides<H>>,
    id: Id<H>,
    limits: fori_history::Parents,
    (filter, fmt): (Option<&search::Filter>, &Format),
    body: &mut Vec<u8>,
    line: &mut Vec<u8>,
) -> Result<bool> {
    if filter.is_none() && limits == Default::default() {
        return Ok(true);
    }
    store.read(&overrides.map_or(Ok(id), |o| o.resolve(id))?, body)?;
    let commit = Commit::<H>::parse(body)?;
    let count = overrides.and_then(|o| o.parents(id)).map_or_else(|| commit.parents().count(), <[_]>::len);
    if count < limits.min || limits.max.is_some_and(|max| count > max) {
        return Ok(false);
    }
    match filter {
        Some(filter) => filter.matches(body, commit.message(), fmt, line),
        None => Ok(true),
    }
}

fn parents<'a, H: HashKind>(commit: &Commit<'a, H>, graft: Option<&'a [Id<H>]>) -> impl Iterator<Item = Id<H>> + 'a {
    graft.into_iter().flatten().copied().chain(commit.parents().take(if graft.is_none() { usize::MAX } else { 0 }))
}

// Keep the logical parent IDs for headings, traversal and --follow. Only the
// comparison reads the replacement objects (Git log-tree.c:log_tree_diff).
pub(crate) fn diff_parents<'a, H: HashKind>(
    commit: &Commit<'_, H>,
    graft: Option<&'a [Id<H>]>,
    overrides: Option<&fori_history::Overrides<H>>,
    scratch: &'a mut Vec<Id<H>>,
) -> Result<Option<&'a [Id<H>]>> {
    let Some(map) = overrides.filter(|map| map.has_replacements()) else { return Ok(graft) };
    scratch.clear();
    for parent in parents(commit, graft) {
        scratch.push(map.resolve(parent)?);
    }
    Ok(Some(scratch))
}

fn history_output<'a>(file: &'a mut Option<&mut dyn Write>, stdout: &'a mut dyn Write) -> &'a mut dyn Write {
    match file {
        Some(writer) => *writer,
        None => stdout,
    }
}

fn print<H: HashKind>(
    ctx: &mut Context<'_>,
    mut list: Listing<'_>,
    mut opts: Options,
    mut output: Option<&mut dyn Write>,
) -> Result<ExitStatus> {
    let mut store = ctx.display_objects::<H>()?;
    // show has already read the named object to distinguish tags, blobs,
    // trees and commits. A plain single-object request needs no revision
    // queue, parent prefetch or commit-graph.
    let multiple = opts.show && (list.revs.len() > 1 || list.revs.first().is_some_and(|arg| arg.starts_with(b"--")));
    let single = opts.show
        && !multiple
        && list.walk.skip == 0
        && list.walk.since.is_none()
        && list.walk.since_as_filter.is_none()
        && list.walk.until.is_none()
        && list.walk.parents == Default::default()
        && !list.walk.ancestry_path;
    if !single && opts.diff.is_some() {
        store.reuse_display_bodies();
    }
    let mut trees = crate::show::Trees::new(&store);
    trees.single = single;
    trees.display_only = true;
    let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
    let attribute_index = list.attribute_index::<H>(ctx)?;
    let mut history = if single {
        None
    } else {
        let overrides = ranges::display_replacements(ctx, &*refs)?;
        let mut history = ranges::history_with(ctx, &store, overrides)?.for_display();
        list.bind_anchors(ctx, &store, &mut history)?;
        Some(history)
    };
    let mut page = Page::default();
    let width = Id::<H>::null().hex().as_bytes().len();
    let minimum = match opts.minimum {
        Some(n) => n.min(width),
        None => match ctx.repo.config.get("core.abbrev") {
            Some(b"false" | b"off" | b"no") => width,
            Some(value) if revision::number(value).is_ok_and(|n| n > width) => width,
            _ => revision::minimum(&ctx.repo.config, &store)?,
        },
    };
    let implicit = list.revs.is_empty();
    if implicit {
        list.revs.push(b"HEAD");
    }
    let only_head = matches!(list.revs.as_slice(), [b"HEAD"]);
    let decorate = opts.simplify || opts.fmt.decorations();
    let mut names = HashMap::new();
    let mut head = None;
    if only_head || decorate {
        let resolved = revision::initial_head(ctx, &*refs)?;
        if implicit
            && resolved.id.is_none()
            && let Some(branch) = resolved.name.strip_prefix(b"refs/heads/")
        {
            return Err(Error::invalid(format!(
                "your current branch '{}' does not have any commits yet",
                String::from_utf8_lossy(branch)
            )));
        }
        if decorate {
            names = decorations(ctx, &store, &opts.fmt, &opts.refs, (&*refs, &resolved), history.as_ref(), None)?;
        }
        if only_head {
            head = resolved.id;
        }
    }
    if opts.simplify
        && let Some(history) = &mut history
    {
        history.simplify_by_decoration(names.keys().copied());
    }
    let mut notes = opts.notes.resolve_with(ctx, &store, &*refs)?;
    let mut note_buf = notes::Buffer::default();

    let mut description = if let Some(pattern) = opts.fmt.custom() {
        crate::describe::Description::prepare(ctx, &store, pattern)?.map(Box::new)
    } else {
        None
    };
    let mut range = ranges::Range::display();
    let mut sources = HashMap::<Id<H>, Vec<u8>>::new();
    if !opts.fmt.source.is_empty() {
        range.labels = Some(HashMap::new());
    }
    let mut first = true;
    let mut mixed = None;
    let mut headings = HashMap::new();
    let mut replacements =
        (opts.show && (single || multiple)).then(|| ranges::display_replacements(ctx, &*refs)).transpose()?;
    if single && let Some(overrides) = &mut replacements {
        ranges::read_ancestry(ctx, overrides)?;
        // Single-object show bypasses the walk, not its graph diagnostics.
        ranges::commit_graph(ctx, overrides)?;
    }
    // Use the same replacement ref snapshot for the history and patch.
    if opts.line_specs.is_empty()
        && let Some(diff) = &mut opts.diff
        && let Some(map) = replacements.as_ref().or_else(|| history.as_ref().map(fori_history::History::overrides))
    {
        diff.reuse_blob_replacements(map);
    }
    if multiple {
        // Keep the caller's ordering. The pathspec limits each diff, not the
        // revision queue. Check every type before writing the first heading.
        // Git builtin/log.c:cmd_show walks each pending object separately.
        list.walk.reverse = false;
        let history = history.as_mut().ok_or_else(|| Error::invalid("missing show history"))?;
        let mut add =
            |history: &mut fori_history::History<'_, H>, range: &mut ranges::Range<H>, id, name: &[u8]| -> Result<()> {
                if history.tip_kind(id)? != fori_core::ObjectKind::Commit {
                    headings.insert(range.tips.len(), name.to_vec());
                } else if !opts.fmt.source.is_empty() {
                    sources.entry(id).or_insert_with(|| name.into());
                }
                range.tips.push(id);
                Ok(())
            };
        let exclusion = |arg: &[u8]| arg.starts_with(b"--exclude=") || arg.starts_with(b"--exclude-hidden=");
        if list.revs.iter().all(|arg| exclusion(arg)) {
            list.revs.push(b"HEAD");
        }
        for (index, &arg) in list.revs.iter().enumerate() {
            if exclusion(arg) {
                range.exclusions.push(ctx, arg)?;
                continue;
            }
            if range.exclusions.incompatible(arg) {
                return Err(Error::invalid(format!("unrecognized argument: {}", String::from_utf8_lossy(arg))));
            }
            if arg.starts_with(b"--")
                && range.group(ctx, arg, |range, id, row| {
                    add(
                        history,
                        range,
                        id,
                        row.map_or(b"HEAD".as_slice(), |(name, prefix, _)| ranges::groups::ref_name(name, prefix)),
                    )
                })?
            {
                continue;
            }
            if let Some(name) = arg.strip_suffix(b"^@").filter(|_| !ranges::object_path(arg)) {
                let id = ranges::commit(ctx, &store, name).map_err(|err| list.range_error(index, arg, err))?;
                let pos = history.position(id)?;
                for i in 0..history.get(pos)?.parents.len() {
                    let parent = history.get(pos)?.parents[i];
                    let id = history.id(parent)?;
                    add(history, &mut range, id, name)?;
                }
            } else {
                let id = revision::show_object(ctx, arg, &store).map_err(|err| list.range_error(index, arg, err))?.id;
                add(history, &mut range, id, arg)?;
            }
        }
        if !headings.is_empty() || opts.show_reflog {
            if opts.blob_textconv || opts.diff.as_ref().is_some_and(LogDiff::child_patches) {
                return Err(Error::unsupported("mixed show with conversions or child patches"));
            }
            mixed = Some(std::mem::take(&mut range.tips).into_iter().enumerate());
        }
        list.walk.paths.clear();
        list.no_walk = Some(false);
    } else if opts.show {
        let [arg] = list.revs.as_slice() else { return Err(Error::invalid("missing show object")) };
        let id = match head {
            Some(id) => id,
            None => {
                let resolved = revision::show_object(ctx, arg, &store).map_err(|err| list.range_error(0, arg, err))?;
                if opts.blob_textconv
                    && let Some(diff) = &opts.diff
                    && let Some(mode) = resolved.mode
                    && mode & 0o170000 == 0o100000
                    && let (_, Some(path)) = revision::split_path(arg)
                {
                    let path = revision::revision_path(ctx, path)?;
                    let mut data = Vec::new();
                    if store.read(&resolved.id, &mut data)? == fori_core::ObjectKind::Blob {
                        ctx.out.write_all(&diff.converted(&path, &data, mode)?).map_err(output_error)?;
                        return Ok(ExitStatus::Success);
                    }
                }
                resolved.id
            }
        };
        if crate::submodule::children::partial(&ctx.repo) && crate::transfer::promisor::ensure(ctx, &store, vec![id])? {
            trees.take_reader()?;
        }
        let write = |blob, data: &[u8]| {
            if blob { ctx.out.write_all(data) } else { history_output(&mut output, ctx.out).write_all(data) }
        };
        let Some((commit, bytes)) =
            crate::show::object(write, &trees, id, arg, &opts.fmt, replacements.as_ref(), &mut first)?
        else {
            return Ok(ExitStatus::Success);
        };
        if opts.show_reflog {
            // An explicit show has no reflog queue for its pending commit.
            return Ok(ExitStatus::Success);
        }
        if single {
            page = Page::single(commit, bytes);
        } else {
            range.tips.push(commit);
        }
        list.walk.max_count = Some(1);
        list.walk.paths.clear();
    } else if let Some(history) = &mut history {
        if let Some(id) = head
            && history.tip_kind(id)? == fori_core::ObjectKind::Commit
        {
            range.tips.push(id);
        } else {
            for (index, &arg) in list.revs.iter().enumerate() {
                if opts.ignore_missing
                    && let Some(id) = Id::<H>::from_hex(arg)
                    && !store.contains(&id)?
                {
                    continue;
                }
                if let Err(err) = range.add(ctx, &store, history, arg) {
                    if opts.ignore_missing && matches!(err.reason(), fori_core::Reason::Missing(_)) {
                        continue;
                    }
                    return Err(list.range_error(index, arg, err));
                }
            }
            sources = range.labels.take().unwrap_or_default();
        }
    }
    if opts.graph.enabled && list.no_walk.is_some() && range.negative.is_empty() {
        return Err(Error::invalid("options '--no-walk' and '--graph' cannot be used together"));
    }
    if (opts.cherry_pick || opts.cherry_mark || opts.only_left.is_some())
        && !range.left.is_empty()
        && (opts.graph.enabled
            || opts.graph.boundary
            || (opts.cherry_pick || opts.cherry_mark)
                && (list.walk.first_parent
                    || list.patterns.as_ref().is_some_and(|spec| spec.needs_attributes())
                    || list.revs.len() != 1))
    {
        return Err(Error::unsupported("log side filter outside one range"));
    }
    // Git skips before log_tree_commit follows renames, but restores the
    // count for a comparison that produces no record (builtin/log.c).
    let mut skip = 0;
    let (mut follow, mut remaining) = if opts.follow {
        // Decoration simplification still compares the original path. Only
        // the displayed diff's path changes as it follows a rename.
        let path = if opts.simplify { list.walk.paths.last().cloned() } else { list.walk.paths.pop() };
        if opts.filter.is_some() {
            skip = std::mem::take(&mut list.walk.skip);
        }
        (path, list.walk.max_count.take().unwrap_or(usize::MAX))
    } else {
        (None, usize::MAX)
    };
    let skipped_path = follow.as_ref().filter(|_| opts.follow_merges && list.walk.skip != 0).cloned();
    // With --follow=merges each side may know the same file under a
    // different name. Retain only paths on the pending walk frontier.
    let mut followed = std::collections::HashMap::new();
    if opts.follow_merges
        && let Some(path) = &follow
    {
        followed.extend(range.tips.iter().map(|&tip| (tip, path.clone())));
    }
    let mut line_until = None;
    let mut line_parents = HashMap::new();
    // The shown commits in walk order, for the graph's lookahead.
    let mut line_order = Vec::new();
    let mut line_seen = 0;
    let mut line_selection = lines::Selection { patch: false, show: true };
    let mut lines = if opts.line_specs.is_empty() {
        None
    } else {
        let [tip] = range.tips.as_slice() else { return Err(Error::invalid("-L requires one starting commit")) };
        line_until = list.walk.until.take();
        if list.walk.order == fori_history::Order::Default {
            list.walk.order = fori_history::Order::Topo;
        }
        let diff = opts.diff.take().ok_or_else(|| Error::invalid("missing line diff"))?;
        let (tree, overrides) = if let Some(history) = &mut history {
            let pos = history.position(*tip)?;
            (history.get(pos)?.tree, history.overrides())
        } else {
            let map = replacements.as_ref().ok_or_else(|| Error::invalid("missing line history"))?;
            (revision::tree(&store, map.resolve(*tip)?, &mut Vec::new())?, map)
        };
        let mut trace = lines::Trace::start(ctx, &store, overrides, (*tip, tree), opts.line_specs, minimum, diff)?;
        if (opts.fmt.show_parents || opts.graph.enabled)
            && let Some(history) = &mut history
        {
            let mut full = list.walk.clone();
            full.max_count = None;
            full.skip = 0;
            full.reverse = false;
            let walk = history.excluding(&range.tips, &range.negative, full)?;
            (line_order, line_parents) = trace.parents(&store, walk, list.walk.first_parent)?;
        }
        Some(trace)
    };
    let mut reverse_selected = false;
    if follow.is_none()
        && (opts.filter.is_some()
            || opts.pickaxe && !list.walk.reverse
            || opts.require_change
            || lines.is_some()
            || opts.only_left.is_some()
            || opts.cherry_pick)
    {
        skip = std::mem::take(&mut list.walk.skip);
        remaining = list.walk.max_count.take().unwrap_or(usize::MAX);
        // Line history is traced from the tip, so --reverse turns the output.
        if skip != 0 || remaining != usize::MAX || lines.is_some() {
            reverse_selected = std::mem::take(&mut list.walk.reverse);
        }
    }
    if opts.graph.boundary && list.walk.reverse {
        reverse_selected = true;
        list.walk.reverse = false;
    }
    if opts.exit_code && reverse_selected {
        return Err(Error::unsupported("exit status with deferred history selection"));
    }
    let boundary_order = list.walk.order;
    let mut graph = opts.graph.enabled.then(|| {
        graph::Graph::<H>::new(&opts.graph, opts.fmt.colour.enabled(), ctx.repo.config.get("log.graphcolors"))
    });
    let mut visible = None;
    let mut ahead = Page::default();
    let mut left = std::collections::HashSet::new();
    let first_parent = list.walk.first_parent;
    let limits = list.walk.parents;
    // Generation-based topo walks count only first-parent edges, even with uncovered tips.
    let order_all = graph.is_some()
        && history.as_ref().is_none_or(|h| h.graph().is_none())
        && first_parent
        && range.tips.len() > 1
        && list.walk.max_count.is_none()
        && list.walk.skip == 0
        && !opts.graph.boundary;
    let rewrite = list.walk.simplify_merges || list.walk.rewrite_parents || list.walk.show_pulls;
    let mut rewritten = Vec::new();
    let mut projection = reflog::paths::Projection::default();
    let path_limited = list.has_paths() || follow.is_some() || lines.is_some();
    // A simplified history compares each commit with the parent it was given.
    let project_diff = !opts.full_diff
        && (list.has_paths() && (opts.fmt.show_parents || opts.child_headers) || opts.simplify || list.walk.show_pulls);
    let full_history = list.walk.full_history;
    // A dense, unfiltered positive path walk has already pruned each drawn edge.
    let projected_paths = graph.is_some()
        && !opts.show
        && list.has_paths()
        && range.negative.is_empty()
        && !full_history
        && !list.walk.simplify_merges
        && !list.walk.ancestry_path
        && !list.walk.first_parent
        && !list.walk.sparse
        && !list.walk.show_pulls
        && !list.walk.maximal_only
        && !opts.simplify
        && !opts.graph.boundary
        && opts.graph.oldest.is_none()
        && list.walk.since.is_none()
        && list.walk.since_as_filter.is_none()
        && list.walk.until.is_none()
        && limits == fori_history::Parents::default()
        && opts.filter.is_none()
        && attribute_index.is_none()
        && !crate::submodule::children::partial(&ctx.repo);
    // An ID-only walk can answer from the graph. Keep all body consumers on the normal path.
    let ids_only = history.as_ref().is_some_and(|h| h.graph().is_some())
        && opts.fmt.custom() == Some(b"%H")
        && !opts.show
        && !opts.verify
        && !opts.log_size
        && !opts.follow
        && !opts.pickaxe
        && opts.only_left.is_none()
        && !opts.cherry_pick
        && opts.diff.is_none()
        && opts.filter.is_none()
        && lines.is_none()
        && notes.is_empty()
        && graph.is_none()
        && !opts.graph.boundary
        && opts.graph.linear.is_none()
        && opts.graph.prefix.is_empty();
    let need = if ids_only { Need::Ids } else { Need::Bodies };
    let custom_mark = opts.fmt.custom().is_some_and(|fmt| fmt.windows(2).any(|w| w == b"%m"));
    let cherry_paths = if opts.cherry_pick || opts.cherry_mark { list.walk.paths.clone() } else { Vec::new() };
    let include = |path: &[u8]| {
        if let Some(spec) = &list.patterns {
            spec.matches(path, None)
        } else {
            Ok(cherry_paths.is_empty()
                || cherry_paths
                    .iter()
                    .any(|p| path == p || path.strip_prefix(p.as_slice()).is_some_and(|s| s.starts_with(b"/"))))
        }
    };
    let mut comparison = None;
    let mut walk = if let Some(history) = &mut history {
        if (opts.cherry_pick || opts.cherry_mark) && !range.left.is_empty() {
            let [a, b] = range.tips.as_slice() else { return Err(Error::unsupported("multiple cherry ranges")) };
            comparison = Some((
                crate::patch_id::Upstream::filtered(&store, history, *a, *b, &cherry_paths, Some(&include))?,
                crate::patch_id::Upstream::filtered(&store, history, *b, *a, &cherry_paths, Some(&include))?,
            ));
        }
        if (list.sides || custom_mark || opts.only_left.is_some() || comparison.is_some()) && !range.left.is_empty() {
            for id in history.excluding(
                &range.left,
                &range.negative,
                fori_history::Options { first_parent, ..Default::default() },
            )? {
                left.insert(id?);
            }
        }
        if !opts.show {
            list.filter_log(history, &store, &ctx.repo, attribute_index.as_ref())?;
        }
        if opts.graph.oldest.is_some()
            || order_all
            || graph.is_some()
                && (!range.negative.is_empty() || list.has_paths() && !projected_paths)
                && !opts.graph.boundary
        {
            let mut full = list.walk.clone();
            full.max_count = None;
            full.skip = 0;
            // Membership for a dense path walk does not need a second graph sort or parent rewrite.
            if full.order == fori_history::Order::Topo
                && range.negative.is_empty()
                && !full.full_history
                && !full.simplify_merges
                && !full.ancestry_path
                && !crate::submodule::children::partial(&ctx.repo)
            {
                full.order = fori_history::Order::Default;
                full.rewrite_parents = false;
            }
            let ids = history
                .excluding(&range.tips, &range.negative, full)?
                .collect::<Result<std::collections::HashSet<_>>>()?;
            if let Some(n) = opts.graph.oldest {
                list.walk.skip = ids.len().saturating_sub(n);
            }
            visible = Some(ids);
        }
        // Extra tips can explicitly select non-first parents. They still
        // participate in ordering but have no drawn edge from the merge.
        if order_all {
            list.walk.first_parent = false;
        }
        if range.negative.is_empty()
            && let Some(sorted) = list.no_walk
        {
            Some(history.tip_walk(&range.tips, list.walk, sorted)?)
        } else {
            Some(history.excluding(&range.tips, &range.negative, list.walk)?)
        }
    } else {
        None
    };
    if let Some(walk) = &mut walk {
        if sources.len() == 1
            && let Some(label) = sources.values().next()
        {
            opts.fmt.source.clone_from(label);
        } else if !sources.is_empty() {
            walk.track_sources(range.tips.iter().chain(&range.negative).copied())?;
        }
        if opts.child_headers {
            walk.prepare_children()?;
        }
    }
    let mut children = Vec::new();
    let mut previous = Vec::new();
    let mut linear_parents = None::<Vec<_>>;
    let mut edges = Vec::new();
    let mut boundary_ids = std::collections::HashSet::new();
    let mut parent_body = Vec::new();
    let mut emitted = std::collections::HashSet::new();
    let mut boundary = false;
    let mut decorated = Vec::new();
    let mut limit = 1;
    let mut out = Vec::new();
    let mut patch = Vec::new();
    let mut diff_ids = Vec::new();
    let mut converted = Vec::new();
    let mut grep_converted = Vec::new();
    let custom = opts.fmt.custom().is_some();
    let mut highlighted = Vec::new();
    let mut grep_line = Vec::new();
    // Empty --format= suppresses the entire heading, including the
    // separator before patch/stat output. --pretty=format: still separates.
    let heading = opts.fmt.style != b"tformat:";
    let mut widths = Vec::new();
    let mut abbreviations = store.abbreviation_reader();
    let abbreviate = opts.fmt.abbrev
        || opts.fmt.style == b"reference"
        || opts.fmt.custom().is_some_and(|s| s.windows(2).any(|p| p == b"%h"));
    // Nested patch generation can refuse a later child. Do not emit an
    // earlier page in that case; keep the normal history walk streaming.
    let defer = reverse_selected || output.is_none() && opts.diff.as_ref().is_some_and(LogDiff::child_patches);
    let mut selected = Vec::new();
    let line_rows = lines.is_some() && comparison.is_none() && opts.only_left.is_none() && walk.is_some();
    let follow_rows = follow.is_some()
        && skip == 0
        && opts.graph.linear.is_none()
        && !opts.follow_merges
        && matches!(opts.merge_diff, MergeDiff::Off | MergeDiff::First)
        && graph.is_none()
        && !opts.graph.boundary
        && opts.filter.is_none()
        && !opts.require_change
        && !rewrite
        && comparison.is_none()
        && opts.only_left.is_none()
        && opts.diff.is_some()
        && walk.as_ref().is_some_and(|w| !w.overrides().has_replacements());
    if follow_rows
        && !opts.graph.prefix.is_empty()
        && let Some(diff) = &mut opts.diff
    {
        diff.record_prefix(&opts.graph.prefix);
    }
    let mut walk_edges = Vec::new();
    while remaining != 0 || opts.graph.boundary {
        if let Some(objects) = &mut mixed {
            if remaining == 0 {
                break;
            }
            let Some((index, id)) = objects.next() else { break };
            let arg = headings.get(&index).map_or(&[][..], Vec::as_slice);
            let write = |blob, data: &[u8]| {
                if blob { ctx.out.write_all(data) } else { history_output(&mut output, ctx.out).write_all(data) }
            };
            let Some((commit, bytes)) =
                crate::show::object(write, &trees, id, arg, &opts.fmt, replacements.as_ref(), &mut first)?
            else {
                continue;
            };
            if opts.show_reflog || !emitted.insert(commit) {
                continue;
            }
            if !arg.is_empty() && !opts.fmt.source.is_empty() {
                sources.insert(commit, arg.into());
            }
            page = Page::single(commit, bytes);
        } else if !ahead.ids().is_empty() {
            page = std::mem::take(&mut ahead);
        } else if let Some(walk) = &mut walk
            && (boundary
                || remaining == 0
                || !if line_rows || follow_rows {
                    // Ranges and rename targets evolve in walk order. Keep just
                    // the patch that belongs to the body selected for this page.
                    walk.read_page_selected(need, 1, &mut page, |walk, id| {
                        patch.clear();
                        if line_rows && let Some(lines) = &mut lines {
                            let Some(selection) =
                                lines.step_walk(&store, walk, id, first_parent, &mut walk_edges, Some(&mut patch))?
                            else {
                                return Ok(false);
                            };
                            line_selection = selection;
                            return Ok(line_selection.show || skip > 0);
                        }
                        let (Some(path), Some(diff)) = (&mut follow, &opts.diff) else { return Ok(true) };
                        let tree = walk.commit_edges(id, &mut walk_edges)?;
                        if walk_edges.len() > 1 && opts.merge_diff != MergeDiff::First {
                            return Ok(false);
                        }
                        let before = walk_edges.first().map(|&p| walk.commit_tree(p)).transpose()?;
                        if !walk.literal_changed(id, path, before, tree)? {
                            return Ok(false);
                        }
                        diff.render_follow_tree(Some(ctx), &trees, minimum, (before, tree), &mut patch, Some(path))
                    })?
                } else {
                    walk.read_page(need, limit, &mut page)?
                })
        {
            if !boundary && opts.graph.boundary {
                let map = walk.overrides();
                let mut raw = Vec::new();
                boundary_ids = boundaries::sort_with(&mut edges, &emitted, boundary_order, |id, out| {
                    store.read(&map.resolve(id)?, &mut raw)?;
                    let row = Commit::parse(&raw)?;
                    out.extend(parents(&row, map.parents(id)).take(if first_parent { 1 } else { usize::MAX }));
                    Ok(if boundary_order == fori_history::Order::AuthorDate { row.author_time() } else { row.time })
                })?;
            }
            boundary = true;
            let Some(id) = edges.pop().filter(|_| opts.graph.boundary) else { break };
            if !emitted.insert(id) {
                continue;
            }
            let mut bytes = Vec::new();
            store.read(&walk.overrides().resolve(id)?, &mut bytes)?;
            page = Page::single(id, bytes);
        }
        let initial = first;
        limit = 32;
        if !defer {
            out.clear();
        }
        if ids_only {
            for id in page.ids() {
                if opts.fmt.separator && !first {
                    out.push(opts.term);
                }
                out.extend_from_slice(id.hex().as_bytes());
                if !opts.fmt.separator {
                    out.push(opts.term);
                }
                first = false;
            }
        } else if abbreviate {
            widths.resize(page.ids().len(), 0);
            abbreviations.widths(page.ids(), minimum, &mut widths)?;
        }
        for (ordinal, (id, raw)) in page.bodies().enumerate() {
            if order_all && visible.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                continue;
            }
            let signed_bytes = raw;
            let original = if path_limited
                && !boundary
                && let Some(walk) = &walk
            {
                walk.display_commit(id, raw)?
            } else {
                Commit::<H>::parse(raw)?
            };
            let projected = if !opts.show
                && (rewrite || boundary)
                && let Some(walk) = &mut walk
            {
                if boundary {
                    walk.boundary_parents(id, &mut rewritten)?
                } else {
                    walk.rewritten_parents(id, &mut rewritten)?
                }
            } else {
                false
            };
            let overrides = walk.as_ref().map(|w| w.overrides()).or(replacements.as_ref());
            let graft = overrides.and_then(|map| map.parents(id)).map(<[_]>::to_vec);
            let original_parents = graft.as_deref();
            let projected_parents = if opts.show
                && (opts.fmt.show_parents || opts.full_diff || parents(&original, original_parents).nth(1).is_some())
                && let Some(spec) = &list.patterns
                && let Some(ancestry) = overrides
            {
                let mut attributes = attribute_index
                    .as_ref()
                    .map(|base| {
                        fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(drop))
                    })
                    .transpose()?;
                let mut matches = |path: &[u8], gitlink| {
                    let resolved = attributes.as_mut().map(|source| source.checkout_attributes(path)).transpose()?;
                    spec.matches_entry(path, gitlink, resolved.as_ref())
                };
                let mut view = reflog::paths::View {
                    store: &store,
                    spec,
                    first_parent,
                    full_history,
                    ancestry,
                    parsed: None,
                    attributes: spec.needs_attributes().then_some(&mut matches),
                };
                if !projection.select(&mut view, &original, original_parents, opts.fmt.show_parents)? {
                    continue;
                }
                opts.fmt.show_parents.then_some(projection.parents.as_slice())
            } else {
                projected.then_some(rewritten.as_slice())
            };
            // revision.c:simplify_commit saves the unsimplified parents only for --full-diff.
            let graft = if project_diff { projected_parents.or(original_parents) } else { original_parents };
            if let Some(g) = &graph
                && opts.fmt.custom().is_some()
            {
                opts.fmt.graph_margin = g.indent(id, parents(&original, graft).count());
            }
            let encoding = original.encoding();
            let bytes = opts.encoding.pretty_input(custom, encoding, raw, &mut converted)?;
            let commit = if std::ptr::eq(raw, bytes) { original } else { Commit::<H>::parse(bytes)? };
            if !sources.is_empty() {
                let tip = match &walk {
                    Some(walk) => walk.source_tip(id)?,
                    None => id,
                };
                if let Some(label) = sources.get(&tip) {
                    opts.fmt.source.clone_from(label);
                }
            }
            let raw = bytes;
            let mut bases = parents(&commit, graft);
            let parent = bases.next();
            let merge = bases.next().is_some();
            let combined = merge && matches!(opts.merge_diff, MergeDiff::Combined { .. });
            let diff_bases = if opts.diff.is_some() || comparison.is_some() {
                diff_parents(&commit, graft, overrides, &mut diff_ids)?
            } else {
                graft
            };
            let diff_parent = diff_bases.map_or(parent, |ids| ids.first().copied());
            let prefix = if graph.is_none() && lines.is_none() { opts.graph.prefix.as_slice() } else { &[] };
            if let Some(diff) = &mut opts.diff {
                if let Some(g) = &graph {
                    diff.stat_indent(
                        g.indent(id, parents(&commit, graft).count()).saturating_add(opts.graph.prefix.len()),
                    );
                } else if !prefix.is_empty() {
                    diff.record_prefix(prefix);
                }
            }
            if opts.only_left.is_some_and(|side| side != left.contains(&id)) {
                continue;
            }
            let same = if let Some((a, b)) = &mut comparison {
                !merge
                    && if left.contains(&id) { b } else { a }.contains(
                        &store,
                        diff_parent.map(|p| trees.parent_tree(p)).transpose()?,
                        commit.tree,
                    )?
            } else {
                false
            };
            if same && opts.cherry_pick {
                continue;
            }
            if !boundary && let Some(lines) = &mut lines {
                if !line_rows {
                    patch.clear();
                    let map = overrides.ok_or_else(|| Error::invalid("missing line history"))?;
                    let Some(selection) = lines.step_commit(&store, id, &commit, map, first_parent, &mut patch)? else {
                        continue;
                    };
                    line_selection = selection;
                }
                if line_until.is_some_and(|max| commit.time > max) {
                    continue;
                }
            }
            if let Some(filter) = &opts.filter {
                let grep_raw =
                    if custom { opts.encoding.convert(encoding, signed_bytes, &mut grep_converted)? } else { raw };
                let message = if std::ptr::eq(raw, grep_raw) {
                    commit.message()
                } else {
                    Commit::<H>::parse(grep_raw)?.message()
                };
                let message = note_buf.render(&store, &mut notes, id, &opts.encoding, true, message)?;
                if !filter.matches(grep_raw, message, &opts.fmt, &mut grep_line)? {
                    continue;
                }
            }
            let display_parents = line_parents.get(&id).map(Vec::as_slice).or(projected_parents).or(original_parents);
            if let Some(bar) = &opts.graph.linear
                && !reverse_selected
            {
                // Git tracks the revision walk, including commits with no displayed diff.
                if linear_parents.as_ref().is_some_and(|previous| !previous.contains(&id)) && skip == 0 {
                    out.push(b'\n');
                    out.extend_from_slice(bar);
                    out.push(b'\n');
                }
                let previous = linear_parents.get_or_insert_with(Vec::new);
                previous.clear();
                previous.extend(parents(&commit, display_parents));
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let base_at = |i: usize, id| diff_bases.and_then(|ids| ids.get(i)).copied().unwrap_or(id);
            if opts.follow_merges
                && let Some(path) = &mut follow
                && let Some(diff) = &opts.diff
            {
                let Some(current) = followed.remove(&id).or_else(|| skipped_path.clone()) else { continue };
                *path = current;
                if merge {
                    for (i, base) in parents(&commit, graft).take(if first_parent { 1 } else { usize::MAX }).enumerate()
                    {
                        // The displayed first-parent comparison below also carries its rename.
                        if i == 0 && opts.merge_diff == MergeDiff::First {
                            continue;
                        }
                        let mut previous = path.clone();
                        patch.clear();
                        diff.render_follow(
                            Some(ctx),
                            &trees,
                            minimum,
                            (Some(base_at(i, base)), commit.tree),
                            &mut patch,
                            Some(&mut previous),
                        )?;
                        followed.entry(base).or_insert(previous);
                    }
                }
            }
            if graph.is_some() || opts.graph.boundary {
                previous.clear();
                if boundary {
                    previous.extend(
                        commit
                            .parents()
                            .take(if first_parent { 1 } else { usize::MAX })
                            .filter(|p| boundary_ids.contains(p)),
                    );
                } else {
                    for p in parents(&commit, display_parents).take(if first_parent { 1 } else { usize::MAX }) {
                        if !opts.graph.boundary && visible.as_ref().is_some_and(|ids| !ids.contains(&p)) {
                            continue;
                        }
                        if graph.is_none()
                            || drawn(
                                &store,
                                overrides,
                                p,
                                limits,
                                (opts.filter.as_ref(), &opts.fmt),
                                &mut parent_body,
                                &mut grep_line,
                            )?
                        {
                            previous.push(p);
                        }
                    }
                }
            }
            if opts.graph.boundary && !boundary && follow.is_some() {
                // Revision boundaries precede diff-based filtering under --follow.
                emitted.insert(id);
                edges.extend(previous.iter().copied());
            }
            let follow_each = merge && opts.merge_diff == MergeDiff::Separate && follow.is_some();
            let mut preselect = opts.pickaxe && follow.is_none()
                || opts.require_change && !merge && projected_parents.is_none()
                || follow_each;
            let mut first_match = None;
            if preselect && let Some(diff) = &opts.diff {
                patch.clear();
                let matched = if !merge || opts.merge_diff == MergeDiff::First {
                    diff.render_follow(Some(ctx), &trees, minimum, (diff_parent, commit.tree), &mut patch, None)?
                } else if opts.merge_diff == MergeDiff::Separate {
                    // Select before applying skip/count, then reuse this parent's comparison below.
                    for (i, from) in parents(&commit, diff_bases).enumerate() {
                        patch.clear();
                        if diff.render_follow(
                            Some(ctx),
                            &trees,
                            minimum,
                            (Some(from), commit.tree),
                            &mut patch,
                            follow.as_mut(),
                        )? {
                            first_match = Some(i);
                            break;
                        }
                    }
                    first_match.is_some()
                } else if combined {
                    // Git combine-diff.c shows the heading before intersecting the parent queues.
                    true
                } else {
                    opts.merge_diff == MergeDiff::Remerge
                        && diff.remerge(ctx, &store, minimum, &commit, overrides, &mut patch)?
                };
                if !matched {
                    if let Some(g) = &mut graph {
                        g.skip(id, &previous)?;
                    }
                    continue;
                }
            }
            if !follow_rows
                && !follow_each
                && !combined
                && let Some(path) = &mut follow
                && let Some(diff) = &mut opts.diff
            {
                patch.clear();
                let changed = if merge && opts.merge_diff == MergeDiff::Remerge {
                    preselect = true;
                    diff.remerge_follow(
                        ctx,
                        &store,
                        minimum,
                        (commit.tree, parents(&commit, graft)),
                        overrides,
                        (path, &mut patch),
                    )?
                } else if merge && opts.merge_diff != MergeDiff::First {
                    false
                } else {
                    let mut compare = |path: &mut Vec<u8>| {
                        diff.render_follow(
                            Some(ctx),
                            &trees,
                            minimum,
                            (diff_parent, commit.tree),
                            &mut patch,
                            Some(path),
                        )
                    };
                    if let Some(walk) = &mut walk { walk.follow_change(id, path, compare)? } else { compare(path)? }
                };
                if opts.follow_merges
                    && let Some(base) = parent
                {
                    followed.entry(base).or_insert_with(|| std::mem::take(path));
                }
                if !changed {
                    if let Some(g) = &mut graph {
                        g.skip(id, &previous)?;
                    }
                    continue;
                }
            }
            if !boundary && !line_selection.show {
                continue;
            }
            if opts.graph.boundary && !boundary && follow.is_none() {
                emitted.insert(id);
                edges.extend(previous.iter().copied());
            }
            if !first && (opts.fmt.multiline() || opts.fmt.separator) {
                if opts.fmt.multiline()
                    && opts.term == b'\n'
                    && let Some(g) = &mut graph
                {
                    g.separator();
                } else {
                    if opts.fmt.multiline() && opts.term == b'\n' {
                        out.extend_from_slice(&opts.graph.prefix);
                    }
                    out.push(opts.term);
                }
            }
            opts.fmt.mark = if graph.is_some() && opts.fmt.custom().is_none() {
                None
            } else if boundary {
                Some(b'-')
            } else if same {
                Some(b'=')
            } else if list.sides || custom_mark {
                Some(if left.contains(&id) { b'<' } else { b'>' })
            } else if opts.cherry_mark {
                Some(b'+')
            } else {
                None
            };
            if opts.child_headers
                && let Some(walk) = &walk
            {
                walk.child_ids(id, &mut children)?;
                opts.fmt.child_suffix.clear();
                for &child in &children {
                    let hex = child.hex();
                    opts.fmt.child_suffix.push(b' ');
                    opts.fmt.child_suffix.extend_from_slice(if opts.fmt.abbrev {
                        revision::abbreviated(&store, child, &hex, minimum)?
                    } else {
                        hex.as_bytes()
                    });
                }
            }
            let start = out.len();
            let note_codec = if custom { &Encoding::UTF8 } else { &opts.encoding };
            let note = note_buf.render(&store, &mut notes, id, note_codec, custom, b"")?;
            if let Some(description) = &mut description {
                description.render(&store, id, opts.fmt.description.get_or_insert_with(Vec::new))?;
            }
            let entry = Entry {
                encoding,
                width: widths.get(ordinal).copied(),
                id,
                commit,
                raw,
                store: &store,
                minimum,
                refs: names.get(&id).map(Vec::as_slice).unwrap_or_default(),
                notes: note,
            };
            let mut emitted_prefix = start;
            let mut render_title = |out: &mut Vec<u8>| -> Result<usize> {
                let start = out.len();
                let mut report = Vec::new();
                // An explicit report precedes any separate verification requested by %G fields.
                if opts.verify && opts.fmt.custom().is_some() {
                    signatures::show(ctx, &opts.fmt.colour, id, signed_bytes, &mut report)?;
                }
                if heading {
                    let body = if let Some(filter) = &opts.filter
                        && opts.fmt.colour.enabled()
                        && opts.fmt.multiline()
                    {
                        highlighted.clear();
                        entry.render_with_parents(&opts.fmt, &mut highlighted, display_parents)?;
                        if let Some(header) = highlighted.strip_suffix(note) {
                            filter.highlight(header, out)?;
                            out.extend_from_slice(note);
                        } else {
                            filter.highlight(&highlighted, out)?;
                        }
                        start
                    } else {
                        let mut fields = signatures::Fields::new(ctx, signed_bytes);
                        entry.render_fields(&opts.fmt, out, display_parents, Some(&mut fields), None)?
                    };
                    finish_notes(&opts.fmt.style, note, out);
                    if custom {
                        opts.encoding.recode_pretty(out, start);
                    }
                    if opts.log_size {
                        let size = format!("log size {}\n", out.len() - body);
                        out.splice(body..body, size.bytes());
                    }
                    if !opts.fmt.multiline() && !opts.fmt.separator {
                        out.push(opts.term);
                    }
                } else if opts.log_size {
                    out.extend_from_slice(b"log size 0\n");
                }
                if opts.verify {
                    let title = out.get(start..).unwrap_or_default();
                    let offset = if opts.fmt.custom().is_some() || opts.fmt.style == b"reference" {
                        0
                    } else if opts.fmt.style == b"oneline" {
                        title.iter().position(|&c| c == b' ').map_or(0, |p| p + 1)
                    } else {
                        title.iter().position(|&c| c == b'\n').map_or(0, |p| p + 1)
                    };
                    if opts.fmt.custom().is_none()
                        && let Err(error) = signatures::show(ctx, &opts.fmt.colour, id, signed_bytes, &mut report)
                    {
                        emitted_prefix = start + offset;
                        return Err(error);
                    }
                    if !report.is_empty() {
                        out.splice(start + offset..start + offset, report);
                    }
                }
                let width = out.len().saturating_sub(start);
                // Even an empty pretty format emits its own prefix before the diff records.
                if !prefix.is_empty() {
                    decorated.clear();
                    if start == out.len() {
                        decorated.extend_from_slice(prefix);
                    } else {
                        crate::diff_tree::options::write_prefixed(&mut decorated, &out[start..], prefix)?;
                    }
                    out.truncate(start);
                    out.extend_from_slice(&decorated);
                }
                Ok(width)
            };
            let width = match render_title(&mut out) {
                Ok(width) => width,
                Err(error) => {
                    // Git has already emitted the separator and any built-in heading.
                    if !defer {
                        history_output(&mut output, ctx.out).write_all(&out[..emitted_prefix]).map_err(output_error)?;
                    }
                    return Err(error);
                }
            };
            if heading && let Some(g) = &mut graph {
                g.end_header(width);
            }
            if lines.is_some() {
                if !opts.no_patch && line_selection.patch {
                    if heading && opts.fmt.style != b"oneline" {
                        out.push(b'\n');
                    }
                    out.extend_from_slice(&patch);
                }
            } else if merge
                && opts.merge_diff == MergeDiff::Separate
                && let Some(diff) = &opts.diff
            {
                let mut title = out.split_off(start);
                let verify_each =
                    opts.verify || opts.fmt.custom().is_some() && entry.commit.signatures().next().is_some();
                // log-tree.c:show_log prints the comparison after all displayed parent IDs.
                let anchor = children.last().copied().unwrap_or_else(|| {
                    if opts.fmt.show_parents {
                        parents(&entry.commit, display_parents).last().unwrap_or(id)
                    } else {
                        id
                    }
                });
                let mut any = false;
                for (i, from) in parents(&entry.commit, graft).enumerate().skip(first_match.unwrap_or(0)) {
                    if first_match != Some(i) {
                        patch.clear();
                        let matched = diff.render_follow(
                            Some(ctx),
                            &trees,
                            minimum,
                            (Some(base_at(i, from)), entry.commit.tree),
                            &mut patch,
                            follow.as_mut(),
                        )?;
                        if !matched {
                            continue;
                        }
                    }
                    if any && (opts.fmt.multiline() || opts.fmt.separator) {
                        if opts.fmt.multiline() && opts.term == b'\n' {
                            out.extend_from_slice(prefix);
                        }
                        out.push(opts.term);
                    }
                    // Each matching parent gets a separate show_log call and verifier transcript.
                    if any && verify_each {
                        title.clear();
                        render_title(&mut title)?;
                    }
                    if heading
                        && opts.fmt.custom().is_none()
                        && !matches!(opts.fmt.style.as_slice(), b"reference" | b"email" | b"mboxrd")
                    {
                        let hex = anchor.hex();
                        let name = if opts.fmt.abbrev {
                            revision::abbreviated(&store, anchor, &hex, minimum)?
                        } else {
                            hex.as_bytes()
                        };
                        let pos = title.windows(name.len()).position(|w| w == name).map(|p| p + name.len());
                        if let Some(pos) = pos {
                            let (before, after) = title.split_at(pos);
                            out.extend_from_slice(before);
                            out.extend_from_slice(b" (from ");
                            let hex = from.hex();
                            out.extend_from_slice(if opts.fmt.abbrev {
                                revision::abbreviated(&store, from, &hex, minimum)?
                            } else {
                                hex.as_bytes()
                            });
                            out.push(b')');
                            out.extend_from_slice(after);
                        } else {
                            out.extend_from_slice(&title);
                        }
                    } else {
                        out.extend_from_slice(&title);
                    }
                    if !any
                        && heading
                        && let Some(g) = &mut graph
                    {
                        g.end_header(out.len().saturating_sub(start));
                    }
                    any = true;
                    if heading
                        && (!patch.is_empty() || !follow_each && !opts.no_patch && diff.has_output())
                        && opts.fmt.style != b"oneline"
                    {
                        out.extend_from_slice(prefix);
                        out.extend_from_slice(patch_separator(diff, &opts.fmt.style, note));
                    }
                    out.extend_from_slice(&patch);
                }
                if !any {
                    out.extend_from_slice(&title);
                }
            } else if let Some(diff) = &opts.diff
                && (!opts.no_patch || opts.exit_code)
                && (merge || !opts.merge_only)
                && (parent.is_some() || opts.root)
                && (!merge || opts.merge_diff != MergeDiff::Off)
            {
                // A selected comparison can have an empty body, for example under --summary.
                let mut changed = preselect || follow.is_some() && diff.has_output();
                if combined {
                    patch.clear();
                    if let Some(ids) = diff_bases {
                        diff.merge_parents(
                            ctx,
                            &store,
                            minimum,
                            (entry.commit.tree, ids),
                            follow.as_deref(),
                            &mut patch,
                        )?;
                    } else {
                        diff.merge(ctx, &store, minimum, &entry.commit, follow.as_deref(), &mut patch)?;
                    }
                } else if merge && opts.merge_diff == MergeDiff::Remerge && !preselect {
                    patch.clear();
                    diff.remerge(
                        ctx,
                        &store,
                        minimum,
                        &entry.commit,
                        walk.as_ref().map(|w| w.overrides()).or(replacements.as_ref()),
                        &mut patch,
                    )?;
                } else if follow.is_none() && !preselect {
                    patch.clear();
                    changed = diff.render_follow(
                        Some(ctx),
                        &trees,
                        minimum,
                        (diff_parent, entry.commit.tree),
                        &mut patch,
                        None,
                    )?;
                }
                // A content-only change still opens a diff section under --summary.
                if !opts.no_patch && (changed || !patch.is_empty() || combined) {
                    if heading && (opts.fmt.style != b"oneline" || combined) {
                        out.extend_from_slice(prefix);
                        if combined {
                            out.push(opts.term);
                        } else {
                            out.extend_from_slice(patch_separator(diff, &opts.fmt.style, note));
                        }
                    }
                    out.extend_from_slice(&patch);
                }
            }
            if graph.is_some() || lines.is_some() && !opts.graph.prefix.is_empty() {
                decorated.clear();
                let body = out.get(start..).unwrap_or_default();
                if let Some(g) = &mut graph {
                    let lookahead = previous.is_empty() && !boundary && !opts.graph.no_indent && remaining > 1;
                    if lookahead && lines.is_some() {
                        // Hidden commits are between the shown ones, so a page would not do.
                        line_seen += line_order.iter().skip(line_seen).take_while(|&&c| c != id).count();
                        let mut later = line_order.iter().skip(line_seen + 1);
                        if let Some(&next) = later.next() {
                            g.peek(next, false);
                            if later.next().is_some() {
                                let root = line_parents.get(&next).is_some_and(Vec::is_empty);
                                g.peek(next, root && remaining > 2);
                            }
                        }
                    } else if lookahead {
                        // Only roots need the two-commit lookahead. The usual
                        // streaming path still flushes after its first commit.
                        if (ordinal + 2 >= page.ids().len() || opts.filter.is_some())
                            && ahead.ids().is_empty()
                            && let Some(walk) = &mut walk
                        {
                            walk.read_page(Need::Bodies, if opts.filter.is_some() { 32 } else { 2 }, &mut ahead)?;
                        }
                        let mut next = None;
                        for (candidate, data) in page.bodies().skip(ordinal + 1).chain(ahead.bodies()) {
                            if order_all && visible.as_ref().is_some_and(|ids| !ids.contains(&candidate)) {
                                continue;
                            }
                            let future = Commit::<H>::parse(data)?;
                            if let Some(filter) = &opts.filter
                                && !filter.matches(data, future.message(), &opts.fmt, &mut grep_line)?
                            {
                                continue;
                            }
                            if let Some((id, root)) = next {
                                g.peek(id, root && remaining > 2);
                                break;
                            }
                            let mut root = true;
                            let mut future_parents = Vec::new();
                            let projected = if projected_paths && let Some(walk) = &mut walk {
                                walk.rewritten_parents(candidate, &mut future_parents)?
                            } else {
                                false
                            };
                            let overrides = walk.as_ref().map(|w| w.overrides());
                            let grafted = projected
                                .then_some(future_parents.as_slice())
                                .or_else(|| overrides.and_then(|o| o.parents(candidate)));
                            let parents = grafted.into_iter().flatten().copied();
                            let parents = parents.chain(future.parents().filter(|_| grafted.is_none()));
                            for p in parents.take(if first_parent { 1 } else { usize::MAX }) {
                                root = root
                                    && (visible.as_ref().is_some_and(|ids| !ids.contains(&p))
                                        || !drawn(
                                            &store,
                                            overrides,
                                            p,
                                            limits,
                                            (opts.filter.as_ref(), &opts.fmt),
                                            &mut parent_body,
                                            &mut grep_line,
                                        )?);
                            }
                            next = Some((candidate, root));
                            g.peek(candidate, false);
                        }
                    }
                    g.draw(
                        id,
                        &previous,
                        if boundary {
                            b'o'
                        } else if list.sides {
                            if left.contains(&id) { b'<' } else { b'>' }
                        } else {
                            b'*'
                        },
                        &opts.graph.prefix,
                        Some(body),
                        &mut decorated,
                    )?;
                } else {
                    for line in body.split_inclusive(|&c| c == b'\n') {
                        decorated.extend_from_slice(&opts.graph.prefix);
                        decorated.extend_from_slice(line);
                    }
                }
                out.truncate(start);
                out.extend_from_slice(&decorated);
            }
            if reverse_selected {
                selected.push(out.split_off(start));
            }
            first = false;
            remaining = remaining.saturating_sub(1);
            if multiple
                && opts.exit_code
                && opts.diff.as_ref().is_some_and(|d| d.result_code(true) != ExitStatus::Success)
            {
                remaining = 0;
            }
            if remaining == 0 {
                break;
            }
        }
        if !defer {
            let writer = history_output(&mut output, ctx.out);
            writer.write_all(&out).map_err(output_error)?;
            if initial {
                writer.flush().map_err(output_error)?;
            }
        }
        if single {
            break;
        }
    }
    if reverse_selected {
        out.clear();
        for (i, row) in selected.into_iter().rev().enumerate() {
            if i != 0 && (opts.fmt.multiline() || opts.fmt.separator) {
                if opts.fmt.multiline() && opts.term == b'\n' {
                    out.extend_from_slice(&opts.graph.prefix);
                }
                out.push(opts.term);
            }
            out.extend_from_slice(&row);
        }
    }
    if defer {
        history_output(&mut output, ctx.out).write_all(&out).map_err(output_error)?;
    }
    if let Some(diff) = &opts.diff {
        diff.report_rename_limit();
    }
    // A remerge must not leave even optional notes or textconv cache objects behind.
    if opts.merge_diff != MergeDiff::Remerge {
        for source in notes {
            source.publish(&store)?;
        }
        if let Some(diff) = &opts.diff {
            diff.publish_cache(ctx);
        }
    }
    #[cfg(test)]
    tests::READS.set(history.as_ref().map_or(0, fori_history::History::object_reads));
    Ok(opts.diff.as_ref().map_or(ExitStatus::Success, |diff| diff.result_code(opts.exit_code)))
}

#[cfg(test)]
mod tests;
