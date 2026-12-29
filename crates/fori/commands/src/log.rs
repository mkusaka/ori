mod encoding;
mod notes;
mod reflog;
use crate::{
    Context, ExitStatus,
    diff_tree::LogDiff,
    output_error,
    pretty::{Entry, Format},
    ranges,
    rev_list::Listing,
    revision,
};
use encoding::Encoding;
use fori_core::{Error, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Page, Peel, peel};
use fori_odb::ObjectStore;
pub(crate) use reflog::show as show_reflog;
use std::{collections::HashMap, ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let Some(i) = args
        .iter()
        .take_while(|arg| arg.as_bytes() != b"--")
        .position(|arg| matches!(arg.as_bytes(), b"-g" | b"--walk-reflogs"))
    {
        let mut options = args.to_vec();
        options.remove(i);
        if !options.iter().any(|s| {
            s.as_bytes().starts_with(b"--format=")
                || s.as_bytes().starts_with(b"--pretty=tformat:")
                || s.as_bytes() == b"--oneline"
        }) {
            return Err(Error::unsupported("reflog walk without a custom or oneline format"));
        }
        return match ctx.repo.layout.format {
            fori_core::Format::Sha1 => show_reflog(ctx, &*revision::refs::<Sha1>(&ctx.repo.layout)?, &options),
            fori_core::Format::Sha256 => show_reflog(ctx, &*revision::refs::<Sha256>(&ctx.repo.layout)?, &options),
        };
    }
    dispatch(ctx, args, false)
}
pub(crate) fn show(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, true)
}
fn dispatch(ctx: &mut Context<'_>, args: &[OsString], show: bool) -> Result<ExitStatus> {
    let mut walk = Vec::new();
    let mut diff = Vec::new();
    let colour = ctx.colour("diff")?;
    // Decoration follows the output destination even on a dumb terminal.
    let auto = ctx.paging
        || std::io::IsTerminal::is_terminal(&std::io::stdout())
        || std::env::var_os("GIT_PAGER_IN_USE")
            .is_some_and(|value| fori_repo::config_boolean(Some(value.as_bytes())).unwrap_or(false));
    let mut fmt =
        Format { colour, decorate: auto, use_map: ctx.repo.config.boolean("log.mailmap", true)?, ..Default::default() };
    fmt.abbrev = ctx.repo.config.boolean("log.abbrevcommit", false)?;
    if let Some(value) = ctx.repo.config.get("log.decorate") {
        fmt.decorate = match value {
            b"auto" => auto,
            b"short" | b"full" => true,
            _ => fori_repo::config_boolean(Some(value))?,
        };
        fmt.full = value == b"full";
    }
    let mut encoding = ctx
        .repo
        .config
        .get("i18n.logoutputencoding")
        .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
        .unwrap_or(b"UTF-8");
    let mut minimum = None;
    let mut notes = notes::Selection::default();
    let mut no_patch = false;
    let mut follow = None;
    let mut output = false;
    let mut zero = false;
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        let arg = a.as_bytes();
        match arg {
            b"--" => {
                walk.push(a.clone());
                diff.push(a.clone());
                walk.extend_from_slice(iter.as_slice());
                diff.extend_from_slice(iter.as_slice());
                break;
            }
            b"--graph" => return Err(Error::unsupported("--graph history drawing")),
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
            b"--abbrev-commit" => fmt.abbrev = true,
            b"--no-abbrev-commit" => fmt.abbrev = false,
            b"--no-decorate" | b"--decorate=no" => fmt.decorate = false,
            b"--decorate=auto" => fmt.decorate = auto,
            b"--decorate" | b"--decorate=short" | b"--decorate=full" => {
                fmt.decorate = true;
                fmt.full = arg == b"--decorate=full";
            }
            _ if arg.starts_with(b"--encoding=") => encoding = arg.strip_prefix(b"--encoding=").unwrap_or_default(),
            b"--follow" if !show => follow = Some(true),
            b"--no-follow" if !show => follow = Some(false),
            b"--notes" => {
                notes.enabled = Some(true);
                notes.defaults = true;
            }
            b"--no-notes" => {
                notes = notes::Selection { enabled: Some(false), ..Default::default() };
            }
            _ if arg.starts_with(b"--notes=") => notes.add(arg.strip_prefix(b"--notes=").unwrap_or_default()),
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
            b"-s" | b"--no-patch" => no_patch = true,
            b"-p"
            | b"--patch"
            | b"--stat"
            | b"--numstat"
            | b"--shortstat"
            | b"--raw"
            | b"--name-only"
            | b"--name-status"
            | [b'-', b'U', ..] => {
                output = true;
                diff.push(a.clone());
            }
            b"-w"
            | b"-b"
            | b"--textconv"
            | b"--no-textconv"
            | b"--no-renames"
            | b"--full-index"
            | [b'-', b'M' | b'C', ..] => diff.push(a.clone()),
            _ if arg.starts_with(b"--inter-hunk-context=") || arg.starts_with(b"--stat-") => diff.push(a.clone()),
            _ if arg.starts_with(b"--abbrev=") => {
                minimum = Some(revision::number(arg.strip_prefix(b"--abbrev=").unwrap_or_default())?.max(4))
            }
            _ if arg.starts_with(b"--date=") => fmt.date = arg.strip_prefix(b"--date=").unwrap_or_default().to_vec(),
            b"--pretty" => {
                fmt.style = b"medium".to_vec();
                fmt.separator = false;
            }
            _ if arg.starts_with(b"--pretty=") || arg.starts_with(b"--format=") => {
                let value = arg.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                fmt.separator = value.starts_with(b"format:");
                fmt.style = if value.starts_with(b"format:")
                    || value.starts_with(b"tformat:")
                    || matches!(
                        value,
                        b"oneline"
                            | b"medium"
                            | b"short"
                            | b"full"
                            | b"fuller"
                            | b"raw"
                            | b"reference"
                            | b"email"
                            | b"mboxrd"
                    ) {
                    value.to_vec()
                } else if value.contains(&b'%') || value.is_empty() {
                    [b"tformat:".as_slice(), value].concat()
                } else {
                    return Err(Error::unsupported("pretty format"));
                };
            }
            _ => walk.push(a.clone()),
        }
    }
    let list = Listing::parse(ctx, &walk)?;
    let follow = follow.unwrap_or(
        !show && list.walk.paths.len() == 1 && !list.walk.reverse && ctx.repo.config.boolean("log.follow", false)?,
    );
    if fmt.custom().is_some_and(|s| s.windows(2).any(|w| w == b"%S")) {
        let source = list.revs.first().copied().unwrap_or(b"HEAD");
        let source = source
            .windows(2)
            .rposition(|s| s == b"..")
            .and_then(|i| source.get(i.saturating_add(2)..))
            .unwrap_or(source);
        fmt.source.extend_from_slice(if source.is_empty() { b"HEAD" } else { source });
    }
    if fmt.use_map || fmt.custom().is_some() {
        fmt.map.load(ctx)?;
    }
    if list.count || list.sides || list.objects {
        return Err(Error::unsupported("log count or sides"));
    }
    if follow && (list.walk.paths.len() != 1 || list.walk.reverse) {
        return Err(Error::unsupported("follow requires one path in forward order"));
    }
    let diff = if !no_patch && (output || show) {
        Some(LogDiff::parse(ctx, &diff)?)
    } else if follow {
        Some(LogDiff::parse(ctx, &["--name-only".into(), "--quiet".into()])?)
    } else {
        None
    };
    fmt.notes_disabled = notes.enabled == Some(false);
    notes
        .enabled
        .get_or_insert_with(|| fmt.style.is_empty() || fmt.custom().is_some_and(|p| p.windows(2).any(|s| s == b"%N")));
    let opts = Options {
        follow,
        encoding: Encoding::parse(encoding)?,
        show,
        minimum,
        diff,
        notes,
        fmt,
        term: if zero { 0 } else { b'\n' },
    };
    match ctx.repo.layout.format {
        fori_core::Format::Sha1 => print::<Sha1>(ctx, list, opts),
        fori_core::Format::Sha256 => print::<Sha256>(ctx, list, opts),
    }
}
struct Options {
    follow: bool,
    encoding: Encoding,
    show: bool,
    minimum: Option<usize>,
    diff: Option<LogDiff>,
    notes: notes::Selection,
    fmt: Format,
    term: u8,
}

