use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ori_core::config::{Config, canonical_bool};
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::repo::Repository;
use ori_core::worktree::os_bytes;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git var (-l | <variable>)";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('l'), "list", false, "list variables"),
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    let repo = Repository::discover().ok();
    let config = Config::read_all(repo.as_ref())?;
    if parsed.is_set("list") {
        if !parsed.arguments.is_empty() {
            return Err(Error::Usage(format!("{USAGE}\n")));
        }
        return list_variables(&config);
    }
    if parsed.arguments.len() != 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    let variable = parsed.arguments[0]
        .to_str()
        .ok_or_else(|| Error::fatal("variable name must be UTF-8"))?;
    let values = variable_values(variable, &config)?;
    if values.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    let mut stdout = io::stdout().lock();
    for value in values {
        stdout.write_all(&value)?;
        stdout.write_all(b"\n")?;
    }
    Ok(())
}

fn list_variables(config: &Config) -> Result<()> {
    let mut output = Vec::new();
    for entry in &config.entries {
        output.extend_from_slice(entry.name().as_bytes());
        output.push(b'=');
        output.extend_from_slice(entry.value_or_true().as_bytes());
        output.push(b'\n');
    }
    for variable in [
        "GIT_COMMITTER_IDENT",
        "GIT_AUTHOR_IDENT",
        "GIT_EDITOR",
        "GIT_SEQUENCE_EDITOR",
        "GIT_PAGER",
        "GIT_DEFAULT_BRANCH",
        "GIT_SHELL_PATH",
        "GIT_ATTR_SYSTEM",
        "GIT_ATTR_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_GLOBAL",
    ] {
        if let Ok(values) = variable_values(variable, config) {
            for value in values {
                output.extend_from_slice(variable.as_bytes());
                output.push(b'=');
                output.extend_from_slice(&value);
                output.push(b'\n');
            }
        }
    }
    io::stdout().lock().write_all(&output)?;
    Ok(())
}

fn variable_values(variable: &str, config: &Config) -> Result<Vec<Vec<u8>>> {
    let values = match variable {
        "GIT_AUTHOR_IDENT" => vec![identity(IdentityRole::Author, config)?],
        "GIT_COMMITTER_IDENT" => vec![identity(IdentityRole::Committer, config)?],
        "GIT_DEFAULT_BRANCH" => vec![
            config
                .value("init.defaultbranch")
                .map(str::to_owned)
                .or_else(|| std::env::var("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME").ok())
                .unwrap_or_else(|| "master".to_owned())
                .into_bytes(),
        ],
        "GIT_EDITOR" => editor(config).into_iter().map(os_bytes_owned).collect(),
        "GIT_SEQUENCE_EDITOR" => sequence_editor(config)
            .into_iter()
            .map(os_bytes_owned)
            .collect(),
        "GIT_PAGER" => vec![git_pager(config)?.into_bytes()],
        "GIT_SHELL_PATH" => vec![b"/bin/sh".to_vec()],
        "GIT_ATTR_SYSTEM" => {
            if std::env::var("GIT_ATTR_NOSYSTEM").is_ok_and(|value| is_true(&value)) {
                Vec::new()
            } else {
                vec![std::env::var_os("GIT_ATTR_SYSTEM").map_or_else(
                    || b"/etc/gitattributes".to_vec(),
                    |path| os_bytes(&path).to_vec(),
                )]
            }
        }
        "GIT_ATTR_GLOBAL" => global_attributes_path()
            .into_iter()
            .map(os_bytes_owned)
            .collect(),
        "GIT_CONFIG_SYSTEM" => {
            if std::env::var("GIT_CONFIG_NOSYSTEM").is_ok_and(|value| is_true(&value)) {
                Vec::new()
            } else {
                vec![std::env::var_os("GIT_CONFIG_SYSTEM").map_or_else(
                    || b"/etc/gitconfig".to_vec(),
                    |path| os_bytes(&path).to_vec(),
                )]
            }
        }
        "GIT_CONFIG_GLOBAL" => global_config_paths()
            .into_iter()
            .map(os_bytes_owned)
            .collect(),
        _ => return Err(Error::fatal(format!("unknown variable: {variable}"))),
    };
    Ok(values)
}

fn identity(role: IdentityRole, config: &Config) -> Result<Vec<u8>> {
    Ok(build_identity(
        role,
        |name| std::env::var(name).ok(),
        |key| config.value(key).map(str::to_owned),
        || None,
    )?
    .to_bytes())
}

fn editor(config: &Config) -> Option<OsString> {
    std::env::var_os("GIT_EDITOR")
        .or_else(|| config.value("core.editor").map(OsString::from))
        .or_else(|| std::env::var_os("VISUAL"))
        .or_else(|| std::env::var_os("EDITOR"))
}

fn sequence_editor(config: &Config) -> Option<OsString> {
    std::env::var_os("GIT_SEQUENCE_EDITOR")
        .or_else(|| config.value("sequence.editor").map(OsString::from))
        .or_else(|| editor(config))
}

fn git_pager(config: &Config) -> Result<String> {
    if let Some(pager) = std::env::var_os("GIT_PAGER") {
        return Ok(pager.to_string_lossy().into_owned());
    }
    if let Some(pager) = config.value("core.pager") {
        if canonical_bool(pager).is_ok_and(|value| value == "false") {
            return Ok("cat".to_owned());
        }
        return Ok(pager.to_owned());
    }
    if let Some(pager) = std::env::var_os("PAGER") {
        let pager = pager.to_string_lossy();
        if canonical_bool(&pager).is_ok_and(|value| value == "false") {
            return Ok("cat".to_owned());
        }
        return Ok(pager.into_owned());
    }
    Ok("less".to_owned())
}

fn global_config_paths() -> Vec<OsString> {
    if let Some(path) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return vec![path];
    }
    let mut paths = Vec::new();
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    if let Some(xdg) = xdg {
        paths.push(xdg.join("git/config").into_os_string());
    }
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".gitconfig").into_os_string());
    }
    paths
}

fn global_attributes_path() -> Option<OsString> {
    if let Some(path) = std::env::var_os("GIT_ATTR_GLOBAL") {
        return Some(path);
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|path| path.join("git/attributes").into_os_string())
}

fn os_bytes_owned(value: OsString) -> Vec<u8> {
    os_bytes(Path::new(&value).as_os_str()).to_vec()
}

fn is_true(value: &str) -> bool {
    canonical_bool(value).is_ok_and(|canonical| canonical == "true")
}
