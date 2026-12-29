//! Replacement names always refer to the original object, even when its
//! current replacement has another type. Read headers from the raw store.
use crate::{Context, ExitStatus, effects::refs, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, Reason, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

mod graft;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Write,
    Edit,
    Graft,
    Convert,
    List,
    Delete,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut iter = args.iter().map(|a| a.as_bytes());
    let mut force = false;
    let mut mode = Mode::Write;
    let mut names = Vec::new();
    let mut format = None;
    while let Some(arg) = iter.next() {
        match arg {
            b"--" => {
                names.extend(iter);
                break;
            }
            b"-l"
            | b"--list"
            | b"-d"
            | b"--delete"
            | b"-g"
            | b"--graft"
            | b"-e"
            | b"--edit"
            | b"--convert-graft-file" => {
                let next = match arg {
                    b"--convert-graft-file" => Mode::Convert,
                    b"-e" | b"--edit" => Mode::Edit,
                    b"-l" | b"--list" => Mode::List,
                    b"-g" | b"--graft" => Mode::Graft,
                    _ => Mode::Delete,
                };
                if mode != Mode::Write && mode != next {
                    return Ok(ExitStatus::Usage);
                }
                mode = next;
            }
            b"-f" | b"--force" => force = true,
            b"--no-force" => force = false,
            b"--format" => {
                let Some(value) = iter.next() else { return Ok(ExitStatus::Usage) };
                format = Some(value);
            }
            a if a.starts_with(b"--format=") => format = a.strip_prefix(b"--format="),
            a if a.starts_with(b"-") => return Err(Error::unsupported("replace option")),
            a => names.push(a),
        }
    }
    if names.is_empty() && mode == Mode::Write {
        mode = Mode::List;
    }
    if (force && !matches!(mode, Mode::Write | Mode::Graft | Mode::Edit | Mode::Convert))
        || (format.is_some() && mode != Mode::List)
    {
        return Ok(ExitStatus::Usage);
    }
    let base = ctx.repo.local_env("GIT_REPLACE_REF_BASE");
    let prefix = base.as_deref().map(OsStrExt::as_bytes).unwrap_or(b"refs/replace/");
    if !prefix.starts_with(b"refs/") || !prefix.ends_with(b"/") {
        return Err(Error::unsupported("replacement namespace"));
    }
    let opts = Options { prefix, force, mode, names: &names, format: format.unwrap_or_default() };
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts),
        Format::Sha256 => execute::<Sha256>(ctx, opts),
    }
}

struct Options<'a> {
    prefix: &'a [u8],
    force: bool,
    mode: Mode,
    names: &'a [&'a [u8]],
    format: &'a [u8],
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    match (opts.mode, opts.names) {
        (Mode::Convert, []) => graft::convert(ctx, &*refs, opts),
        (Mode::List, [] | [_]) => list(ctx, &*refs, opts),
        (Mode::Delete, [_, ..]) => delete(ctx, &*refs, opts),
        (Mode::Write, [object, replacement]) => {
            let Some(old) = resolve::<H>(ctx, object)? else { return Ok(ExitStatus::Negative) };
            let Some(new) = resolve::<H>(ctx, replacement)? else { return Ok(ExitStatus::Negative) };
            let store = ctx.objects::<H>()?;
            if !opts.force {
                let a = store.header(&old)?.0;
                let b = store.header(&new)?.0;
                if a != b {
                    eprintln!(
                        "error: Objects must be of the same type.\n'{}' points to a replaced object of type '{}'\nwhile '{}' points to a replacement object of type '{}'.",
                        String::from_utf8_lossy(object),
                        a.name(),
                        String::from_utf8_lossy(replacement),
                        b.name()
                    );
                    return Ok(ExitStatus::Negative);
                }
            }
            install(ctx, &*refs, opts, old, Some(new), None)
        }
        (Mode::Edit, [object]) => {
            let Some(old) = resolve::<H>(ctx, object)? else { return Ok(ExitStatus::Negative) };
            install(ctx, &*refs, opts, old, None, None)
        }
        (Mode::Graft, [source, parents @ ..]) => {
            let Some(graft::Graft { old, body }) = graft::prepare::<H>(ctx, source, parents)? else {
                return Ok(ExitStatus::Negative);
            };
            let new = fori_core::hash_object::<H>(fori_core::ObjectKind::Commit, &body)?;
            if old == new {
                eprintln!("error: new commit is the same as the old one: '{}'", old);
                return Ok(ExitStatus::Negative);
            }
            install(ctx, &*refs, opts, old, Some(new), Some(&body))
        }
        _ => Ok(ExitStatus::Usage),
    }
}

