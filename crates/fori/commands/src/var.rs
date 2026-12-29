use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::Result;
use fori_repo::Config;
use std::{env, ffi::OsString, io::Write, os::unix::ffi::OsStringExt, path::PathBuf};

// Listing order from Git builtin/var.c:git_vars.
const KEYS: &[&str] = &[
    "GIT_COMMITTER_IDENT",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
    "GIT_AUTHOR_IDENT",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_DEFAULT_BRANCH",
    "GIT_SHELL_PATH",
    "GIT_ATTR_SYSTEM",
    "GIT_ATTR_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_GLOBAL",
    "GIT_COMMENT_STRING",
    "GIT_HOSTNAME",
];

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.repo.config, ctx.out, args)
}

pub(super) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, ctx.out, args)
}

fn execute(config: &Config, out: &mut dyn Write, mut args: &[OsString]) -> Result<ExitStatus> {
    let mut list = false;
    let mut nul = false;
    while let Some((arg, tail)) = args.split_first() {
        let Some(opts) = arg.as_encoded_bytes().strip_prefix(b"-") else { break };
        args = tail;
        if opts == b"-" {
            break;
        }
        for opt in opts {
            match opt {
                b'l' => list = true,
                b'z' => nul = true,
                _ => return Ok(ExitStatus::Usage),
            }
        }
    }
    if list != args.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let mut bytes = Vec::new();
    let mut record = |key: Option<&[u8]>, value: Option<&[u8]>| {
        if let Some(key) = key {
            bytes.extend_from_slice(key);
            if value.is_some() {
                bytes.push(if nul { b'\n' } else { b'=' });
            }
        }
        bytes.extend_from_slice(value.unwrap_or_default());
        bytes.push(if nul { 0 } else { b'\n' });
    };
    if list {
        for (_, key, value) in config.entries() {
            record(Some(key), value);
        }
    }
    let mut status = ExitStatus::Success;
    let keys = if list { KEYS.to_vec() } else { args.iter().map(|a| a.to_str().unwrap_or_default()).collect() };
    let named = keys.len() != 1;
    for key in keys {
        if !KEYS.contains(&key) {
            status = ExitStatus::Usage;
            break;
        }
        let values = values(config, key, list)?;
        if !named && values.is_empty() {
            status = ExitStatus::Failure;
        }
        for value in values {
            record(named.then_some(key.as_bytes()), Some(&value));
        }
    }
    out.write_all(&bytes).map_err(output_error)?;
    if status == ExitStatus::Usage {
        crate::help::usage(&mut std::io::stderr(), b"var")?;
        eprintln!(
            "\n    -l                    list all variables\n    -z                    terminate entries with NUL\n"
        );
    }
    Ok(status)
}

fn variable(key: &str) -> Option<Vec<u8>> {
    env::var_os(key).map(OsStringExt::into_vec)
}

pub(super) fn editor(config: &Config) -> Option<Vec<u8>> {
    let dumb = env::var_os("TERM").is_none_or(|t| t == "dumb");
    variable("GIT_EDITOR")
        .or_else(|| config.get("core.editor").map(<[u8]>::to_vec))
        .or_else(|| if dumb { None } else { variable("VISUAL") })
        .or_else(|| variable("EDITOR"))
        .or_else(|| (!dumb).then(|| b"vi".to_vec()))
}

fn xdg() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|p| p.join("git"))
}

fn paths(c: &Config, key: &str) -> Result<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    match key {
        "GIT_CONFIG_GLOBAL" => {
            if let Some(file) = env::var_os(key) {
                if !file.is_empty() {
                    paths.push(PathBuf::from(file));
                }
            } else {
                paths.extend(xdg().map(|p| p.join("config")));
                paths.extend(env::var_os("HOME").map(|p| PathBuf::from(p).join(".gitconfig")));
            }
        }
        "GIT_ATTR_GLOBAL" => {
            paths.extend(c.path("core.attributesfile")?.or_else(|| xdg().map(|p| p.join("attributes"))))
        }
        _ => {
            let system = key == "GIT_CONFIG_SYSTEM";
            let disable = if system { "GIT_CONFIG_NOSYSTEM" } else { "GIT_ATTR_NOSYSTEM" };
            if !variable(disable).is_some_and(|v| fori_repo::config_boolean(Some(&v)).unwrap_or(false)) {
                paths.push(if system { Config::system_path() } else { PathBuf::from("/etc/gitattributes") });
            }
        }
    }
    Ok(paths.into_iter().map(|p| p.into_os_string().into_vec()).collect())
}

fn values(c: &Config, key: &str, list: bool) -> Result<Vec<Vec<u8>>> {
    let setting = |key| c.get(key).map(<[u8]>::to_vec);
    let value = match key {
        "GIT_EDITOR" => editor(c),
        "GIT_SEQUENCE_EDITOR" => variable(key).or_else(|| setting("sequence.editor")).or_else(|| editor(c)),
        "GIT_PAGER" => Some(crate::pager::program(c, None).unwrap_or_else(|| "cat".into()).into_vec()),
        "GIT_SHELL_PATH" => Some(b"/bin/sh".to_vec()),
        "GIT_DEFAULT_BRANCH" => Some(
            variable("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME")
                .filter(|v| !v.is_empty())
                .or_else(|| setting("init.defaultbranch"))
                .unwrap_or_else(|| b"master".to_vec()),
        ),
        "GIT_COMMENT_STRING" => Some(
            c.entries()
                .rev()
                .find_map(|(_, k, v)| matches!(k, b"core.commentchar" | b"core.commentstring").then_some(v).flatten())
                .filter(|v| !v.eq_ignore_ascii_case(b"auto"))
                .unwrap_or(b"#")
                .to_vec(),
        ),
        "GIT_HOSTNAME" => fori_repo::hostname().map(OsStringExt::into_vec),
        "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" | "GIT_ATTR_SYSTEM" | "GIT_ATTR_GLOBAL" => return paths(c, key),
        _ => {
            let author = key.starts_with("GIT_AUTHOR_");
            let id = if list {
                c.listed_ident(author)
            } else if author {
                c.author()
            } else {
                c.committer()
            };
            if list && id.is_err() {
                return Ok(Vec::new());
            }
            let id = id?;
            let [name, email, date] = crate::commit::author_environment(&id)?;
            Some(match key.rsplit('_').next() {
                Some("NAME") => name.into_vec(),
                Some("EMAIL") => email.into_vec(),
                Some("DATE") => date.as_encoded_bytes().strip_prefix(b"@").unwrap_or_default().to_vec(),
                _ => id,
            })
        }
    };
    Ok(value.into_iter().collect())
}
