//! Git configuration query and mutation commands. Only the target file is read under the writer lock.
mod args;
mod edit;
pub(crate) mod editor;
mod query;

use crate::{Context, ExitStatus};
use args::{Action, Args, Location};
use edit::{Outcome, Request};
use fori_core::{Error, Result};
use fori_repo::Scope;
use std::{
    borrow::Cow,
    env,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (action, args) = Args::parse(args)?;
    let explicit = location(ctx, args.location)?;
    let matcher = Matcher::new(args.pattern, args.fixed)?;
    if matches!(action, Action::List | Action::Get) {
        return query::run(ctx, &args, explicit, matcher);
    }
    let path = explicit.map_or_else(|| ctx.repo.layout.common_dir.join("config"), |file| file.path);
    let Some(&key) = args.operands.first() else { return Ok(ExitStatus::Usage) };
    let other = args.operands.get(1).copied();
    let value;
    let request = match action {
        Action::Rename | Action::Remove => Request::Section { old: key, new: other },
        _ => {
            value = other.map(|v| convert(args.kind, Some(v), true)).transpose()?;
            Request::Pair { key, value: value.as_deref(), matcher, all: args.all, append: args.append }
        }
    };
    match edit::apply(&path, request)? {
        Outcome::Changed => Ok(ExitStatus::Success),
        Outcome::Missing if matches!(action, Action::Rename | Action::Remove) => {
            Err(Error::invalid(format!("no such section: {}", String::from_utf8_lossy(key))))
        }
        Outcome::Missing => Ok(ExitStatus::Failure),
        Outcome::Multiple => {
            eprintln!("warning: {} has multiple values", String::from_utf8_lossy(key));
            Ok(ExitStatus::Failure)
        }
    }
}

pub(crate) fn set_local(ctx: &Context<'_>, key: &[u8], value: Option<&[u8]>) -> Result<()> {
    let request = Request::Pair { key, value, matcher: Matcher::Any, all: true, append: false };
    edit::apply(&ctx.repo.layout.common_dir.join("config"), request)?;
    Ok(())
}

pub(crate) fn remove_local(ctx: &Context<'_>, section: &[u8]) -> Result<()> {
    edit::apply(&ctx.repo.layout.common_dir.join("config"), Request::Section { old: section, new: None })?;
    Ok(())
}

struct File {
    path: PathBuf,
    origin: PathBuf,
    scope: Scope,
}

fn location(ctx: &Context<'_>, select: Location<'_>) -> Result<Option<File>> {
    let layout = &ctx.repo.layout;
    let (path, scope) = match select {
        Location::Default => match env::var_os("GIT_CONFIG") {
            None => return Ok(None),
            Some(file) => (PathBuf::from(file), Scope::Command),
        },
        Location::File(b"-") => return Err(Error::unsupported("config from standard input")),
        Location::File(file) => (PathBuf::from(OsStr::from_bytes(file)), Scope::Command),
        Location::System => (
            env::var_os("GIT_CONFIG_SYSTEM").map_or_else(|| PathBuf::from("/etc/gitconfig"), PathBuf::from),
            Scope::System,
        ),
        Location::Global => {
            let path = if let Some(file) = env::var_os("GIT_CONFIG_GLOBAL") {
                PathBuf::from(file)
            } else {
                let home = PathBuf::from(env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?);
                let standard = home.join(".gitconfig");
                let xdg = env::var_os("XDG_CONFIG_HOME")
                    .map_or_else(|| home.join(".config"), PathBuf::from)
                    .join("git/config");
                if !standard.exists() && xdg.exists() { xdg } else { standard }
            };
            (path, Scope::Global)
        }
        Location::Worktree if ctx.repo.config.boolean("extensions.worktreeconfig", false)? => {
            (layout.git_dir.join("config.worktree"), Scope::Worktree)
        }
        Location::Worktree | Location::Local => (layout.common_dir.join("config"), Scope::Local),
    };
    let origin = if matches!(select, Location::Local | Location::Worktree) {
        path.strip_prefix(&ctx.cwd).unwrap_or(&path).to_owned()
    } else {
        path.clone()
    };
    Ok(Some(File { path: ctx.cwd.join(path), origin, scope }))
}

