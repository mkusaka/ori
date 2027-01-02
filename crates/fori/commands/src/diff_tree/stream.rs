//! Command-line and streamed diff-tree requests share the parent loop. Use one
//! store and renderer, flushing each comparison independently.
use super::{AttrWalk, Command, DisplayTrees, Header, Options, Output, gitlinks, top_level};
use crate::{Context, ExitStatus, format_patch::Mode, log::Encoding, output_error, pretty, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{Commit, Peel, peel};
use fori_odb::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufRead, Read};
use std::os::unix::ffi::OsStrExt;

pub(super) fn run(ctx: &mut Context<'_>, original: &[OsString]) -> Result<ExitStatus> {
    let mut invocation = Invocation::default();
    let mut mode = Mode::Off;
    let mut ordinary = false;
    let mut merge_base = false;
    let mut flags = Vec::new();
    let mut paths = false;
    let mut fmt = pretty::Format { raw_mail_headers: true, ..Default::default() };
    let mut charset = None;
    let mut notes = crate::log::notes::Selection::default();
    let select = |fmt: &mut pretty::Format, value: &[u8]| {
        fmt.select(&ctx.repo.config, value).map_err(|e| match e.reason() {
            fori_core::Reason::Unsupported(reason) if reason == "pretty format" => {
                Error::invalid(format!("invalid --pretty format: {}", String::from_utf8_lossy(value)))
            }
            _ => e,
        })
    };
    let mut all_paths = false;
    let explicit = original.iter().any(|arg| arg == "--");
    let mut args = original.iter();
    while let Some(arg) = args.next() {
        if paths {
            flags.push(arg.clone());
            continue;
        }
        match arg.as_bytes() {
            b"--end-of-options" => {
                flags.push(arg.clone());
                flags.extend(args.cloned());
                break;
            }
            b"--encode-email-headers" => fmt.raw_mail_headers = false,
            b"--no-encode-email-headers" => fmt.raw_mail_headers = true,
            b"--parents" => fmt.show_parents = true,
            b"--expand-tabs" => fmt.tabs = Some(8),
            b"--no-expand-tabs" => fmt.tabs = Some(0),
            arg if let Some(value) = arg.strip_prefix(b"--expand-tabs=") => {
                let width = std::str::from_utf8(value)
                    .ok()
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&n| n >= 0)
                    .ok_or_else(|| {
                        Error::invalid(format!("'{}': not a non-negative integer", String::from_utf8_lossy(value)))
                    })?;
                if width > 16_384 {
                    return Err(Error::invalid("tab width too large"));
                }
                fmt.tabs = Some(width as usize);
            }
            b"--relative-date" => fmt.date = b"relative".to_vec(),
            arg if arg == b"--date"
                || arg == b"--encoding"
                || arg.starts_with(b"--date=")
                || arg.starts_with(b"--encoding=") =>
            {
                let mut split = arg.splitn(2, |&b| b == b'=');
                let key = split.next().unwrap_or_default();
                let value = split.next().or_else(|| args.next().map(|s| s.as_bytes())).ok_or_else(|| {
                    Error::invalid(format!("Option '{}' requires a value", String::from_utf8_lossy(key)))
                })?;
                if key == b"--date" {
                    date_mode(value)?;
                    fmt.date = value.to_vec();
                } else {
                    charset = Some(value);
                }
            }
            b"--pretty" => select(&mut fmt, b"medium")?,
            b"-v" => {
                if fmt.style.is_empty() {
                    select(&mut fmt, b"medium")?;
                }
            }
            b"--oneline" => {
                select(&mut fmt, b"oneline")?;
                fmt.abbrev = true;
            }
            b"--abbrev-commit" => fmt.abbrev = true,
            b"--no-abbrev-commit" => fmt.abbrev = false,
            arg if let Some(value) = arg.strip_prefix(b"--format=").or_else(|| arg.strip_prefix(b"--pretty=")) => {
                select(&mut fmt, value)?;
            }
            b"--notes" => {
                notes.enabled = Some(true);
                notes.defaults = true;
            }
            b"--no-notes" => notes = crate::log::notes::Selection { enabled: Some(false), ..Default::default() },
            arg if let Some(name) = arg.strip_prefix(b"--notes=") => notes.add(name),
            b"--quiet" | b"--no-textconv" | b"--no-ext-diff" => flags.push(arg.clone()),
            b"--" => {
                paths = true;
                flags.push(arg.clone());
            }
            path if !explicit && !path.starts_with(b"-") && ctx.cwd.join(arg).exists() => {
                paths = true;
                flags.push("--".into());
                flags.push(arg.clone());
            }
            rev if !rev.starts_with(b"-") => flags.push(arg.clone()),
            b"--stdin" => invocation.stdin = true,
            b"--merge-base" => {
                merge_base = true;
                flags.push(arg.clone());
            }
            b"--format"
            | b"--no-decorate"
            | b"--clear-decorations"
            | b"--no-binary"
            | b"--no-check"
            | b"--no-parents"
            | b"--no-encoding"
            | b"--no-unified"
            | b"--no-ignore-blank-lines"
            | b"--no-patience"
            | b"--no-histogram"
            | b"--no-minimal" => {
                return crate::help::usage_error(b"diff-tree");
            }
            b"--always" => invocation.always = true,
            b"--combined-all-paths" => all_paths = true,
            bytes
            @ (b"-m" | b"--dd" | b"-c" | b"--cc" | b"--no-diff-merges" | b"--remerge-diff" | b"--diff-merges") => {
                all_paths = false;
                mode = match bytes {
                    b"-m" => Mode::Separate,
                    b"--dd" => Mode::First,
                    b"-c" | b"--cc" => Mode::Combined { dense: arg == "--cc", all_paths: false },
                    b"--no-diff-merges" => Mode::Off,
                    b"--remerge-diff" => Mode::Remerge,
                    _ => {
                        let value =
                            args.next().ok_or_else(|| Error::invalid("Option '--diff-merges' requires a value"))?;
                        Mode::parse(value.as_bytes(), Mode::Separate)?
                    }
                };
            }
            value if let Some(value) = value.strip_prefix(b"--diff-merges=") => {
                all_paths = false;
                mode = Mode::parse(value, Mode::Separate)?;
            }
            [b'-', b'S' | b'G' | b'l' | b'M' | b'C' | b'B' | b'I' | b'U' | b'O', ..] => flags.push(arg.clone()),
            value => {
                // arguments() already joined detached values. Leave validation to
                // Options, but admit only modes supported by the stream walker.
                let key = value.split(|&b| b == b'=').next().unwrap_or_default();
                match key {
                    b"-p"
                    | b"--patch"
                    | b"--patch-with-raw"
                    | b"--full-index"
                    | b"-r"
                    | b"-t"
                    | b"-z"
                    | b"--root"
                    | b"--raw"
                    | b"--no-commit-id"
                    | b"--name-only"
                    | b"--name-status"
                    | b"--abbrev"
                    | b"--no-abbrev"
                    | b"--exit-code"
                    | b"-s"
                    | b"--no-patch"
                    | b"-R"
                    | b"--no-full-index"
                    | b"--line-prefix"
                    | b"--src-prefix"
                    | b"--dst-prefix"
                    | b"--no-prefix"
                    | b"--default-prefix"
                    | b"-D"
                    | b"--irreversible-delete"
                    | b"--submodule"
                    | b"--ita-invisible-in-index"
                    | b"--ita-visible-in-index" => (),
                    b"-a"
                    | b"--text"
                    | b"--binary"
                    | b"--check"
                    | b"--unified"
                    | b"-W"
                    | b"--function-context"
                    | b"--no-function-context"
                    | b"--inter-hunk-context"
                    | b"--minimal"
                    | b"--patience"
                    | b"--histogram"
                    | b"--diff-algorithm"
                    | b"--anchored"
                    | b"--indent-heuristic"
                    | b"--no-indent-heuristic" => (),
                    b"-w"
                    | b"-b"
                    | b"--ignore-all-space"
                    | b"--ignore-space-change"
                    | b"--ignore-space-at-eol"
                    | b"--ignore-cr-at-eol"
                    | b"--ignore-blank-lines"
                    | b"--ignore-matching-lines" => (),
                    b"--color"
                    | b"--no-color"
                    | b"--color-moved"
                    | b"--no-color-moved"
                    | b"--color-moved-ws"
                    | b"--no-color-moved-ws"
                    | b"--ws-error-highlight"
                    | b"--output-indicator-new"
                    | b"--output-indicator-old"
                    | b"--output-indicator-context"
                    | b"--word-diff"
                    | b"--word-diff-regex"
                    | b"--color-words" => (),
                    b"--stat"
                    | b"--shortstat"
                    | b"--numstat"
                    | b"--summary"
                    | b"--compact-summary"
                    | b"--dirstat"
                    | b"--patch-with-stat"
                    | b"--stat-count"
                    | b"--stat-width"
                    | b"--stat-name-width"
                    | b"--stat-graph-width" => (),
                    b"--decorate" | b"--decorate-refs" | b"--decorate-refs-exclude" => {
                        return crate::help::usage_error(b"diff-tree");
                    }
                    b"--no-renames"
                    | b"--find-renames"
                    | b"--find-copies"
                    | b"--break-rewrites"
                    | b"--find-copies-harder"
                    | b"--no-find-copies-harder"
                    | b"--rename-empty"
                    | b"--no-rename-empty"
                    | b"--pickaxe-all"
                    | b"--pickaxe-regex"
                    | b"--diff-filter"
                    | b"--rotate-to"
                    | b"--skip-to"
                    | b"--relative"
                    | b"--no-relative"
                    | b"--find-object" => (),
                    _ => ordinary = true,
                }
                flags.push(arg.clone());
            }
        }
    }
    if merge_base && invocation.stdin {
        return Err(Error::invalid("options '--stdin' and '--merge-base' cannot be used together"));
    }
    if ordinary {
        // Keep direct-only options (notably external drivers) on their guarded path.
        if invocation.stdin {
            return Err(Error::unsupported("diff-tree --stdin option"));
        }
        return super::direct(ctx, original);
    }
    if all_paths && !matches!(mode, Mode::Combined { .. }) {
        return Err(Error::invalid("--combined-all-paths makes no sense without -c or --cc"));
    }
    // Bind only the final mode. A first-parent comparison has no (from ...) label.
    invocation.first = mode == Mode::First;
    match mode {
        Mode::Off => (),
        Mode::Separate | Mode::First => flags.insert(0, "-m".into()),
        Mode::Combined { dense, .. } => flags.insert(0, if dense { "--cc" } else { "-c" }.into()),
        Mode::Remerge => flags.insert(0, "--remerge-diff".into()),
    }
    // A merge-base request compares two trees without a commit heading.
    if merge_base {
        return super::dispatch(ctx, &flags, Command::Tree);
    }
    if !fmt.style.is_empty() {
        fmt.notes_disabled = notes.enabled == Some(false);
        if fmt.requests(|field| field.starts_with(b"N")) {
            notes.enabled.get_or_insert(true);
        }
        if fmt.mapped_identities() {
            fmt.map.load(ctx)?;
        }
    }
    let encoding = if fmt.style.is_empty() {
        None
    } else {
        let charset = charset
            .or_else(|| ctx.repo.config.get("i18n.logoutputencoding"))
            .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
            .unwrap_or(b"UTF-8");
        if matches!(fmt.style.as_slice(), b"email" | b"mboxrd") {
            // A charset is copied into MIME fields, not just used for conversion.
            if charset.len() > 40 || !charset.iter().all(|c| c.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(c))
            {
                return Err(Error::invalid("invalid mail encoding name"));
            }
            fmt.mail_charset = Some(if charset.eq_ignore_ascii_case(b"none") { Vec::new() } else { charset.to_vec() });
        }
        Some(Encoding::parse(charset)?)
    };
    let display = Display { fmt, notes, encoding };
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, &flags, invocation, display, all_paths),
        Format::Sha256 => render::<Sha256>(ctx, &flags, invocation, display, all_paths),
    }
}

