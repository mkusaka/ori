//! Git configuration query and mutation commands. Only the target file is read under the writer lock.
mod args;
pub(crate) mod edit;
pub(crate) mod editor;
mod expiry;
mod query;
mod usage;

use crate::{Context, ExitStatus};
use args::{Action, Args, Location, Parsed};
pub(crate) use edit::{LocalPair, LocalWrites, Outcome, Request};
use fori_core::{Error, Result};
use fori_repo::Scope;
use std::{
    borrow::Cow,
    env,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

struct Command<'a> {
    config: &'a fori_repo::Config,
    layout: Option<&'a fori_repo::Layout>,
    cwd: &'a std::path::Path,
    out: &'a mut dyn std::io::Write,
}

impl<'a> Command<'a> {
    fn base(&self) -> &'a std::path::Path {
        self.layout.map_or(self.cwd, |layout| layout.config_base(self.cwd))
    }
}

// The dispatcher needs this before it wraps stdout. Never infer actions from operand text.
pub(crate) fn auto_pager(args: &[OsString]) -> Result<Option<bool>> {
    let file = env::var_os("GIT_CONFIG");
    Ok(Args::parse(args, file.as_deref())?.map(|parsed| match parsed {
        Parsed::Run(Action::List, _) => true,
        Parsed::Run(Action::Get, opts) if opts.modern => !opts.color,
        Parsed::Run(Action::Get, opts) => opts.all || opts.url.is_some(),
        _ => false,
    }))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let file = env::var_os("GIT_CONFIG");
    let (action, mut args) = match Args::parse(args, file.as_deref())? {
        Some(Parsed::Run(action, args)) => (action, args),
        Some(Parsed::Display(info)) => return info.show(ctx.out),
        None => return Ok(ExitStatus::Usage),
    };
    if matches!(args.location, Location::Worktree) {
        // Repository format comes from the shared file, not includes or command overrides.
        let shared = ctx.repo.layout.common_dir.join("config");
        let enabled = ctx.repo.config.entries().rev().find(|(src, key, _)| {
            *key == b"extensions.worktreeconfig" && src.scope == Scope::Local && src.file.as_ref() == Some(&shared)
        });
        if !enabled.map(|(_, _, value)| fori_repo::config_boolean(value)).transpose()?.unwrap_or(false) {
            if crate::worktree::registrations(ctx)?.len() > 1 {
                return Err(Error::invalid(concat!(
                    "--worktree cannot be used with multiple working trees unless the config\n",
                    "extension worktreeConfig is enabled. Please read \"CONFIGURATION FILE\"\n",
                    "section in \"git help worktree\" for details"
                )));
            }
            args.location = Location::Local;
        }
    }
    let input = input_config(Some(ctx), &ctx.cwd, &ctx.overrides, action, &args)?;
    execute(
        &mut Command {
            config: input.as_ref().unwrap_or(&ctx.repo.config),
            layout: Some(&ctx.repo.layout),
            cwd: &ctx.cwd,
            out: ctx.out,
        },
        action,
        args,
        |cmd| ctx.repo.child_env(cmd),
    )
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let file = env::var_os("GIT_CONFIG");
    let (action, args) = match Args::parse(args, file.as_deref())? {
        Some(Parsed::Run(action, args)) => (action, args),
        Some(Parsed::Display(info)) => return info.show(ctx.out),
        None => return Ok(ExitStatus::Usage),
    };
    let input = input_config(None, &ctx.cwd, &ctx.overrides, action, &args)?;
    execute(
        &mut Command { config: input.as_ref().unwrap_or(&ctx.config), layout: None, cwd: &ctx.cwd, out: ctx.out },
        action,
        args,
        |cmd| {
            fori_core::child::prepare_path(cmd);
            cmd.env("GIT_PREFIX", "");
            if let Some(parameters) = fori_repo::child_parameters(&ctx.overrides) {
                cmd.env("GIT_CONFIG_PARAMETERS", parameters);
            }
        },
    )
}