fn identifier(name: &[u8]) -> bool {
    !name.is_empty() && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn section_name(section: &[u8]) -> Result<Vec<u8>> {
    let mut parts = section.splitn(2, |&b| b == b'.');
    let base = parts.next().unwrap_or_default();
    if !identifier(base) || section.iter().any(|b| matches!(b, 0 | b'\n')) {
        return Err(Error::invalid("invalid config section"));
    }
    let mut result = base.to_ascii_lowercase();
    if let Some(sub) = parts.next() {
        result.push(b'.');
        result.extend_from_slice(sub);
    }
    Ok(result)
}

fn canonical(key: &[u8]) -> Result<Vec<u8>> {
    let (section, field) = edit::split(key)?;
    if !identifier(field) || !field.first().is_some_and(u8::is_ascii_alphabetic) {
        return Err(Error::invalid("invalid config key"));
    }
    let mut result = section_name(section)?;
    result.push(b'.');
    result.extend(field.iter().map(u8::to_ascii_lowercase));
    Ok(result)
}

enum Matcher<'a> {
    Any,
    Fixed(&'a [u8]),
    Literal { text: &'a [u8], start: bool, end: bool, negate: bool },
}

impl<'a> Matcher<'a> {
    fn new(value: Option<&'a [u8]>, fixed: bool) -> Result<Self> {
        let Some(value) = value else { return Ok(Self::Any) };
        if fixed {
            return Ok(Self::Fixed(value));
        }
        let negate = value.starts_with(b"!");
        let value = value.strip_prefix(b"!").unwrap_or(value);
        let start = value.starts_with(b"^");
        let end = value.ends_with(b"$");
        let value = value.strip_prefix(b"^").unwrap_or(value);
        let text = value.strip_suffix(b"$").unwrap_or(value);
        if text.iter().any(|b| b".^$*?+()[]{}|\\".contains(b)) {
            return Err(Error::unsupported("config regular expression"));
        }
        Ok(Self::Literal { text, start, end, negate })
    }

    fn accepts(&self, value: Option<&[u8]>) -> bool {
        let value = value.unwrap_or_default();
        match *self {
            Self::Any => true,
            Self::Fixed(text) => value == text,
            Self::Literal { text, start, end, negate } => {
                negate
                    != match (start, end) {
                        (true, true) => value == text,
                        (true, false) => value.starts_with(text),
                        (false, true) => value.ends_with(text),
                        _ => text.is_empty() || value.windows(text.len()).any(|part| part == text),
                    }
            }
        }
    }
}

fn convert<'a>(kind: Option<&[u8]>, input: Option<&'a [u8]>, write: bool) -> Result<Cow<'a, [u8]>> {
    let value = input.unwrap_or_default();
    match kind {
        None | Some(b"string") => return Ok(Cow::Borrowed(value)),
        Some(b"path") => {
            if !write && let Some(rest) = value.strip_prefix(b"~/") {
                let home = env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?;
                return Ok(Cow::Owned([home.as_bytes(), b"/", rest].concat()));
            }
            return Ok(Cow::Borrowed(value));
        }
        Some(b"bool" | b"bool-or-int" | b"bool-or-str" | b"int") => (),
        _ => return Err(Error::unsupported("config value type")),
    }
    if input.is_none() && kind != Some(b"int") {
        return Ok(Cow::Borrowed(b"true"));
    }
    let mut config = fori_repo::Config::default();
    let mut bytes = b"[input]\n".to_vec();
    edit::pair(b"v", value, &mut bytes);
    config.parse(fori_repo::Source { scope: Scope::Command, file: None }, &bytes)?;
    let word =
        [b"true".as_slice(), b"false", b"yes", b"no", b"on", b"off", b""].iter().any(|v| value.eq_ignore_ascii_case(v));
    if kind == Some(b"bool") || kind != Some(b"int") && word {
        return Ok(Cow::Borrowed(if config.boolean("input.v", false)? { b"true" } else { b"false" }));
    }
    if kind == Some(b"bool-or-str") {
        return Ok(Cow::Borrowed(value));
    }
    Ok(Cow::Owned(config.integer("input.v", 0)?.to_string().into_bytes()))
}