pub(crate) fn date_mode(value: &[u8]) -> Result<()> {
    if value.starts_with(b"auto:")
        || value.starts_with(b"format:")
        || value.starts_with(b"format-local:")
        || value == b"local"
    {
        return Ok(());
    }
    match value.strip_suffix(b"-local").unwrap_or(value) {
        b"default" | b"relative" | b"raw" | b"unix" | b"human" | b"short" | b"rfc" | b"rfc2822" | b"iso"
        | b"iso8601" | b"iso-strict" | b"iso8601-strict" => Ok(()),
        _ if value.starts_with(b"format") => {
            Err(Error::invalid(format!("date format missing colon separator: {}", String::from_utf8_lossy(value))))
        }
        _ => Err(Error::invalid(format!("unknown date format {}", String::from_utf8_lossy(value)))),
    }
}

#[derive(Default)]
struct Invocation {
    stdin: bool,
    always: bool,
    first: bool,
}

struct Display {
    fmt: pretty::Format,
    notes: crate::log::notes::Selection,
    encoding: Option<Encoding>,
}

fn render<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    Invocation { stdin, always, first: first_parent }: Invocation,
    Display { mut fmt, notes, encoding }: Display,
    all_paths: bool,
) -> Result<ExitStatus> {
    let (mut opts, revs, paths) = Options::parse(ctx, args, Command::Tree)?;
    opts.replace_blobs(ctx)?;
    if stdin && !revs.is_empty() && paths.patterns().next().is_some() {
        return Err(Error::unsupported("diff-tree --stdin revisions with pathspecs"));
    }
    fmt.colour = opts.colour.clone();
    opts.combined_paths = all_paths;
    opts.prepare_quick();
    opts.stream = stdin;
    opts.record_prefix = !opts.line_prefix.is_empty();
    let limit = opts.walk_limit.insert(Default::default()).clone();
    let mut advice = super::queue::Limit::default();
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let diff = super::LogDiff { opts, paths, high, status: Default::default() };
    let (opts, paths) = (&diff.opts, &diff.paths);
    let store = ctx.objects::<H>()?;
    let mut excluded = HashSet::new();
    let pending = initial(ctx, &store, &revs, args.iter().any(|arg| arg == "--"), &mut excluded)?;
    if !stdin && pending.is_empty() {
        return crate::help::usage_error(b"diff-tree");
    }
    let reader = std::cell::RefCell::new(store.sequential_reader());
    let trees = DisplayTrees::<_, false> { reader: &reader, visit_equal: paths.has_object_mode() };
    let snapshot;
    let mut source = if paths.needs_attributes() {
        snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
        Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &snapshot.index, |id, buf| {
            store.read(id, buf).map(drop)
        })?)
    } else {
        None
    };
    let mut sources = notes.resolve(ctx, &store)?;
    let mut description = if let Some(pattern) = fmt.custom() {
        crate::describe::Description::prepare(ctx, &store, pattern)?
    } else {
        None
    };
    let mut parent_data = Vec::new();
    let mut raw = Vec::new();
    let mut initial_commit = None;
    if let [id] = pending.as_slice() {
        let (id, kind) = peel(&store, *id, Peel::Tags, &mut parent_data)?;
        if kind == ObjectKind::Commit {
            initial_commit = Some(id);
        } else {
            eprintln!("error: object {id} is a {}, not a commit", kind.name());
        }
    }
    // Plumbing placeholders load short names from all namespaces, not log's display filters.
    let labels = if fmt.decorations() && (!opts.no_id || always || opts.remerge) && (stdin || initial_commit.is_some())
    {
        let selected = if stdin { None } else { initial_commit.map(|id| HashSet::from([id])) };
        crate::log::revision_labels(ctx, &store, &fmt, true, selected.as_ref())?
    } else {
        HashMap::new()
    };
    let signature_fields = fmt.requests(|field| field.starts_with(b"G"));
    let mut overrides = ranges::display_overrides(ctx)?;
    let mut ancestry_loaded = false;
    let mut resolved = Vec::new();
    let mut output = diff.output(&store, opts.width(), ctx.out);
    output.links = Some(gitlinks::Links::new(&ctx.repo, &ctx.overrides, Command::Tree));
    let mut compare = |output: &mut Output<'_, '_, H>, before, after| -> Result<()> {
        if output.begin_comparison() {
            let emit = |c: fori_diff::Change<'_, H>| {
                if output.accept_tree_pair() {
                    output.tree_entry(c, AttrWalk::DiffTree, source.as_mut())?;
                }
                Ok(())
            };
            if opts.recursive {
                opts.walk(&trees, before, Some(after), emit)?;
            } else {
                top_level(&trees, before, Some(after), opts.top_sources(), emit)?;
            }
            output.unchanged(before, Some(after), AttrWalk::DiffTree, source.as_mut())?;
            output.flush_request()?;
        }
        Ok(())
    };
    let mut grafts = HashMap::new();
    let mut combined = Vec::new();
    let mut converted = Vec::new();
    let mut utf8 = Vec::new();
    let mut note = Vec::new();
    let mut note_buf = Vec::new();
    let minimum = if opts.full_raw {
        2 * H::LEN
    } else if opts.width() == 0 {
        revision::auto_minimum(&store)?
    } else {
        opts.width()
    };
    // Command-line pairs have no input-line banner and precede stream advice collection.
    if let [a, b] = pending.as_slice() {
        let mut tree = |id| {
            let (target, kind) = peel(&store, id, Peel::Tags, &mut parent_data)?;
            if kind == ObjectKind::Blob {
                return Err(Error::invalid(format!("unable to read tree ({id})")));
            }
            revision::tree(&store, overrides.resolve(target)?, &mut parent_data)
        };
        compare(&mut output, Some(tree(*a)?), tree(*b)?)?;
    }
    let mut input = stdin.then(|| io::stdin().lock());
    let mut line = Vec::new();
    loop {
        let positional = initial_commit.take();
        // Only the command-line comparison requires an exact rotation target.
        output.render.request = if positional.is_some() {
            super::Request::Direct
        } else if pending.is_empty() {
            super::Request::Input
        } else {
            // A positional diff releases its order file before the reusable input loop.
            super::Request::InputAfterInitial
        };
        let (id, rest) = if let Some(id) = positional {
            (id, &[][..])
        } else {
            let Some(input) = input.as_mut() else { break };
            line.clear();
            // fgets consumes the whole chunk, but fputs and strlen stop at NUL.
            if input
                .take(999)
                .read_until(b'\n', &mut line)
                .map_err(|e| Error::io("read diff-tree requests", "stdin", e))?
                == 0
            {
                break;
            }
            let bytes = line.split(|&b| b == 0).next().unwrap_or_default();
            let Some((id, rest)) = request::<H>(bytes) else {
                output.out.write_all(bytes).and_then(|()| output.out.flush()).map_err(output_error)?;
                continue;
            };
            let Some(rest) = rest.strip_suffix(b"\n") else { continue };
            (id, rest)
        };
        let kind = match store.read(&overrides.resolve(id)?, &mut raw) {
            Ok(kind) => kind,
            Err(err) if positional.is_none() && matches!(err.reason(), fori_core::Reason::Missing(_)) => continue,
            Err(err) => return Err(err),
        };
        match kind {
            ObjectKind::Commit => {
                let commit = Commit::<H>::parse(&raw)?;
                // Literal and tree-only streams never consult commit ancestry.
                if !ancestry_loaded {
                    ranges::read_ancestry_from(&ctx.repo.layout.common_dir, &mut overrides, Some(&ctx.repo.config))?;
                    ancestry_loaded = true;
                }
                // Explicit stdin parents replace even a shallow boundary for subsequent requests.
                let supplied = graft(&mut grafts, id, rest)?.or_else(|| overrides.parents(id));
                let marked = excluded.contains(&id);
                let entry = if let Some(encoding) = &encoding {
                    if let Some(description) = &mut description {
                        description.render(&store, id, fmt.description.get_or_insert_with(Vec::new))?;
                    }
                    fmt.mark = marked.then_some(b'^');
                    note.clear();
                    for source in &mut sources {
                        source.append(&store, id, fmt.custom().is_some(), &mut note_buf, &mut note)?;
                    }
                    let source = commit.encoding();
                    let data = encoding.convert(source, &raw, &mut converted)?;
                    // Git's reference style is itself a template, including UTF-8 fallback.
                    let data = if source.is_some()
                        && (fmt.custom().is_some() || fmt.style == b"reference")
                        && std::ptr::eq(raw.as_slice(), data)
                    {
                        Encoding::parse(b"UTF-8")?.convert(source, &raw, &mut utf8)?
                    } else {
                        data
                    };
                    Some(pretty::Entry {
                        id,
                        commit: Commit::parse(data)?,
                        raw: data,
                        encoding: source,
                        store: &store,
                        minimum,
                        width: None,
                        refs: labels.get(&id).map(Vec::as_slice).unwrap_or_default(),
                        notes: &note,
                    })
                } else {
                    None
                };
                let parents = || pretty::display_parents(&commit, supplied);
                let signed = signature_fields && commit.signatures().next().is_some();
                let header = |parent, context: Option<&Context<'_>>| {
                    if let Some(entry) = &entry {
                        // Verify original commit bytes, not the display encoding or grafted parent list.
                        let mut fields = context.map(|ctx| crate::log::signatures::Fields::new(ctx, &raw));
                        heading(&fmt, entry, parent, supplied, opts, fields.as_mut())
                    } else if fmt.abbrev || fmt.show_parents {
                        let mut bytes = Vec::new();
                        if marked {
                            bytes.extend_from_slice(b"^ ");
                        }
                        let list = fmt.show_parents.then(parents).into_iter().flatten();
                        for (index, oid) in std::iter::once(id).chain(list).enumerate() {
                            if index != 0 {
                                bytes.push(b' ');
                            }
                            let hex = oid.hex();
                            bytes.extend_from_slice(if fmt.abbrev {
                                revision::abbreviated(&store, oid, &hex, minimum)?
                            } else {
                                hex.as_bytes()
                            });
                        }
                        Ok(Header::Pretty { bytes, separator: false, gap: b"", term: Some(opts.term()) })
                    } else {
                        Ok(Header::Id(id, marked))
                    }
                };
                let mut list = parents().peekable();
                let first = list.next();
                let merge = list.peek().is_some();
                let mut shown = false;
                let pair = first.zip(list.peek().copied()).filter(|_| opts.remerge);
                let octopus = pair.is_some() && parents().nth(2).is_some();
                let combined_merge = merge && opts.combined_tree && pair.is_none();
                if combined_merge {
                    combined.clear();
                    let sources = crate::log::diff_parents(&commit, supplied, Some(&overrides), &mut resolved)?;
                    let late_error = super::merge::defer_rotation(diff.combined(
                        &store,
                        opts.width(),
                        commit.tree,
                        || pretty::display_parents(&commit, sources),
                        (output.render.request, None, Some((&ctx.repo, &ctx.overrides))),
                        &mut combined,
                    ))?;
                    // Combined headings precede even an empty path intersection.
                    if !opts.no_id {
                        let mut detached = output.redirect(&mut combined);
                        detached.header = Some(header(None, signed.then_some(ctx))?);
                        output = detached.redirect(ctx.out);
                        output.heading(false)?;
                        if !fmt.style.is_empty() && fmt.custom() != Some(b"") && !opts.quiet {
                            output
                                .out
                                .write_all(&opts.line_prefix)
                                .and_then(|()| output.out.write_all(&[opts.term()]))
                                .map_err(output_error)?;
                        }
                        shown = true;
                    }
                    output.out.write_all(&combined).map_err(output_error)?;
                    if let Some(error) = late_error {
                        return Err(error);
                    }
                } else if !octopus && (pair.is_some() || !merge || opts.separate) && (first.is_some() || opts.root) {
                    // A root has one comparison against an empty tree.
                    for parent in std::iter::once(first).chain(list.map(Some)) {
                        let from = parent.filter(|_| merge && !first_parent && pair.is_none());
                        combined.clear();
                        let mut detached = output.redirect(&mut combined);
                        let plan =
                            pair.map(|(a, b)| diff.reconstruct(ctx, &store, [a, b], Some(&overrides))).transpose()?;
                        let run = |out: &mut Output<'_, '_, H>| {
                            if let Some(plan) = plan {
                                out.queue_remerge((&ctx.repo, &ctx.overrides), plan, commit.tree)?;
                                out.flush_request()
                            } else {
                                let base = parent
                                    .map(|p| parent_tree(&store, overrides.resolve(p)?, &mut parent_data))
                                    .transpose()?;
                                compare(out, base, commit.tree)
                            }
                        };
                        if signed && !opts.no_id {
                            // Keep only this comparison's body until we know whether to run the verifier.
                            detached.header = Some(Header::Deferred);
                            run(&mut detached)?;
                            let selected = detached.header.is_none();
                            if selected {
                                detached.header = Some(header(from, Some(ctx))?);
                            }
                            output = detached.redirect(ctx.out);
                            if selected {
                                output.heading(true)?;
                            }
                            output.out.write_all(&combined).map_err(output_error)?;
                        } else {
                            output = detached.redirect(ctx.out);
                            output.header = if opts.no_id { None } else { Some(header(from, None)?) };
                            run(&mut output)?;
                        }
                        shown |= !opts.no_id && output.header.is_none();
                        if first_parent || pair.is_some() {
                            break;
                        }
                    }
                }
                if octopus || always && !shown {
                    let mut detached = output.redirect(&mut combined);
                    detached.header = Some(header(None, signed.then_some(ctx))?);
                    output = detached.redirect(ctx.out);
                    output.heading(false)?;
                }
                if octopus {
                    output
                        .out
                        .write_all(b"diff: warning: Skipping remerge-diff for octopus merges.\n")
                        .map_err(output_error)?;
                }
            }
            ObjectKind::Tree => {
                let Some((right, [])) = parent::<H>(rest) else {
                    eprintln!("error: Need exactly two trees, separated by a space");
                    continue;
                };
                match store.header(&right) {
                    Ok((ObjectKind::Tree, _)) => (),
                    Ok(_) => {
                        eprintln!("error: Object {right} not a tree");
                        continue;
                    }
                    Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => {
                        eprintln!("error: Could not read {right}");
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                writeln!(output.out, "{id} {right}").map_err(output_error)?;
                output.header = None;
                compare(&mut output, Some(id), right)?;
            }
            _ => {
                eprintln!("error: Object {id} is a {}, not a commit or tree", kind.name());
                continue;
            }
        }
        // Within a separate merge only the last matrix check wins. Across
        // requests builtin/diff-tree.c retains the largest resulting limit.
        output.out.flush().map_err(output_error)?;
        if positional.is_some() {
            continue;
        }
        let current = limit.take();
        advice.needed = advice.needed.max(current.needed);
        advice.degraded |= current.degraded;
    }
    super::warn_limit("diff.renameLimit", if stdin { advice } else { limit.take() });
    Ok(output.receipt().result_code(opts.exit))
}

