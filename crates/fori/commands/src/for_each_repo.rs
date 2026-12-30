//! Run the same fori binary in each configured repository, in config order.
use crate::{COMMANDS, Context, ExitStatus, Standalone, config, rev_parse::LOCAL_ENV};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd), &ctx.overrides, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, &ctx.overrides, args)
}

fn execute(config: &Config, cwd: &Path, overrides: &[OsString], mut args: &[OsString]) -> Result<ExitStatus> {
    let mut key = None;
    let mut keep = false;
    while let Some((arg, rest)) = args.split_first() {
        match arg.as_bytes() {
            b"--" => {
                args = rest;
                break;
            }
            b"--keep-going" => keep = true,
            b"--no-keep-going" => keep = false,
            b"--config" => {
                let Some((value, next)) = rest.split_first() else { return Ok(ExitStatus::Usage) };
                key = Some(value.as_bytes());
                args = next;
                continue;
            }
            bytes if bytes.starts_with(b"--config=") => key = bytes.strip_prefix(b"--config="),
            bytes if bytes.starts_with(b"-") => return Err(Error::unsupported("for-each-repo option")),
            _ => break,
        }
        args = rest;
    }
    let Some(key) = key else { return Err(Error::invalid("missing --config=<config>")) };
    let Ok(key) = config::canonical(key) else {
        let key = String::from_utf8_lossy(key);
        if key.ends_with('.') {
            let _ = writeln!(io::stderr(), "error: key does not contain variable name: {key}");
        }
        // Usage text from Git builtin/for-each-repo.c and parse-options.
        let _ = writeln!(
            io::stderr(),
            "fatal: got bad config --config={key}\n\nusage: git for-each-repo --config=<config> [--] <arguments>\n\n    --[no-]config <config>\n                          config key storing a list of repository paths\n    --[no-]keep-going     keep going even if command fails in a repository\n"
        );
        return Ok(ExitStatus::Usage);
    };
    let key = std::str::from_utf8(&key).map_err(|_| Error::unsupported("non-UTF-8 repository list key"))?;
    if config.all(key).any(|v| v.is_none()) {
        let _ = writeln!(io::stderr(), "error: missing value for '{key}'");
        return Ok(ExitStatus::Usage);
    }
    // Validate the whole list before the first child can change anything.
    let repos = config.paths(key).collect::<Result<Vec<_>>>()?;
    if repos.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if !args.first().is_some_and(|name| COMMANDS.iter().any(|(key, _)| *key == name.as_bytes())) {
        return Err(Error::unsupported("for-each-repo requires a registered command"));
    }
    let exe = env::current_exe().map_err(|e| Error::io("resolve executable", "fori", e))?;
    // Forward config as Git does, without exposing --config-env values in child argv or traces.
    let parameters = fori_repo::child_parameters(overrides);
    let mut result = ExitStatus::Success;
    for repo in repos {
        let mut cmd = Command::new(&exe);
        cmd.current_dir(cwd.join(&repo));
        for var in LOCAL_ENV.split(|&b| b == b'\n') {
            if !matches!(var, b"" | b"GIT_CONFIG_PARAMETERS" | b"GIT_CONFIG_COUNT") {
                cmd.env_remove(OsStr::from_bytes(var));
            }
        }
        if let Some(parameters) = &parameters {
            cmd.env("GIT_CONFIG_PARAMETERS", parameters);
        }
        let status = match fori_core::child::status(cmd.args(args), "for-each-repo") {
            Ok(status) => status,
            Err(e) if !cwd.join(&repo).is_dir() => {
                let reason = e.to_string();
                let reason = reason.split(" (os error ").next().unwrap_or(&reason);
                let _ = writeln!(io::stderr(), "fatal: cannot change to '{}': {reason}", repo.display());
                if !keep {
                    return Ok(ExitStatus::Fatal);
                }
                result = ExitStatus::Failure;
                continue;
            }
            Err(e) => return Err(Error::io("run", &exe, e)),
        };
        if !status.success() {
            if !keep {
                return Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(1)));
            }
            result = ExitStatus::Failure;
        }
    }
    Ok(result)
}