#[test]
fn pager_follows_the_action_not_its_operands() -> Result<()> {
    for (words, page) in [
        ("--get-colorbool -- --list yes", false),
        ("--file --list --get-color demo.slot red", false),
        ("--get demo.slot", false),
        ("--get-all demo.slot", true),
        ("--get-regexp demo", true),
        ("--get-urlmatch demo https://example.org", true),
        ("get --type=color demo.slot", false),
        ("get --type=color --no-type demo.slot", true),
        ("list --type=color", true),
        ("list --file=cfg -h", false),
        ("list --git-completion-helper", false),
        ("--list -zh", false),
        ("get --file -h demo.key", true),
        ("get --end-of-options -h", true),
        ("set demo.slot --list", false),
    ] {
        let args: Vec<_> = words.split_ascii_whitespace().map(OsString::from).collect();
        assert_eq!(auto_pager(&args)?, Some(page), "{words}");
    }
    Ok(())
}

fn input_config(
    ctx: Option<&Context<'_>>,
    cwd: &std::path::Path,
    overrides: &[OsString],
    action: Action,
    args: &Args<'_>,
) -> Result<Option<fori_repo::Config>> {
    use fori_core::{Format, Sha1, Sha256};
    use std::io::Read;
    let reading = matches!(action, Action::Get | Action::List);
    let mut data = Vec::new();
    let legacy_edit = action == Action::Edit && !args.modern;
    let origin = match args.location {
        Location::Default if reading && args.includes == Some(false) => {
            return fori_repo::Config::unexpanded(cwd, overrides, ctx.map(|c| &c.repo)).map(Some);
        }
        Location::File(b"-") => {
            if !reading {
                return Err(Error::invalid(if legacy_edit {
                    "editing stdin is not supported"
                } else {
                    "writing to stdin is not supported"
                }));
            }
            std::io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read", "stdin", e))?;
            Cow::Borrowed("standard input")
        }
        Location::Blob(name) => {
            if !reading {
                return Err(Error::invalid(if legacy_edit {
                    "editing blobs is not supported"
                } else {
                    "writing config blobs is not supported"
                }));
            }
            let ctx = ctx.ok_or_else(|| Error::invalid("--blob can only be used inside a git repository"))?;
            let loaded = match ctx.repo.layout.format {
                Format::Sha1 => blob::<Sha1>(ctx, name, &mut data),
                Format::Sha256 => blob::<Sha256>(ctx, name, &mut data),
            };
            if let Err(e) = loaded {
                if !matches!(e.reason(), fori_core::Reason::Invalid(_)) {
                    return Err(e);
                }
                eprintln!("error: {e}");
                if action == Action::List {
                    return Err(Error::invalid("error processing config file(s)"));
                }
                // A failed lookup still allows --default, never the repository config.
                return Ok(Some(fori_repo::Config::default()));
            }
            Cow::Owned(format!("blob {}", String::from_utf8_lossy(name)))
        }
        _ => return Ok(None),
    };
    let mut config = fori_repo::Config::default();
    config
        .parse(fori_repo::Source { scope: Scope::Command, file: None }, &data)
        .map_err(|e| Error::invalid(format!("{e} in {origin}")))?;
    if args.includes.unwrap_or(true) {
        config.expand_input(ctx.map(|repo| &repo.repo.layout), cwd)?;
    }
    Ok(Some(config))
}

fn blob<H: fori_core::HashKind>(ctx: &Context<'_>, name: &[u8], data: &mut Vec<u8>) -> Result<()> {
    let objects = ctx.objects::<H>()?;
    let id = crate::revision::resolve_in(ctx, name, &objects)
        .map_err(|e| match e.reason() {
            fori_core::Reason::Invalid(_) => {
                Error::invalid(format!("unable to resolve config blob '{}'", String::from_utf8_lossy(name)))
            }
            _ => e,
        })?
        .id;
    let id = crate::ranges::replacements(ctx)?.resolve(id)?;
    if objects.read(&id, data)? != fori_core::ObjectKind::Blob {
        return Err(Error::invalid(format!("reference '{}' does not point to a blob", String::from_utf8_lossy(name))));
    }
    Ok(())
}

