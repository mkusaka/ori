//! Render the whole record in one pretty-format pass. Reflog values are data, not format strings.
pub(super) mod paths;
mod tags;

use super::MergeDiff;
use crate::{
    Context, ExitStatus,
    for_each_ref::object::date_value,
    pretty,
    ranges::{self, groups},
    revision,
    revision::reflog::Selector,
};
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{RefName, RefStore};
use std::{collections::HashSet, ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(PartialEq)]
enum Walk {
    RevList,
    Reflog,
    Log,
    Stash { tag_tip: bool },
}

pub(crate) fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    rev_list: bool,
) -> Result<ExitStatus> {
    display(ctx, refs, args, if rev_list { Walk::RevList } else { Walk::Reflog })
}

pub(super) fn show_log<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    display(ctx, refs, args, Walk::Log)
}

pub(crate) fn show_stash<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    tag_tip: bool,
) -> Result<ExitStatus> {
    display(ctx, refs, args, Walk::Stash { tag_tip })
}

fn invalid_revision(input: &[u8], explicit: bool) -> Error {
    if explicit {
        Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(input)))
    } else {
        revision::unknown_argument(input)
    }
}

enum Set<'a> {
    Range(&'a [u8], &'a [u8]),
    Symmetric,
    Parents { name: &'a [u8], index: Option<usize> },
}

fn revision_set<'a>(input: &'a [u8]) -> Result<Option<Set<'a>>> {
    if ranges::object_path(input) || revision::message_search(input) {
        return Ok(None);
    }
    if let Some((left, right, symmetric)) = ranges::dots(input) {
        let head = |name: &'a [u8]| if name.is_empty() { b"HEAD".as_slice() } else { name };
        return Ok(Some(if symmetric { Set::Symmetric } else { Set::Range(head(left), head(right)) }));
    }
    if let Some(name) = input.strip_suffix(b"^@").or_else(|| input.strip_suffix(b"^!")) {
        return Ok(Some(Set::Parents { name, index: None }));
    }
    Ok(ranges::parent_range(input)?.map(|(name, index)| Set::Parents { name, index: Some(index) }))
}

