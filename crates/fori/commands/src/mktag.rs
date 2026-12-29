use crate::{Context, ExitStatus, ranges};
use fori_core::{Error, Format, HashKind, Id, ObjectHasher, ObjectKind, Result, Sha1, Sha256};
use fori_odb::{Fsck, FsckScope};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut strict = true;
    for arg in args {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => break,
            b"-h" | b"--help-all" => return crate::help::usage(ctx.out, b"mktag"),
            [b'-', b'-', option @ ..] => {
                let name = option.split(|&b| b == b'=').next().unwrap_or_default();
                if name == b"no-" {
                    eprintln!("error: ambiguous option: no- (could be --no-strict or --no-strict)");
                    return crate::help::usage_error(b"mktag");
                }
                strict = if b"strict".starts_with(name) {
                    true
                } else if b"no-strict".starts_with(name) {
                    false
                } else {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                    return crate::help::usage_error(b"mktag");
                };
                if name != option {
                    let option = if strict { "strict" } else { "no-strict" };
                    eprintln!("error: option `{option}' takes no value");
                    return Ok(ExitStatus::Usage);
                }
            }
            [b'-', flag, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
                return crate::help::usage_error(b"mktag");
            }
            _ => (),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => create::<Sha1>(ctx, strict),
        Format::Sha256 => create::<Sha256>(ctx, strict),
    }
}

fn create<H: HashKind>(ctx: &mut Context<'_>, strict: bool) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let replacements = ranges::replacements::<H>(ctx)?;
    let mut policy = Fsck::default();
    for name in ["extraheaderentry", "badtagname", "missingtaggerentry"] {
        policy.set(name, if strict { "error" } else { "warn" })?;
    }
    // mktag promotes even explicit warnings in strict mode, unlike ordinary fsck.
    let entries = ctx.repo.config.entries().map(|(_, key, value)| {
        if strict && key.starts_with(b"fsck.") && key != b"fsck.skiplist" && value == Some(b"warn") {
            (key, Some(b"error".as_slice()))
        } else {
            (key, value)
        }
    });
    policy.configure::<H>(FsckScope::Local, &ctx.cwd, entries)?;
    let mut raw = Vec::new();
    io::stdin().lock().read_to_end(&mut raw).map_err(|e| Error::io("read tag", "stdin", e))?;
    let checked = policy.inspection::<H>(true).check(&Id::null(), ObjectKind::Tag, &raw, |target, expected| {
        let actual = replacements.resolve(target)?;
        let (kind, size) = objects.header(&actual)?;
        if kind != expected {
            return Err(Error::invalid(format!(
                "object '{target}' tagged as '{}', but is a '{}' type",
                expected.name(),
                kind.name()
            )));
        }
        let mut digest = Digest(ObjectHasher::<H>::new(kind, size));
        if objects.stream(&actual, &mut digest)? != kind || digest.0.finish()? != actual {
            return Err(Error::corrupt("invalid tag target"));
        }
        Ok(())
    });
    if let Err(err) = checked {
        if matches!(err.reason(), fori_core::Reason::Corrupt(_)) {
            let _ = writeln!(
                io::stderr(),
                "error: tag input does not pass fsck: {}",
                fori_odb::Inspection::<H>::diagnostic(&err, &raw)
            );
            return Err(Error::invalid("tag on stdin did not pass our strict fsck check"));
        }
        return Err(err);
    }
    let id = objects.write(ObjectKind::Tag, &raw)?;
    ctx.line(id.hex().as_bytes())?;
    Ok(ExitStatus::Success)
}

// A tag may point to a blob much larger than the tag itself.
struct Digest<H: HashKind>(ObjectHasher<H>);

impl<H: HashKind> Write for Digest<H> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