fn decorations<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    fmt: &Format,
) -> Result<HashMap<Id<H>, Vec<u8>>> {
    let mut map = HashMap::<Id<H>, Vec<u8>>::new();
    if !fmt.decorations() {
        return Ok(map);
    }
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let paint = fmt.colour.enabled() && fmt.custom().is_none_or(|s| s.windows(8).any(|w| w == b"%C(auto)"));
    let colours = ctx.colour("decorate")?.force(paint);
    let punctuation = if paint { fmt.colour.slot("commit", b"\x1b[33m") } else { b"" };
    let reset = colours.reset();
    let separator = [punctuation, b", ", reset].concat();
    let mut current = Vec::new();
    let mut buf = Vec::new();
    ranges::ref_pages(&*refs, b"refs/", |page| {
        for row in page.rows() {
            let tag = row.name.starts_with(b"refs/tags/");
            let short = if fmt.full {
                row.name
            } else {
                row.name
                    .strip_prefix(b"refs/heads/")
                    .or_else(|| row.name.strip_prefix(b"refs/remotes/"))
                    .or_else(|| row.name.strip_prefix(b"refs/tags/"))
                    .unwrap_or(row.name)
            };
            let id = if tag { peel(store, row.id, Peel::Tags, &mut buf)?.0 } else { row.id };
            let colour = if tag {
                colours.slot("tag", b"\x1b[1;33m")
            } else if row.name.starts_with(b"refs/remotes/") {
                colours.slot("remotebranch", b"\x1b[1;31m")
            } else {
                colours.slot("branch", b"\x1b[1;32m")
            };
            let mut label = Vec::new();
            if tag {
                label.extend_from_slice(colour);
                label.extend_from_slice(b"tag: ");
                label.extend_from_slice(reset);
            }
            label.extend_from_slice(colour);
            label.extend_from_slice(short);
            label.extend_from_slice(reset);
            if head.name == row.name {
                current = label;
                continue;
            }
            let names = map.entry(id).or_default();
            if !names.is_empty() {
                label.extend_from_slice(&separator);
                label.extend_from_slice(names);
            }
            *names = label;
        }
        Ok(())
    })?;
    if let Some(id) = head.id {
        let names = map.entry(id).or_default();
        let mut new = [colours.slot("head", b"\x1b[1;36m"), b"HEAD", reset].concat();
        if !current.is_empty() {
            new.extend_from_slice(punctuation);
            new.extend_from_slice(b" -> ");
            new.extend_from_slice(reset);
            new.extend_from_slice(&current);
        }
        if !names.is_empty() {
            new.extend_from_slice(&separator);
            new.extend_from_slice(names);
        }
        *names = new;
    }
    Ok(map)
}

