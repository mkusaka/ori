use super::{Args, File, Matcher, canonical, convert};
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::{Config, Scope, Source};
use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(super) fn run(
    ctx: &mut super::Command<'_>,
    args: &Args<'_>,
    file: Option<File>,
    matcher: Matcher<'_>,
) -> Result<ExitStatus> {
    let mut local = Config::default();
    let explicit = file.is_some();
    let config = if let Some(file) = file {
        let data = match fs::read(&file.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound && !args.operands.is_empty() => Vec::new(),
            Err(e) => return Err(Error::io("read config", &file.path, e)),
        };
        local.parse(Source { scope: file.scope, file: Some(file.origin) }, &data)?;
        &local
    } else {
        ctx.config
    };
    let key = args.operands.first().copied();
    let pattern = if args.regexp {
        let mut expression = key.unwrap_or_default().to_vec();
        for b in expression.iter_mut().take_while(|c| **c != b'.') {
            b.make_ascii_lowercase();
        }
        for b in expression.iter_mut().rev().take_while(|c| **c != b'.') {
            b.make_ascii_lowercase();
        }
        match Matcher::pattern(&expression, false) {
            Ok(matcher) => matcher,
            Err(_) => {
                eprintln!("error: invalid key pattern: {}", String::from_utf8_lossy(&expression));
                return Ok(ExitStatus::ConfigPattern);
            }
        }
    } else {
        Matcher::Any
    };
    let exact = if args.regexp { None } else { key.map(canonical).transpose()? };
    let mut output = Output { args, out: ctx.out, cwd: ctx.cwd, explicit, list: key.is_none() };
    let mut found = false;
    let mut last = None;
    for (source, name, value) in config.entries() {
        if exact.as_deref().is_some_and(|k| k != name) || !pattern.accepts(Some(name)) || !matcher.accepts(value) {
            continue;
        }
        found = true;
        if args.all || output.list {
            output.write(source, name, value)?;
        } else {
            last = Some((source, name, value));
        }
    }
    if let Some((source, name, value)) = last {
        output.write(source, name, value)?;
    }
    if found || output.list {
        return Ok(ExitStatus::Success);
    }
    if let Some(default) = args.default {
        output.write(&Source { scope: Scope::Command, file: None }, key.unwrap_or_default(), Some(default))?;
        return Ok(ExitStatus::Success);
    }
    Ok(ExitStatus::Failure)
}

struct Output<'a, 'b> {
    args: &'a Args<'a>,
    out: &'b mut dyn Write,
    cwd: &'a Path,
    explicit: bool,
    list: bool,
}

impl Output<'_, '_> {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        self.out.write_all(data).map_err(output_error)
    }

    fn write(&mut self, source: &Source, name: &[u8], value: Option<&[u8]>) -> Result<()> {
        let args = self.args;
        let separator = if args.null { b"\0" } else { b"\t" };
        if args.scope {
            self.put(match source.scope {
                Scope::Local => b"local",
                Scope::Global => b"global",
                Scope::Worktree => b"worktree",
                Scope::System => b"system",
                Scope::Command => b"command",
            })?;
            self.put(separator)?;
        }
        if args.origin {
            if let Some(path) = &source.file {
                self.put(b"file:")?;
                let path = if !self.explicit && matches!(source.scope, Scope::Local | Scope::Worktree) {
                    path.strip_prefix(self.cwd).unwrap_or(path)
                } else {
                    path
                };
                self.put(path.as_os_str().as_bytes())?;
            } else {
                self.put(b"command line:")?;
            }
            self.put(separator)?;
        }
        let named = self.list || args.names || args.only_names;
        if named {
            self.put(name)?;
        }
        if !args.only_names && (value.is_some() || args.kind.is_some()) {
            if named {
                self.put(if args.null {
                    b"\n"
                } else if self.list {
                    b"="
                } else {
                    b" "
                })?;
            }
            self.put(&convert(args.kind, value, false)?)?;
        }
        self.put(if args.null { b"\0" } else { b"\n" })
    }
}
