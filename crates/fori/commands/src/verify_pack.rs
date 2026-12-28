use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, PackIndex, PackStat, ReceiveOptions};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Default)]
struct Options {
    verbose: bool,
    stats: bool,
    paths: Vec<OsString>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut options = Options::default();
    let mut format = Some(ctx.repo.layout.format);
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
        Some(Format::Sha1) => verify::<Sha1>(ctx, options, true),
        Some(Format::Sha256) => verify::<Sha256>(ctx, options, true),
        None => verify::<Sha1>(ctx, options, false),
    }
}

fn verify<H: HashKind>(ctx: &mut Context<'_>, options: Options, known_format: bool) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut status = ExitStatus::Success;
    for name in &options.paths {
        let bytes = name.as_bytes();
        let mut pack = OsStr::from_bytes(bytes.strip_suffix(b".idx").unwrap_or(bytes)).to_owned();
        if !bytes.ends_with(b".pack") {
            pack.push(".pack");
        }
        let result = if known_format {
            check(&store, &ctx.cwd.join(&pack))
        } else {
            Err(Error::invalid("unknown hash algorithm"))
        };
        let suffix = match result {
            Ok(stats) => {
                if options.verbose || options.stats {
                    let mut out = std::io::BufWriter::new(&mut ctx.out);
                    report(&mut out, &stats, options.stats).and_then(|()| out.flush()).map_err(output_error)?;
                }
                if options.stats || !options.verbose {
                    continue;
                }
                b": ok".as_slice()
            }
            Err(err) => {
                eprintln!("fatal: {err}");
                status = ExitStatus::Failure;
                if !options.verbose && !options.stats {
                    continue;
                }
                b": bad".as_slice()
            }
        };
        ctx.out.write_all(pack.as_bytes()).map_err(output_error)?;
        ctx.line(suffix)?;
    }
    Ok(status)
}

pub(super) fn check<H: HashKind>(store: &ObjectStore<H>, pack: &Path) -> Result<Vec<PackStat<H>>> {
    let idx = pack.with_extension("idx");
    let bytes = std::fs::read(&idx).map_err(|e| Error::io("read", &idx, e))?;
    let index = PackIndex::parse(pack.to_owned(), bytes)?;
    let options = ReceiveOptions { pack_path: Some(pack.to_owned()), ..Default::default() };
    let mut links = store;
    store.receive_file(&options)?.verify(&mut links)?.verify_index(&index)
}

fn report<H: HashKind>(out: &mut impl Write, stats: &[PackStat<H>], only: bool) -> std::io::Result<()> {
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