impl<'a, H: HashKind> Output<'a, '_, H> {
    fn redirect(self, out: &mut dyn io::Write) -> Output<'a, '_, H> {
        Output { out, ..self }
    }
}

fn heading<H: HashKind>(
    fmt: &pretty::Format,
    entry: &pretty::Entry<'_, H>,
    parent: Option<Id<H>>,
    supplied: Option<&[Id<H>]>,
    opts: &Options,
    fields: Option<&mut crate::log::signatures::Fields<'_, '_>>,
) -> Result<Header<H>> {
    let mut gap: &[u8] = if opts.patch && opts.stat { b"---\n" } else { b"\n" };
    if let Some(charset) = &fmt.mail_charset {
        let bytes = crate::format_patch::stream_mail(fmt, entry, charset)?;
        // Notes already opened the mail's diff section.
        if !entry.notes.is_empty() {
            gap = b"\n";
        }
        return Ok(Header::Pretty { bytes, separator: true, gap, term: None });
    }
    let mut bytes = Vec::new();
    entry.render_fields(fmt, &mut bytes, supplied, fields, None)?;
    if matches!(fmt.style.as_slice(), b"raw" | b"oneline") {
        bytes.extend_from_slice(entry.notes);
    }
    let empty = fmt.custom() == Some(b"");
    let separator = fmt.separator || fmt.multiline();
    let term = (!separator && !empty).then_some(opts.term());
    if let Some(parent) = parent
        && (fmt.multiline() || fmt.style == b"oneline")
    {
        let hex = parent.hex();
        let from =
            if fmt.abbrev { revision::abbreviated(entry.store, parent, &hex, entry.minimum)? } else { hex.as_bytes() };
        // Built-in headings put the parent after the commit ID, before the subject.
        let offset = if fmt.multiline() {
            memchr::memchr(b'\n', &bytes)
        } else {
            let start = if fmt.mark.is_some() { 2 } else { 0 };
            let count =
                if fmt.show_parents { supplied.map_or_else(|| entry.commit.parents().count(), <[_]>::len) } else { 0 };
            bytes.get(start..).and_then(|s| memchr::memchr_iter(b' ', s).nth(count)).map(|n| n + start)
        }
        .ok_or_else(|| Error::invalid("missing commit heading"))?;
        // The separate parent label belongs inside the commit colour span.
        let offset = bytes[..offset].strip_suffix(fmt.colour.reset()).map_or(offset, <[u8]>::len);
        bytes.splice(offset..offset, [b" (from ".as_slice(), from, b")"].concat());
    }
    if empty || fmt.style == b"oneline" {
        gap = b"";
    }
    Ok(Header::Pretty { bytes, separator, gap, term })
}

