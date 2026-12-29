use crate::{Context, ExitStatus, Standalone};
use fori_core::{Error, Result, child};
use fori_repo::Config;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    browse(&ctx.repo.config, &ctx.cwd, args)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    browse(&ctx.config, &ctx.cwd, args)
}

fn usage() -> ExitStatus {
    eprintln!("usage: git web--browse [--browser=browser|--tool=browser] [--config=conf.var] url/file ...");
    ExitStatus::Failure
}

fn browse(config: &Config, cwd: &Path, mut args: &[OsString]) -> Result<ExitStatus> {
    let mut browser = None;
    let mut key = None;
    while let Some((arg, rest)) = args.split_first() {
        let bytes = arg.as_bytes();
        if !bytes.starts_with(b"-") || bytes == b"--" {
            break;
        }
        let mut parts = bytes.splitn(2, |&c| c == b'=');
        let target = match parts.next() {
            Some(b"-b" | b"-t" | b"--browser" | b"--tool") => &mut browser,
            Some(b"-c" | b"--config") => &mut key,
            _ => return Ok(usage()),
        };
        args = rest;
        *target = if let Some(value) = parts.next() {
            Some(value)
        } else if let Some((value, rest)) = args.split_first() {
            args = rest;
            Some(value.as_bytes())
        } else {
            return Ok(usage());
        };
    }
    if args.is_empty() {
        return Ok(usage());
    }
    let browser = browser
        .filter(|v| !v.is_empty())
        .or_else(|| key.and_then(|k| config.get(std::str::from_utf8(k).ok()?)).filter(|v| !v.is_empty()))
        .or_else(|| config.get("web.browser").filter(|v| !v.is_empty()))
        .ok_or_else(|| Error::refused("web--browse: set web.browser or --browser"))?;
    launch(config, cwd, browser, args)
}

pub(crate) fn launch(config: &Config, cwd: &Path, browser: &[u8], urls: &[OsString]) -> Result<ExitStatus> {
    let setting = |suffix: &[u8]| {
        let key = [b"browser.".as_slice(), browser, suffix].concat();
        config.entries().rev().find(|(_, k, _)| *k == key).and_then(|(_, _, v)| v).filter(|v| !v.is_empty())
    };
    let mut command = match browser {
        b"w3m" | b"elinks" | b"links" | b"lynx" | b"open" | b"cygstart" | b"xdg-open" => {
            let path = setting(b".path").ok_or_else(|| {
                Error::refused(format_args!("browser.{}.path is not configured", browser.escape_ascii()))
            })?;
            Command::new(OsStr::from_bytes(path))
        }
        b"firefox" | b"iceweasel" | b"seamonkey" | b"iceape" | b"chrome" | b"google-chrome" | b"chromium"
        | b"chromium-browser" | b"konqueror" | b"opera" | b"dillo" | b"start" => {
            return Err(Error::refused(format_args!("web--browse --browser={}", browser.escape_ascii())));
        }
        _ => {
            let script = setting(b".cmd").ok_or_else(|| {
                Error::refused(format_args!("browser.{}.cmd is not configured", browser.escape_ascii()))
            })?;
            let mut body = OsStr::from_bytes(script).to_owned();
            body.push(" \"$@\"");
            let mut sh = Command::new("/bin/sh");
            sh.arg("-c").arg(body).arg("git-web--browse");
            sh
        }
    };
    let status = fori_core::child::status(command.current_dir(cwd).args(urls), "browser")
        .map_err(|e| Error::io("run browser", cwd, e))?;
    Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)))
}
