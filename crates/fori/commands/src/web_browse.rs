use crate::{Context, ExitStatus, Standalone, config, output_error};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

pub(super) const USAGE: &str =
    "usage: git web--browse [--browser=browser|--tool=browser] [--config=conf.var] url/file ...";

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    browse(&ctx.repo.config, &ctx.cwd, &ctx.overrides, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    browse(&ctx.config, &ctx.cwd, &ctx.overrides, args)
}

pub(super) fn usage() -> Result<ExitStatus> {
    diagnostic(&[USAGE.as_bytes()])?;
    Ok(ExitStatus::Failure)
}

fn diagnostic(parts: &[&[u8]]) -> Result<()> {
    let mut err = io::stderr().lock();
    for part in parts {
        err.write_all(part).map_err(output_error)?;
    }
    err.write_all(b"\n").map_err(output_error)
}

// Shell command substitution removes all trailing LFs, not spaces or embedded lines.
fn substituted(mut value: &[u8]) -> &[u8] {
    while let Some(rest) = value.strip_suffix(b"\n") {
        value = rest;
    }
    value
}

fn setting<'a>(config: &'a Config, key: &[u8]) -> Option<&'a [u8]> {
    config
        .entries()
        .rev()
        .find(|(_, k, _)| *k == key)
        .and_then(|(_, _, v)| v)
        .map(substituted)
        .filter(|v| !v.is_empty())
}

pub(super) fn configured<'a>(config: &'a Config, key: Option<&[u8]>) -> Result<Option<&'a [u8]>> {
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        // The script expands this selector unquoted. Do not turn it into extra config arguments.
        if key.starts_with(b"-") || key.iter().any(|b| b" \t\n*?[".contains(b)) {
            return Err(Error::refused("web--browse --config"));
        }
        if let Ok(canonical) = config::canonical(key) {
            if let Some(value) = setting(config, &canonical) {
                return Ok(Some(value));
            }
        } else {
            diagnostic(&[b"error: ", config::key_error(key), key])?;
        }
    }
    Ok(setting(config, b"web.browser"))
}

fn browse(config: &Config, cwd: &Path, overrides: &[OsString], mut args: &[OsString]) -> Result<ExitStatus> {
    let mut browser = None;
    let mut key = None;
    while let Some((arg, rest)) = args.split_first() {
        let bytes = arg.as_bytes();
        // The shell helper passes the separator itself to the browser.
        if !bytes.starts_with(b"-") || bytes == b"--" {
            break;
        }
        let target = match bytes {
            b"-b" | b"-t" => &mut browser,
            b"-c" => &mut key,
            b if b.starts_with(b"--browser") || b.starts_with(b"--tool") => &mut browser,
            b if b.starts_with(b"--config") => &mut key,
            _ => return usage(),
        };
        args = rest;
        *target = if let Some(eq) = bytes.iter().position(|&b| b == b'=') {
            Some(substituted(&bytes[eq + 1..]))
        } else if let Some((value, rest)) = args.split_first() {
            args = rest;
            Some(value.as_bytes())
        } else {
            return usage();
        };
    }
    if args.is_empty() {
        return usage();
    }
    let explicit = browser.filter(|v| !v.is_empty());
    let browser = match explicit {
        Some(name) => name,
        None => configured(config, key)?.ok_or_else(|| Error::refused("web--browse: set web.browser or --browser"))?,
    };
    launch(config, cwd, browser, args, explicit.is_some(), |cmd| {
        if let Some(parameters) = fori_repo::child_parameters(overrides) {
            cmd.env("GIT_CONFIG_PARAMETERS", parameters);
        }
        crate::options::helper_search(cmd, cwd, None)
    })
}

// Git asks the host shell's `type` before launching. Some shells find a non-executable
// file, then fail at invocation (126); others reject it during lookup (1).
// Keep paths and URLs out of the script. Bare names must not turn URLs into builtin input.
const READER: &str = r#"browser=$1
shift
if ! type "$1" >/dev/null 2>&1; then
    printf "The browser %s is not available as '%s'.\n" "$browser" "$1" >&2
    exit 1
fi
case "$1" in
    */*|-*) "$@" ;;
    *) exec "$@" ;;
esac"#;

pub(super) fn launch(
    config: &Config,
    cwd: &Path,
    browser: &[u8],
    urls: &[OsString],
    explicit: bool,
    prepare: impl FnOnce(&mut Command) -> Result<()>,
) -> Result<ExitStatus> {
    let lookup = |suffix: &[u8]| setting(config, &[b"browser.".as_slice(), browser, suffix].concat());
    let mut command = Command::new("/bin/sh");
    command.arg("-c");
    match browser {
        b"w3m" | b"elinks" | b"links" | b"lynx" | b"open" | b"cygstart" | b"xdg-open" => {
            let path = lookup(b".path").ok_or_else(|| {
                Error::refused(format_args!("browser.{}.path is not configured", browser.escape_ascii()))
            })?;
            command.arg(READER).arg("git-web--browse").arg(OsStr::from_bytes(browser)).arg(OsStr::from_bytes(path));
        }
        b"firefox" | b"iceweasel" | b"seamonkey" | b"iceape" | b"chrome" | b"google-chrome" | b"chromium"
        | b"chromium-browser" | b"konqueror" | b"opera" | b"dillo" | b"start" => {
            return Err(Error::refused(format_args!("web--browse --browser={}", browser.escape_ascii())));
        }
        _ => {
            let Some(script) = lookup(b".cmd") else {
                if explicit {
                    if browser.contains(&b'\n') {
                        diagnostic(&[b"error: invalid key (newline): browser.", browser, b".cmd"])?;
                    }
                    diagnostic(&[b"Unknown browser '", browser, b"'."])?;
                    return Ok(ExitStatus::Failure);
                }
                return Err(Error::refused("web--browse: automatic browser selection"));
            };
            let trimmed = script.trim_ascii_end();
            if trimmed.is_empty() || script.starts_with(b"-") || script[trimmed.len()..].contains(&b'\n') {
                return Err(Error::refused("web--browse: invalid browser command"));
            }
            // A trailing LF here would put the first URL in command position.
            let mut body = OsStr::from_bytes(script).to_owned();
            body.push(" \"$@\"");
            command.arg(body).arg("git-web--browse");
        }
    }
    prepare(&mut command)?;
    let status =
        child::status(command.current_dir(cwd).args(urls), "browser").map_err(|e| Error::io("run browser", cwd, e))?;
    Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))
}
