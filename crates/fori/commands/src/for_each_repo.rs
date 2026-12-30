//! Run the same fori binary in each configured repository, in config order.
use crate::{COMMANDS, Context, ExitStatus, Standalone, config, help, options, rev_parse::LOCAL_ENV};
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
    execute(&ctx.repo.config, ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.cwd), &ctx.overrides, args, ctx.out)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, &ctx.overrides, args, ctx.out)
}

const COMMAND: &[u8] = b"for-each-repo";
const NAMES: &[&[u8]] = &[b"config", b"keep-going"];

fn bad_key(key: &[u8], prefix: &[u8], suffix: &[u8]) -> Result<ExitStatus> {
    let mut err = io::stderr().lock();
    for part in [b"error: ".as_slice(), prefix, key, suffix, b"\nfatal: got bad config --config=", key, b"\n\n"] {
        err.write_all(part).map_err(crate::output_error)?;
    }
    help::usage(&mut err, COMMAND)?;
    Ok(ExitStatus::Usage)
}

fn execute(
    config: &Config,
    cwd: &Path,
    overrides: &[OsString],
    mut args: &[OsString],
    out: &mut dyn Write,
) -> Result<ExitStatus> {
    let mut key = None;
    let mut keep = false;
    while let Some((arg, rest)) = args.split_first() {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                args = rest;
                break;
            }
            b"--help" | b"--help-all" | [b'-', b'h', ..] => return help::usage(out, COMMAND),
            [b'-', b'-', long @ ..] => {
                let Some((name, positive)) = options::long_option(long, NAMES)? else {
                    return help::usage_error(COMMAND);
                };
                let inline = long.splitn(2, |&b| b == b'=').nth(1);
                if name == b"config" && positive {
                    if let Some(value) = inline {
                        key = Some(value);
                    } else {
                        let Some((value, next)) = rest.split_first() else {
                            eprintln!("error: option `config' requires a value");
                            return Ok(ExitStatus::Usage);
                        };
                        key = Some(value.as_bytes());
                        args = next;
                        continue;
                    }
                } else if inline.is_some() {
                    return options::no_value(name, positive);
                } else if name == b"config" {
                    key = None;
                } else {
                    keep = positive;
                }
            }
            [b'-', short, ..] => {
                if options::short_typo(arg.as_bytes(), NAMES) {
                    return Ok(ExitStatus::Usage);
                }
                eprintln!("error: unknown switch `{}'", char::from(*short));
                return help::usage_error(COMMAND);
            }
            _ => break,
        }
        args = rest;
    }
    let Some(key) = key else { return Err(Error::invalid("missing --config=<config>")) };
    let Ok(canonical) = config::canonical(key) else {
        let reason = match key.iter().rposition(|&b| b == b'.') {
            None | Some(0) => "key does not contain a section: ",
            Some(i) if i + 1 == key.len() => "key does not contain variable name: ",
            _ => "invalid key: ",
        };
        return bad_key(key, reason.as_bytes(), b"");
    };
    // Validate every entry before expanding paths or starting any child. Keep the
    // indexed lookup for ordinary names; subsection bytes need not be UTF-8.
    let values: Option<Vec<_>> = if let Ok(name) = std::str::from_utf8(&canonical) {
        config.all(name).collect()
    } else {
        config.entries().filter_map(|(_, name, value)| (name == canonical).then_some(value)).collect()
    };
    let Some(values) = values else { return bad_key(key, b"missing value for '", b"'") };
    let repos = values.into_iter().map(Config::expand_path).collect::<Result<Vec<_>>>()?;
    if repos.is_empty() {
        return Ok(ExitStatus::Success);
    }
    if !matches!(args, [flag] if flag == "-v" || flag == "--version")
        && !args.first().is_some_and(|name| COMMANDS.iter().any(|(key, _)| *key == name.as_bytes()))
    {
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
                let mut err = io::stderr().lock();
                err.write_all(b"fatal: cannot change to '")
                    .and_then(|_| err.write_all(repo.as_os_str().as_bytes()))
                    .and_then(|_| writeln!(err, "': {reason}"))
                    .map_err(crate::output_error)?;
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
