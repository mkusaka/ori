use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Format, HashKind, Reason, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, PackIndex, PackStat, ReceiveOptions};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Write, stderr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Default)]
struct Options {
    verbose: bool,
    stats: bool,
    paths: Vec<OsString>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(Location::Repository(ctx), args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(Location::Standalone(ctx), args)
}

enum Location<'a, 'b> {
    Repository(&'a mut Context<'b>),
    Standalone(&'a mut Standalone<'b>),
}

fn dispatch(location: Location<'_, '_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = Options::default();
    let mut format = Some(match &location {
        Location::Repository(ctx) => ctx.repo.layout.format,
        Location::Standalone(_) => Format::Sha1,
    });
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => {
                options.paths.extend(args.cloned());
                break;
            }
            b"--stat-only" => options.stats = true,
            b"--no-stat-only" => options.stats = false,
            b"--verbose" => options.verbose = true,
            b"--no-verbose" => options.verbose = false,
            b"--object-format" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                format = Format::from_name(value.as_bytes());
            }
            bytes if bytes.starts_with(b"--object-format=") => {
                format = bytes.strip_prefix(b"--object-format=").and_then(Format::from_name)
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b'v' => options.verbose = true,
                        b's' => options.stats = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            _ => options.paths.push(arg.clone()),
        }
    }
    if options.paths.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    match format {
        Some(Format::Sha256) => verify::<Sha256>(location, options, true),
        _ => verify::<Sha1>(location, options, format.is_some()),
    }
}

fn verify<H: HashKind>(location: Location<'_, '_>, options: Options, known_format: bool) -> Result<ExitStatus> {
    let (store, cwd, out) = match location {
        Location::Repository(ctx) => (Some(ctx.objects::<H>()?), &ctx.cwd, &mut *ctx.out),
        Location::Standalone(ctx) => (None, &ctx.cwd, &mut *ctx.out),
    };
    let mut status = ExitStatus::Success;
    for name in &options.paths {
        let bytes = name.as_bytes();
        let mut pack = OsStr::from_bytes(bytes.strip_suffix(b".idx").unwrap_or(bytes)).to_owned();
        if !bytes.ends_with(b".pack") {
            pack.push(".pack");
        }
        let mut diagnostic = None;
        let result = if known_format {
            let path = cwd.join(&pack);
            let show = options.verbose || options.stats;
            index(&path).and_then(|idx| match &store {
                Some(store) => {
                    let options = ReceiveOptions { pack_path: Some(path), ..Default::default() };
                    store.receive_file(&options)?.inspect(false, |verified, _, _| {
                        let result = verified.verify_index(&idx);
                        if show && result.is_err() {
                            diagnostic = verified.stats().ok();
                        }
                        result
                    })
                }
                None => PackStat::<H>::verify_file(&idx, show.then_some(&mut diagnostic)),
            })
        } else {
            Err(Error::invalid("unknown hash algorithm"))
        };
        if (options.verbose || options.stats)
            && let Some(stats) = result.as_ref().ok().or(diagnostic.as_ref())
        {
            let mut out = std::io::BufWriter::new(&mut *out);
            report(&mut out, stats, options.stats).and_then(|()| out.flush()).map_err(output_error)?;
        }
        let suffix = match result {
            Ok(_) => {
                if options.stats || !options.verbose {
                    continue;
                }
                b": ok".as_slice()
            }
            Err(err) => {
                match err.reason() {
                    Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::UnexpectedEof => {
                        let _ = writeln!(stderr().lock(), "fatal: early EOF");
                    }
                    Reason::Corrupt(why)
                        if diagnostic.is_some()
                            && matches!(why.as_ref(), "bad pack index" | "reverse index checksum") =>
                    {
                        let ext = if why == "bad pack index" { "idx" } else { "rev" };
                        let path = Path::new(&pack).with_extension(ext);
                        let _ = writeln!(stderr().lock(), "fatal: sha1 file '{}' validation error", path.display());
                    }
                    _ => {
                        let _ = writeln!(stderr().lock(), "fatal: {err}");
                    }
                }
                status = ExitStatus::Failure;
                if !options.verbose && !options.stats {
                    continue;
                }
                b": bad".as_slice()
            }
        };
        out.write_all(pack.as_bytes())
            .and_then(|()| out.write_all(suffix))
            .and_then(|()| out.write_all(b"\n"))
            .map_err(output_error)?;
    }
    Ok(status)
}

pub(super) fn index<H: HashKind>(pack: &Path) -> Result<PackIndex<H>> {
    let idx = pack.with_extension("idx");
    let bytes = fori_odb::read_pack_index(&idx).map_err(|e| Error::io("read", &idx, e))?;
    PackIndex::parse(pack.to_owned(), bytes)
}

pub(super) fn scan<'a, H: HashKind>(store: &'a ObjectStore<H>, pack: &Path) -> Result<fori_odb::Verified<'a, H>> {
    let options = ReceiveOptions { pack_path: Some(pack.to_owned()), ..Default::default() };
    store.receive_file(&options)?.verify(&mut &*store)
}

pub(super) fn report<H: HashKind>(out: &mut impl Write, stats: &[PackStat<H>], only: bool) -> std::io::Result<()> {
    let mut counts = BTreeMap::new();
    for stat in stats {
        *counts.entry(stat.depth).or_insert(0usize) += 1;
        if only {
            continue;
        }
        write!(
            out,
            "{} {:<6} {} {} {}",
            stat.id.hex().as_str(),
            stat.kind.name(),
            stat.size,
            stat.packed_size,
            stat.offset
        )?;
        if let Some(base) = stat.base {
            write!(out, " {} {}", stat.depth, base.hex().as_str())?;
        }
        writeln!(out)?;
    }
    for (depth, n) in counts {
        if depth == 0 {
            write!(out, "non delta")?;
        } else {
            write!(out, "chain length = {depth}")?;
        }
        writeln!(out, ": {n} object{}", if n == 1 { "" } else { "s" })?;
    }
    Ok(())
}
