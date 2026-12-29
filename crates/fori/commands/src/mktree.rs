use crate::{Context, ExitStatus, hash_object::unquote, output_error};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_diff::base_name_compare;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options {
    nul: bool,
    missing: bool,
    batch: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    for arg in args {
        match arg.as_bytes() {
            b"-z" => opts.nul = true,
            b"--missing" => opts.missing = true,
            b"--batch" => opts.batch = true,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => build::<Sha1>(ctx, opts),
        Format::Sha256 => build::<Sha256>(ctx, opts),
    }
}

struct Entry<H: HashKind> {
    mode: u32,
    id: Id<H>,
    name: Range<usize>,
}

fn parse<H: HashKind>(line: &[u8]) -> Result<(u32, ObjectKind, Id<H>, &[u8])> {
    let bad = || Error::invalid("invalid tree entry");
    let mut parts = line.splitn(2, |&b| b == b'\t');
    let mut fields = parts.next().ok_or_else(bad)?.split(|&b| b == b' ');
    let name = parts.next().ok_or_else(bad)?;
    let mode = fields
        .next()
        .and_then(|m| std::str::from_utf8(m).ok())
        .and_then(|m| u32::from_str_radix(m, 8).ok())
        .ok_or_else(bad)?;
    let kind = match mode & 0o170000 {
        0o040000 => ObjectKind::Tree,
        0o160000 => ObjectKind::Commit,
        _ => ObjectKind::Blob,
    };
    if fields.next() != Some(kind.name().as_bytes()) {
        return Err(Error::invalid("type does not match mode"));
    }
    let id = Id::parse(fields.next().ok_or_else(bad)?)?;
    if fields.next().is_some() {
        return Err(bad());
    }
    Ok((mode, kind, id, name))
}

fn build<H: HashKind>(ctx: &mut Context<'_>, opts: Options) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut reader = store.reader();
    let mut input = io::stdin().lock();
    let sep = if opts.nul { 0 } else { b'\n' };
    let mut line = Vec::new();
    let mut decoded = Vec::new();
    let mut names = Vec::new();
    let mut entries = Vec::new();
    let mut tree = Vec::new();
    loop {
        line.clear();
        let eof = input.read_until(sep, &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0;
        if line.last() == Some(&sep) {
            line.pop();
        }
        if !line.is_empty() {
            let (mode, kind, id, name) = parse::<H>(&line)?;
            let name = if opts.nul { name } else { unquote(name, &mut decoded)? };
            if name.contains(&b'/') {
                return Err(Error::invalid(format!("path {} contains slash", String::from_utf8_lossy(name))));
            }
            if name.contains(&0) {
                return Err(Error::invalid("invalid name in tree"));
            }
            match reader.header(&id) {
                Ok((actual, _)) if actual != kind => {
                    return Err(Error::invalid(format!(
                        "entry '{}' object {id} is a {} but specified type was ({})",
                        String::from_utf8_lossy(name),
                        actual.name(),
                        kind.name()
                    )));
                }
                Ok(_) => (),
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                    if !opts.missing && kind != ObjectKind::Commit {
                        return Err(Error::invalid(format!(
                            "entry '{}' object {id} is unavailable",
                            String::from_utf8_lossy(name)
                        )));
                    }
                }
                Err(e) => return Err(e),
            }
            let start = names.len();
            names.extend_from_slice(name);
            entries.push(Entry { mode, id, name: start..names.len() });
            continue;
        }
        if eof && opts.batch && entries.is_empty() {
            break;
        }
        if !eof && !opts.batch {
            return Err(Error::invalid("input format error: (blank line only valid in batch mode)"));
        }
        // All ranges come from consecutive appends above, not from input offsets.
        entries.sort_by(|a, b| base_name_compare(&names[a.name.clone()], a.mode, &names[b.name.clone()], b.mode));
        tree.clear();
        for entry in entries.drain(..) {
            write!(tree, "{:o} ", entry.mode).map_err(output_error)?;
            tree.extend_from_slice(&names[entry.name]);
            tree.push(0);
            tree.extend_from_slice(entry.id.as_bytes());
        }
        names.clear();
        let id = store.write(ObjectKind::Tree, &tree)?;
        ctx.line(id.hex().as_bytes())?;
        ctx.out.flush().map_err(output_error)?;
        if eof {
            break;
        }
    }
    Ok(ExitStatus::Success)
}