fn display<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    walk: Walk,
) -> Result<ExitStatus> {
    if matches!(walk, Walk::Log | Walk::Reflog) {
        crate::refs::default_config(ctx)?;
    }
    let rev_list = walk == Walk::RevList;
    let stash_list = matches!(walk, Walk::Stash { .. });
    let (operands, separator) = args.split_at(args.iter().position(|s| s == "--").unwrap_or(args.len()));
    let explicit = !separator.is_empty();
    let mut path_args = separator.get(1..).unwrap_or_default();
    enum Target<'a> {
        Named(&'a [u8]),
        Endpoint(&'a [u8]),
        NoWalk(bool),
        Group(groups::Group, groups::Exclusions, bool),
    }
    let mut targets = Vec::new();
    let mut walking_logs = !matches!(walk, Walk::Log | Walk::RevList);
    let mut exclusions = groups::Exclusions::default();
    let mut linked = true;
    let mut inverted = false;
    let mut graph = false;
    let mut abbrev = None;
    let mut diff_abbrev = None;
    let mut grep = super::search::Query::default();
    let mut limits = fori_history::Options::default();
    let mut parents = false;
    let mut count = false;
    let mut boundary = false;
    let mut timestamp = false;
    let mut sides = false;
    let mut left = HashSet::new();
    let mut left_count = 0;
    let mut nul = false;
    let mut quiet = false;
    let mut shown = 0;
    let mut style = pretty::Format::default();
    let mut mailmap = None;
    let mut notes = super::notes::Options::default();
    let mut encoding = ctx
        .repo
        .config
        .get("i18n.logoutputencoding")
        .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
        .unwrap_or(b"UTF-8");
    let mut verify = !rev_list && ctx.repo.config.boolean("log.showsignature", false)?;
    let mut diff_args = Vec::new();
    let mut diff_tuning = Vec::new();
    let mut full_diff = false;
    let mut full_history = false;
    let mut root_diff = None;
    let mut decoration = super::DecorationRefs { all: rev_list, ..Default::default() };
    let mut merge_diff = None;
    let mut implicit_patch = false;
    let mut first_parent = stash_list;
    let mut full_index = false;
    let mut abbreviate = !rev_list && (walk != Walk::Log || ctx.repo.config.boolean("log.abbrevcommit", false)?);
    let mut explicit_abbrev = false;
    let mut rev_style = None;
    let mut header = true;
    let mut colour = None;
    let mut date = b"".as_slice();
    let mut end = b"\n".as_slice();
    let mut end_options = false;
    let mut args = operands.iter().map(|s| s.as_bytes());
    while let Some(value) = args.next() {
        match value {
            b"--end-of-options" if !end_options => end_options = true,
            _ if end_options && value.starts_with(b"-") => {
                if explicit {
                    return Err(invalid_revision(value, true));
                }
                crate::rev_parse::verify_paths(ctx, std::iter::once(value))?;
            }
            b"-z" if rev_list => nul = true,
            b"-z" => end = b"\0",
            b"--no-color" | b"--color=never" => colour = Some(false),
            b"--color" | b"--color=always" => colour = Some(true),
            b"--color=auto" => colour = None,
            b"--mailmap" | b"--use-mailmap" if !rev_list => mailmap = Some(true),
            b"--no-mailmap" | b"--no-use-mailmap" if !rev_list => mailmap = Some(false),
            _ if !rev_list && notes.parse(value) => (),
            b"--encoding" if !rev_list => {
                encoding = args.next().ok_or_else(|| Error::invalid("Option '--encoding' requires a value"))?;
            }
            _ if !rev_list && let Some(label) = value.strip_prefix(b"--encoding=") => encoding = label,
            b"-g" | b"--walk-reflogs" if rev_list || walk == Walk::Log => walking_logs = true,
            b"--parents" => parents = true,
            b"--boundary" if !stash_list => boundary = true,
            b"--left-right" if !stash_list => sides = true,
            b"--timestamp" if rev_list => timestamp = true,
            b"--pretty" if rev_list => rev_style = Some(b"medium".as_slice()),
            b"--show-signature" | b"--no-show-signature" => verify = !rev_list && value == b"--show-signature",
            b"--count" if rev_list => count = true,
            b"--quiet" | b"--no-quiet" => quiet = rev_list && value == b"--quiet",
            b"-q" if !rev_list => (),
            _ if crate::rev_list::walk_limit(&mut limits, value, &mut args)? => {
                // A count resumes the pending walk, unlike a skip or date limit.
                if !stash_list
                    && (value.starts_with(b"--max-count")
                        || value.starts_with(b"-n")
                        || matches!(value, [b'-', b'0'..=b'9', ..]))
                {
                    targets.push((Target::NoWalk(false), false, walking_logs));
                }
            }
            b"--commit-header" | b"--no-commit-header" if rev_list => header = value == b"--commit-header",
            b"--oneline" if rev_list => {
                abbreviate = true;
                rev_style = Some(b"oneline".as_slice());
            }
            _ if rev_list
                && let Some(style) = value.strip_prefix(b"--pretty=").or_else(|| value.strip_prefix(b"--format=")) =>
            {
                rev_style = Some(style);
            }
            b"-p" | b"--patch" => diff_args.push(OsString::from("-p")),
            b"-s" | b"--no-patch" if rev_list => diff_args.clear(),
            b"-s" | b"--no-patch" => diff_args.push("-s".into()),
            b"--first-parent" => first_parent = true,
            b"--exclude-first-parent-only" if !stash_list => limits.exclude_first_parent = true,
            b"--no-walk" | b"--no-walk=sorted" | b"--no-walk=unsorted" | b"--do-walk" if !stash_list => {
                targets.push((Target::NoWalk(value != b"--do-walk"), false, walking_logs));
            }
            _ if !stash_list && value.starts_with(b"--no-walk=") => {
                eprintln!("error: invalid argument to --no-walk");
                if rev_list {
                    return crate::rev_list::usage_error();
                }
                return Err(Error::invalid(format!("unrecognized argument: {}", String::from_utf8_lossy(value))));
            }
            b"--reverse" if stash_list => {
                return Err(Error::invalid("options '--reverse' and '--walk-reflogs' cannot be used together"));
            }
            b"-c"
            | b"--cc"
            | b"--diff-merges=c"
            | b"--diff-merges=combined"
            | b"--diff-merges=cc"
            | b"--diff-merges=dense-combined"
                if !rev_list =>
            {
                implicit_patch = matches!(value, b"-c" | b"--cc");
                let dense = matches!(value, b"--cc" | b"--diff-merges=cc" | b"--diff-merges=dense-combined");
                merge_diff = Some(MergeDiff::Combined { dense, all_paths: false });
            }
            b"--dd" | b"--diff-merges=1" | b"--diff-merges=first-parent" if !rev_list => {
                implicit_patch = value == b"--dd";
                merge_diff = Some(MergeDiff::First);
            }
            b"--no-diff-merges" | b"--diff-merges=off" | b"--diff-merges=none" if !rev_list => {
                merge_diff = Some(MergeDiff::Off);
            }
            b"-m" if !rev_list => merge_diff = Some(MergeDiff::Separate),
            b"--remerge-diff" | b"--diff-merges=remerge" | b"--diff-merges=r" if !rev_list => {
                implicit_patch = value == b"--remerge-diff";
                merge_diff = Some(MergeDiff::Remerge);
            }
            b"--full-index" if !rev_list => full_index = true,
            b"--full-diff" if !rev_list => full_diff = true,
            b"--full-history" if !stash_list => full_history = true,
            b"--sparse" | b"--dense" if !stash_list && path_args.is_empty() => (),
            b"--root" | b"--no-root" if !rev_list => root_diff = Some(value == b"--root"),
            b"--source" | b"--no-source" if !rev_list => (),
            b"--relative-date" => date = b"relative",
            b"--expand-tabs" if !rev_list => style.tabs = Some(8),
            b"--no-expand-tabs" if !rev_list => style.tabs = Some(0),
            _ if !rev_list && let Some(width) = value.strip_prefix(b"--expand-tabs=") => {
                style.tabs = Some(revision::number(width)?);
            }
            b"--decorate" | b"--decorate=short" | b"--decorate=full" | b"--decorate=auto" | b"--no-decorate"
                if !rev_list =>
            {
                style.decorate = match value {
                    b"--no-decorate" => false,
                    b"--decorate=auto" => ctx.colour("diff")?.interactive(),
                    _ => true,
                };
                style.full = value == b"--decorate=full";
            }
            _ if !rev_list && let Some(pattern) = value.strip_prefix(b"--decorate-refs=") => {
                decoration.include.push(super::ref_pattern(pattern));
            }
            _ if !rev_list && let Some(pattern) = value.strip_prefix(b"--decorate-refs-exclude=") => {
                decoration.exclude.push(super::ref_pattern(pattern));
            }
            b"--topo-order" | b"--date-order" | b"--author-date-order" if !stash_list => (),
            b"-u" | b"--patch-with-stat" | b"--patch-with-raw" | b"--compact-summary" | b"--stat" | b"--shortstat"
            | b"--numstat" | b"--summary" | b"--name-only" | b"--name-status" | b"--raw" | b"--dirstat"
                if !rev_list =>
            {
                diff_args.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            _ if !rev_list && (value.starts_with(b"--stat=") || value.starts_with(b"--dirstat=")) => {
                diff_args.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            _ if !rev_list
                && matches!(
                    value.split(|&c| c == b'=').next(),
                    Some(b"--stat-count" | b"--stat-width" | b"--stat-name-width" | b"--stat-graph-width")
                ) =>
            {
                let mut flag = std::ffi::OsStr::from_bytes(value).to_owned();
                if !value.contains(&b'=') {
                    let size = args.next().ok_or_else(|| Error::invalid("missing diffstat size"))?;
                    flag.push("=");
                    flag.push(std::ffi::OsStr::from_bytes(size));
                }
                diff_args.push(flag);
            }
            _ if grep.option(value) => (),
            _ if let Some(pattern) = value.strip_prefix(b"--grep-reflog=") => {
                grep.terms.push((super::search::Field::Reflog, pattern));
            }
            b"--grep-reflog" => {
                let pattern = args.next().ok_or_else(|| Error::invalid("missing reflog pattern"))?;
                grep.terms.push((super::search::Field::Reflog, pattern));
            }
            b"--oneline" => {
                explicit_abbrev = true;
                abbreviate = true;
                style.select(&ctx.repo.config, b"oneline")?;
            }
            b"--pretty" if !rev_list => style.select(&ctx.repo.config, b"medium")?,
            b"--no-abbrev" | b"--abbrev" if !rev_list => {
                abbrev = (value == b"--no-abbrev").then_some(usize::MAX);
                diff_abbrev = Some(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            b"--no-abbrev" | b"--no-abbrev-commit" => abbreviate = false,
            b"--graph" | b"--no-graph" => graph = value == b"--graph",
            b"--single-worktree" => linked = false,
            b"--glob" => {
                let glob = args.next().ok_or_else(|| Error::invalid("Option '--glob' requires a value"))?;
                targets.push((
                    Target::Group(groups::Group::glob(glob), std::mem::take(&mut exclusions), linked),
                    inverted,
                    walking_logs,
                ));
            }
            b"--not" => inverted = !inverted,
            _ if value.starts_with(b"--exclude=") || value.starts_with(b"--exclude-hidden=") => {
                exclusions.push(ctx, value)?
            }
            _ if let Some(group) = groups::Group::parse(value) => {
                if exclusions.incompatible(value) {
                    if rev_list {
                        return crate::rev_list::usage_error();
                    }
                    return Err(Error::invalid(format!("unrecognized argument: {}", String::from_utf8_lossy(value))));
                }
                targets.push((Target::Group(group, std::mem::take(&mut exclusions), linked), inverted, walking_logs));
            }
            b"--abbrev-commit" => {
                explicit_abbrev = true;
                abbreviate = true;
            }
            _ if let Some(n) = value.strip_prefix(b"--abbrev=") => {
                let width = if rev_list { revision::number(n)? } else { revision::abbreviation_value(n) as usize };
                let width = width.clamp(4, H::LEN * 2);
                abbrev = Some(width);
                diff_abbrev = Some(format!("--abbrev={width}").into());
            }
            _ if let Some(spec) = value.strip_prefix(b"--format=").or_else(|| value.strip_prefix(b"--pretty=")) => {
                style.select(&ctx.repo.config, spec)?;
            }
            _ if value.starts_with(b"--date=") => date = value.strip_prefix(b"--date=").unwrap_or_default(),
            b"-I" | b"--ignore-matching-lines" if !rev_list => {
                let pattern = args.next().ok_or_else(|| Error::invalid("missing regex for -I"))?;
                diff_tuning.push(
                    std::ffi::OsStr::from_bytes(&[b"--ignore-matching-lines=".as_slice(), pattern].concat()).to_owned(),
                );
            }
            _ if !rev_list && (value.starts_with(b"-I") || value.starts_with(b"--ignore-matching-lines=")) => {
                diff_tuning.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            _ if let Some(option) = super::rename_option(value, || args.next()) => match option {
                Ok(flag) => diff_tuning.push(flag),
                Err(err) => return crate::diff_tree::option_error(err),
            },
            _ if !rev_list
                && (matches!(
                    value,
                    b"-R"
                        | b"-w"
                        | b"-b"
                        | b"-t"
                        | b"--ignore-space-at-eol"
                        | b"--patience"
                        | b"--histogram"
                        | b"--indent-heuristic"
                        | b"--no-indent-heuristic"
                        | b"--word-diff"
                        | b"--color-words"
                ) || matches!(
                    value.strip_prefix(b"--diff-algorithm="),
                    Some(b"default" | b"myers" | b"minimal" | b"patience" | b"histogram")
                ) || [
                    b"--ws-error-highlight=".as_slice(),
                    b"--anchored=",
                    b"--word-diff=",
                    b"--word-diff-regex=",
                    b"--color-words=",
                    b"--color-moved=",
                    b"--color-moved-ws=",
                    b"--diff-filter=",
                    b"--output-indicator-new=",
                    b"--output-indicator-old=",
                    b"--output-indicator-context=",
                ]
                .iter()
                .any(|prefix| value.starts_with(prefix))
                    || value
                        .strip_prefix(b"-U")
                        .is_some_and(|width| !width.is_empty() && width.iter().all(u8::is_ascii_digit))) =>
            {
                if value == b"--word-diff=color" || value.starts_with(b"--color-words") {
                    colour = Some(true);
                }
                diff_tuning.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            _ if value.starts_with(b"-") => {
                return Err(Error::invalid(format!("unrecognized argument: {}", String::from_utf8_lossy(value))));
            }
            _ if !explicit && !stash_list && crate::rev_parse::implicit_path(ctx, value)? => {
                crate::rev_parse::verify_paths(ctx, args.clone())?;
                path_args = &operands[operands.len() - args.len() - 1..];
                break;
            }
            _ if let Some(name) = value.strip_prefix(b"^") => {
                targets.push((Target::Named(name), !inverted, walking_logs))
            }
            _ => targets.push((Target::Named(value), inverted, walking_logs)),
        }
    }
    let paths = if path_args.is_empty() {
        None
    } else {
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, path_args)?;
        if spec.needs_attributes()
            || stash_list
                && (ctx.repo.layout.common_dir.join("shallow").exists()
                    || ctx.repo.layout.common_dir.join("info/grafts").exists())
        {
            return Err(Error::unsupported("reflog pathspec with attributes or rewritten ancestry"));
        }
        Some(spec)
    };
    if graph {
        return Err(Error::invalid("cannot combine --walk-reflogs with history-limiting options"));
    }
    if targets.iter().all(|(target, _, _)| matches!(target, Target::NoWalk(_))) {
        if rev_list {
            return crate::rev_list::usage_error();
        }
        targets.push((Target::Endpoint(b"HEAD"), false, true));
    }
    if nul && (timestamp || sides || rev_style.is_some()) {
        return Err(Error::invalid("-z option used with unsupported option"));
    }
    // Only an implicit format enables notes by default, including for message grep.
    let notes = if rev_list { super::notes::Selection::default() } else { notes.finish(&mut style) };
    if walk == Walk::Log && style.style.is_empty() {
        style.select(&ctx.repo.config, b"medium")?;
    }
    let (multiline, template) = match style.style.as_slice() {
        b"" | b"oneline" => (None, None),
        format @ (b"email" | b"mboxrd") => (Some(format), Some(b"".as_slice())),
        format @ (b"medium" | b"short" | b"full" | b"fuller" | b"raw") => {
            (Some(format), Some(b"Reflog: %gD (%gn <%ge>)%nReflog message: %gs%n".as_slice()))
        }
        b"reference" => (None, Some(b"".as_slice())),
        _ => (None, Some(style.custom().ok_or_else(|| Error::unsupported("reflog display format"))?)),
    };
    let oneline = template.is_none();
    let template = template.unwrap_or(b" %gD: %gs");
    let reference = style.style == b"reference";
    let has_heading = multiline.is_some() || reference || !template.is_empty();
    if !date.is_empty() {
        date_value(b"1700000000 +0000", date, &mut Vec::new())?;
    }
    // Unlike -c, --cc and --dd, long merge formats alone do not request non-merge patches.
    let merges_only = !implicit_patch && diff_args.is_empty();
    if matches!(merge_diff, Some(MergeDiff::First | MergeDiff::Combined { .. } | MergeDiff::Remerge))
        && diff_args.is_empty()
    {
        diff_args.push("-p".into());
    }
    if merge_diff == Some(MergeDiff::Separate) && (!diff_args.is_empty() || full_diff) {
        return Err(Error::unsupported("separate parent reflog diffs"));
    }
    // Only log (including stash list) defaults merge output to the first parent.
    let merge_diff =
        merge_diff.unwrap_or(if first_parent && walk != Walk::Reflog { MergeDiff::First } else { MergeDiff::Off });
    let suppressed = diff_args.last().is_some_and(|arg| arg == "-s");
    let diff = if !diff_args.is_empty() {
        if rev_list && multiline.is_none() {
            return Err(Error::unsupported("custom reflog patch format"));
        }
        if end == b"\0" {
            diff_args.push("-z".into());
        }
        if full_index {
            diff_args.push("--full-index".into());
        }
        // Tuning rename detection alone does not request a diff or undo -s.
        diff_args.extend(diff_tuning);
        diff_args.extend(diff_abbrev);
        if let Some(colour) = colour {
            diff_args.push(if colour { "--color=always".into() } else { "--no-color".into() });
        }
        if !full_diff && !path_args.is_empty() {
            diff_args.push("--".into());
            diff_args.extend_from_slice(path_args);
        }
        let diff = super::LogDiff::parse(ctx, &diff_args)?
            .with_blob_replacements(ctx)?
            .non_dense(matches!(merge_diff, MergeDiff::Combined { dense: false, .. }))
            .collect_rename_limit();
        (!suppressed).then_some(diff)
    } else {
        None
    };
    let root = diff.is_some() && root_diff.map_or_else(|| ctx.repo.config.boolean("log.showroot", true), Ok)?;
    let filter = grep.compile(ctx, false)?;
    let mut identity = Vec::new();
    let commit_date = if !rev_list && !reference && date.is_empty() {
        ctx.repo.config.get("log.date").unwrap_or_default()
    } else {
        date
    };
    let mut standard =
        pretty::Format { abbrev: abbreviate, show_parents: parents, date: commit_date.to_vec(), ..Default::default() };
    if let Some(style) = rev_style {
        standard.select(&ctx.repo.config, style)?;
        standard.body_only = true;
        header |= standard.custom().is_none() && standard.style != b"reference";
        if matches!(standard.style.as_slice(), b"email" | b"mboxrd") {
            return Err(Error::unsupported("rev-list reflog format"));
        }
    } else {
        standard.style.clone_from(&style.style);
        if standard.style == b"raw" && !explicit_abbrev {
            standard.abbrev = false;
        }
    }
    header |= rev_style.is_none();
    if let Some(enabled) = colour {
        standard.colour = ctx.colour("diff")?.force(enabled);
    }
    standard.source_disabled = true;
    standard.decorate = style.decorate;
    standard.full = style.full;
    standard.tabs = style.tabs;
    standard.use_map = !rev_list && mailmap.unwrap_or(ctx.repo.config.boolean("log.mailmap", true)?);
    if standard.mapped_identities()
        || !rev_list && standard.requests(|s| matches!(s, [b'g', b'N' | b'E', ..]))
        || standard.use_map && filter.as_ref().is_some_and(super::MessageFilter::identities)
    {
        standard.map.load(ctx)?;
    }
    let mut body = Vec::new();
    let mut changes = Vec::new();
    let mut projection = paths::Projection::default();
    let mut first = true;
    let store = ctx.display_objects::<H>()?;
    let labels = if !quiet && !count && standard.decorations() {
        let head = revision::initial_head(ctx, refs)?;
        super::decorations(ctx, &store, &standard, &decoration, (refs, &head), None, None)?
    } else {
        Default::default()
    };
    standard.notes_disabled = rev_list || style.notes_disabled;
    let mut notes = notes.resolve_with(ctx, &store, refs)?;
    let mut note_buf = super::notes::Buffer::default();
    // Git revision.c:add_pending_object_with_path validates named tips, but only
    // direct commits start logs. Missing historical records are skipped instead.
    let track = targets.iter().any(|(target, negative, _)| {
        *negative || matches!(target, Target::Named(name) if ranges::dots(name).is_some())
    });
    let mut tips = tags::Tips::tracking(track || boundary);
    // Repeated selectors have independent cursors over one physical log.
    type SharedLog<H> = std::rc::Rc<fori_refs::Reflog<H>>;
    let mut cache = std::collections::HashMap::<Vec<u8>, SharedLog<H>>::new();
    let mut read = |reference: RefName<'_>| -> Result<_> {
        if let Some(log) = cache.get(reference.as_bytes()) {
            return Ok(Some(log.clone()));
        }
        if !refs.reflog_exists(reference)? {
            return Ok(None);
        }
        let log = std::rc::Rc::new(refs.reflog(reference)?);
        cache.insert(reference.as_bytes().to_vec(), log.clone());
        Ok(Some(log))
    };
    // reflog-walk.c:read_complete_reflog tries these spellings before DWIM,
    // even when the revision itself resolved to a same-named tag.
    fn direct<H: HashKind>(
        short: &[u8],
        mut read: impl FnMut(RefName<'_>) -> Result<Option<SharedLog<H>>>,
    ) -> Result<Option<(Vec<u8>, SharedLog<H>)>> {
        for prefix in [b"refs/".as_slice(), b"refs/heads/"] {
            let name = [prefix, short].concat();
            if let Some(log) = read(RefName::new(&name)?)?
                && log.entries().next().is_some()
            {
                return Ok(Some((name, log)));
            }
        }
        Ok(None)
    }
    let mut logs = Vec::new();
    let mut history = None;
    targets.reverse();
    while let Some((mut target, mut negative, can_log)) = targets.pop() {
        let mut copies = 1;
        let mut parent_set = None;
        if !stash_list
            && let Target::Named(input) = target
            && let Some(set) = revision_set(input).map_err(|_| invalid_revision(input, explicit))?
        {
            let invalid = || invalid_revision(input, explicit);
            let lookup_error = |err| if revision::is_missing(&err) { invalid() } else { err };
            let walk = match &mut history {
                Some(walk) => walk,
                None => history.insert(ranges::display_history(ctx, &store)?),
            };
            match set {
                Set::Range(left, right) => {
                    // revision.c:handle_dotdot_1 validates both named objects, not
                    // their peeled commits. An excluded tag may have lost its target.
                    let a = revision::display_commit(ctx, left, &store).map_err(lookup_error)?.id;
                    let b = revision::display_commit(ctx, right, &store).map_err(lookup_error)?.id;
                    for id in [a, b] {
                        if let Err(err) = store.header(&id) {
                            if matches!(err.reason(), fori_core::Reason::Missing(_)) {
                                return Err(Error::invalid(format!(
                                    "Invalid revision range {}",
                                    String::from_utf8_lossy(input)
                                )));
                            }
                            return Err(err);
                        }
                    }
                    // UNINTERESTING belongs to the object, even under two names.
                    targets.push((Target::Endpoint(right), negative || a == b, can_log));
                    targets.push((Target::Endpoint(left), !negative || a == b, can_log));
                    continue;
                }
                Set::Symmetric => {
                    let mut range = ranges::Range::display();
                    let Some([a, b]) = range.add_with_endpoints(ctx, &store, walk, input).map_err(lookup_error)? else {
                        return Err(invalid());
                    };
                    if !negative && let Some(base) = range.negative.first() {
                        return Err(Error::invalid(format!("cannot walk reflogs for {base}")));
                    }
                    // Reflog order does not propagate the left flag to ancestors.
                    left.insert(a.1.target);
                    for (name, _, _) in [b, a] {
                        targets.push((
                            Target::Endpoint(if name.is_empty() { b"HEAD" } else { name }),
                            negative,
                            can_log,
                        ));
                    }
                    continue;
                }
                // revision.c:add_parents_only adds a cursor per parent under the
                // original name. A root has none, but ^! also includes the tip.
                Set::Parents { name, index } => {
                    let named = revision::display_commit(ctx, name, &store).map_err(lookup_error)?.id;
                    let id = ranges::peel(&store, named, &mut Vec::new())?.ok_or_else(invalid)?;
                    let pos = walk.position(id)?;
                    let count = walk.get(pos)?.parents.len();
                    if index.is_some_and(|i| i >= count) {
                        return Err(invalid());
                    }
                    if input.ends_with(b"^@") {
                        if count == 0 {
                            continue;
                        }
                        copies = count;
                    } else if count > 0 {
                        // Inverted ^! excludes the tip, but tags don't start cursors.
                        negative = !negative || named == id;
                        copies = if index.is_some() { 1 } else { count };
                    }
                    parent_set = (count > 0).then_some(id);
                    target = Target::Endpoint(name);
                }
            }
        }
        match target {
            Target::NoWalk(value) => tips.no_walk = value,
            Target::Group(group, excluded, linked) => {
                group.visit(ctx, refs, excluded, linked, |full, id, row| {
                    let short = groups::ref_name(full, group.prefix);
                    if !tips.check(&store, short, id, negative)? || !can_log {
                        return Ok(());
                    }
                    if short != full
                        && let Some((name, log)) = direct(short, &mut read)?
                    {
                        logs.push((name, log, short.to_vec(), None, None, 1));
                        return Ok(());
                    }
                    let reference = RefName::new(full)?;
                    let mut log = read(reference)?;
                    if row.is_none_or(|r| r.symbolic.is_some())
                        && log.as_ref().is_none_or(|l| l.entries().next().is_none())
                    {
                        log = read(RefName::new(&refs.resolve(reference)?.name)?)?;
                    }
                    if let Some(log) = log {
                        logs.push((full.to_vec(), log, full.to_vec(), None, None, 1));
                    }
                    Ok(())
                })?;
            }
            Target::Named(input) | Target::Endpoint(input) => {
                if matches!(walk, Walk::Stash { tag_tip: true }) && input == b"refs/stash" {
                    continue;
                }
                if input.is_empty() && !stash_list {
                    return Err(invalid_revision(input, explicit));
                }
                let invalid = || invalid_revision(input, explicit);
                let lookup_error = |err| if revision::is_missing(&err) { invalid() } else { err };
                // setup.c:verify_non_filename checks the argument, not a range
                // endpoint, a group member, or the implicit HEAD.
                let check = |tips: &mut tags::Tips<H>, name: &[u8], id| {
                    if !stash_list
                        && !explicit
                        && matches!(target, Target::Named(_))
                        && !input.starts_with(b"-")
                        && !input.is_empty()
                        && ctx.repo.layout.worktree.as_ref().is_some_and(|root| ctx.cwd.starts_with(root))
                        && !ctx.cwd.starts_with(&ctx.repo.layout.git_dir)
                        && crate::rev_parse::is_filename(ctx, input, false)?
                    {
                        return Err(revision::ambiguous_argument(input, "both revision and filename"));
                    }
                    tips.check(&store, name, id, negative)
                };
                let mut base = input;
                let mut selected = None;
                if !stash_list && let Some(end) = input.iter().position(|b| matches!(b, b'^' | b'~')) {
                    // Resolve ancestry first. A suffix alone names no log, but
                    // reflog-walk.c still uses an explicit selector before it.
                    let id =
                        revision::reflog_object(ctx, input, &store, tips.parsed.as_mut()).map_err(lookup_error)?.id;
                    base = &input[..end];
                    if !negative && (revision::branch_mark(base) || !base.ends_with(b"}")) {
                        check(&mut tips, input, id)?;
                        continue;
                    }
                    selected = Some(id);
                }
                let (spelling, start, cutoff) = crate::reflog::selector(base, |date| {
                    crate::rev_list::time(date).or_else(|_| crate::reflog::absolute_date(date))
                })?;
                let expanded;
                let requested = if revision::branch_mark(spelling) {
                    let branch = revision::reflog::spelling(spelling);
                    if branch.iter().any(|b| matches!(b, b':' | b'^' | b'~')) || revision::branch_mark(branch) {
                        return Err(invalid());
                    }
                    let revision = revision::show_object(ctx, spelling, &store).map_err(lookup_error)?;
                    expanded = revision.name.ok_or_else(invalid)?;
                    crate::update_ref::shorten(refs, &expanded)?
                } else if let Some(count) = spelling.strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}")) {
                    let index = revision::number(count).ok().and_then(|n| n.checked_sub(1)).ok_or_else(invalid)?;
                    let prior = revision::reflog::previous(refs, index).map_err(lookup_error)?;
                    if let Some(id) = fori_core::Id::<H>::from_hex(&prior) {
                        if start.is_some() || cutoff.is_some() {
                            return Err(invalid());
                        }
                        check(&mut tips, &[prior.as_slice(), &input[base.len()..]].concat(), selected.unwrap_or(id))?;
                        continue;
                    }
                    expanded = crate::refs::checked_branch(spelling, [b"refs/heads/".as_slice(), &prior].concat())?;
                    expanded.strip_prefix(b"refs/heads/").ok_or_else(invalid)?
                } else {
                    spelling
                };
                let current;
                let label = if requested.is_empty() {
                    current = refs.resolve(RefName::new(b"HEAD")?)?.name;
                    &current
                } else if requested == b"@" {
                    b"HEAD".as_slice()
                } else {
                    requested
                };
                let selector = start.map(Selector::decimal).or_else(|| cutoff.map(Selector::Time));
                if let Some(id) = selected
                    && selector.is_none()
                {
                    check(&mut tips, &[requested, &input[base.len()..]].concat(), id)?;
                    continue;
                }
                let default_head = matches!(target, Target::Endpoint(b"HEAD"));
                let (full, target, tip) = if !stash_list
                    && let Some(found) =
                        revision::reflog::lookup(ctx, refs, requested, spelling, selector.is_some(), true)?
                {
                    (found.name, found.target, Some(found.id))
                } else {
                    let full = if stash_list {
                        crate::reflog::find(refs, label)?.ok_or_else(|| {
                            Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(input)))
                        })?
                    } else if selector.is_some() || requested != spelling {
                        return Err(invalid());
                    } else {
                        let Some(full) = crate::reflog::find(refs, label)? else {
                            let id = revision::show_object(ctx, input, &store).map_err(lookup_error)?.id;
                            check(&mut tips, input, id)?;
                            continue;
                        };
                        full
                    };
                    let target = refs.resolve(RefName::new(&full)?)?;
                    (full, target.name, target.id)
                };
                if tip.is_none() && full == b"HEAD" && !stash_list {
                    if default_head && let Some(branch) = target.strip_prefix(b"refs/heads/") {
                        return Err(Error::invalid(format!(
                            "your current branch '{}' does not have any commits yet",
                            String::from_utf8_lossy(branch)
                        )));
                    }
                    return Err(invalid());
                }
                let mut log = read(RefName::new(&full)?)?;
                let own = log.is_some();
                let empty = log.as_ref().is_none_or(|log| log.entries().next().is_none());
                // read_complete_reflog tries the literal label, refs/<label> and
                // refs/heads/<label>. Only the DWIM fallback changes the label.
                let dwim = !stash_list
                    && label != full
                    && (empty
                        || (full.strip_prefix(b"refs/") != Some(label)
                            && full.strip_prefix(b"refs/heads/") != Some(label)));
                // Validate the revision against its own log before the walk follows
                // an empty symbolic log. Only an absent log falls back for lookup.
                let follow = empty && (!stash_list || start.unwrap_or(0) == 0) && tip.is_some() && target != full;
                if follow && !own {
                    log = read(RefName::new(&target)?)?;
                }
                if stash_list {
                    if let Some(n) = start.filter(|&n| n != 0)
                        && log.as_ref().is_none_or(|log| log.at_index(n).is_none())
                    {
                        let count = log.as_ref().map_or(0, |log| log.entries().count());
                        if count == 0 {
                            return Err(revision::reflog::empty(&full));
                        }
                        let name = String::from_utf8_lossy(&full);
                        return Err(Error::invalid(format!("log for '{name}' only has {count} entries")));
                    }
                } else if let Some(mut id) = tip {
                    if let Some(resolved) = parent_set.or(selected) {
                        id = resolved;
                    } else if let Some(selector) = selector {
                        let selected = if follow && !own { &target } else { &full };
                        if let Some(log) = &log {
                            id = selector.select_log(log, id, spelling, selected, true)?;
                        } else if start != Some(0) {
                            return Err(revision::reflog::empty(selected));
                        }
                    }
                    // The pending revision has an expanded branch, unlike the
                    // spelling used to diagnose a failed selector above.
                    let pending;
                    let name = if requested == spelling {
                        input
                    } else {
                        pending = [requested, &input[spelling.len()..]].concat();
                        &pending
                    };
                    if !check(&mut tips, name, id)? {
                        continue;
                    }
                }
                if !can_log {
                    continue;
                }
                if dwim && let Some((name, log)) = direct(label, &mut read)? {
                    logs.push((name, log, label.to_vec(), start, cutoff, copies));
                    continue;
                }
                if follow && own {
                    log = read(RefName::new(&target)?)?;
                }
                let full = if dwim && !own { target } else { full };
                let label = if dwim { full.as_slice() } else { label };
                if let Some(log) = log {
                    let label = label.to_vec();
                    logs.push((full, log, label, start, cutoff, copies));
                }
            }
        }
    }
    drop(cache);
    limits.first_parent = first_parent;
    let hidden = if tips.pending()? {
        let walk = match &mut history {
            Some(walk) => walk,
            None => history.insert(ranges::display_history(ctx, &store)?),
        };
        tags::exclusions(walk, &mut tips, &limits)?
    } else {
        Default::default()
    };
    let mut parsed = tips.parsed.take().filter(|_| boundary).unwrap_or_default();
    drop(tips);
    let ancestry = match history {
        Some(walk) => {
            if boundary {
                parsed.extend(walk.loaded_ids());
            }
            walk.into_overrides()
        }
        None if stash_list => fori_history::Overrides::default(),
        None => {
            let mut overrides = ranges::display_replacements(ctx, refs)?;
            ranges::read_ancestry(ctx, &mut overrides)?;
            overrides
        }
    };
    if logs.is_empty() && !count {
        return Ok(ExitStatus::Success);
    }
    // Git reflog-walk.c shortens the displayed selector, not its resolved target.
    let mut short_names = vec![None; logs.len()];
    let mut diff_ids = Vec::new();
    let minimum = match abbrev {
        Some(n) => n,
        None => revision::minimum(&ctx.repo.config, &store)?,
    };
    let mut line = Vec::new();
    let mut raw = Vec::new();
    super::mail_options(ctx, &mut standard, encoding, None)?;
    let output_encoding = super::Encoding::parse(encoding)?;
    let mut converted = Vec::new();
    let mut grep_converted = Vec::new();
    let custom = standard.custom().is_some();
    let mut stamp = Vec::new();
    // Merge the next visible entry of each log, not all its entries sorted
    // by date. Clocks can run backwards. Ties retain ref iteration order.
    let mut cursors: Vec<_> = logs
        .iter()
        .enumerate()
        .flat_map(|(slot, (_, log, _, start, cutoff, copies))| {
            let skip = cutoff
                .map_or(start.unwrap_or(0), |time| log.entries().rev().take_while(|e| e.timestamp > time).count());
            (0..*copies).map(move |_| (slot, log.entries().rev().enumerate().skip(skip).peekable()))
        })
        .collect();
    let mut pending = std::collections::BinaryHeap::new();
    let mut refill = 0..cursors.len();
    let mut next_record = |parsed: &mut HashSet<_>| -> Result<_> {
        // Compare reflog timestamps only after skipping tags, even if clocks ran backwards.
        for pos in refill.by_ref() {
            let (_, cursor) = cursors.get_mut(pos).ok_or_else(|| Error::invalid("missing reflog cursor"))?;
            while let Some((_, record)) = cursor.peek() {
                if !record.new.is_null() {
                    match store.header(&ancestry.resolve(record.new)?) {
                        Ok((ObjectKind::Commit, _)) => {
                            if boundary {
                                parsed.insert(record.new);
                            }
                            pending.push((record.timestamp, std::cmp::Reverse(pos)));
                            break;
                        }
                        Ok(_) => (),
                        Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => (),
                        Err(err) => return Err(err),
                    }
                }
                cursor.next();
            }
        }
        let Some((_, std::cmp::Reverse(pos))) = pending.pop() else { return Ok(None) };
        refill = pos..pos + 1;
        let (slot, cursor) = cursors.get_mut(pos).ok_or_else(|| Error::invalid("missing reflog cursor"))?;
        let (index, record) = cursor.next().ok_or_else(|| Error::invalid("empty reflog cursor"))?;
        Ok(Some((*slot, index, record)))
    };
    // Git revision.c:get_revision_internal collects parents only after skip,
    // then emits boundaries using the last scanned selector, even if filtered.
    let mut last = None;
    let mut emitted = HashSet::new();
    let mut finished = HashSet::new();
    let remember_parents = rev_list
        && (parents
            || rev_style.is_some()
            || limits.parents.min > 0
            || limits.parents.max.is_some()
            || paths.is_some());
    let mut candidates = HashSet::new();
    let mut edges = Vec::new();
    let mut at_edge = false;
    loop {
        if !at_edge {
            let next = if limits.max_count == Some(shown) { None } else { next_record(&mut parsed)? };
            if let Some(row) = next {
                last = Some(row);
            } else if boundary && !edges.is_empty() {
                at_edge = true;
                super::boundaries::sort_with(&mut edges, &emitted, fori_history::Order::Default, |id, out| {
                    if parsed.contains(&id) {
                        if let Some(ids) = ancestry.parents(id) {
                            out.extend_from_slice(ids);
                        } else {
                            store.read(&ancestry.resolve(id)?, &mut raw)?;
                            out.extend(fori_history::Commit::<H>::parse(&raw)?.parents());
                        }
                    }
                    Ok(0)
                })?;
            } else {
                break;
            }
        }
        let Some((slot, index, record)) = last else { break };
        let id = if at_edge {
            let Some(id) = edges.pop() else { break };
            id
        } else {
            if boundary {
                // get_revision_1 resets SHOWN on every occurrence, before filtering.
                emitted.remove(&record.new);
            }
            record.new
        };
        let (full, _, label, start, cutoff, _) = logs.get(slot).ok_or_else(|| Error::invalid("missing reflog"))?;
        let label = label.as_slice();
        // A hidden commit still takes its turn in the date heap before its
        // cursor can expose the next (possibly newer) physical record.
        if !at_edge
            && (hidden.contains(&record.new)
                || limits.since.is_some_and(|min| record.timestamp < min)
                || limits.since_as_filter.is_some_and(|min| record.timestamp < min)
                || limits.until.is_some_and(|max| record.timestamp > max))
        {
            continue;
        }
        // Git reflog-walk.c:next_reflog_commit checks the new object itself, not its peel.
        match store.read(&ancestry.resolve(id)?, &mut raw) {
            Ok(ObjectKind::Commit) => (),
            Ok(_) => continue,
            Err(e) if !at_edge && matches!(e.reason(), fori_core::Reason::Missing(_)) => continue,
            Err(e) => return Err(e),
        }
        let original = fori_history::Commit::<H>::parse(&raw)?;
        // builtin/rev-list.c:finish_commit releases the parents after display.
        // A later occurrence still has its commit body but no remaining edges.
        let mut rewritten =
            if remember_parents && finished.contains(&id) { Some([].as_slice()) } else { ancestry.parents(id) };
        let n = pretty::display_parents(&original, rewritten).count();
        if !at_edge && (n < limits.parents.min || limits.parents.max.is_some_and(|max| n > max)) {
            continue;
        }
        let encoding = original.encoding();
        let bytes = output_encoding.pretty_input(custom, encoding, &raw, &mut converted)?;
        let commit = if std::ptr::eq(bytes, raw.as_slice()) { original } else { fori_history::Commit::parse(bytes)? };
        if !at_edge && let Some(filter) = &filter {
            if !filter.matches_reflog(record.message)? {
                continue;
            }
            let grep_raw = if custom { output_encoding.convert(encoding, &raw, &mut grep_converted)? } else { bytes };
            let message = if std::ptr::eq(bytes, grep_raw) {
                commit.message()
            } else {
                fori_history::Commit::<H>::parse(grep_raw)?.message()
            };
            let message = note_buf.render(&store, &mut notes, id, &output_encoding, true, message)?;
            if !filter.matches(grep_raw, message, &standard, &mut identity)? {
                continue;
            }
        }
        if !at_edge && let Some(spec) = &paths {
            let mut view = paths::View {
                store: &store,
                spec,
                first_parent,
                full_history,
                ancestry: &ancestry,
                parsed: boundary.then_some(&mut parsed),
                attributes: None,
            };
            if !projection.select(&mut view, &commit, rewritten, parents && !stash_list)? {
                continue;
            }
            if parents && !stash_list {
                rewritten = Some(&projection.parents);
            }
        }
        if !at_edge && limits.skip != 0 {
            limits.skip -= 1;
            continue;
        }
        if boundary && !at_edge {
            emitted.insert(id);
            edges.extend(
                pretty::display_parents(&commit, rewritten).filter(|p| !emitted.contains(p) && candidates.insert(*p)),
            );
        }
        if remember_parents {
            finished.insert(id);
        }
        shown += 1;
        let on_left = !left.is_empty() && left.contains(&id);
        if on_left && count && !quiet {
            left_count += 1;
        }
        if count || quiet {
            continue;
        }
        line.clear();
        let mark = if at_edge {
            b'-'
        } else if on_left {
            b'<'
        } else {
            b'>'
        };
        standard.mark = (at_edge || sides || on_left && standard.custom().is_some()).then_some(mark);
        // The prefix sees only previously parsed parents; pretty fields read the body.
        let loaded = !at_edge || parsed.contains(&id);
        standard.show_parents = parents && loaded;
        if timestamp {
            write!(line, "{} ", if loaded { commit.time } else { 0 }).map_err(crate::output_error)?;
        }
        let rev_oneline = rev_list && standard.style == b"oneline";
        if oneline {
            if !rev_list {
                line.extend_from_slice(standard.colour.slot("commit", b"\x1b[33m"));
            }
            if header && rev_style.is_some() && !rev_oneline {
                line.extend_from_slice(b"commit ");
            }
            if header && !nul && (at_edge || sides) {
                line.push(mark);
                if !rev_list {
                    line.push(b' ');
                }
            }
            for (i, oid) in std::iter::once(id)
                .chain(pretty::display_parents(&commit, rewritten).take(if standard.show_parents {
                    usize::MAX
                } else {
                    0
                }))
                .enumerate()
            {
                let short = abbreviate && (i == 0 || !rev_list);
                if i == 0 && !header {
                    continue;
                }
                if i != 0 {
                    line.push(b' ');
                }
                let hex = oid.hex();
                line.extend_from_slice(if short {
                    revision::abbreviated(&store, oid, &hex, minimum)?
                } else {
                    hex.as_bytes()
                });
                if i == 0 && nul && at_edge {
                    line.extend_from_slice(b"\0boundary=yes");
                }
            }
            if rev_list {
                if rev_oneline {
                    line.push(b' ');
                } else if header {
                    line.push(if nul { 0 } else { b'\n' });
                }
                ctx.out.write_all(&line).map_err(crate::output_error)?;
                if rev_style.is_none() {
                    continue;
                }
                line.clear();
            } else {
                line.extend_from_slice(standard.colour.reset());
            }
        }
        let note_codec = if custom { &super::Encoding::UTF8 } else { &output_encoding };
        let note = note_buf.render(&store, &mut notes, id, note_codec, custom, b"")?;
        let entry = pretty::Entry {
            encoding,
            width: None,
            id,
            commit,
            raw: bytes,
            store: &store,
            minimum,
            refs: labels.get(&id).map(Vec::as_slice).unwrap_or_default(),
            notes: note,
        };
        if !first && (style.separator || multiline.is_some()) {
            ctx.out.write_all(end).map_err(crate::output_error)?;
        }
        let mut signatures = super::signatures::Fields::new(ctx, &raw);
        if rev_list {
            // rev-list uses the normal commit formatter, without log's %g fields.
            let start = line.len();
            entry.render_fields(&standard, &mut line, rewritten, Some(&mut signatures), None)?;
            if custom {
                output_encoding.recode_pretty(&mut line, start);
            }
            if rev_oneline || !line.is_empty() {
                ctx.line(&line)?;
            }
            continue;
        }
        if verify && !oneline && multiline.is_none() {
            super::signatures::show(ctx, &standard.colour, id, &raw, &mut line)?;
        }
        let log = pretty::Reflog {
            pattern: template,
            message: record.message,
            who: pretty::Person::parse(record.committer, b""),
            selector: &mut |short, line| {
                let name = if short {
                    let slot = short_names.get_mut(slot).ok_or_else(|| Error::invalid("missing reflog"))?;
                    match *slot {
                        Some(name) => name,
                        None => *slot.insert(if full == b"refs/stash" {
                            crate::stash::list_name(refs)?
                        } else {
                            crate::update_ref::shorten(refs, label)?
                        }),
                    }
                } else {
                    label
                };
                line.extend_from_slice(name);
                line.extend_from_slice(b"@{");
                if start.is_some() || (cutoff.is_none() && date.is_empty()) {
                    write!(line, "{index}").map_err(crate::output_error)?;
                } else {
                    stamp.clear();
                    write!(stamp, "{} ", record.timestamp).map_err(crate::output_error)?;
                    stamp.extend_from_slice(record.timezone);
                    date_value(&stamp, date, line)?;
                }
                line.push(b'}');
                Ok(())
            },
        };
        let start = line.len();
        entry.render_fields(&standard, &mut line, rewritten, Some(&mut signatures), (!reference).then_some(log))?;
        if custom {
            output_encoding.recode_pretty(&mut line, start);
        }
        let mut heading_end = 0;
        if multiline.is_some() {
            body.clear();
            entry.render_with_parents(&standard, &mut body, rewritten)?;
            super::finish_notes(&standard.style, note, &mut body);
            heading_end = body.iter().position(|&c| c == b'\n').map_or(body.len(), |i| i + 1);
            if verify && let Err(error) = super::signatures::show(ctx, &standard.colour, id, &raw, &mut line) {
                ctx.out
                    .write_all(&body[..heading_end])
                    .and_then(|()| ctx.out.write_all(&line))
                    .map_err(crate::output_error)?;
                return Err(error);
            }
        }
        changes.clear();
        let mut separator = b"".as_slice();
        if let Some(diff) = &diff {
            // Stash list implies --first-parent. Never compare adjacent reflog entries.
            let bases = super::diff_parents(&entry.commit, rewritten, Some(&ancestry), &mut diff_ids)?;
            let mut parents = pretty::display_parents(&entry.commit, bases);
            let parent = parents.next();
            let merge = parents.next().is_some();
            let single = if merge { merge_diff == MergeDiff::First } else { !merges_only };
            if merge && matches!(merge_diff, MergeDiff::Combined { .. }) {
                if let Some(ids) = bases {
                    diff.merge_parents(ctx, &store, minimum, (entry.commit.tree, ids), None, &mut changes)?;
                } else {
                    diff.merge(ctx, &store, minimum, &entry.commit, None, &mut changes)?;
                }
                if has_heading {
                    separator = end;
                }
            } else if merge && merge_diff == MergeDiff::Remerge {
                if diff.remerge(ctx, &store, minimum, &entry.commit, Some(&ancestry), &mut changes)?
                    && !oneline
                    && has_heading
                {
                    separator = super::patch_separator(diff, &standard.style, note);
                }
            } else if single && (parent.is_some() || root) {
                let changed = diff.render_follow(
                    (!stash_list).then_some(&*ctx),
                    &crate::show::Trees::new(&store),
                    minimum,
                    (parent, entry.commit.tree),
                    &mut changes,
                    None,
                )?;
                // --summary opens a section even for a content-only change.
                if (!changes.is_empty() || changed) && !oneline && has_heading {
                    separator = super::patch_separator(diff, &standard.style, note);
                }
            }
        }
        if multiline.is_some() {
            let (heading, rest) = body.split_at(heading_end);
            first = false;
            ctx.out
                .write_all(heading)
                .and_then(|()| ctx.out.write_all(&line))
                .and_then(|()| ctx.out.write_all(rest))
                .map_err(crate::output_error)?;
        } else if oneline {
            ctx.line(&line)?;
        } else {
            first = false;
            if !style.separator && has_heading {
                line.extend_from_slice(end);
            }
            ctx.out.write_all(&line).map_err(crate::output_error)?;
        }
        if diff.is_some() {
            ctx.out.write_all(separator).and_then(|()| ctx.out.write_all(&changes)).map_err(crate::output_error)?;
        }
    }
    if count {
        // Quiet rev-list skips the counting callback, not the traversal limit.
        let total = if quiet { 0 } else { shown };
        if sides { writeln!(ctx.out, "{left_count}\t{}", total - left_count) } else { writeln!(ctx.out, "{total}") }
            .map_err(crate::output_error)?;
    }
    if let Some(diff) = diff {
        diff.report_rename_limit();
    }
    for source in notes {
        source.publish(&store)?;
    }
    Ok(ExitStatus::Success)
}
