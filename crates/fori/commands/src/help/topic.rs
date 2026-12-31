//! Resolve a manual page without dispatching the command being described.
use super::{BUILTINS, listing, man};
use crate::{ExitStatus, alias, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt, path::Path};

fn validate<'a>(config: &'a Config, cwd: &Path) -> Result<man::Viewers<'a>> {
    let mut viewers = man::Viewers::default();
    for (index, (source, key, value)) in config.entries().enumerate() {
        if !matches!(key, b"help.format" | b"help.htmlpath" | b"man.viewer")
            && !key.strip_prefix(b"man.").is_some_and(|viewer| viewer.ends_with(b".cmd") || viewer.ends_with(b".path"))
        {
            continue;
        }
        let Some(value) = value else {
            let name = String::from_utf8_lossy(key);
            eprintln!("error: missing value for '{name}'");
            if let (Some(path), Some(line)) = (&source.file, config.entry_line(index)) {
                let path = path.strip_prefix(cwd).unwrap_or(path);
                return Err(Error::invalid(format!(
                    "bad config variable '{name}' in file '{}' at line {line}",
                    path.display()
                )));
            }
            return Err(Error::invalid(format!("unable to parse '{name}' from command-line config")));
        };
        if let Some(setting) = key.strip_prefix(b"man.") {
            viewers.add(setting, value)?;
        }
        if key == b"help.format" && !matches!(value, b"man" | b"info" | b"web" | b"html") {
            return Err(Error::invalid(format!("unrecognized help format '{}'", String::from_utf8_lossy(value))));
        }
    }
    Ok(viewers)
}

fn definition(out: &mut dyn Write, name: &[u8], value: &[u8]) -> Result<()> {
    for part in [b"'".as_slice(), name, b"' is aliased to '", value, b"'\n"] {
        out.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

pub(super) fn show(
    config: &Config,
    cwd: &Path,
    out: &mut dyn Write,
    topic: &[u8],
    exclude_guides: bool,
    format: Option<&[u8]>,
    env: &super::Environment<'_>,
) -> Result<ExitStatus> {
    let viewers = validate(config, cwd)?;
    let manual = |name: &[u8], command| manual(config, cwd, name, command, format, &viewers, env);
    // Some commands installed as dashed scripts by Git are built into this client.
    let registered = |word: &[u8]| crate::COMMANDS.iter().any(|(key, _)| *key == word);
    if registered(topic) || BUILTINS.split_ascii_whitespace().any(|name| name.as_bytes() == topic) {
        return manual(topic, true);
    }
    let exec = env.directory()?;
    let commands = listing::topic_commands(cwd, env.cwd, Path::new(&exec))?;
    let known = |word: &[u8]| commands.main.contains(word) || commands.others.contains(word);
    if known(topic) {
        return manual(topic, true);
    }
    let words = if let Some(value) = alias::lookup(config, cwd, topic)? {
        if !exclude_guides || value.starts_with(b"!") {
            definition(out, topic, value)?;
            return Ok(ExitStatus::Success);
        }
        definition(&mut std::io::stderr().lock(), topic, value)?;
        alias::words(OsStr::from_bytes(topic), value)?
    } else if exclude_guides {
        match alias::suggest_help(OsStr::from_bytes(topic), config, cwd, &commands)? {
            alias::Resolution::Done(status) => return Ok(status),
            alias::Resolution::Expand(words) => words,
        }
    } else {
        return manual(topic, false);
    };
    // Like Git's check_git_cmd, use only word zero, never recursive alias expansion.
    let name = words.first().ok_or_else(|| Error::invalid("empty help target"))?.as_bytes();
    manual(name, registered(name) || known(name))
}

fn manual(
    config: &Config,
    cwd: &Path,
    name: &[u8],
    command: bool,
    format: Option<&[u8]>,
    viewers: &man::Viewers<'_>,
    env: &super::Environment<'_>,
) -> Result<ExitStatus> {
    // Topic bytes become part of a local path or a URL, not a free-form browser argument.
    if name.iter().any(|&b| b.is_ascii() && !b.is_ascii_alphanumeric() && !matches!(b, b'-' | b'_' | b'.')) {
        return Err(Error::refused("unsafe help topic"));
    }
    let prefix: &[u8] = if name.starts_with(b"git") || (!command && name == b"scalar") {
        b""
    } else if command {
        b"git-"
    } else {
        b"git"
    };
    match format.or_else(|| config.get("help.format")).unwrap_or(b"man") {
        b"web" | b"html" if env.exec.is_some() => Err(Error::unsupported("exec-path override for web help")),
        b"web" | b"html" => {
            let root = config
                .get("help.htmlpath")
                .ok_or_else(|| Error::refused("help --web: help.htmlPath is not configured"))?;
            let file = [root, b"/", prefix, name, b".html"].concat();
            let path = OsStr::from_bytes(&file);
            if !root.windows(3).any(|w| w == b"://") && !cwd.join(path).is_file() {
                return Err(Error::invalid(format!("'{}': documentation file not found.", path.to_string_lossy())));
            }
            if file.starts_with(b"-") {
                return Err(Error::refused("help --web: option-like HTML path"));
            }
            let browser = crate::web_browse::configured(config, Some(b"help.browser"))?
                .ok_or_else(|| Error::refused("help --web: set help.browser or web.browser"))?;
            crate::web_browse::launch(config, cwd, browser, &[path.to_owned()], false, |cmd| env.child(cmd))
        }
        b"man" => viewers.show(cwd, &[prefix, name].concat(), env),
        _ => Err(Error::refused("help --man, --info or help.format: manual viewer")),
    }
}