fn print<H: HashKind>(ctx: &mut Context<'_>, mut list: Listing<'_>, opts: Options) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    // show has already read the named object to distinguish tags, blobs,
    // trees and commits. A plain single-object request needs no revision
    // queue, parent prefetch, graft file or commit-graph.
    let single = opts.show
        && list.walk.skip == 0
        && list.walk.since.is_none()
        && list.walk.until.is_none()
        && list.walk.parents == Default::default()
        && !list.walk.ancestry_path;
    let mut history = if single { None } else { Some(ranges::history(ctx, &store)?) };
    let mut page = Page::default();
    let minimum = match opts.minimum {
        Some(n) => n,
        None => revision::minimum(&ctx.repo.config, &store)?,
    };
    let names = decorations(ctx, &store, &opts.fmt)?;
    let notes = opts.notes.resolve(ctx, &store)?;
    let mut note_buf = Vec::new();
    if list.revs.is_empty() {
        list.revs.push(b"HEAD");
    }
    let mut range = ranges::Range::default();
    if opts.show {
        let [arg] = list.revs.as_slice() else { return Err(Error::unsupported("multiple show objects")) };
        let id = revision::resolve::<H>(ctx, arg)?.id;
        let replacements = single.then(|| ranges::replacements(ctx)).transpose()?;
        let Some((commit, bytes)) = crate::show::object(ctx, &store, id, arg, &opts.fmt.date, replacements.as_ref())?
        else {
            return Ok(ExitStatus::Success);
        };
        if single {
            page = Page::single(commit, bytes);
        } else {
            range.tips.push(commit);
        }
        list.walk.max_count = Some(1);
        list.walk.paths.clear();
    } else if let Some(history) = &mut history {
        for &arg in &list.revs {
            range.add(ctx, &store, history, arg)?;
        }
    }
    let (mut follow, mut skip, mut remaining) = if opts.follow {
        (list.walk.paths.pop(), std::mem::take(&mut list.walk.skip), list.walk.max_count.take().unwrap_or(usize::MAX))
    } else {
        (None, 0, usize::MAX)
    };
    let mut walk = if let Some(history) = &mut history {
        if !opts.show {
            list.filter(history, &store);
        }
        Some(history.excluding(&range.tips, &range.negative, list.walk)?)
    } else {
        None
    };
    let mut limit = 1;
    let mut first = true;
    let mut out = Vec::new();
    let mut patch = Vec::new();
    let mut note = Vec::new();
    let mut converted = Vec::new();
    // Empty --format= suppresses the entire heading, including the
    // separator before patch/stat output. --pretty=format: still separates.
    let heading = opts.fmt.style != b"tformat:";
    let mut widths = Vec::new();
    let abbreviate = opts.fmt.abbrev
        || opts.fmt.style == b"reference"
        || opts.fmt.custom().is_some_and(|s| s.windows(2).any(|p| p == b"%h"));
    while remaining != 0 {
        if let Some(walk) = &mut walk
            && !walk.read_page(Need::Bodies, limit, &mut page)?
        {
            break;
        }
        let initial = first;
        limit = 32;
        out.clear();
        if abbreviate {
            widths.resize(page.ids().len(), 0);
            store.abbreviations(page.ids(), minimum, &mut widths)?;
        }
        for (ordinal, (id, raw)) in page.bodies().enumerate() {
            let original = Commit::<H>::parse(raw)?;
            let encoding = original.encoding();
            let bytes = opts.encoding.convert(encoding, raw, &mut converted)?;
            let commit = if std::ptr::eq(raw, bytes) { original } else { Commit::<H>::parse(bytes)? };
            let raw = bytes;
            let mut parents = commit.parents();
            let parent = parents.next();
            let merge = parents.next().is_some();
            if let Some(path) = &mut follow
                && let Some(diff) = &opts.diff
            {
                patch.clear();
                if merge || !diff.render_follow(&store, minimum, parent, commit.tree, &mut patch, Some(path))? {
                    continue;
                }
                if skip > 0 {
                    skip = skip.saturating_sub(1);
                    continue;
                }
            }
            if !first && (opts.fmt.multiline() || opts.fmt.separator) {
                out.push(opts.term);
            }
            note.clear();
            for source in &notes {
                source.append(&store, id, opts.fmt.custom().is_some(), &mut note_buf, &mut note)?;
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
                notes: &note,
            };
            if heading {
                entry.render(&opts.fmt, &mut out)?;
                if !opts.fmt.multiline() && !opts.fmt.separator {
                    out.push(opts.term);
                }
            }
            if let Some(diff) = &opts.diff
                && (!merge || opts.show)
            {
                if opts.show && merge {
                    patch.clear();
                    diff.merge(&store, minimum, &entry.commit, &mut patch)?;
                } else if follow.is_none() {
                    patch.clear();
                    diff.render(&store, minimum, parent, entry.commit.tree, &mut patch)?;
                }
                if !patch.is_empty() || opts.show && merge {
                    if heading && !merge && opts.fmt.style != b"oneline" && diff.stat_patch() {
                        out.extend_from_slice(b"---\n");
                    } else if heading && (opts.fmt.style != b"oneline" || merge) {
                        out.push(b'\n');
                    }
                    out.extend_from_slice(&patch);
                }
            }
            first = false;
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                break;
            }
        }
        ctx.out.write_all(&out).map_err(output_error)?;
        if initial {
            ctx.out.flush().map_err(output_error)?;
        }
        if single {
            break;
        }
    }
    #[cfg(test)]
    tests::READS.set(history.as_ref().map_or(0, fori_history::History::object_reads));
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests;
