use crate::{
    Context, ExitStatus,
    diff_tree::LogDiff,
    output_error,
    pretty::{Entry, Format},
    ranges,
    rev_list::Listing,
    revision,
};
use fori_core::{Error, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Page, Peel, peel};
use fori_odb::ObjectStore;
use std::{collections::HashMap, ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, false)
}
pub(crate) fn show(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, true)
}
fn dispatch(ctx: &mut Context<'_>, args: &[OsString], show: bool) -> Result<ExitStatus> {
    let mut walk = Vec::new();
    let mut diff = Vec::new();
    let mut fmt = Format::default();
    let mut minimum = None;
    let mut notes = None;
    let mut no_patch = false;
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
            b"--oneline" => {
                fmt.style = b"oneline".to_vec();
                fmt.abbrev = true;
            }
            b"--abbrev-commit" => fmt.abbrev = true,
            b"--no-abbrev-commit" => fmt.abbrev = false,
            b"--no-decorate" | b"--decorate=no" | b"--decorate=auto" => fmt.decorate = false,
            b"--decorate" | b"--decorate=short" | b"--decorate=full" => {
                fmt.decorate = true;
                fmt.full = arg == b"--decorate=full";
            }
            b"--notes" => notes = Some(true),
            b"--no-notes" => notes = Some(false),
            b"--no-color" | b"--color=never" | b"--color=auto" => {}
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
            b"-w" | b"-b" | b"--no-renames" | b"--full-index" | [b'-', b'M' | b'C', ..] => diff.push(a.clone()),
            _ if arg.starts_with(b"--abbrev=") => {
                minimum = Some(revision::number(arg.strip_prefix(b"--abbrev=").unwrap_or_default())?.max(4))
            }
            _ if arg.starts_with(b"--date=") => fmt.date = arg.strip_prefix(b"--date=").unwrap_or_default().to_vec(),
            _ if arg.starts_with(b"--pretty=") || arg.starts_with(b"--format=") => {
                let value = arg.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                fmt.separator = value.starts_with(b"format:");
                fmt.style = if value.starts_with(b"format:")
                    || value.starts_with(b"tformat:")
                    || matches!(
                        value,
                        b"oneline" | b"medium" | b"short" | b"full" | b"fuller" | b"raw" | b"reference" | b"email"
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
    if list.count || list.sides {
        return Err(Error::unsupported("log count or sides"));
    }
    let diff = if !no_patch && (output || show) { Some(LogDiff::parse(ctx, &diff)?) } else { None };
    let opts = Options {
        show,
        minimum,
        diff,
        notes: notes.unwrap_or(fmt.style.is_empty() || fmt.custom().is_some_and(|p| p.windows(2).any(|s| s == b"%N"))),
        fmt,
        term: if zero { 0 } else { b'\n' },
    };
    match ctx.repo.layout.format {
        fori_core::Format::Sha1 => print::<Sha1>(ctx, list, opts),
        fori_core::Format::Sha256 => print::<Sha256>(ctx, list, opts),
    }
}
struct Options {
    show: bool,
    minimum: Option<usize>,
    diff: Option<LogDiff>,
    notes: bool,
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
            let names = map.entry(id).or_default();
            let mut label = Vec::new();
            if tag {
                label.extend_from_slice(b"tag: ");
            }
            if head.name == row.name {
                label.extend_from_slice(b"HEAD -> ");
            }
            label.extend_from_slice(short);
            if !names.is_empty() {
                label.extend_from_slice(b", ");
                label.extend_from_slice(names);
            }
            *names = label;
        }
        Ok(())
    })?;
    if let Some(id) = head.id {
        let names = map.entry(id).or_default();
        if let Some(i) = names.windows(8).position(|w| w == b"HEAD -> ") {
            if i > 0 {
                let (left, right) = names.split_at(i);
                let mut parts = right.splitn(2, |&b| b == b',');
                let mut new = parts.next().unwrap_or_default().to_vec();
                new.extend_from_slice(b", ");
                new.extend_from_slice(left.strip_suffix(b", ").unwrap_or(left));
                if let Some(tail) = parts.next() {
                    new.push(b',');
                    new.extend_from_slice(tail);
                }
                *names = new;
            }
        } else {
            let mut new = b"HEAD".to_vec();
            if !names.is_empty() {
                new.extend_from_slice(b", ");
                new.extend_from_slice(names);
            }
            *names = new;
        }
    }
    Ok(map)
}

fn print<H: HashKind>(ctx: &mut Context<'_>, mut list: Listing<'_>, opts: Options) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let minimum = match opts.minimum {
        Some(n) => n,
        None => revision::minimum(&ctx.repo.config, &store)?,
    };
    let names = decorations(ctx, &store, &opts.fmt)?;
    let notes = if opts.notes {
        revision::refs::<H>(&ctx.repo.layout)?.resolve(fori_refs::RefName::new(b"refs/notes/commits")?)?.id
    } else {
        None
    };
    if list.revs.is_empty() {
        list.revs.push(b"HEAD");
    }
    let mut range = ranges::Range::default();
    if opts.show {
        let [arg] = list.revs.as_slice() else { return Err(Error::unsupported("multiple show objects")) };
        let id = revision::resolve::<H>(ctx, arg)?.id;
        let Some(commit) = crate::show::object(ctx, &store, id, arg, &opts.fmt.date)? else {
            return Ok(ExitStatus::Success);
        };
        range.tips.push(commit);
        list.walk.max_count = Some(1);
        list.walk.paths.clear();
    } else {
        for arg in list.revs {
            range.add(ctx, &store, &mut history, arg)?;
        }
    }
    let mut walk = history.excluding(&range.tips, &range.negative, list.walk)?;
    let mut page = Page::default();
    let mut limit = 1;
    let mut first = true;
    let mut out = Vec::new();
    let mut patch = Vec::new();
    let mut note = Vec::new();
    while walk.read_page(Need::Bodies, limit, &mut page)? {
        let initial = first;
        limit = 32;
        out.clear();
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if !first && (opts.fmt.multiline() || opts.fmt.separator) {
                out.push(opts.term);
            }
            let mut parents = commit.parents();
            let parent = parents.next();
            let merge = parents.next().is_some();
            note.clear();
            if let Some(root) = notes {
                crate::show::note(&store, root, id, &mut note)?;
            }
            let entry = Entry {
                id,
                commit,
                raw,
                store: &store,
                minimum,
                refs: names.get(&id).map(Vec::as_slice).unwrap_or_default(),
                notes: &note,
            };
            entry.render(&opts.fmt, &mut out)?;
            if !opts.fmt.multiline() && !opts.fmt.separator {
                out.push(opts.term);
            }
            if let Some(diff) = &opts.diff
                && (!merge || opts.show)
            {
                patch.clear();
                diff.render(&store, minimum, parent, entry.commit.tree, &mut patch)?;
                if opts.show && merge && patch.starts_with(b"diff --git ") {
                    return Err(Error::unsupported("combined merge patch"));
                }
                if !patch.is_empty() {
                    if opts.fmt.style != b"oneline" {
                        out.push(b'\n');
                    }
                    out.extend_from_slice(&patch);
                }
            }
            first = false;
        }
        ctx.out.write_all(&out).map_err(output_error)?;
        if initial {
            ctx.out.flush().map_err(output_error)?;
        }
    }
    #[cfg(test)]
    tests::READS.set(history.object_reads());
    Ok(ExitStatus::Success)
}

#[cfg(test)]
mod tests;
