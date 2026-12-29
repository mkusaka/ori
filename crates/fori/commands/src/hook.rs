//! Explicit hook invocation. Never treat a hook name as a path.
use crate::{
    Context, ExitStatus,
    effects::hooks::{Hook, Outcome},
};
use fori_core::{Error, Result};
use fori_repo::Hooks;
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

fn execute(site: Site<'_, '_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    let listing = action == "list";
    if !listing && action != "run" {
        return Err(Error::unsupported("hook subcommand"));
    }
    let usage = if listing { LIST } else { RUN };
    if matches!(rest, [arg] if arg == "-h") {
        let out = match site {
            Site::Repository(ctx) => &mut *ctx.out,
            Site::Outside(ctx) => &mut *ctx.out,
        };
        out.write_all(usage.as_bytes()).map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut scope = false;
    let mut end = b'\n';
    let mut allow = false;
    let mut ignore = false;
    let mut file = None;
    let mut jobs = 0;
    let mut name = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" => break,
            b"--allow-unknown-hook-name" => allow = true,
            b"--no-allow-unknown-hook-name" => allow = false,
            b"-z" if listing => end = 0,
            b"--show-scope" if listing => scope = true,
            b"--no-show-scope" if listing => scope = false,
            [b'-', b'-', option @ ..] if unknown(option, listing) => {
                let _ = write!(io::stderr(), "error: unknown option `{}'\n{usage}", String::from_utf8_lossy(option));
                return Ok(ExitStatus::Usage);
            }
            flag if listing && flag.starts_with(b"-") => return Err(Error::unsupported("hook list option")),
            b"--ignore-missing" => ignore = true,
            b"--no-ignore-missing" => ignore = false,
            b"--no-to-stdin" => file = None,
            b"--to-stdin" => {
                let Some(path) = args.next() else { return Ok(ExitStatus::Usage) };
                file = Some(path.as_os_str());
            }
            b"--no-jobs" => jobs = 0,
            flag if flag == b"--jobs" || flag.starts_with(b"--jobs=") || flag.starts_with(b"-j") => {
                let short = flag.starts_with(b"-j");
                let value = match flag {
                    b"--jobs" | b"-j" => args.next().map(|a| a.as_bytes()),
                    _ => Some(&flag[if short { 2 } else { 7 }..]),
                };
                let flag = if short { "switch `j'" } else { "option `jobs'" };
                let Some(n) = value.and_then(|v| fori_repo::config_integer(v).ok()) else {
                    let reason = match value {
                        None => "requires a value",
                        Some([]) => "expects a numerical value",
                        Some(_) => "expects an integer value with an optional k/m/g suffix",
                    };
                    eprintln!("error: {flag} {reason}");
                    return Ok(ExitStatus::Usage);
                };
                let Ok(n) = i32::try_from(n) else {
                    eprintln!("error: value {n} for {flag} not in range [{},{}]", i32::MIN, i32::MAX);
                    return Ok(ExitStatus::Usage);
                };
                jobs = n;
            }
            bytes if bytes.starts_with(b"--to-stdin=") => {
                file = bytes.strip_prefix(b"--to-stdin=").map(OsStr::from_bytes)
            }
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("hook run option")),
            _ if name.is_some() => return Ok(ExitStatus::Usage),
            _ => name = Some(arg),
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
    let Some(name) = name else { return Ok(ExitStatus::Usage) };
    let Some(name) = name.to_str() else { return Err(Error::unsupported("non-UTF-8 hook name")) };
    if !allow && !Hooks::is_known(name) {
        let _ = writeln!(
            io::stderr(),
            "error: unknown hook event '{name}';\nuse --allow-unknown-hook-name to allow non-native hook names"
        );
        return Ok(ExitStatus::Failure);
    }
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err(Error::invalid("invalid hook name"));
    }
    if listing {
        if args.next().is_some() {
            return Ok(ExitStatus::Usage);
        }
        let (hooks, out) = match site {
            Site::Repository(ctx) => (Hooks::new(&ctx.repo)?, &mut *ctx.out),
            Site::Outside(ctx) => (Hooks::standalone(&ctx.config)?, &mut *ctx.out),
        };
        return list(hooks, out, name, scope, end);
    }
    let event = Event { name, jobs };
    let arguments: Vec<_> = args.map(OsString::as_os_str).collect();
    let (outcome, status) = match site {
        Site::Repository(ctx) => {
            let input = file.map(|path| crate::push::push_dir(ctx).join(path));
            ctx.hook_status(Hook::Explicit(event, &arguments, input.as_deref()))?
        }
        Site::Outside(ctx) => {
            let input = file.map(|path| ctx.cwd.join(path));
            ctx.explicit_hook(event, &arguments, input.as_deref())?
        }
    };
    if outcome == Outcome::Absent && !ignore {
        let _ = writeln!(io::stderr(), "error: cannot find a hook named {name}");
        return Ok(ExitStatus::Failure);
    }
    Ok(if status == 0 { ExitStatus::Success } else { ExitStatus::Code(status) })
}

fn unknown(option: &[u8], listing: bool) -> bool {
    // Leave abbreviations of supported Git options to the refusal path.
    let name = option.strip_prefix(b"no-").unwrap_or(option);
    let key = name.split(|c| *c == b'=').next().unwrap_or_default();
    let known = ["allow-unknown-hook-name", "help", "help-all", "end-of-options"];
    let extra: &[&str] = if listing { &["show-scope"] } else { &["ignore-missing", "to-stdin", "jobs"] };
    !known.iter().chain(extra).any(|opt| opt.as_bytes().starts_with(key))
}

fn list(hooks: Hooks<'_>, out: &mut dyn Write, event: &str, show_scope: bool, end: u8) -> Result<ExitStatus> {
    use crate::output_error;
    use fori_repo::Scope;
    let mut found = false;
    let disabled = hooks.disabled(event.as_bytes());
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
    if hooks.traditional(event).is_some() {
        emit(b"hook from hookdir", None)?;
    }
    if !found {
        let _ = writeln!(io::stderr(), "warning: no hooks found for event '{event}'");
        return Ok(ExitStatus::Failure);
    }
    Ok(ExitStatus::Success)
}
