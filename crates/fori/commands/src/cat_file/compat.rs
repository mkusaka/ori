//! Separate from normal dispatch: no pager, helpers, index refresh or lazy fetch.
use super::{
    Context, Error, ExitStatus, Format, HashKind, Id, ObjectKind, OsStrExt, OsString, Reason, Result, Sha1, Sha256,
    output_error, revision,
};
use fori_odb::CompatMap;
use fori_repo::{DiscoverOptions, Repository};
use std::{
    io::{BufRead, Write},
    path::Path,
};

pub(crate) const ENABLED: bool = false;

pub(crate) enum Operation<'a> {
    Format(bool),
    Revision(Option<Format>, &'a [u8]),
    Single(&'a [u8], &'a [u8]),
    Batch(bool),
}

impl<'a> Operation<'a> {
    pub(crate) fn parse(command: &[u8], args: &'a [OsString]) -> Option<Self> {
        match (command, args) {
            (b"rev-parse", [arg]) => match arg.as_bytes() {
                b"--show-object-format"
                | b"--show-object-format=storage"
                | b"--show-object-format=input"
                | b"--show-object-format=output" => Some(Self::Format(false)),
                b"--show-object-format=compat" => Some(Self::Format(true)),
                _ => None,
            },
            (b"rev-parse", [arg, name]) if !name.as_bytes().starts_with(b"-") => {
                let format = arg.as_bytes().strip_prefix(b"--output-object-format=")?;
                Some(Self::Revision(
                    if format == b"storage" { None } else { Some(Format::from_name(format)?) },
                    name.as_bytes(),
                ))
            }
            (b"cat-file", [arg]) if arg == "--batch" || arg == "--batch-check" => Some(Self::Batch(arg == "--batch")),
            (b"cat-file", [arg, name])
                if !name.as_bytes().starts_with(b"-")
                    && (matches!(arg.as_bytes(), b"-p" | b"-s" | b"-t" | b"-e")
                        || ObjectKind::from_name(arg.as_bytes()).is_some()) =>
            {
                Some(Self::Single(arg.as_bytes(), name.as_bytes()))
            }
            _ => None,
        }
    }

    pub(crate) fn read(
        self,
        cwd: &Path,
        options: &DiscoverOptions<'_>,
        input: impl BufRead,
        out: &mut dyn Write,
    ) -> Result<ExitStatus> {
        let repo = Repository::discover_compat_reader(cwd, options)?;
        let mut ctx = Context {
            repo,
            cwd: cwd.to_owned(),
            out,
            optional_locks: false,
            overrides: Vec::new(),
            git_dir: options.git_dir.map(Into::into),
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        match ctx.repo.layout.format {
            Format::Sha1 => self.run::<Sha1, Sha256>(&mut ctx, input),
            Format::Sha256 => self.run::<Sha256, Sha1>(&mut ctx, input),
        }
    }

    fn run<H: HashKind, C: HashKind>(self, ctx: &mut Context<'_>, mut input: impl BufRead) -> Result<ExitStatus> {
        if let Self::Format(other) = self {
            ctx.line(if other { C::FORMAT } else { H::FORMAT }.name().as_bytes())?;
            return Ok(ExitStatus::Success);
        }
        let store = ctx.objects::<H>()?;
        let map = CompatMap::<H, C>::open(&store)?;
        if let Self::Revision(format, name) = self {
            let id = revision::resolve_in(ctx, name, &store)?.id;
            if format == Some(C::FORMAT) {
                ctx.line(map.convert(id)?.0.hex().as_bytes())?;
            } else {
                ctx.line(id.hex().as_bytes())?;
            }
            return Ok(ExitStatus::Success);
        }
        let replacements = crate::ranges::replacements::<H>(ctx)?;
        let mut line = Vec::new();
        let mut bytes = Vec::new();
        loop {
            let name = match self {
                Self::Single(_, name) => name,
                Self::Batch(_) => {
                    line.clear();
                    if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
                        break;
                    }
                    line.strip_suffix(b"\n").unwrap_or(&line)
                }
                _ => break,
            };
            let other = Id::<C>::from_hex(name);
            let mut read = || -> Result<_> {
                if let Some(other) = other {
                    let (id, kind, data) = map.read(other)?;
                    if replacements.resolve(id)? != id {
                        return Err(Error::unsupported("replaced compatibility object"));
                    }
                    bytes = data;
                    Ok((other.to_string(), kind))
                } else {
                    let id = revision::resolve_in(ctx, name, &store)?.id;
                    let kind = store.read(&replacements.resolve(id)?, &mut bytes)?;
                    Ok((id.to_string(), kind))
                }
            };
            let (id, kind) = match read() {
                Err(e) if matches!(e.reason(), Reason::Invalid(_) | Reason::Missing(_)) => match self {
                    Self::Batch(_) => {
                        ctx.out.write_all(name).map_err(output_error)?;
                        ctx.line(b" missing")?;
                        ctx.out.flush().map_err(output_error)?;
                        continue;
                    }
                    Self::Single(b"-e", _) => return Ok(ExitStatus::Failure),
                    _ => return Err(e),
                },
                result => result?,
            };
            if let Self::Batch(contents) = self {
                writeln!(ctx.out, "{id} {} {}", kind.name(), bytes.len()).map_err(output_error)?;
                if contents {
                    ctx.line(&bytes)?;
                }
                ctx.out.flush().map_err(output_error)?;
                continue;
            }
            if let Self::Single(op, _) = self {
                match op {
                    b"-e" => (),
                    b"-s" => ctx.line(bytes.len().to_string().as_bytes())?,
                    b"-t" => ctx.line(kind.name().as_bytes())?,
                    b"-p" if kind == ObjectKind::Tree => {
                        if other.is_some() {
                            super::pretty_tree::<C>(ctx, &bytes)?
                        } else {
                            super::pretty_tree::<H>(ctx, &bytes)?
                        }
                    }
                    _ if op == b"-p" || ObjectKind::from_name(op) == Some(kind) => {
                        ctx.out.write_all(&bytes).map_err(output_error)?
                    }
                    _ => return Err(Error::unsupported("compatibility object peeling")),
                }
            }
            break;
        }
        Ok(ExitStatus::Success)
    }
}

#[cfg(test)]
mod tests;
