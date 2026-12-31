//! Explicit hook invocation. Never treat a hook name as a path.
use crate::{
    Context, ExitStatus,
    effects::hooks::{Hook, Outcome},
};
use fori_core::{Error, Result};
use fori_repo::{ConfigNumberError, Hooks};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

// Usage text from Git builtin/hook.c and parse-options.c.
const RUN: &str =
    "usage: git hook run [--allow-unknown-hook-name] [--ignore-missing] [--to-stdin=<path>] [(-j|--jobs) <n>]
       <hook-name> [-- <hook-args>]

    --[no-]allow-unknown-hook-name
                          allow running a hook with a non-native hook name
    --[no-]ignore-missing silently ignore missing requested <hook-name>
    --[no-]to-stdin <path>
                          file to read into hooks' stdin
    -j, --[no-]jobs <n>   run up to <n> hooks simultaneously (-1 for CPU count)

";
const LIST: &str = "usage: git hook list [--allow-unknown-hook-name] [-z] [--show-scope] <hook-name>

    -z                    use NUL as line terminator
    --[no-]show-scope     show the config scope that defined each hook
    --[no-]allow-unknown-hook-name
                          allow running a hook with a non-native hook name

";

#[derive(Clone, Copy)]
pub(crate) struct Event<'a> {
    name: &'a str,
    pub(crate) jobs: usize,
}
impl<'a> Event<'a> {
    pub(crate) fn name(self) -> &'a str {
        self.name
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(Site::Repository(ctx), args)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(Site::Outside(ctx), args)
}

enum Site<'a, 'b> {
    Repository(&'a mut Context<'b>),
    Outside(&'a mut crate::Standalone<'b>),
}

const RUN_NAMES: &[&[u8]] = &[b"allow-unknown-hook-name", b"ignore-missing", b"to-stdin", b"jobs"];
const LIST_NAMES: &[&[u8]] = &[b"show-scope", b"allow-unknown-hook-name"];

fn completion(args: &[OsString]) -> bool {
    matches!(args, [arg] if arg == "--git-completion-helper" || arg == "--git-completion-helper-all")
}

