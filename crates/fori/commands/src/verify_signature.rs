pub(crate) use crate::for_each_ref::format::VerifiedFormat;
use crate::{Context, ExitStatus, output_error, revision, signature};
use fori_core::{Error, Format, HashKind, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_history::{Commit, Tag};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn commit(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, ObjectKind::Commit)
}

pub(crate) fn tag(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run(ctx, args, ObjectKind::Tag)
}

fn usage(out: &mut dyn Write, kind: ObjectKind) -> Result<ExitStatus> {
    let command = if kind == ObjectKind::Tag { b"verify-tag".as_slice() } else { b"verify-commit" };
    let synopsis = crate::help::reserved_usage(command).expect("verification synopsis");
    writeln!(out, "{synopsis}\n\n    -v, --[no-]verbose    print {} contents\n    --[no-]raw            print raw gpg status output", kind.name()).map_err(output_error)?;
    if kind == ObjectKind::Tag {
        writeln!(out, "    --[no-]format <format>\n                          format to use for the output")
            .map_err(output_error)?;
    }
    writeln!(out).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn run(ctx: &mut Context<'_>, args: &[OsString], kind: ObjectKind) -> Result<ExitStatus> {
    use crate::options::{self, Argument, Flags};
    let options: &[&[u8]] = &[b"verbose", b"raw", b"format"];
    let options = if kind == ObjectKind::Tag { options } else { &options[..2] };
    let usage_error = || {
        usage(&mut io::stderr().lock(), kind)?;
        Ok(ExitStatus::Usage)
    };
    let mut verbose = false;
    let mut raw_status = false;
    let mut names = Vec::new();
    let mut spec = None;
    let mut args = Flags::with_dash_operand(args);
    loop {
        if args.path_typo(options) {
            return Ok(ExitStatus::Usage);
        }
        match args.next_with_end_of_options() {
            None => break,
            Some(Argument::Operand(name)) => names.push(name.as_bytes()),
            Some(Argument::Flag(b"v")) => verbose = true,
            Some(Argument::Flag(b"h" | b"--help-all")) => return usage(ctx.out, kind),
            Some(Argument::Flag([b'-', b'-', arg @ ..])) => {
                let Some((key, enabled)) = options::long_option(arg, options)? else { return usage_error() };
                let value = arg.splitn(2, |&b| b == b'=').nth(1);
                if value.is_some() && (!enabled || key != b"format") {
                    return options::no_value(key, enabled);
                }
                match key {
                    b"verbose" => verbose = enabled,
                    b"raw" => raw_status = enabled,
                    b"format" if !enabled => spec = None,
                    b"format" => {
                        let Some(value) = value.or_else(|| args.value()) else {
                            eprintln!("error: option `format' requires a value");
                            return Ok(ExitStatus::Usage);
                        };
                        spec = Some(value);
                    }
                    _ => unreachable!(),
                }
            }
            Some(Argument::Flag(flag)) => {
                eprintln!("error: unknown switch `{}'", String::from_utf8_lossy(flag));
                return usage_error();
            }
        }
    }
    if names.is_empty() {
        return usage_error();
    }
    let mut format = spec.map(VerifiedFormat::parse).transpose()?;
    let mut output = TagOutput::new(verbose, raw_status);
    let result = match ctx.repo.layout.format {
        Format::Sha1 => verify::<Sha1>(ctx, &names, kind, &mut output, format.as_mut()),
        Format::Sha256 => verify::<Sha256>(ctx, &names, kind, &mut output, format.as_mut()),
    };
    output.finish(ctx.out)?;
    result
}

fn verify<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    kind: ObjectKind,
    output: &mut TagOutput,
    mut format: Option<&mut VerifiedFormat<'_>>,
) -> Result<ExitStatus> {
    let (verbose, raw_status) = (output.verbose, output.raw_status);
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
            verify_tag(ctx, &raw, output, input, id, format.as_deref_mut())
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

// Git writes unsigned payloads directly, but signed output goes through
// stdio. Starting the next verifier flushes the previous partial block.
pub(crate) struct TagOutput {
    verbose: bool,
    raw_status: bool,
    pending: Vec<u8>,
    block: Option<usize>,
}

impl TagOutput {
    pub(crate) fn new(verbose: bool, raw_status: bool) -> Self {
        Self { verbose, raw_status, pending: Vec::new(), block: None }
    }

    pub(crate) fn finish(&mut self, out: &mut dyn Write) -> Result<()> {
        out.write_all(&self.pending).map_err(output_error)?;
        self.pending.clear();
        Ok(())
    }

    fn signed(&mut self, out: &mut dyn Write, bytes: &[u8]) -> Result<()> {
        // Stdio sizes the buffer once, even if a large write later grows the pipe.
        let block = *self.block.get_or_insert_with(|| {
            let stdout = io::stdout();
            if stdout.is_terminal() {
                return 0;
            }
            // shortcut: model Darwin and glibc buffering; revisit for other C runtimes.
            let limit = if cfg!(target_os = "macos") { 65536 } else { 8192 };
            rustix::fs::fstat(stdout)
                .ok()
                .and_then(|stat| usize::try_from(stat.st_blksize).ok())
                .filter(|&size| size != 0)
                .unwrap_or(limit)
                .min(limit)
        });
        let split = if block == 0 {
            bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
        } else {
            bytes.len() - bytes.len() % block
        };
        out.write_all(&bytes[..split]).map_err(output_error)?;
        self.pending.extend_from_slice(&bytes[split..]);
        Ok(())
    }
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
    output: &mut TagOutput,
    name: &[u8],
    id: fori_core::Id<H>,
    format: Option<&mut VerifiedFormat<'_>>,
) -> Result<bool> {
    let tag = Tag::<H>::parse(raw)?;
    let mut unsigned = Vec::new();
    let (payload, armor) = split_tag(&tag, raw, &mut unsigned)?;
    if armor.is_empty() {
        if output.verbose {
            ctx.out.write_all(raw).map_err(output_error)?;
        }
        let _ = writeln!(io::stderr(), "error: no signature found");
        return Ok(false);
    }
    output.finish(ctx.out)?;
    ctx.out.flush().map_err(output_error)?;
    let raw_status = output.raw_status;
    if format.is_none() && output.verbose {
        output.signed(ctx.out, payload)?;
    }
    if let Some(format) = format {
        if !signature::verify_to(ctx, payload, armor, tag.time, &mut io::sink()).or_else(unavailable)? {
            return Ok(false);
        }
        let mut line = format.render(name, id, &tag)?;
        line.push(b'\n');
        output.signed(ctx.out, &line)?;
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