fn parent_tree<H: HashKind>(store: &ObjectStore<H>, id: Id<H>, data: &mut Vec<u8>) -> Result<Id<H>> {
    match store.read(&id, data) {
        Ok(ObjectKind::Commit) => return revision::tree_id(ObjectKind::Commit, id, data),
        Ok(_) => eprintln!("error: Object {id} not a commit"),
        Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => eprintln!("error: Could not read {id}"),
        Err(e) => return Err(e),
    }
    Err(Error::invalid(format!("unable to parse commit {id}")))
}

pub(super) fn validate_revisions<H: HashKind>(ctx: &Context<'_>, revs: &[&[u8]], explicit: bool) -> Result<usize> {
    initial(ctx, &ctx.display_objects::<H>()?, revs, explicit, &mut HashSet::new()).map(|ids| ids.len())
}

// diff-tree dispatches by pending object count, not by revision walk order.
fn initial<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    revs: &[&[u8]],
    explicit: bool,
    excluded: &mut HashSet<Id<H>>,
) -> Result<Vec<Id<H>>> {
    let mut ids = Vec::with_capacity(revs.len());
    for &arg in revs {
        let mut resolve = || -> Result<()> {
            if ranges::dots(arg).is_some()
                || !arg.contains(&b':')
                    && (arg.ends_with(b"^!") || arg.ends_with(b"^@") || ranges::parent_range(arg)?.is_some())
            {
                let mut range = ranges::Range::display();
                let mut history = ranges::display_history(ctx, store)?;
                if let Some([(_, left, _), (_, right, _)]) = range.add_with_endpoints(ctx, store, &mut history, arg)? {
                    ids.extend([left.target, right.target]);
                    if !range.left.is_empty() {
                        ids.extend_from_slice(&range.negative);
                    }
                } else {
                    ids.extend_from_slice(&range.negative);
                    ids.extend(range.tips);
                }
                excluded.extend(range.negative);
                return Ok(());
            }
            let name = arg.strip_prefix(b"^").unwrap_or(arg);
            let id = revision::resolve_in(ctx, name, store)?.id;
            if arg.starts_with(b"^") {
                excluded.insert(id);
            }
            ids.push(id);
            Ok(())
        };
        resolve().map_err(|err| {
            if !revision::is_missing(&err) {
                err
            } else if explicit {
                Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg)))
            } else {
                revision::unknown_argument(arg)
            }
        })?;
    }
    if let [left, right] = ids.as_mut_slice()
        && excluded.contains(right)
    {
        std::mem::swap(left, right);
    }
    Ok(ids)
}

