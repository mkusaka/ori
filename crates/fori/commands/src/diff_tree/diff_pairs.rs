//! A raw diff supplies the queue directly. Keep the same patch and raw
//! renderers as diff-tree, including the order of copy and rename pairs.
use super::{Batches, Command, Output, Queue, Render, gitlinks, options::Options, queue::Pair};
use crate::{Context, ExitStatus, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_diff::Item;
use std::ffi::OsString;
use std::io::{self, BufRead, Read};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if !args.iter().take_while(|v| *v != "--").any(|v| v == "-z") {
        eprintln!("usage: working without -z is not supported");
        return Ok(ExitStatus::Usage);
    }
    if args.iter().skip_while(|v| *v != "--").nth(1).is_some() {
        eprintln!("usage: pathspec arguments not supported");
        return Ok(ExitStatus::Usage);
    }
    let mut args = args.to_vec();
    let mut format = false;
    for arg in &args {
        match arg.as_bytes() {
            b"--raw" | b"-p" | b"--patch" | b"--name-only" | b"--name-status" | b"--stat" | b"--numstat"
            | b"--shortstat" => format = true,
            b"--" | b"-z" | b"--no-abbrev" | b"--full-index" | b"--exit-code" | b"--quiet" => (),
            value if value.starts_with(b"--abbrev=") => (),
            value if value.starts_with(b"-") => return Err(Error::unsupported("diff-pairs option")),
            _ => {
                eprintln!("usage: revision arguments not allowed");
                return Ok(ExitStatus::Usage);
            }
        }
    }
    if !format {
        args.insert(0, OsString::from("-p"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, &args),
        Format::Sha256 => render::<Sha256>(ctx, &args),
    }
}

fn render<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (opts, _, paths) = Options::parse(ctx, args, Command::Tree)?;
    let store = ctx.objects::<H>()?;
    let minimum = match opts.abbrev {
        Some(n) if n != 0 => n,
        _ => revision::minimum(&ctx.repo.config, &store)?,
    };
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut output = Output {
        store: &store,
        opts: &opts,
        paths: &paths,
        batches: Batches::new(&store, minimum, opts.abbrev.is_none(), high),
        links: Some(gitlinks::Links::new(&ctx.repo, &ctx.overrides, Command::Tree)),
        queue: Queue::default(),
        render: Render::default(),
        out: ctx.out,
        header: None,
        changed: false,
    };
    let mut input = io::stdin().lock();
    let mut meta = Vec::new();
    loop {
        meta.clear();
        if !field(&mut input, &mut meta)? {
            break;
        }
        if meta.is_empty() {
            output.flush()?;
            output.out.write_all(&[0]).and_then(|()| output.out.flush()).map_err(output_error)?;
        } else {
            add(&mut output.queue, &meta, &mut input)?;
            if !opts.summary() && !(opts.patch && opts.names != super::Names::None) && output.queue.pairs.len() >= 64 {
                output.flush()?;
            }
        }
    }
    output.flush()?;
    Ok(if opts.exit && output.changed { ExitStatus::Failure } else { ExitStatus::Success })
}

fn field(input: &mut impl BufRead, out: &mut Vec<u8>) -> Result<bool> {
    let n = input.take(1 << 20).read_until(0, out).map_err(|e| Error::io("read diff pair", "stdin", e))?;
    if n == 0 {
        return Ok(false);
    }
    if out.pop() != Some(0) {
        return Err(Error::invalid("unterminated or oversized diff pair"));
    }
    Ok(true)
}
fn path(input: &mut impl BufRead, paths: &mut Vec<u8>) -> Result<Range<usize>> {
    let start = paths.len();
    if !field(input, paths)? {
        return Err(Error::invalid("got EOF while reading path"));
    }
    Ok(start..paths.len())
}
fn invalid() -> Error {
    Error::invalid("invalid raw diff input")
}
fn mode(text: &[u8]) -> Result<u32> {
    match text {
        b"000000" => Ok(0),
        b"100644" => Ok(0o100644),
        b"100755" => Ok(0o100755),
        b"120000" => Ok(0o120000),
        b"160000" => Ok(0o160000),
        b"040000" | b"40000" => Err(Error::invalid("tree objects not supported")),
        _ => Err(invalid()),
    }
}
fn add<H: HashKind>(queue: &mut Queue<H>, meta: &[u8], input: &mut impl BufRead) -> Result<()> {
    let mut fields = meta.strip_prefix(b":").ok_or_else(invalid)?.split(|&b| b == b' ');
    let a = mode(fields.next().ok_or_else(invalid)?)?;
    let b = mode(fields.next().ok_or_else(invalid)?)?;
    let old = Item { mode: a, id: Id::parse(fields.next().ok_or_else(invalid)?)? };
    let new = Item { mode: b, id: Id::parse(fields.next().ok_or_else(invalid)?)? };
    let (&status, score) = fields.next().and_then(|v| v.split_first()).ok_or_else(invalid)?;
    if fields.next().is_some() {
        return Err(invalid());
    }
    let first = path(input, &mut queue.paths)?;
    let (from, path, score) = match status {
        b'A' | b'D' | b'M' | b'T' => (None, first, 0),
        b'R' | b'C' => {
            let score = revision::number(score)?;
            if score > 100 {
                return Err(invalid());
            }
            (Some(first), path(input, &mut queue.paths)?, score as u16)
        }
        _ => return Err(Error::invalid(format!("unknown diff status: {}", char::from(status)))),
    };
    queue.pairs.push(Pair { path, from, old, new, status, score, unknown: false, dirty: *b".." });
    Ok(())
}