fn execute(mut site: Site<'_, '_>, args: &[OsString]) -> Result<ExitStatus> {
    let out = match &mut site {
        Site::Repository(ctx) => &mut *ctx.out,
        Site::Outside(ctx) => &mut *ctx.out,
    };
    if completion(args) {
        writeln!(out, "run list").map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    let (listing, usage, names) = match args.first().map(|a| a.as_bytes()) {
        Some(b"run") => (false, RUN, RUN_NAMES),
        Some(b"list") => (true, LIST, LIST_NAMES),
        Some([b'-', b'h', ..] | b"--help" | b"--help-all") => return crate::help::usage(out, b"hook"),
        Some(word) if crate::options::short_typo(word, &[]) => return Ok(ExitStatus::Usage),
        other => {
            match other {
                None | Some(b"--" | b"--end-of-options") => eprintln!("error: need a subcommand"),
                Some([b'-', b'-', key @ ..]) => eprintln!("error: unknown option `{}'", String::from_utf8_lossy(key)),
                Some([b'-', key, ..]) => eprintln!("error: unknown switch `{}'", char::from(*key)),
                Some(key) => eprintln!("error: unknown subcommand: `{}'", String::from_utf8_lossy(key)),
            }
            return crate::help::usage_error(b"hook");
        }
    };
    let rest = &args[1..];
    if completion(rest) {
        let mut words = Vec::new();
        for &key in names {
            let suffix = if matches!(key, b"jobs" | b"to-stdin") { "=" } else { "" };
            words.push(format!("--{}{suffix}", String::from_utf8_lossy(key)));
        }
        for (i, key) in names.iter().enumerate() {
            words.push(format!("--no-{}", String::from_utf8_lossy(key)));
            if i == 0 {
                words.push("--".into());
            }
        }
        writeln!(out, "{}", words.join(" ")).map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut help = || {
        out.write_all(usage.as_bytes()).map_err(crate::output_error)?;
        Ok(ExitStatus::Success)
    };
    let invalid = || {
        eprint!("{usage}");
        Ok(ExitStatus::Usage)
    };
    let mut scope = false;
    let mut end = b'\n';
    let mut allow = false;
    let mut ignore = false;
    let mut file = None;
    let mut jobs = 0;
    let mut operands = Vec::new();
    let mut args = rest.iter().map(OsString::as_os_str);
    while let Some(arg) = args.next() {
        let (key, enabled, value) = match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                // Only run uses PARSE_OPT_KEEP_DASHDASH. Both drop --end-of-options.
                if !listing && arg == "--" {
                    operands.push(arg);
                }
                operands.extend(args);
                break;
            }
            b"--help" | b"--help-all" => return help(),
            [b'-', b'-', long @ ..] => {
                let Some((key, enabled)) = crate::options::long_option(long, names)? else { return invalid() };
                let value = long.splitn(2, |&b| b == b'=').nth(1);
                if value.is_some() && (!enabled || !matches!(key, b"jobs" | b"to-stdin")) {
                    let no = if enabled { "" } else { "no-" };
                    eprintln!("error: option `{no}{}' takes no value", String::from_utf8_lossy(key));
                    return Ok(ExitStatus::Usage);
                }
                (key, enabled, value)
            }
            [b'-', b'j', tail @ ..] if !listing => (b"jobs".as_slice(), true, (!tail.is_empty()).then_some(tail)),
            [b'-', flags @ ..] if !flags.is_empty() => {
                if crate::options::short_typo(arg.as_bytes(), names) {
                    return Ok(ExitStatus::Usage);
                }
                for &flag in flags {
                    match flag {
                        b'z' if listing => end = 0,
                        b'h' => return help(),
                        _ => {
                            eprintln!("error: unknown switch `{}'", char::from(flag));
                            return invalid();
                        }
                    }
                }
                continue;
            }
            _ => {
                operands.push(arg);
                continue;
            }
        };
        match key {
            b"allow-unknown-hook-name" => allow = enabled,
            b"show-scope" => scope = enabled,
            b"ignore-missing" => ignore = enabled,
            b"to-stdin" if !enabled => file = None,
            b"to-stdin" => {
                file = value.map(OsStr::from_bytes).or_else(|| args.next());
                if file.is_none() {
                    eprintln!("error: option `to-stdin' requires a value");
                    return Ok(ExitStatus::Usage);
                }
            }
            b"jobs" if !enabled => jobs = 0,
            b"jobs" => {
                let short = arg.as_bytes().starts_with(b"-j");
                let value = value.or_else(|| args.next().map(OsStr::as_bytes));
                let flag = if short { "switch `j'" } else { "option `jobs'" };
                let Some(value) = value else {
                    eprintln!("error: {flag} requires a value");
                    return Ok(ExitStatus::Usage);
                };
                match fori_repo::checked_config_integer(value)
                    .and_then(|n| i32::try_from(n).map_err(|_| ConfigNumberError::OutOfRange))
                {
                    Ok(n) => jobs = n,
                    Err(ConfigNumberError::InvalidUnit) => {
                        let reason = if value.is_empty() {
                            "a numerical value"
                        } else {
                            "an integer value with an optional k/m/g suffix"
                        };
                        eprintln!("error: {flag} expects {reason}");
                        return Ok(ExitStatus::Usage);
                    }
                    Err(ConfigNumberError::OutOfRange) => {
                        let raw = String::from_utf8_lossy(value);
                        eprintln!("error: value {raw} for {flag} not in range [{},{}]", i32::MIN, i32::MAX);
                        return Ok(ExitStatus::Usage);
                    }
                }
            }
            _ => return invalid(),
        }
    }
    let jobs = match jobs {
        -1 => std::thread::available_parallelism().map_or(1, usize::from),
        0.. => jobs as usize,
        _ => {
            return Err(Error::invalid(format!(
                "invalid value for -j: {jobs} (use -1 for CPU count or a positive integer)"
            )));
        }
    };
    let (name, arguments) = match operands.as_slice() {
        [name] => (name, &[][..]),
        [name, separator, tail @ ..] if !listing && (*separator == "--" || *separator == "--end-of-options") => {
            (name, tail)
        }
        _ => {
            if listing {
                eprintln!("fatal: you must specify a hook event name to list\n");
            }
            return invalid();
        }
    };
    // Only run reads Git's default configuration, after usage checks but before event lookup.
    if !listing {
        let (config, base) = match &site {
            Site::Repository(ctx) => (&ctx.repo.config, ctx.repo.layout.config_base(&ctx.cwd)),
            Site::Outside(ctx) => (&ctx.config, ctx.cwd.as_path()),
        };
        crate::validate_advice(config, base, false)?;
    }
    if !allow && !name.to_str().is_some_and(Hooks::is_known) {
        let mut err = io::stderr().lock();
        let _ = err.write_all(b"error: unknown hook event '");
        let _ = err.write_all(name.as_bytes());
        let _ = err.write_all(b"';\nuse --allow-unknown-hook-name to allow non-native hook names\n");
        return Ok(ExitStatus::Failure);
    }
    if !Hooks::valid_name(name.as_bytes()) {
        return Err(Error::invalid("invalid hook name"));
    }
    if listing {
        let (hooks, out) = match site {
            Site::Repository(ctx) => (Hooks::new(&ctx.repo)?, &mut *ctx.out),
            Site::Outside(ctx) => (Hooks::standalone(&ctx.config)?, &mut *ctx.out),
        };
        return list(hooks, out, name.as_bytes(), scope, end);
    }
    let Some(name) = name.to_str() else { return Err(Error::unsupported("non-UTF-8 hook name")) };
    let event = Event { name, jobs };
    let input = file.map(|path| {
        // Joining an empty filename opens the directory instead of failing at dispatch.
        if path.is_empty() {
            return std::path::PathBuf::new();
        }
        match &site {
            Site::Repository(ctx) => crate::push::push_dir(ctx).join(path),
            Site::Outside(ctx) => ctx.cwd.join(path),
        }
    });
    let result = match site {
        Site::Repository(ctx) => ctx.hook_status(Hook::Explicit(event, arguments, input.as_deref())),
        Site::Outside(ctx) => ctx.explicit_hook(event, arguments, input.as_deref()),
    };
    // Report the supplied filename, not the absolute path used for dispatch.
    if let (Some(name), Err(error)) = (file, &result)
        && let fori_core::Reason::Io { action: "open", path, source } = error.reason()
        && input.as_ref() == Some(path)
    {
        let text = source.to_string();
        let reason = text.split_once(" (os error ").map_or(text.as_str(), |(s, _)| s);
        let mut err = io::stderr().lock();
        err.write_all(b"fatal: could not open '")
            .and_then(|_| err.write_all(name.as_bytes()))
            .and_then(|_| writeln!(err, "' for reading: {reason}"))
            .map_err(crate::output_error)?;
        return Ok(ExitStatus::Fatal);
    }
    let (outcome, status) = result?;
    if outcome == Outcome::Absent && !ignore {
        let _ = writeln!(io::stderr(), "error: cannot find a hook named {name}");
        return Ok(ExitStatus::Failure);
    }
    Ok(if status == 0 { ExitStatus::Success } else { ExitStatus::Code(status) })
}

