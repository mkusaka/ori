//! Layout queries do not open the object store. Verification delays output until the last argument.
use crate::{Context, ExitStatus, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut output = Vec::new();
    let mut line = |value: &[u8]| {
        output.extend_from_slice(value);
        output.push(b'\n');
    };
    let mut verify = false;
    let mut abbrev = false;
    let mut short = None;
    let mut pending = None;
    for arg in args {
        let layout = &ctx.repo.layout;
        match arg.as_bytes() {
            b"--verify" => verify = true,
            b"--abbrev-ref" => abbrev = true,
            bytes if bytes == b"--short" || bytes.starts_with(b"--short=") => {
                verify = true;
                short = Some(bytes.strip_prefix(b"--short=").map(revision::number).transpose()?);
            }
            b"--git-dir" => {
                let path = if let Some(dir) = &ctx.git_dir {
                    dir.as_bytes()
                } else if ctx.repo.dot_git_here() {
                    b".git"
                } else if layout.git_dir == ctx.cwd {
                    b"."
                } else {
                    layout.git_dir.as_os_str().as_bytes()
                };
                line(path);
            }
            b"--show-toplevel" => {
                let path = layout
                    .worktree
                    .as_ref()
                    .ok_or_else(|| Error::invalid("this operation must be run in a work tree"))?
                    .clone();
                line(path.as_os_str().as_bytes());
            }
            b"--absolute-git-dir" => line(layout.git_dir.as_os_str().as_bytes()),
            b"--show-prefix" => line(&layout.prefix),
            b"--show-cdup" => {
                if let Some(root) = &layout.worktree
                    && !ctx.cwd.starts_with(root)
                {
                    line(root.as_os_str().as_bytes());
                } else {
                    line(&b"../".repeat(layout.prefix.iter().filter(|&&c| c == b'/').count()));
                }
            }
            b"--is-inside-git-dir" => line(if ctx.cwd.starts_with(&layout.git_dir) { b"true" } else { b"false" }),
            b"--is-bare-repository" => {
                let bare = layout.worktree.is_none() && ctx.repo.config.boolean("core.bare", true)?;
                line(if bare { b"true" } else { b"false" });
            }
            b"--show-object-format"
            | b"--show-object-format=storage"
            | b"--show-object-format=input"
            | b"--show-object-format=output" => {
                line(match layout.format {
                    Format::Sha1 => b"sha1",
                    Format::Sha256 => b"sha256",
                });
            }
            b"--show-ref-format" => line(match layout.ref_storage {
                fori_repo::RefStorage::Files => b"files",
                fori_repo::RefStorage::Reftable => b"reftable",
            }),
            b"--is-inside-work-tree" => {
                let inside = layout.worktree.as_ref().is_some_and(|p| ctx.cwd.starts_with(p));
                line(if inside { b"true" } else { b"false" });
            }
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("rev-parse option")),
            spec => {
                let value = match layout.format {
                    Format::Sha1 => render::<Sha1>(ctx, spec, short, abbrev)?,
                    Format::Sha256 => render::<Sha256>(ctx, spec, short, abbrev)?,
                };
                if verify {
                    if pending.replace(value).is_some() {
                        return Err(Error::invalid("Needed a single revision"));
                    }
                } else if !value.is_empty() {
                    line(&value);
                }
            }
        }
    }
    if verify {
        let value = pending.ok_or_else(|| Error::invalid("Needed a single revision"))?;
        if !value.is_empty() {
            line(&value);
        }
    }
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

fn render<H: HashKind>(ctx: &Context<'_>, spec: &[u8], short: Option<Option<usize>>, abbrev: bool) -> Result<Vec<u8>> {
    let rev = revision::resolve::<H>(ctx, spec)?;
    if abbrev {
        let Some(name) = rev.name else { return Ok(Vec::new()) };
        for prefix in [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/"] {
            if let Some(rest) = name.strip_prefix(prefix) {
                use fori_refs::RefName;
                let store = revision::refs::<H>(&ctx.repo.layout)?;
                for other in [b"".as_slice(), b"refs/", b"refs/tags/", b"refs/heads/", b"refs/remotes/"] {
                    if other == prefix {
                        continue;
                    }
                    let candidate = [other, rest].concat();
                    if let Ok(reference) = RefName::new(&candidate)
                        && store.read(reference)?.is_some()
                    {
                        return Ok(name.strip_prefix(b"refs/").unwrap_or(&name).to_owned());
                    }
                }
                return Ok(rest.to_owned());
            }
        }
        return Ok(name);
    }
    let hex = rev.id.hex();
    let bytes = hex.as_bytes();
    if let Some(n) = short {
        let objects = ctx.objects::<H>()?;
        let minimum = match n {
            Some(n) => n,
            None => revision::minimum(&ctx.repo.config, &objects)?,
        };
        return Ok(revision::abbreviated(&objects, rev.id, &hex, minimum)?.to_owned());
    }
    Ok(bytes.to_owned())
}