// Git replaces the parsed commit's parents for subsequent requests, not just
// for the current line. Retain only explicit replacements, never ordinary IDs.
fn graft<'a, H: HashKind>(
    grafts: &'a mut HashMap<Id<H>, Vec<Id<H>>>,
    id: Id<H>,
    rest: &[u8],
) -> Result<Option<&'a [Id<H>]>> {
    if let Some(first) = parent(rest) {
        // Each replacement fits one 999-byte input record.
        if grafts.len() >= 65_536 && !grafts.contains_key(&id) {
            return Err(Error::unsupported("too many diff-tree parent replacements"));
        }
        let ids = grafts.entry(id).or_default();
        ids.clear();
        ids.extend(std::iter::successors(Some(first), |(_, tail)| parent(tail)).map(|(p, _)| p));
        return Ok(Some(ids));
    }
    Ok(grafts.get(&id).map(Vec::as_slice))
}

fn request<H: HashKind>(bytes: &[u8]) -> Option<(Id<H>, &[u8])> {
    let (hex, tail) = bytes.split_at_checked(2 * H::LEN)?;
    Some((Id::from_hex(hex)?, tail))
}
fn parent<H: HashKind>(bytes: &[u8]) -> Option<(Id<H>, &[u8])> {
    let (space, rest) = bytes.split_first()?;
    if !space.is_ascii_whitespace() {
        return None;
    }
    request(rest)
}