fn list(hooks: Hooks<'_>, out: &mut dyn Write, event: &[u8], show_scope: bool, end: u8) -> Result<ExitStatus> {
    use crate::output_error;
    use fori_repo::Scope;
    let traditional = hooks.listed(event)?;
    let mut found = false;
    let disabled = hooks.event_disabled(event);
    let mut emit = |name: &[u8], scope: Option<Scope>| -> Result<()> {
        found = true;
        if let Some(location) = scope.filter(|_| show_scope) {
            let label: &[u8] = match location {
                Scope::System => b"system\t",
                Scope::Local => b"local\t",
                Scope::Global => b"global\t",
                Scope::Worktree => b"worktree\t",
                Scope::Command => b"command\t",
            };
            out.write_all(label).map_err(output_error)?;
        }
        if disabled {
            out.write_all(b"event-disabled\t").map_err(output_error)?;
        } else if scope.is_some() && hooks.disabled(name) {
            out.write_all(b"disabled\t").map_err(output_error)?;
        }
        out.write_all(name).map_err(output_error)?;
        out.write_all(&[end]).map_err(output_error)
    };
    for (name, scope) in hooks.names(event) {
        emit(name, Some(scope))?;
    }
    if traditional {
        emit(b"hook from hookdir", None)?;
    }
    if !found {
        let mut err = io::stderr().lock();
        err.write_all(b"warning: no hooks found for event '")
            .and_then(|_| err.write_all(event))
            .and_then(|_| err.write_all(b"'\n"))
            .map_err(output_error)?;
        return Ok(ExitStatus::Failure);
    }
    Ok(ExitStatus::Success)
}
