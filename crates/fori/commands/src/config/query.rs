mod render;
use super::{Args, File, Matcher, canonical, convert};
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::{Config, Scope, Source};
use render::Row;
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
    if args.color_raw {
        let value =
            key.and_then(|name| std::str::from_utf8(name).ok()).and_then(|name| config.get(name)).or(args.default);
        if let Some(value) = value {
            ctx.out.write_all(&crate::colour::parse(value)?).map_err(output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    // The parser already indexed the last value for every normalized key.
    // Keep the full scan for typed values (earlier matches can fail), filters,
    // source metadata, and multi-value or non-UTF-8 queries.
    if let Some(name) = key.and_then(|k| std::str::from_utf8(k).ok())
        && !args.regexp
        && !args.all
        && !args.names
        && !args.only_names
        && !args.scope
        && !args.origin
        && args.kind.is_none()
        && !args.color
        && matches!(matcher, Matcher::Any)
        && let Some(value) = config.raw(name)
    {
        if let Some(value) = value {
            ctx.out.write_all(value).map_err(output_error)?;
        }
        ctx.out.write_all(if args.null { b"\0" } else { b"\n" }).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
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
    for (index, (source, name, value)) in config.entries().enumerate() {
        if exact.as_deref().is_some_and(|k| k != name) || !pattern.accepts(Some(name)) || !matcher.accepts(value) {
            continue;
        }
        let Row::Value(rendered) = output.render(source, name, value).map_err(|error| {
            if (args.color || args.kind == Some(super::args::Kind::Path) && value.is_none())
                && let Some(path) = output.path(source)
                && let Some(line) = config.entry_line(index)
            {
                eprintln!("error: {error}");
                return Error::invalid(format!("bad config line {line} in file {}", path.display()));
            }
            error
        })?
        else {
            continue;
        };
        found = true;
        if args.all || output.list {
            output.write(source, name, rendered.as_deref())?;
        } else {
            last = Some((source, name, rendered));
        }
    }
    if let Some((source, name, value)) = last {
        output.write(source, name, value.as_deref())?;
    }
    if found || output.list {
        return Ok(ExitStatus::Success);
    }
    if let Some(default) = args.default {
        let source = Source { scope: Scope::Command, file: None };
        let key = key.unwrap_or_default();
        let Row::Value(value) = output.render(&source, key, Some(default))? else { return Ok(ExitStatus::Failure) };
        output.write(&source, key, value.as_deref())?;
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
    fn path<'a>(&self, source: &'a Source) -> Option<&'a Path> {
        let path = source.file.as_deref()?;
        Some(if !self.explicit && matches!(source.scope, Scope::Local | Scope::Worktree) {
            path.strip_prefix(self.cwd).unwrap_or(path)
        } else {
            path
        })
    }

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
            if let Some(path) = self.path(source) {
                self.put(b"file:")?;
                let raw = path.as_os_str().as_bytes();
                if args.null {
                    self.put(raw)?;
                } else {
                    let mut quoted = Vec::new();
                    fori_diff::quote_path(&mut quoted, raw, true);
                    self.put(&quoted)?;
                }
            } else {
                self.put(b"command line:")?;
            }
            self.put(separator)?;
        }
        let named = self.list || args.names || args.only_names;
        if named {
            self.put(name)?;
        }
        if !args.only_names
            && let Some(value) = value
        {
            if named {
                self.put(if args.null {
                    b"\n"
                } else if self.list {
                    b"="
                } else {
                    b" "
                })?;
            }
            self.put(value)?;
        }
        self.put(if args.null { b"\0" } else { b"\n" })
    }
}