fn execute(
    ctx: &mut Command<'_>,
    action: Action,
    args: Args<'_>,
    prepare: impl FnOnce(&mut std::process::Command),
) -> Result<ExitStatus> {
    let explicit = location(ctx, args.location)?;
    let matcher = match Matcher::new(args.pattern, args.fixed) {
        Ok(matcher) => matcher,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::ConfigPattern);
        }
    };
    if matches!(action, Action::Get | Action::Set | Action::Unset)
        && !args.regexp
        && args.color_query.is_none()
        && args.url.is_none()
        && let Some(key) = args.operands.first()
        && validate_key(key).is_err()
    {
        let missing = !key.contains(&b'.');
        let reason = if missing { "key does not contain a section" } else { "invalid key" };
        eprintln!("error: {reason}: {}", String::from_utf8_lossy(key));
        return Ok(if missing && action != Action::Get { ExitStatus::NoMatch } else { ExitStatus::Failure });
    }
    if matches!(action, Action::List | Action::Get) {
        return query::run(ctx, &args, explicit, matcher);
    }
    let path = match explicit {
        Some(file) => file.path,
        None => ctx.layout.ok_or_else(|| Error::invalid("not in a git directory"))?.common_dir.join("config"),
    };
    let key = args.operands.first().copied().unwrap_or_default();
    let other = args.operands.get(1).copied();
    let value;
    let request = match action {
        Action::Edit => {
            let global = matches!(args.location, Location::Global);
            return editor::edit_config(ctx.config, ctx.base(), &path, global, prepare);
        }
        _ if args.operands.is_empty() => return Ok(ExitStatus::Usage),
        Action::Rename | Action::Remove => Request::Section { old: key, new: other },
        _ => {
            if args.color
                && let Some(v) = other
            {
                crate::colour::parse(v)
                    .map_err(|_| Error::invalid(format!("cannot parse color '{}'", String::from_utf8_lossy(v))))?;
            }
            value = other.map(|v| convert(args.kind, Some(v), key, String::new)).transpose()?;
            Request::Pair { key, value: value.as_deref(), matcher, all: args.all, append: args.append }
        }
    };
    let display = path.strip_prefix(ctx.cwd).unwrap_or(&path);
    let timeout = ctx.config.integer("core.configlocktimeout", 1000)?;
    let outcome = match crate::effects::config::apply(&path, request, timeout, display, args.comment) {
        Ok(outcome) => outcome,
        Err(e) if matches!(e.reason(), fori_core::Reason::Locked(_)) => {
            eprintln!("error: could not lock config file {}: File exists", display.display());
            return Ok(ExitStatus::Negative);
        }
        Err(ref e) if let fori_core::Reason::Io { action: "create", source, .. } = e.reason() => {
            // config.c distinguishes failure to take the lock from a failed
            // write to an already locked file (CONFIG_NO_LOCK vs 4).
            if matches!(action, Action::Rename | Action::Remove) {
                eprintln!("error: could not lock config file {}", display.display());
            } else {
                let message = source.to_string();
                let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                eprintln!("error: could not lock config file {}: {reason}", display.display());
            }
            return Ok(ExitStatus::Negative);
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Io { .. }) => {
            eprintln!("error: {e}");
            return Ok(ExitStatus::ConfigWrite);
        }
        Err(e) => return Err(e),
    };
    match outcome {
        Outcome::Changed => Ok(ExitStatus::Success),
        Outcome::Missing if matches!(action, Action::Rename | Action::Remove) => {
            Err(Error::invalid(format!("no such section: {}", String::from_utf8_lossy(key))))
        }
        Outcome::Missing => Ok(ExitStatus::ConfigNothing),
        Outcome::Multiple => {
            let key = String::from_utf8_lossy(key);
            eprintln!("warning: {key} has multiple values");
            if action == Action::Set {
                // Git builtin/config.c: single-value overwrite refusal.
                eprintln!(
                    "error: cannot overwrite multiple values with a single value\n       Use --value=<pattern>, --append or --all to change {key}."
                );
            }
            Ok(ExitStatus::ConfigNothing)
        }
    }
}

