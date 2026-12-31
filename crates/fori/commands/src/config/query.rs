mod render;
mod url;
use super::{Args, File, Matcher, args::ColorQuery, canonical, convert};
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use fori_repo::{Config, Scope, Source};
use render::Row;
use std::{
    fs,
    io::{ErrorKind, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

fn color_enabled(config: &Config, key: &[u8], tty: Option<bool>) -> Result<bool> {
    // Validate all three slots in declaration order, even when a stronger one already won.
    let (mut exact, mut diff, mut ui) = (None, None, None);
    for (_, name, value) in config.entries() {
        let slot = match name {
            _ if name == key => &mut exact,
            b"diff.color" => &mut diff,
            b"color.ui" => &mut ui,
            _ => continue,
        };
        *slot = Some(crate::colour::forced(value).map_err(|_| super::bad_boolean(name, value.unwrap_or_default()))?);
    }
    if key == b"color.diff" {
        exact = exact.or(diff);
    }
    if let Some(enabled) = exact.or(ui).flatten() {
        return Ok(enabled);
    }
    let terminal = tty.unwrap_or_else(|| std::io::stdout().is_terminal());
    Ok((terminal || fori_repo::env_bool("GIT_PAGER_IN_USE", false)?) && crate::colour::color_terminal())
}

pub(super) fn run(
    ctx: &mut super::Command<'_>,
    args: &Args<'_>,
    file: Option<File>,
    matcher: Matcher<'_>,
) -> Result<ExitStatus> {
    let cwd = ctx.base();
    let mut local = Config::default();
    let explicit = file.is_some();
    let mut list_error = None;
    let config = if let Some(file) = file {
        let data = match fs::read(&file.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound && !args.operands.is_empty() => Vec::new(),
            Err(e) => return Err(Error::io("read config", &file.path, e)),
        };
        if let Err(error) = local.parse(Source { scope: file.scope, file: Some(file.origin) }, &data) {
            if !args.operands.is_empty() {
                return Err(error);
            }
            // List streams complete entries before reporting a malformed line.
            list_error = Some(error);
        }
        if args.includes.unwrap_or(false) {
            local.expand_input(ctx.layout, cwd)?;
        }
        &local
    } else {
        ctx.config
    };
    let key = args.operands.first().copied();
    if let (Some(url), Some(key)) = (args.url, key) {
        let mut output = Output { args, out: ctx.out, cwd, explicit, list: false };
        return url::get(&mut output, config, key, url);
    }
    if let (Some(query), Some(key)) = (args.color_query, key) {
        let ColorQuery::Enabled(tty) = query else {
            return Output { args, out: ctx.out, cwd, explicit, list: false }.raw_color(config, key);
        };
        let enabled = color_enabled(config, key, tty)?;
        if tty.is_some() {
            writeln!(ctx.out, "{enabled}").map_err(output_error)?;
            return Ok(ExitStatus::Success);
        }
        return Ok(if enabled { ExitStatus::Success } else { ExitStatus::Failure });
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
    let mut output = Output { args, out: ctx.out, cwd, explicit, list: key.is_none() };
    let matches = |name: &[u8], value: Option<&[u8]>| {
        exact.as_deref().is_none_or(|k| k == name) && pattern.accepts(Some(name)) && matcher.accepts(value)
    };
    // Git collects typed matches before printing. Validate pure conversions without buffering the output.
    use super::args::Kind;
    if args.all && !output.list && matches!(args.kind, Some(Kind::Int | Kind::BoolOrInt | Kind::Bool)) {
        for (source, name, value) in config.entries() {
            if matches(name, value) {
                output.render(Some(source), name, value)?;
            }
        }
    }
    // Optional paths and relative dates can change between passes. Keep each result once,
    // borrowing the source, name and unexpanded values instead of copying formatted records.
    let defer = args.all
        && !output.list
        && !args.only_names
        && (args.color || matches!(args.kind, Some(Kind::Path | Kind::Expiry)));
    let mut budget = crate::bounded::Budget::new(64 << 20);
    let mut pending = Vec::new();
    let mut found = false;
    let mut last = None;
    for (index, (source, name, value)) in config.entries().enumerate() {
        if !matches(name, value) {
            continue;
        }
        let Row::Value(rendered) = output.render(Some(source), name, value).map_err(|error| {
            if args.conversion_diagnostic(value) {
                output.conversion_error(config, index, source, error)
            } else {
                error
            }
        })?
        else {
            continue;
        };
        found = true;
        if defer {
            if let Some(std::borrow::Cow::Owned(bytes)) = &rendered {
                budget.charge(bytes.capacity())?;
            }
            let row = (source, name, rendered);
            budget.charge(size_of_val(&row))?;
            pending.push(row);
        } else if args.all || output.list {
            output.write(source, name, rendered.as_deref())?;
        } else {
            last = Some((source, name, rendered));
        }
    }
    if let Some(error) = list_error {
        return Err(error);
    }
    for (source, name, value) in pending.into_iter().chain(last) {
        output.write(source, name, value.as_deref())?;
    }
    if found || output.list {
        return Ok(ExitStatus::Success);
    }
    if let Some(default) = args.default {
        let source = Source { scope: Scope::Command, file: None };
        let key = key.unwrap_or_default();
        let row = output.render(None, key, Some(default)).map_err(|e| {
            if !args.color && args.kind != Some(Kind::Expiry) {
                return e;
            }
            eprintln!("error: {e}");
            Error::invalid(format!("failed to format default config value: {}", String::from_utf8_lossy(default)))
        })?;
        let Row::Value(value) = row else { return Ok(ExitStatus::Failure) };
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
        let relative = !self.explicit && matches!(source.scope, Scope::Local | Scope::Worktree);
        Some(if relative { path.strip_prefix(self.cwd).unwrap_or(path) } else { path })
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
            if let Some(raw) = match args.location {
                super::Location::File(b"-") if source.file.is_none() => {
                    self.put(b"standard input:")?;
                    None
                }
                super::Location::Blob(name) if source.file.is_none() => {
                    self.put(b"blob:")?;
                    Some(name)
                }
                _ => {
                    if let Some(path) = self.path(source) {
                        self.put(b"file:")?;
                        Some(path.as_os_str().as_bytes())
                    } else {
                        self.put(b"command line:")?;
                        None
                    }
                }
            } {
                if args.null {
                    self.put(raw)?;
                } else {
                    let mut quoted = Vec::new();
                    fori_diff::quote_path(&mut quoted, raw, true);
                    self.put(&quoted)?;
                }
            }
            self.put(separator)?;
        }
        let named = self.list || args.names;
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
