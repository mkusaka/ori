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

#[derive(Clone, Copy)]
pub(crate) struct Event<'a>(&'a str);
impl<'a> Event<'a> {
    pub(crate) fn name(self) -> &'a str {
        self.0
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((action, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    let listing = action == "list";
    if !listing && action != "run" {
        return Err(Error::unsupported("hook subcommand"));
    }
    let mut scope = false;
    let mut end = b'\n';
    let mut allow = false;
    let mut ignore = false;
    let mut file = None;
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
            flag if listing && flag.starts_with(b"-") => return Err(Error::unsupported("hook list option")),
            b"--ignore-missing" => ignore = true,
            b"--no-ignore-missing" => ignore = false,
            b"--no-to-stdin" => file = None,
            b"--to-stdin" => {
                let Some(path) = args.next() else { return Ok(ExitStatus::Usage) };
                file = Some(path.as_os_str());
            }
            b"--jobs" | b"-j" => {
                let Some(n) = args.next() else { return Ok(ExitStatus::Usage) };
                if n != "1" && n != "0" {
                    return Err(Error::unsupported("hook jobs"));
                }
            }
            b"-j1" | b"--jobs=1" | b"-j0" | b"--jobs=0" => (),
            bytes if bytes.starts_with(b"--to-stdin=") => {
                file = bytes.strip_prefix(b"--to-stdin=").map(OsStr::from_bytes)
            }
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("hook run option")),
            _ if name.is_some() => return Ok(ExitStatus::Usage),
            _ => name = Some(arg),
        }
    }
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
        return list(ctx, name, scope, end);
    }
    let input = file.map(|path| ctx.cwd.join(path));
    let arguments: Vec<_> = args.map(OsString::as_os_str).collect();
    let (outcome, status) = ctx.hook_status(Hook::Explicit(Event(name), &arguments, input.as_deref()))?;
    if outcome == Outcome::Absent && !ignore {
        let _ = writeln!(io::stderr(), "error: cannot find a hook named {name}");
        return Ok(ExitStatus::Failure);
    }
    Ok(if status == 0 { ExitStatus::Success } else { ExitStatus::Code(status) })
}

fn list(ctx: &mut Context<'_>, event: &str, show_scope: bool, end: u8) -> Result<ExitStatus> {
    use crate::output_error;
    use fori_repo::Scope;
    let hooks = Hooks::new(&ctx.repo)?;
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
            ctx.out.write_all(label).map_err(output_error)?;
        }
        if disabled {
            ctx.out.write_all(b"event-disabled\t").map_err(output_error)?;
        } else if scope.is_some() && hooks.disabled(name) {
            ctx.out.write_all(b"disabled\t").map_err(output_error)?;
        }
        ctx.out.write_all(name).map_err(output_error)?;
        ctx.out.write_all(&[end]).map_err(output_error)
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
