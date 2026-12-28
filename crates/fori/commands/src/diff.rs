//! Cached diff compares the pinned index to HEAD. Its overlay never publishes trees or refreshes the index.
use crate::{Context, ExitStatus, output_error, revision, stage};
use fori_core::Id;
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_diff::{Item, Raw, quote_path};
use std::io::Write;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default, PartialEq, Eq)]
enum Style {
    #[default]
    Raw,
    NameOnly,
    NameStatus,
}

#[derive(Default)]
struct Options {
    style: Style,
    nul: bool,
    full: bool,
    quiet: bool,
    exit_code: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut cached = false;
    let mut raw = false;
    for arg in args {
        match arg.as_bytes() {
            b"--cached" | b"--staged" => cached = true,
            b"--raw" => raw = true,
            b"-z" => opts.nul = true,
            b"--no-abbrev" => opts.full = true,
            b"--name-only" if opts.style != Style::NameStatus => opts.style = Style::NameOnly,
            b"--name-status" if opts.style != Style::NameOnly => opts.style = Style::NameStatus,
            b"--quiet" => opts.quiet = true,
            b"--exit-code" => opts.exit_code = true,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if !cached || (!raw && opts.style == Style::Raw && !opts.quiet) {
        return Err(Error::unsupported("only cached raw or name diff"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => compare::<Sha1>(ctx, &opts),
        Format::Sha256 => compare::<Sha256>(ctx, &opts),
    }
}

fn compare<H: HashKind>(ctx: &mut Context<'_>, opts: &Options) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let snapshot = stage::Snapshot::<H>::read(&layout.index_file)?;
    let parent = revision::head(layout)?.id;
    let store = ctx.objects()?;
    let raw = Raw { nul: opts.nul, quote_path: ctx.repo.config.boolean("core.quotepath", true)? };
    let abbrev = match ctx.repo.config.get("core.abbrev") {
        None | Some(b"auto") => 7,
        Some(b"no") => usize::MAX,
        Some(n) => revision::number(n)?,
    };
    let mut changed = false;
    let mut buf = Vec::new();
    let renames = !opts.quiet && ctx.repo.config.boolean("diff.renames", true)?;
    stage::changes(&store, parent, &snapshot.index, renames, |change| {
        changed = true;
        if opts.quiet {
            return Ok(());
        }
        if opts.style == Style::Raw && opts.full {
            raw.append(&mut buf, change)?;
        } else {
            if opts.style == Style::Raw {
                let empty = Item { mode: 0, id: Id::null() };
                let a = change.before.unwrap_or(empty);
                let b = change.after.unwrap_or(empty);
                write!(buf, ":{:06o} {:06o} ", a.mode, b.mode).map_err(output_error)?;
                for id in [a.id, b.id] {
                    let hex = id.hex();
                    let bytes = hex.as_bytes();
                    buf.extend_from_slice(bytes.get(..abbrev).unwrap_or(bytes));
                    buf.push(b' ');
                }
            }
            if opts.style != Style::NameOnly {
                buf.push(stage::letter(change));
                buf.push(if opts.nul { 0 } else { b'\t' });
            }
            if opts.nul {
                buf.extend_from_slice(change.path);
                buf.push(0);
            } else {
                quote_path(&mut buf, change.path, raw.quote_path);
                buf.push(b'\n');
            }
        }
        Ok(())
    })?;
    ctx.out.write_all(&buf).map_err(output_error)?;
    Ok(if changed && (opts.quiet || opts.exit_code) { ExitStatus::Failure } else { ExitStatus::Success })
}
