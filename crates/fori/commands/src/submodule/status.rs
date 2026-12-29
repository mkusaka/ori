//! Collect status before writing so a nested refusal leaves stdout empty.
use crate::{Context, describe, output_error, ranges, rev_parse, revision};
use fori_core::{Error, HashKind, Id, Reason, Result};
use fori_repo::Repository;
use std::{ffi::OsString, io::Write, path::Path};

#[derive(Default)]
pub(super) struct Listing {
    pub cached: bool,
    pub recursive: bool,
    pub quiet: bool,
    pub bytes: Vec<u8>,
}

impl Listing {
    pub(super) fn push<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        dir: &Path,
        index: Id<H>,
        populated: bool,
        depth: u8,
    ) -> Result<()> {
        let display = rev_parse::relative(&ctx.cwd, dir);
        if !populated {
            if !self.quiet {
                write!(self.bytes, "-{index} ").map_err(output_error)?;
                self.bytes.extend_from_slice(&display);
                self.bytes.push(b'\n');
            }
            return Ok(());
        }
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let mut repo = Repository::discover(dir, &ctx.overrides)?;
        if repo.layout.worktree.as_deref() != Some(dir) || repo.layout.format != H::FORMAT {
            return Err(Error::invalid("unexpected submodule layout"));
        }
        repo.layout.index_file = repo.layout.git_dir.join("index");
        let head = revision::head::<H>(&repo.layout)?.id.ok_or_else(|| Error::unsupported("unborn submodule"))?;
        let id = if self.cached { index } else { head };
        let mut name = Vec::new();
        let mut child = Context {
            repo,
            cwd: ctx.cwd.clone(),
            out: &mut name,
            optional_locks: false,
            overrides: ctx.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        if !self.quiet {
            self.bytes.push(if head == index { b' ' } else { b'+' });
            write!(self.bytes, "{id} ").map_err(output_error)?;
            self.bytes.extend_from_slice(&display);
            describe_name(&mut child, id)?;
        }
        // The display path is relative to the original invocation directory,
        // even when descending into children of a detached submodule.
        let mut sink = std::io::sink();
        let child = Context { out: &mut sink, ..child };
        if !self.quiet {
            if let Some(label) = name.strip_suffix(b"\n") {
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
        for args in [std::slice::from_ref(&arg), &[OsString::from("--tags"), arg.clone()][..]] {
            match describe::run(child, args) {
                Ok(_) => return Ok(()),
                Err(e) if matches!(e.reason(), Reason::Invalid(_)) => (),
                Err(e) => return Err(e),
            }
        }
        return Err(Error::unsupported("submodule describe --contains"));
    }
    describe::run(child, &["--all".into(), "--always".into(), arg])?;
    Ok(())
}