pub(crate) fn edit_local(ctx: &Context<'_>, request: Request<'_>) -> Result<Outcome> {
    let path = ctx.repo.layout.common_dir.join("config");
    let timeout = ctx.repo.config.integer("core.configlocktimeout", 1000)?;
    edit::apply_with(&path, request, timeout, path.strip_prefix(&ctx.cwd).unwrap_or(&path))
}

pub(crate) fn set_local(ctx: &Context<'_>, key: &[u8], value: Option<&[u8]>) -> Result<()> {
    set_local_with(ctx, key, value, false)
}

/// Publish related edits together, provided their direct local values still match discovery.
pub(crate) fn set_local_checked(ctx: &Context<'_>, pairs: &[LocalPair<'_>]) -> Result<()> {
    let path = ctx.repo.layout.common_dir.join("config");
    edit_local(ctx, Request::Batch { path: &path, expected: &ctx.repo.config, pairs, series: None })?;
    Ok(())
}

impl LocalWrites {
    pub(crate) fn publish(&mut self, ctx: &Context<'_>, pairs: &[LocalPair<'_>]) -> Result<()> {
        let path = ctx.repo.layout.common_dir.join("config");
        let mut next = Self::default();
        let request =
            Request::Batch { path: &path, expected: &ctx.repo.config, pairs, series: Some((self, &mut next)) };
        // Never adopt an unlocked reread or a failed publication as our own.
        if edit_local(ctx, request)? == Outcome::Changed {
            self.0.extend(next.0);
        }
        Ok(())
    }
}

/// Recheck direct local entries under config.lock when installing a default.
pub(crate) fn set_local_with(ctx: &Context<'_>, key: &[u8], value: Option<&[u8]>, if_absent: bool) -> Result<()> {
    let matcher = if if_absent { Matcher::Absent } else { Matcher::Any };
    let request = Request::Pair { key, value, matcher, all: true, append: false };
    edit_local(ctx, request)?;
    Ok(())
}

pub(crate) fn remove_local(ctx: &Context<'_>, section: &[u8]) -> Result<()> {
    edit_local(ctx, Request::Section { old: section, new: None })?;
    Ok(())
}

struct File {
    path: PathBuf,
    origin: PathBuf,
    scope: Scope,
}

pub(crate) fn global_path(ctx: &Context<'_>) -> Result<PathBuf> {
    let cmd =
        Command { config: &ctx.repo.config, layout: Some(&ctx.repo.layout), cwd: &ctx.cwd, out: &mut std::io::sink() };
    location(&cmd, Location::Global)?.map(|f| f.path).ok_or_else(|| Error::invalid("missing global config"))
}

