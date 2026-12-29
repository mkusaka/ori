use crate::{Context, ExitStatus, output_error, revision, signature};
use fori_core::{Error, Format, HashKind, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_history::{Commit, Tag};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn commit(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, ObjectKind::Commit)
}

pub(crate) fn tag(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, ObjectKind::Tag)
}

fn run(ctx: &mut Context<'_>, args: &[OsString], kind: ObjectKind) -> Result<ExitStatus> {
    let mut verbose = false;
    let mut names = Vec::new();
    let mut flags = true;
    for arg in args {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-v" | b"--verbose" if flags => verbose = true,
            b"--no-verbose" if flags => verbose = false,
            b"--no-raw" if flags => (),
            b"--raw" if flags => return Err(Error::unsupported("raw signature status")),
            arg if flags && kind == ObjectKind::Tag && (arg == b"--format" || arg.starts_with(b"--format=")) => {
                return Err(Error::unsupported("verify-tag --format"));
            }
            arg if flags && arg.starts_with(b"-") => return Ok(ExitStatus::Usage),
            name => names.push(name),
        }
    }
    if names.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    signature::check_verification(ctx)?;
    match ctx.repo.layout.format {
        Format::Sha1 => verify::<Sha1>(ctx, &names, kind, verbose),
        Format::Sha256 => verify::<Sha256>(ctx, &names, kind, verbose),
    }
}

fn verify<H: HashKind>(ctx: &mut Context<'_>, names: &[&[u8]], kind: ObjectKind, verbose: bool) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    // Resolve unsupported revision syntax before any verifier runs.
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        ids.push(match revision::resolve::<H>(ctx, name) {
            Ok(revision) => Some(revision.id),
            Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => return Err(e),
            Err(_) => None,
        });
    }
    let mut raw = Vec::new();
    let mut status = ExitStatus::Success;
    for (name, id) in names.iter().zip(ids) {
        let name = String::from_utf8_lossy(name);
        let Some(id) = id else {
            let _ = writeln!(io::stderr(), "error: {} '{name}' not found.", kind.name());
            status = ExitStatus::Failure;
            continue;
        };
        let Ok(actual) = objects.read(&id, &mut raw) else {
            let _ = writeln!(io::stderr(), "error: {name}: unable to read file.");
            status = ExitStatus::Failure;
            continue;
        };
        if actual != kind {
            let _ = writeln!(
                io::stderr(),
                "error: {name}: cannot verify a non-{} object of type {}.",
                kind.name(),
                actual.name()
            );
            status = ExitStatus::Failure;
            continue;
        }
        let valid = if kind == ObjectKind::Tag {
            verify_tag::<H>(ctx, &raw, verbose)
        } else {
            verify_commit::<H>(ctx, &raw, verbose)
        };
        match valid {
            Ok(true) => (),
            Ok(false) => status = ExitStatus::Failure,
            Err(e) if matches!(e.reason(), Reason::Invalid(_) | Reason::Corrupt(_)) => {
                let _ = writeln!(io::stderr(), "error: {e}");
                status = ExitStatus::Failure;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(status)
}

fn verify_tag<H: HashKind>(ctx: &mut Context<'_>, raw: &[u8], verbose: bool) -> Result<bool> {
    let tag = Tag::<H>::parse(raw)?;
    let offset = tag.signatures().find(|(_, span)| span.end == raw.len()).map_or(raw.len(), |(_, span)| span.start);
    let (payload, armor) = raw.split_at_checked(offset).ok_or_else(|| Error::corrupt("tag signature range"))?;
    if verbose {
        ctx.out.write_all(payload).map_err(output_error)?;
    }
    if armor.is_empty() {
        let _ = writeln!(io::stderr(), "error: no signature found");
        return Ok(false);
    }
    signature::verify(ctx, payload, armor, tag.time)
}

fn verify_commit<H: HashKind>(ctx: &mut Context<'_>, raw: &[u8], verbose: bool) -> Result<bool> {
    let commit = Commit::<H>::parse(raw)?;
    let mut payload = Vec::new();
    let mut armor = Vec::new();
    split_commit(&commit, raw, &mut payload, &mut armor)?;
    if armor.is_empty() {
        return Ok(false);
    }
    if verbose {
        ctx.out.write_all(&payload).map_err(output_error)?;
    }
    signature::verify(ctx, &payload, &armor, commit.time)
}

fn split_commit<H: HashKind>(
    commit: &Commit<'_, H>,
    raw: &[u8],
    payload: &mut Vec<u8>,
    armor: &mut Vec<u8>,
) -> Result<()> {
    let mut start = 0;
    // Neither hash's signature header belongs to the signed payload.
    for (format, range) in commit.signatures() {
        payload.extend_from_slice(raw.get(start..range.start).ok_or_else(|| Error::corrupt("signature position"))?);
        start = range.end;
        if format == H::FORMAT {
            let header = raw.get(range).ok_or_else(|| Error::corrupt("signature range"))?;
            for line in header.split_inclusive(|&c| c == b'\n') {
                let value = line.splitn(2, |&b| b == b' ').nth(1).ok_or_else(|| Error::corrupt("signature line"))?;
                armor.extend_from_slice(value);
            }
        }
    }
    payload.extend_from_slice(raw.get(start..).ok_or_else(|| Error::corrupt("signature range"))?);
    Ok(())
}