fn delete<H: HashKind>(ctx: &mut Context<'_>, refs: &dyn RefStore<H>, opts: Options<'_>) -> Result<ExitStatus> {
    // Resolve everything before the first transaction. A later revision
    // expression could depend on a replacement we just removed.
    let mut planned = Vec::with_capacity(opts.names.len());
    let mut seen = std::collections::HashSet::new();
    for &arg in opts.names {
        let old = if opts.names.len() == 1 {
            let Some(id) = resolve::<H>(ctx, arg)? else { return Ok(ExitStatus::Failure) };
            id
        } else {
            Id::<H>::from_hex(arg).ok_or_else(|| Error::unsupported("multiple replacement deletions by revision"))?
        };
        if !seen.insert(old) {
            return Err(Error::unsupported("repeated replacement deletion"));
        }
        let full = [opts.prefix, old.hex().as_str().as_bytes()].concat();
        let previous = current(refs, RefName::new(&full)?)?;
        planned.push((old, full, previous));
    }
    // Git exposes one reference transaction per name, including to hooks.
    let mut status = ExitStatus::Success;
    for (old, full, previous) in planned {
        let Some(previous) = previous else {
            eprintln!("error: replace ref '{old}' not found");
            status = ExitStatus::Failure;
            continue;
        };
        let edit = Edit {
            name: RefName::new(&full)?,
            expected: Expected::Id(previous),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        };
        refs::publish(ctx, refs, &[edit], false)?;
        writeln!(ctx.out, "Deleted replace ref '{old}'").map_err(output_error)?;
    }
    Ok(status)
}

fn install<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    opts: Options<'_>,
    old: Id<H>,
    new: Option<Id<H>>,
    body: Option<&[u8]>,
) -> Result<ExitStatus> {
    let full = [opts.prefix, old.hex().as_str().as_bytes()].concat();
    let name = RefName::new(&full)?;
    let expected = match current(refs, name)? {
        None => Expected::Missing,
        Some(id) if opts.force => Expected::Id(id),
        Some(_) => {
            eprintln!("error: replace ref '{}' already exists", String::from_utf8_lossy(&full));
            return Ok(ExitStatus::Negative);
        }
    };
    let committer = ctx.repo.config.reflog_ident()?;
    refs::log_policy(ctx)?;
    let edited;
    let (new, body) = if let Some(new) = new {
        (new, body)
    } else {
        let mut raw = Vec::new();
        let kind = ctx.objects::<H>()?.read(&old, &mut raw)?;
        if kind != fori_core::ObjectKind::Commit {
            return Err(Error::unsupported("replace --edit non-commit"));
        }
        edited = crate::config::editor::edit(ctx, "REPLACE_EDITOBJ", &raw)?;
        fori_history::Commit::<H>::parse(&edited)?;
        let new = fori_core::hash_object::<H>(kind, &edited)?;
        if new == old {
            eprintln!("error: new object is the same as the old one: '{old}'");
            return Ok(ExitStatus::Negative);
        }
        (new, Some(edited.as_slice()))
    };
    let edit = Edit { name, expected, change: Change::Set(new), follow: Follow::NoDeref, message: b"" };
    if let Some(body) = body {
        ctx.objects::<H>()?.write(fori_core::ObjectKind::Commit, body)?;
    }
    refs::publish_as(ctx, refs, &[edit], &committer)?;
    Ok(ExitStatus::Success)
}

fn current<H: HashKind>(refs: &dyn RefStore<H>, name: RefName<'_>) -> Result<Option<Id<H>>> {
    match refs.read(name)? {
        None => Ok(None),
        Some(Target::Direct(id, _)) => Ok(Some(id)),
        Some(Target::Symbolic(_)) => Err(Error::unsupported("symbolic replacement")),
    }
}

fn resolve<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<Option<Id<H>>> {
    match revision::original::<H>(ctx, name) {
        Ok(value) => Ok(Some(value.id)),
        Err(e) if matches!(e.reason(), Reason::Invalid(_)) => {
            eprintln!("error: failed to resolve '{}' as a valid ref", String::from_utf8_lossy(name));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, refs: &dyn RefStore<H>, opts: Options<'_>) -> Result<ExitStatus> {
    if !matches!(opts.format, b"" | b"short" | b"medium" | b"long") {
        eprintln!(
            "error: invalid replace format '{}'\nvalid formats are 'short', 'medium' and 'long'",
            String::from_utf8_lossy(opts.format)
        );
        return Ok(ExitStatus::Negative);
    }
    let pattern = opts.names.first().map(|p| fori_repo::Pattern::new(p, false, false));
    let store = ctx.objects::<H>()?;
    ranges::ref_pages(refs, opts.prefix, |page| {
        for row in page.rows() {
            let old = row.name.strip_prefix(opts.prefix).ok_or_else(|| Error::corrupt("replacement prefix"))?;
            if pattern.as_ref().is_some_and(|p| !p.matches(old)) {
                continue;
            }
            let hex = row.id.hex();
            match opts.format {
                b"long" => {
                    let id = Id::<H>::from_hex(old).ok_or_else(|| Error::invalid("invalid replacement name"))?;
                    let a = store.header(&id)?.0;
                    let b = store.header(&row.id)?.0;
                    ctx.out.write_all(old).map_err(output_error)?;
                    writeln!(ctx.out, " ({}) -> {} ({})", a.name(), hex.as_str(), b.name()).map_err(output_error)?;
                }
                b"medium" => {
                    ctx.out.write_all(old).map_err(output_error)?;
                    writeln!(ctx.out, " -> {}", hex.as_str()).map_err(output_error)?;
                }
                _ => ctx.line(old)?,
            }
        }
        Ok(())
    })?;
    Ok(ExitStatus::Success)
}
