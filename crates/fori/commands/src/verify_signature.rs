pub(crate) use crate::for_each_ref::format::VerifiedFormat;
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
    let mut raw_status = false;
    let mut names = Vec::new();
    let mut flags = true;
    let mut spec = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-v" | b"--verbose" if flags => verbose = true,
            b"--no-verbose" if flags => verbose = false,
            b"--no-raw" if flags => raw_status = false,
            b"--raw" if flags => raw_status = true,
            arg if flags && kind == ObjectKind::Tag && (arg == b"--format" || arg.starts_with(b"--format=")) => {
                spec = Some(
                    arg.strip_prefix(b"--format=")
                        .or_else(|| args.next().map(|s| s.as_bytes()))
                        .ok_or_else(|| Error::invalid("missing format"))?,
                );
            }
            arg if flags && arg.starts_with(b"-") => return Ok(ExitStatus::Usage),
            name => names.push(name),
        }
    }
    if names.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let mut format = spec.map(VerifiedFormat::parse).transpose()?;
    match ctx.repo.layout.format {
        Format::Sha1 => verify::<Sha1>(ctx, &names, kind, verbose, raw_status, format.as_mut()),
        Format::Sha256 => verify::<Sha256>(ctx, &names, kind, verbose, raw_status, format.as_mut()),
    }
}

fn verify<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    kind: ObjectKind,
    verbose: bool,
    raw_status: bool,
    mut format: Option<&mut VerifiedFormat<'_>>,
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    // The logical ID is still used for formatting, but a signature must
    // cover the bytes Git actually reads, including a replacement.
    let replacements = crate::ranges::replacements::<H>(ctx)?;
    // Resolve unsupported revision syntax before any verifier runs.
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        ids.push(match revision::resolve::<H>(ctx, name) {
            Ok(revision) => Some((revision.id, replacements.resolve(revision.id)?)),
            Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => return Err(e),
            Err(_) => None,
        });
    }
    let mut raw = Vec::new();
    let mut status = ExitStatus::Success;
    let mut checked = false;
    for (&input, id) in names.iter().zip(ids) {
        let name = String::from_utf8_lossy(input);
        let Some((id, physical)) = id else {
            let _ = writeln!(io::stderr(), "error: {} '{name}' not found.", kind.name());
            status = ExitStatus::Failure;
            continue;
        };
        let Ok(actual) = objects.read(&physical, &mut raw) else {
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
            if !checked {
                checked = check_tag_config::<H>(ctx, &raw)?;
            }
            verify_tag(ctx, &raw, verbose, raw_status, input, id, format.as_deref_mut())
        } else {
            let mut payload = Vec::new();
            let mut armor = Vec::new();
            match Commit::<H>::parse(&raw).and_then(|commit| {
                split_commit(&commit, &raw, &mut payload, &mut armor)?;
                Ok(commit.time)
            }) {
                Err(e) => Err(e),
                Ok(_) if armor.is_empty() => Ok(false),
                Ok(time) => {
                    // Config and unknown armor are fatal before any verbose output.
                    if !checked {
                        signature::check_verification(ctx)?;
                        checked = true;
                    }
                    signature::check_armor(&armor)?;
                    if verbose {
                        ctx.out.write_all(&payload).map_err(output_error)?;
                    }
                    signature::verify_status(ctx, &payload, &armor, time, raw_status, &mut io::stderr())
                        .or_else(unavailable)
                }
            }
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

// A missing verifier fails this object, not the whole list. Never downgrade
// failures reading the object, writing detached data or reporting results.
fn unavailable(error: Error) -> Result<bool> {
    if let Reason::Io { action: "start", source, .. } = error.reason()
        && matches!(source.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied)
    {
        let _ = writeln!(io::stderr(), "error: {error}");
        return Ok(false);
    }
    Err(error)
}

pub(crate) fn split_tag<'a, H: HashKind>(
    tag: &Tag<'_, H>,
    raw: &'a [u8],
    unsigned: &'a mut Vec<u8>,
) -> Result<(&'a [u8], &'a [u8])> {
    // A compatibility-hash signature is a folded header, not part of the
    // detached signature's payload (Git parse_signature/remove_signature).
    let invalid = || Error::corrupt("tag signature range");
    let mut offset = raw.len();
    unsigned.clear();
    let mut start = 0;
    for (_, span) in tag.signatures() {
        if span.end == raw.len() {
            offset = span.start;
            break;
        }
        unsigned.extend_from_slice(raw.get(start..span.start).ok_or_else(invalid)?);
        start = span.end;
    }
    let (body, armor) = raw.split_at_checked(offset).ok_or_else(invalid)?;
    let payload = if start == 0 {
        body
    } else {
        unsigned.extend_from_slice(body.get(start..).ok_or_else(invalid)?);
        unsigned.as_slice()
    };
    Ok((payload, armor))
}

// Leave malformed tags to the caller's per-object error handling.
pub(crate) fn check_tag_config<H: HashKind>(ctx: &Context<'_>, raw: &[u8]) -> Result<bool> {
    if !Tag::<H>::parse(raw).is_ok_and(|tag| tag.signatures().any(|(_, span)| span.end == raw.len())) {
        return Ok(false);
    }
    signature::check_verification(ctx)?;
    Ok(true)
}

pub(crate) fn verify_tag<H: HashKind>(
    ctx: &mut Context<'_>,
    raw: &[u8],
    verbose: bool,
    raw_status: bool,
    name: &[u8],
    id: fori_core::Id<H>,
    format: Option<&mut VerifiedFormat<'_>>,
) -> Result<bool> {
    let tag = Tag::<H>::parse(raw)?;
    let mut unsigned = Vec::new();
    let (payload, armor) = split_tag(&tag, raw, &mut unsigned)?;
    if verbose {
        ctx.out.write_all(payload).map_err(output_error)?;
    }
    if armor.is_empty() {
        let _ = writeln!(io::stderr(), "error: no signature found");
        return Ok(false);
    }
    if let Some(format) = format {
        if !signature::verify_to(ctx, payload, armor, tag.time, &mut io::sink()).or_else(unavailable)? {
            return Ok(false);
        }
        ctx.line(&format.render(name, id, &tag)?)?;
        Ok(true)
    } else if raw_status {
        signature::verify_status(ctx, payload, armor, tag.time, true, &mut io::stderr()).or_else(unavailable)
    } else {
        signature::verify(ctx, payload, armor, tag.time).or_else(unavailable)
    }
}

pub(crate) fn split_commit<H: HashKind>(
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
