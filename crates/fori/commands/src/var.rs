use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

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
    execute(&ctx.repo.config, ctx.repo.layout.config_base(&ctx.cwd), ctx.out, args)
}

pub(super) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, &ctx.cwd, ctx.out, args)
}

fn execute(config: &Config, cwd: &Path, out: &mut dyn Write, mut args: &[OsString]) -> Result<ExitStatus> {
    if matches!(args, [arg] if matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")) {
        out.write_all(b"\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut list = false;
    let mut nul = false;
    while let Some((arg, tail)) = args.split_first() {
        let Some(opts) = arg.as_bytes().strip_prefix(b"-").filter(|v| !v.is_empty()) else { break };
        args = tail;
        match opts {
            b"-" | b"-end-of-options" => break,
            b"-help" | b"-help-all" => return crate::help::usage(out, b"var"),
            [b'-', long @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
                return crate::help::usage_error(b"var");
            }
            _ if crate::options::short_typo(arg.as_bytes(), &[]) => return Ok(ExitStatus::Usage),
            _ => (),
        }
        for (index, &opt) in opts.iter().enumerate() {
            match opt {
                b'l' => list = true,
                b'z' => nul = true,
                b'h' => return crate::help::usage(out, b"var"),
                _ if !opt.is_ascii() => {
                    eprintln!(
                        "error: unknown non-ascii option in string: `-{}'",
                        String::from_utf8_lossy(&opts[index..])
                    );
                    return crate::help::usage_error(b"var");
                }
                _ => {
                    eprintln!("error: unknown switch `{}'", if opt.is_ascii_control() { '?' } else { char::from(opt) });
                    return crate::help::usage_error(b"var");
                }
            }
        }
    }
    if list != args.is_empty() {
        return crate::help::usage_error(b"var");
    }
    let mut bytes = Vec::new();
    // A later invalid declaration or variable does not suppress earlier records.
    let result = render(config, cwd, args, nul, &mut bytes);
    out.write_all(&bytes).map_err(output_error)?;
    match result? {
        ExitStatus::Usage => crate::help::usage_error(b"var"),
        status => Ok(status),
    }
}

fn render(config: &Config, cwd: &Path, args: &[OsString], nul: bool, bytes: &mut Vec<u8>) -> Result<ExitStatus> {
    let list = args.is_empty();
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
    // Git processes every declaration before reading variables, even overridden ones.
    let mut attributes = None;
    for (index, (source, key, value)) in config.entries().enumerate() {
        if list {
            record(Some(key), value);
        }
        if !matches!(key, b"core.commentchar" | b"core.commentstring" | b"core.attributesfile") {
            continue;
        }
        let name = String::from_utf8_lossy(key);
        let problem = match value {
            None => format!("missing value for '{name}'"),
            Some(raw) if key == b"core.attributesfile" => {
                attributes = crate::config::path_value(cwd, raw)?.map(|p| PathBuf::from(OsStr::from_bytes(&p)));
                continue;
            }
            Some(b"") => format!("{name} must have at least one character"),
            Some(raw) if raw.contains(&b'\n') => format!("{name} cannot contain newline"),
            _ => continue,
        };
        eprintln!("error: {problem}");
        return Err(Error::invalid(match (&source.file, config.entry_line(index)) {
            (Some(path), Some(line)) => {
                let path = path.strip_prefix(cwd).unwrap_or(path);
                format!("bad config variable '{name}' in file '{}' at line {line}", path.display())
            }
            _ => format!("unable to parse '{name}' from command-line config"),
        }));
    }
    let mut status = ExitStatus::Success;
    let keys = if list { KEYS.to_vec() } else { args.iter().map(|a| a.to_str().unwrap_or_default()).collect() };
    let named = keys.len() != 1;
    for key in keys {
        if !KEYS.contains(&key) {
            status = ExitStatus::Usage;
            break;
        }
        let values = values(config, key, list, attributes.as_deref())?;
        if !named && values.is_empty() {
            status = ExitStatus::Failure;
        }
        for value in values {
            record(named.then_some(key.as_bytes()), Some(&value));
        }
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

fn paths(key: &str, attributes: Option<&Path>) -> Result<Vec<Vec<u8>>> {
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
            paths.extend(attributes.map(Path::to_owned).or_else(|| xdg().map(|p| p.join("attributes"))))
        }
        _ => {
            let system = key == "GIT_CONFIG_SYSTEM";
            let disable = if system { "GIT_CONFIG_NOSYSTEM" } else { "GIT_ATTR_NOSYSTEM" };
            if !fori_repo::env_bool(disable, false)? {
                paths.push(if system {
                    env::var_os(key).map(PathBuf::from).unwrap_or_else(Config::system_path)
                } else {
                    PathBuf::from("/etc/gitattributes")
                });
            }
        }
    }
    Ok(paths
        .into_iter()
        .map(|path| {
            let raw = path.as_os_str().as_bytes();
            let directory = raw.ends_with(b"/.") || raw.ends_with(b"/..");
            let mut path = Config::normalize_path(path);
            if directory && !path.as_os_str().is_empty() {
                path.push("");
            }
            path.into_os_string().into_vec()
        })
        .collect())
}

fn values(c: &Config, key: &str, list: bool, attributes: Option<&Path>) -> Result<Vec<Vec<u8>>> {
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
        "GIT_COMMENT_STRING" => Some(crate::config::editor::comment_prefix(c)?.to_vec()),
        "GIT_HOSTNAME" => fori_repo::hostname().map(OsStringExt::into_vec),
        "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" | "GIT_ATTR_SYSTEM" | "GIT_ATTR_GLOBAL" => {
            return paths(key, attributes);
        }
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
