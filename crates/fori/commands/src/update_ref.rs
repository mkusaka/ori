//! Ref edits are validated here; expected values are checked by the backend under lock.
use crate::{Context, ExitStatus, effects::refs::publish, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

mod input;

#[derive(Default)]
struct Options<'a> {
    stdin: bool,
    nul: bool,
    delete: bool,
    immediate: bool,
    create_log: bool,
    quiet: bool,
    short: bool,
    message: &'a [u8],
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, false)
}

pub(crate) fn symbolic(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, true)
}

fn parse(ctx: &mut Context<'_>, args: &[OsString], sym: bool) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter().map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                opts.args.extend(args);
                break;
            }
            b"-d" => opts.delete = true,
            b"--delete" if sym => opts.delete = true,
            b"--short" if sym => opts.short = true,
            b"--no-recurse" if sym => opts.immediate = true,
            b"--recurse" if sym => opts.immediate = false,
            b"-q" | b"--quiet" if sym => opts.quiet = true,
            b"--no-deref" if !sym => opts.immediate = true,
            b"--create-reflog" if !sym => opts.create_log = true,
            b"--no-create-reflog" if !sym => opts.create_log = false,
            b"--no-no-deref" if !sym => opts.immediate = false,
            b"--stdin" if !sym => opts.stdin = true,
            b"-z" if !sym => opts.nul = true,
            b"--batch-updates" if !sym => {
                return Err(Error::unsupported("update-ref batch input"));
            }
            b"-m" => {
                let Some(reason) = args.next() else { return Ok(ExitStatus::Usage) };
                if reason.is_empty() {
                    return Err(Error::invalid("Refusing to perform update with empty message"));
                }
                opts.message = reason;
            }
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("reference option")),
            _ => opts.args.push(arg),
        }
    }
    if opts.nul && !opts.stdin {
        return Ok(ExitStatus::Usage);
    }
    match (ctx.repo.layout.format, sym) {
        (Format::Sha1, true) => symref::<Sha1>(ctx, opts),
        (Format::Sha256, true) => symref::<Sha256>(ctx, opts),
        (Format::Sha1, false) => direct::<Sha1>(ctx, opts),
        (Format::Sha256, false) => direct::<Sha256>(ctx, opts),
    }
}

fn direct<H: HashKind>(ctx: &Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if opts.stdin {
        return input::run::<H>(ctx, opts);
    }
    let (name, value, old) = match (opts.delete, opts.args.as_slice()) {
        (true, [name, rest @ ..]) if rest.len() <= 1 => (*name, None, rest.first()),
        (false, [name, value, rest @ ..]) if rest.len() <= 1 => (*name, Some(*value), rest.first()),
        _ => return Ok(ExitStatus::Usage),
    };
    let name = if opts.delete { RefName::for_deletion(name)? } else { RefName::new(name)? };
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let follow = if opts.immediate { Follow::NoDeref } else { Follow::Dereference };
    let change = match value {
        None => Change::Delete,
        Some(b"") => return Err(Error::invalid("not a valid SHA1")),
        Some(value) => {
            let id = revision::resolve::<H>(ctx, value)?.id;
            if id.is_null() { Change::Delete } else { Change::Set(id) }
        }
    };
    let expected = match old {
        None => Expected::Any,
        Some(value) => {
            let id = if value.is_empty() { fori_core::Id::null() } else { revision::resolve::<H>(ctx, value)?.id };
            if !id.is_null() {
                Expected::Id(id)
            } else if opts.delete {
                Expected::Any
            } else {
                Expected::Missing
            }
        }
    };
    let edit = Edit { name, expected, change, follow, message: opts.message };
    match publish(ctx, &*refs, &[edit], opts.create_log) {
        Err(e) if opts.delete => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg.starts_with("cannot lock ref '") || msg.contains("' exists; cannot create '")) =>
        {
            let name = String::from_utf8_lossy(name.as_bytes());
            Err(Error::invalid(format!("update_ref failed for ref '{name}': {e}")))
        }
        Err(e) if e.to_string().starts_with("Unable to create '") => {
            let name = String::from_utf8_lossy(name.as_bytes());
            Err(Error::invalid(format!("update_ref failed for ref '{name}': cannot lock ref '{name}': {e}")))
        }
        result => result.map(|()| ExitStatus::Success),
    }
}

fn symref<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let (name, target) = match opts.args.as_slice() {
        [name] => (*name, None),
        [name, target] if !opts.delete => (*name, Some(*target)),
        _ => return Ok(ExitStatus::Usage),
    };
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let reference = RefName::new(name)?;
    let change = if let Some(target) = target {
        if name == b"HEAD" && !target.starts_with(b"refs/") {
            return Err(Error::invalid("Refusing to point HEAD outside of refs/"));
        }
        Change::Symbolic(RefName::new(target)?)
    } else {
        let Some(Target::Symbolic(first)) = refs.read(reference)? else {
            let label = String::from_utf8_lossy(name);
            if opts.delete {
                return Err(Error::invalid(format!("Cannot delete {label}, not a symbolic ref")));
            }
            if opts.quiet {
                return Ok(ExitStatus::Failure);
            }
            return Err(Error::invalid(format!("ref {label} is not a symbolic ref")));
        };
        if !opts.delete {
            let dest = if opts.immediate { first } else { refs.resolve(reference)?.name };
            ctx.line(if opts.short { shorten(&*refs, &dest)? } else { &dest })?;
            return Ok(ExitStatus::Success);
        }
        if name == b"HEAD" {
            return Err(Error::invalid("deleting 'HEAD' is not allowed"));
        }
        Change::Delete
    };
    let edit =
        Edit { name: reference, expected: Expected::Any, change, follow: Follow::NoDeref, message: opts.message };
    match publish(ctx, &*refs, &[edit], false) {
        Ok(()) => Ok(ExitStatus::Success),
        Err(e) => {
            eprintln!("error: {e}");
            Ok(ExitStatus::Failure)
        }
    }
}

// Non-strict shortening checks only names that would win DWIM resolution.
fn shorten<'a, H: HashKind>(refs: &dyn RefStore<H>, target: &'a [u8]) -> Result<&'a [u8]> {
    let rules = [b"".as_slice(), b"refs/", b"refs/tags/", b"refs/heads/", b"refs/remotes/"];
    for (i, prefix) in rules.iter().enumerate().rev() {
        let Some(short) = target.strip_prefix(*prefix) else { continue };
        let mut ambiguous = false;
        for earlier in rules.iter().take(i) {
            let candidate = [*earlier, short].concat();
            if let Ok(name) = RefName::new(&candidate)
                && refs.resolve(name)?.id.is_some()
            {
                ambiguous = true;
                break;
            }
        }
        if !ambiguous {
            return Ok(short);
        }
    }
    Ok(target)
}
