//! Collect status before writing so a nested refusal leaves stdout empty.
use super::children::{Check, Child};
use crate::{Context, ExitStatus, describe, output_error, ranges, rev_parse, revision};
use fori_core::{Error, HashKind, Id, Reason, Result};
use std::{ffi::OsString, io::Write, path::Path};

pub(super) fn usage(ctx: &mut Context<'_>, arg: &[u8]) -> Result<ExitStatus> {
    const USAGE: &str = "usage: git submodule status [--quiet] [--cached] [--recursive] [<path>...]

    -q, --[no-]quiet      suppress submodule status output
    --[no-]cached         use commit stored in the index instead of the one stored in the submodule HEAD
    --[no-]recursive      recurse into nested submodules\n\n";
    if arg == b"-h" {
        ctx.out.write_all(USAGE.as_bytes()).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    if let Some(long) = arg.strip_prefix(b"--") {
        let key = long.split(|&c| c == b'=').next().unwrap_or_default();
        if key.len() < long.len() && matches!(key, b"quiet" | b"cached" | b"recursive") {
            eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(key));
            return Ok(ExitStatus::Usage);
        }
        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
    } else if let Some(&flag) = arg.get(1) {
        eprintln!("error: unknown switch `{}'", char::from(flag));
    }
    std::io::stderr().write_all(USAGE.as_bytes()).map_err(output_error)?;
    Ok(ExitStatus::Usage)
}

#[derive(Default)]
pub(super) struct Listing {
    pub cached: bool,
    pub recursive: bool,
    pub quiet: bool,
    pub super_prefix: Vec<u8>,
    pub bytes: Vec<u8>,
}

impl Listing {
    pub(super) fn unmerged<H: HashKind>(&mut self, ctx: &Context<'_>, dir: &Path) -> Result<()> {
        if !self.quiet {
            write!(self.bytes, "U{} ", Id::<H>::null()).map_err(output_error)?;
            self.bytes.extend_from_slice(&self.super_prefix);
            self.bytes.extend_from_slice(&rev_parse::relative(&ctx.cwd, dir));
            self.bytes.push(b'\n');
        }
        Ok(())
    }

    pub(super) fn push<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        dir: &Path,
        entry: fori_index::Entry<'_, H>,
        populated: bool,
        depth: u8,
    ) -> Result<()> {
        let index = entry.id;
        let display = rev_parse::relative(&ctx.cwd, dir);
        if !populated {
            if !self.quiet {
                write!(self.bytes, "-{index} ").map_err(output_error)?;
                self.bytes.extend_from_slice(&self.super_prefix);
                self.bytes.extend_from_slice(&display);
                self.bytes.push(b'\n');
            }
            return Ok(());
        }
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let session = Child::open(dir, H::FORMAT, &ctx.overrides, Check::Populated)?;
        // Git's diff-files trusts these index flags; an unborn child also compares clean.
        let head = if entry.flags.assume_valid || entry.flags.skip_worktree {
            index
        } else {
            revision::head::<H>(&session.repo.layout)?.id.unwrap_or(index)
        };
        let id = if self.cached { index } else { head };
        let mut name = Vec::new();
        let mut child = session.context(ctx.cwd.clone(), &mut name);
        let mut missing_pin = false;
        if !self.quiet {
            self.bytes.push(if head == index { b' ' } else { b'+' });
            write!(self.bytes, "{id} ").map_err(output_error)?;
            self.bytes.extend_from_slice(&self.super_prefix);
            self.bytes.extend_from_slice(&display);
            // An indexed pin may not have been fetched into this checkout yet.
            if let Err(err) = describe_name(&mut child, id) {
                if !matches!(err.reason(), Reason::Missing(missing) if missing == id.hex().as_str()) {
                    return Err(err);
                }
                missing_pin = true;
            }
        }
        // The display path is relative to the original invocation directory,
        // even when descending into children of a detached submodule.
        let mut sink = std::io::sink();
        let child = Context { out: &mut sink, ..child };
        if !self.quiet {
            if missing_pin {
                self.bytes.extend_from_slice(b" ()");
            } else if let Some(label) = name.strip_suffix(b"\n") {
                self.bytes.extend_from_slice(b" (");
                self.bytes.extend_from_slice(label);
                self.bytes.push(b')');
            }
            self.bytes.push(b'\n');
        }
        if self.recursive {
            super::execute::<H>(&child, super::Operation::Status, self, &[], depth.saturating_add(1))?;
        }
        Ok(())
    }
}

fn describe_name<H: HashKind>(child: &mut Context<'_>, id: Id<H>) -> Result<()> {
    let arg = OsString::from(id.to_string());
    let mut tags = false;
    ranges::ref_pages(revision::refs::<H>(&child.repo.layout)?.as_ref(), b"refs/tags/", |page| {
        tags |= page.rows().next().is_some();
        Ok(())
    })?;
    if tags {
        for args in [
            std::slice::from_ref(&arg),
            &[OsString::from("--tags"), arg.clone()][..],
            &[OsString::from("--contains"), arg.clone()][..],
        ] {
            match describe::run(child, args) {
                Ok(_) => return Ok(()),
                Err(e) if matches!(e.reason(), Reason::Invalid(_)) => (),
                Err(e) => return Err(e),
            }
        }
    }
    describe::run(child, &["--all".into(), "--always".into(), arg])?;
    Ok(())
}