fn location(ctx: &Command<'_>, select: Location<'_>) -> Result<Option<File>> {
    let root = ctx.base();
    let (path, scope) = match select {
        Location::Default => return Ok(None),
        Location::Blob(_) | Location::File(b"-") => return Ok(None),
        Location::File(file) => (PathBuf::from(OsStr::from_bytes(file)), Scope::Command),
        Location::System => (fori_repo::Config::system_path(), Scope::System),
        Location::Global => {
            let path = if let Some(file) = env::var_os("GIT_CONFIG_GLOBAL") {
                PathBuf::from(file)
            } else {
                let home = PathBuf::from(env::var_os("HOME").ok_or_else(|| Error::invalid("HOME not set"))?);
                let standard = home.join(".gitconfig");
                let xdg = env::var_os("XDG_CONFIG_HOME")
                    .map_or_else(|| home.join(".config"), PathBuf::from)
                    .join("git/config");
                if !root.join(&standard).exists() && root.join(&xdg).exists() { xdg } else { standard }
            };
            (path, Scope::Global)
        }
        Location::Worktree | Location::Local => {
            let layout = ctx.layout.ok_or_else(|| {
                Error::invalid(if matches!(select, Location::Worktree) {
                    "--worktree can only be used inside a git repository"
                } else {
                    "--local can only be used inside a git repository"
                })
            })?;
            if matches!(select, Location::Worktree) {
                (layout.git_dir.join("config.worktree"), Scope::Local)
            } else {
                (layout.common_dir.join("config"), Scope::Local)
            }
        }
    };
    let origin = if matches!(select, Location::Local | Location::Worktree) {
        path.strip_prefix(root).unwrap_or(&path).to_owned()
    } else if scope == Scope::Command && path.is_relative() {
        ctx.cwd.strip_prefix(root).unwrap_or(ctx.cwd).join(&path)
    } else {
        path.clone()
    };
    // --file and GIT_CONFIG are caller-relative, unlike the standard scopes.
    let base = if scope == Scope::Command { ctx.cwd } else { root };
    Ok(Some(File { path: base.join(path), origin, scope }))
}

fn identifier(name: &[u8]) -> bool {
    !name.is_empty() && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn validate_section(section: &[u8]) -> Result<()> {
    let base = section.split(|&b| b == b'.').next().unwrap_or_default();
    if !identifier(base) || section.iter().any(|b| matches!(b, 0 | b'\n')) {
        return Err(Error::invalid("invalid config section"));
    }
    Ok(())
}

fn section_name(section: &[u8]) -> Result<Vec<u8>> {
    validate_section(section)?;
    let mut result = section.to_vec();
    for b in result.iter_mut().take_while(|b| **b != b'.') {
        b.make_ascii_lowercase();
    }
    Ok(result)
}

fn validate_key(key: &[u8]) -> Result<()> {
    let (section, field) = edit::split(key)?;
    if !identifier(field) || !field.first().is_some_and(u8::is_ascii_alphabetic) {
        return Err(Error::invalid("invalid config key"));
    }
    validate_section(section)
}

pub(super) fn key_error(key: &[u8]) -> &'static [u8] {
    match key.iter().rposition(|&b| b == b'.') {
        None | Some(0) => b"key does not contain a section: ",
        Some(i) if i + 1 == key.len() => b"key does not contain variable name: ",
        _ => b"invalid key: ",
    }
}

pub(crate) fn canonical(key: &[u8]) -> Result<Vec<u8>> {
    validate_key(key)?;
    let mut result = key.to_vec();
    for b in result.iter_mut().take_while(|b| **b != b'.') {
        b.make_ascii_lowercase();
    }
    for b in result.iter_mut().rev().take_while(|b| **b != b'.') {
        b.make_ascii_lowercase();
    }
    Ok(result)
}

pub(crate) enum Matcher<'a> {
    Any,
    Absent,
    Fixed(&'a [u8]),
    Pattern { regex: regex::bytes::Regex, negate: bool },
}

impl<'a> Matcher<'a> {
    pub(crate) fn new(value: Option<&'a [u8]>, fixed: bool) -> Result<Self> {
        let Some(value) = value else { return Ok(Self::Any) };
        if fixed {
            return Ok(Self::Fixed(value));
        }
        let negate = value.starts_with(b"!");
        let value = value.strip_prefix(b"!").unwrap_or(value);
        Self::pattern(value, negate)
    }

    fn pattern(value: &[u8], negate: bool) -> Result<Self> {
        let invalid = || Error::invalid(format!("invalid pattern: {}", String::from_utf8_lossy(value)));
        // Git's macOS ERE compiler rejects the empty expression, unlike glibc.
        if cfg!(target_os = "macos") && value.is_empty() {
            return Err(invalid());
        }
        let text = std::str::from_utf8(value).map_err(|_| invalid())?;
        let regex = regex::bytes::RegexBuilder::new(text)
            .unicode(false)
            .dot_matches_new_line(true)
            .build()
            .map_err(|_| invalid())?;
        Ok(Self::Pattern { regex, negate })
    }

