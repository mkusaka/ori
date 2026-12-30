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
    super::options::arguments(args, true)
        .and_then(|args| match ctx.repo.layout.format {
            Format::Sha1 => render::<Sha1>(ctx, &args),
            Format::Sha256 => render::<Sha256>(ctx, &args),
        })
        .or_else(super::option_error)
}

fn render<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    for arg in &args[..end] {
        let value = arg.as_bytes();
        let key = value.split(|&c| c == b'=').next().unwrap_or_default();
        match key {
            b"--output" | b"--ext-diff" | b"--textconv" | b"--submodule" | b"--ignore-submodules" | b"--max-depth" => {
                return Err(Error::unsupported("diff-pairs option"));
            }
            _ => (),
        }
    }
    let (mut opts, revs, paths) = match Options::parse(ctx, args, Command::Pairs) {
        Err(ref error)
            if let fori_core::Reason::Invalid(msg) = error.reason()
                && let Some(option) = msg.strip_prefix("invalid option: ") =>
        {
            super::no_index::unknown(option);
            return crate::help::usage_error(b"diff-pairs");
        }
        result => result?,
    };
    if !revs.is_empty() {
        super::stream::validate_revisions::<H>(ctx, &revs, end < args.len())?;
    }
    if !opts.z {
        eprintln!("usage: working without -z is not supported");
        return Ok(ExitStatus::Usage);
    }
    if args.len() > end + 1 || paths.patterns().next().is_some() {
        eprintln!("usage: pathspec arguments not supported");
        return Ok(ExitStatus::Usage);
    }
    if !revs.is_empty() {
        eprintln!("usage: revision arguments not allowed");
        return Ok(ExitStatus::Usage);
    }
    if opts.break_rewrites && opts.detection == super::Detection::Off {
        return Err(Error::unsupported("diff-pairs rewrites without rename detection"));
    }
    opts.stream = true;
    let limit = opts.walk_limit.insert(Default::default()).clone();
    opts.record_prefix = !opts.line_prefix.is_empty();
    let store = ctx.objects::<H>()?;
    // diff-pairs resets the revision abbreviation after parsing diff flags.
    opts.full_raw = true;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut output = Output {
        store: &store,
        opts: &opts,
        paths: &paths,
        batches: Batches::new(&store, opts.default_abbrev, high),
        links: Some(gitlinks::Links::new(&ctx.repo, &ctx.overrides, Command::Tree)),
        queue: Queue::default(),
        render: Render::default(),
        out: ctx.out,
        header: None,
        changed: false,
    };
    let whole = opts.detection != super::Detection::Off
        || opts.order.is_some()
        || opts.rotate.is_some()
        || opts.summary()
        || opts.pickaxe_all
        || opts.statuses.all_or_none()
        || opts.patch && (opts.names != super::Names::None || opts.moved.active());
    let mut input = io::stdin().lock();
    let mut meta = Vec::new();
    loop {
        meta.clear();
        if !field(&mut input, &mut meta)? {
            break;
        }
        if meta.is_empty() {
            output.flush_request()?;
            output.out.write_all(&[0]).and_then(|()| output.out.flush()).map_err(output_error)?;
            if !opts.content_filter() {
                output.changed = false;
            }
        } else {
            add(&mut output.queue, &meta, &mut input, &opts)?;
            if !whole && output.queue.pairs.len() >= 64 {
                output.flush()?;
            }
        }
    }
    output.flush_request()?;
    super::warn_limit("diff.renameLimit", limit.take());
    Ok(output.receipt().result_code(opts.exit))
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
fn add<H: HashKind>(queue: &mut Queue<H>, meta: &[u8], input: &mut impl BufRead, opts: &Options) -> Result<()> {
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
    if from.is_some() && (opts.detection != super::Detection::Off || !opts.relative.is_empty()) {
        return Err(Error::unsupported("reclassifying or relativizing a supplied rename or copy"));
    }
    // Without detection Git keeps the input status even when -R swaps the sides.
    let (old, new) = if opts.reverse && from.is_none() { (new, old) } else { (old, new) };
    let status = if opts.detection != super::Detection::Off {
        crate::stage::letter(fori_diff::Change {
            path: super::queue::name(&queue.paths, path.clone())?,
            before: (old.mode != 0).then_some(old),
            after: (new.mode != 0).then_some(new),
            unmerged: false,
        })
    } else {
        status
    };
    queue.pairs.push(Pair { path, from, old, new, status, score, unknown: false, dirty: *b".." });
    Ok(())
}