    fn accepts(&self, value: Option<&[u8]>) -> bool {
        let value = value.unwrap_or_default();
        match *self {
            Self::Any | Self::Absent => true,
            Self::Fixed(text) => value == text,
            Self::Pattern { ref regex, negate } => negate != regex.is_match(value),
        }
    }
}

pub(super) fn path_value<'a>(cwd: &std::path::Path, raw: &'a [u8]) -> Result<Option<Cow<'a, [u8]>>> {
    let optional = raw.strip_prefix(b":(optional)");
    let raw = optional.unwrap_or(raw);
    let path = if raw.starts_with(b"~") {
        Cow::Owned(fori_repo::Config::expand_path(raw)?.into_os_string().into_vec())
    } else {
        Cow::Borrowed(raw)
    };
    if optional.is_some() {
        if path.is_empty() {
            return Ok(None);
        }
        let file = cwd.join(OsStr::from_bytes(&path));
        match file.try_exists() {
            Ok(true) => (),
            Ok(false) => return Ok(None),
            Err(e) => {
                let message = e.to_string();
                let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                return Err(Error::invalid(format!("could not stat {}: {reason}", String::from_utf8_lossy(&path))));
            }
        }
    }
    Ok(Some(path))
}

fn boolean(key: &[u8], input: Option<&[u8]>) -> Result<bool> {
    fori_repo::config_boolean(input).map_err(|_| bad_boolean(key, input.unwrap_or_default()))
}

fn bad_boolean(key: &[u8], value: &[u8]) -> Error {
    Error::invalid(format!(
        "bad boolean config value '{}' for '{}'",
        String::from_utf8_lossy(value),
        String::from_utf8_lossy(key)
    ))
}

fn convert<'a>(
    kind: Option<args::Kind>,
    input: Option<&'a [u8]>,
    key: &[u8],
    origin: impl Fn() -> String,
) -> Result<Cow<'a, [u8]>> {
    use args::Kind;
    let value = input.unwrap_or_default();
    if matches!(kind, None | Some(Kind::Expiry | Kind::Path)) {
        return Ok(Cow::Borrowed(value));
    }
    if kind == Some(Kind::BoolOrStr)
        && let Ok(boolean) = fori_repo::config_boolean(input)
    {
        return Ok(Cow::Borrowed(if boolean { b"true" } else { b"false" }));
    }
    if input.is_none() && kind != Some(Kind::Int) {
        return Ok(Cow::Borrowed(b"true"));
    }
    if kind == Some(Kind::Bool) || kind != Some(Kind::Int) && boolean_word(value) {
        let boolean = boolean(key, input)?;
        return Ok(Cow::Borrowed(if boolean { b"true" } else { b"false" }));
    }
    if kind == Some(Kind::BoolOrStr) {
        return Ok(Cow::Borrowed(value));
    }
    let number = if kind == Some(Kind::BoolOrInt) {
        i64::from(number::<i32>(key, value, origin)?)
    } else {
        number::<i64>(key, value, origin)?
    };
    Ok(Cow::Owned(number.to_string().into_bytes()))
}

pub(super) fn boolean_word(value: &[u8]) -> bool {
    [b"true".as_slice(), b"false", b"yes", b"no", b"on", b"off", b""].iter().any(|v| value.eq_ignore_ascii_case(v))
}

pub(super) fn number<T: TryFrom<i64>>(key: &[u8], value: &[u8], origin: impl FnOnce() -> String) -> Result<T> {
    fori_repo::checked_config_integer(value)
        .and_then(|number| T::try_from(number).map_err(|_| fori_repo::ConfigNumberError::OutOfRange))
        .map_err(|why| {
            let file = origin();
            Error::invalid(format!(
                "bad numeric config value '{}' for '{}'{file}: {}",
                String::from_utf8_lossy(value),
                String::from_utf8_lossy(key),
                why.reason()
            ))
        })
}
