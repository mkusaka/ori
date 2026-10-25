use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use ori_core::config::{Config, ConfigEntry, canonical_bool, canonical_int, write_lockfile};
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{OptionSpec, ValueKind, help_error, parse_options};

const USAGE: &str = "usage: git config list [<file-option>] [<display-option>] [--includes]\n   or: git config get [<file-option>] [<display-option>] [--includes] [--all] [--regexp] [--value=<pattern>] [--fixed-value] [--default=<default>] [--url=<url>] <name>\n   or: git config set [<file-option>] [--type=<type>] [--all] [--value=<pattern>] [--fixed-value] <name> <value>\n   or: git config unset [<file-option>] [--all] [--value=<pattern>] [--fixed-value] <name>\n   or: git config rename-section [<file-option>] <old-name> <new-name>\n   or: git config remove-section [<file-option>] <name>\n   or: git config edit [<file-option>]";

const SPECS: &[OptionSpec] = &[
    OptionSpec {
        short: Some('h'),
        long: "help",
        value: ValueKind::Flag,
        negatable: false,
        help: "show the help",
    },
    OptionSpec {
        short: Some('f'),
        long: "file",
        value: ValueKind::Required,
        negatable: false,
        help: "use given config file",
    },
    OptionSpec {
        short: None,
        long: "blob",
        value: ValueKind::Required,
        negatable: false,
        help: "read config from blob",
    },
    OptionSpec {
        short: None,
        long: "global",
        value: ValueKind::Flag,
        negatable: false,
        help: "use global config file",
    },
    OptionSpec {
        short: None,
        long: "system",
        value: ValueKind::Flag,
        negatable: false,
        help: "use system config file",
    },
    OptionSpec {
        short: None,
        long: "local",
        value: ValueKind::Flag,
        negatable: false,
        help: "use repository config file",
    },
    OptionSpec {
        short: None,
        long: "worktree",
        value: ValueKind::Flag,
        negatable: false,
        help: "use worktree config file",
    },
    OptionSpec {
        short: None,
        long: "get",
        value: ValueKind::Flag,
        negatable: false,
        help: "get value",
    },
    OptionSpec {
        short: None,
        long: "get-all",
        value: ValueKind::Flag,
        negatable: false,
        help: "get all values",
    },
    OptionSpec {
        short: None,
        long: "get-regexp",
        value: ValueKind::Flag,
        negatable: false,
        help: "get values for regexp",
    },
    OptionSpec {
        short: None,
        long: "get-urlmatch",
        value: ValueKind::Flag,
        negatable: false,
        help: "get URL-specific values",
    },
    OptionSpec {
        short: None,
        long: "get-color",
        value: ValueKind::Flag,
        negatable: false,
        help: "get color for a name",
    },
    OptionSpec {
        short: None,
        long: "get-colorbool",
        value: ValueKind::Flag,
        negatable: false,
        help: "get color setting for a name",
    },
    OptionSpec {
        short: None,
        long: "replace-all",
        value: ValueKind::Flag,
        negatable: false,
        help: "replace all values",
    },
    OptionSpec {
        short: None,
        long: "add",
        value: ValueKind::Flag,
        negatable: false,
        help: "add a value",
    },
    OptionSpec {
        short: None,
        long: "unset",
        value: ValueKind::Flag,
        negatable: false,
        help: "unset a value",
    },
    OptionSpec {
        short: None,
        long: "unset-all",
        value: ValueKind::Flag,
        negatable: false,
        help: "unset all values",
    },
    OptionSpec {
        short: None,
        long: "rename-section",
        value: ValueKind::Flag,
        negatable: false,
        help: "rename section",
    },
    OptionSpec {
        short: None,
        long: "remove-section",
        value: ValueKind::Flag,
        negatable: false,
        help: "remove section",
    },
    OptionSpec {
        short: Some('l'),
        long: "list",
        value: ValueKind::Flag,
        negatable: false,
        help: "list all variables",
    },
    OptionSpec {
        short: Some('e'),
        long: "edit",
        value: ValueKind::Flag,
        negatable: false,
        help: "open an editor",
    },
    OptionSpec {
        short: Some('t'),
        long: "type",
        value: ValueKind::Required,
        negatable: true,
        help: "value type",
    },
    OptionSpec {
        short: None,
        long: "bool",
        value: ValueKind::Flag,
        negatable: false,
        help: "value is true or false",
    },
    OptionSpec {
        short: None,
        long: "int",
        value: ValueKind::Flag,
        negatable: false,
        help: "value is an integer",
    },
    OptionSpec {
        short: None,
        long: "bool-or-int",
        value: ValueKind::Flag,
        negatable: false,
        help: "value is bool or integer",
    },
    OptionSpec {
        short: None,
        long: "path",
        value: ValueKind::Flag,
        negatable: false,
        help: "value is a path",
    },
    OptionSpec {
        short: None,
        long: "expiry-date",
        value: ValueKind::Flag,
        negatable: false,
        help: "value is an expiry date",
    },
    OptionSpec {
        short: None,
        long: "all",
        value: ValueKind::Flag,
        negatable: false,
        help: "return all values",
    },
    OptionSpec {
        short: None,
        long: "regexp",
        value: ValueKind::Flag,
        negatable: false,
        help: "interpret name as regexp",
    },
    OptionSpec {
        short: None,
        long: "value",
        value: ValueKind::Required,
        negatable: true,
        help: "match value pattern",
    },
    OptionSpec {
        short: None,
        long: "fixed-value",
        value: ValueKind::Flag,
        negatable: true,
        help: "use exact value matching",
    },
    OptionSpec {
        short: None,
        long: "default",
        value: ValueKind::Required,
        negatable: true,
        help: "use default value",
    },
    OptionSpec {
        short: None,
        long: "name-only",
        value: ValueKind::Flag,
        negatable: true,
        help: "show only variable names",
    },
    OptionSpec {
        short: None,
        long: "show-origin",
        value: ValueKind::Flag,
        negatable: true,
        help: "show origin",
    },
    OptionSpec {
        short: None,
        long: "show-scope",
        value: ValueKind::Flag,
        negatable: true,
        help: "show scope",
    },
    OptionSpec {
        short: None,
        long: "show-names",
        value: ValueKind::Flag,
        negatable: true,
        help: "show config keys with values",
    },
    OptionSpec {
        short: Some('z'),
        long: "null",
        value: ValueKind::Flag,
        negatable: true,
        help: "terminate with NUL",
    },
    OptionSpec {
        short: None,
        long: "includes",
        value: ValueKind::Flag,
        negatable: true,
        help: "respect includes",
    },
    OptionSpec {
        short: None,
        long: "comment",
        value: ValueKind::Required,
        negatable: true,
        help: "add comment",
    },
    OptionSpec {
        short: None,
        long: "url",
        value: ValueKind::Required,
        negatable: false,
        help: "URL for URL match",
    },
];

#[derive(Clone, Default)]
struct Options {
    file: Option<PathBuf>,
    scope: Option<String>,
    action: Option<String>,
    all: bool,
    regexp: bool,
    value_pattern: Option<String>,
    legacy_value_pattern: bool,
    fixed: bool,
    default: Option<String>,
    name_only: bool,
    show_origin: bool,
    show_scope: bool,
    comment: Option<String>,
    show_names: bool,
    nul: bool,
    typ: Option<String>,
    url: Option<String>,
    includes: bool,
    blob: Option<String>,
}

pub fn run(args: &[OsString]) -> Result<()> {
    let mut remaining = args.to_vec();
    let subcommand = remaining
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|name| {
            matches!(
                *name,
                "list" | "get" | "set" | "unset" | "rename-section" | "remove-section" | "edit"
            )
        })
        .map(str::to_owned);
    if subcommand.is_some() {
        remaining.remove(0);
    }
    let parsed = parse_options(&remaining, SPECS, USAGE, true)?;
    let mut opt = Options::default();
    let mut positional = Vec::new();
    for item in parsed.options {
        let value = item.value.map(|s| s.to_string_lossy().into_owned());
        match item.name.as_str() {
            "help" => return Err(help_error(USAGE)),
            "file" => opt.file = value.map(PathBuf::from),
            "blob" => opt.blob = value,
            "global" | "system" | "local" | "worktree" => opt.scope = Some(item.name),
            "get" | "get-all" | "get-regexp" | "get-urlmatch" | "get-color" | "get-colorbool"
            | "replace-all" | "add" | "unset" | "unset-all" | "rename-section"
            | "remove-section" | "list" | "edit" => {
                if let Some(previous) = &opt.action
                    && previous != &item.name
                {
                    let (first, second) = if previous == "get" && item.name == "get-all" {
                        ("get-all", "get")
                    } else {
                        (previous.as_str(), item.name.as_str())
                    };
                    return Err(Error::Usage(format!(
                        "error: options '--{first}' and '--{second}' cannot be used together"
                    )));
                }
                opt.action = Some(item.name);
            }
            "type" => {
                if item.negated {
                    opt.typ = None;
                } else if let Some(value) = value {
                    set_type(&mut opt, value)?;
                }
            }
            "bool" => set_type(&mut opt, "bool".into())?,
            "int" => set_type(&mut opt, "int".into())?,
            "bool-or-int" => set_type(&mut opt, "bool-or-int".into())?,
            "path" => set_type(&mut opt, "path".into())?,
            "expiry-date" => set_type(&mut opt, "expiry-date".into())?,
            "all" => opt.all = true,
            "regexp" => opt.regexp = true,
            "value" => opt.value_pattern = if item.negated { None } else { value },
            "fixed-value" => opt.fixed = !item.negated,
            "default" => opt.default = if item.negated { None } else { value },
            "name-only" => opt.name_only = !item.negated,
            "show-origin" => opt.show_origin = !item.negated,
            "show-scope" => opt.show_scope = !item.negated,
            "show-names" => opt.show_names = !item.negated,
            "null" => opt.nul = !item.negated,
            "comment" => opt.comment = if item.negated { None } else { value },
            "url" => opt.url = value,
            "includes" => opt.includes = !item.negated,
            _ => {}
        }
    }
    if let Some(command) = subcommand {
        if opt.action.is_some() {
            return Err(Error::Usage("error: multiple actions specified".into()));
        }
        opt.action = Some(command);
    }
    for arg in parsed.arguments {
        positional.push(
            arg.to_str()
                .ok_or_else(|| Error::fatal("non-UTF-8 config argument"))?
                .to_owned(),
        );
    }
    if !positional.is_empty()
        && matches!(
            positional[0].as_str(),
            "list" | "get" | "set" | "unset" | "rename-section" | "remove-section" | "edit"
        )
    {
        let command = positional.remove(0);
        if opt.action.is_some() {
            return Err(Error::Usage("error: multiple actions specified".into()));
        }
        opt.action = Some(command);
    }
    if opt.action.is_none() && positional.is_empty() {
        return Err(Error::Exit(2, "error: no action specified".into()));
    }
    if opt.action.is_none()
        && positional.len() == 1
        && positional[0].contains('=')
        && (positional[0].ends_with('=') || ori_core::config::split_name(&positional[0]).is_err())
    {
        return missing_set_value(&positional[0]);
    }
    let action = opt.action.clone().unwrap_or_else(|| {
        if positional.len() > 1 {
            "set".into()
        } else {
            "get".into()
        }
    });
    if opt.fixed {
        if !matches!(
            action.as_str(),
            "get" | "get-all" | "get-regexp" | "set" | "replace-all" | "unset" | "unset-all"
        ) {
            return Err(Error::Usage(format!(
                "error: --fixed-value cannot be used with --{action}"
            )));
        }
        let has_pattern = opt.value_pattern.is_some()
            || match action.as_str() {
                "set" | "replace-all" => positional.len() >= 3,
                "get" | "get-all" | "get-regexp" | "unset" | "unset-all" => positional.len() >= 2,
                _ => false,
            };
        if !has_pattern {
            return Err(Error::Usage(
                "error: --fixed-value requires a value-pattern".into(),
            ));
        }
    }
    if action == "list" || action == "get-regexp" || opt.regexp {
        return list_or_regexp(&opt, &positional);
    }
    if action == "get-color" || action == "get-colorbool" {
        return get_color(&opt, &positional, action == "get-colorbool");
    }
    if action == "get-urlmatch" || (action == "get" && opt.url.is_some()) {
        return get_urlmatch(&opt, &positional);
    }
    if matches!(action.as_str(), "get" | "get-all") {
        return get(&opt, &positional, &action);
    }
    if action == "set" && positional.len() == 1 {
        return missing_set_value(&positional[0]);
    }
    if matches!(action.as_str(), "set" | "replace-all" | "add") {
        return set(&opt, &positional, &action);
    }
    if matches!(action.as_str(), "unset" | "unset-all") {
        return unset(&opt, &positional, &action);
    }
    if action == "edit" {
        return edit(&opt);
    }
    if action == "rename-section" {
        return rename_section(&opt, &positional);
    }
    if action == "remove-section" {
        return remove_section(&opt, &positional);
    }
    Err(Error::Usage("error: no action specified".into()))
}

fn set_type(opt: &mut Options, value: String) -> Result<()> {
    if !matches!(
        value.as_str(),
        "bool" | "int" | "bool-or-int" | "path" | "expiry-date" | "color"
    ) {
        return Err(Error::Usage(format!(
            "error: unrecognized --type argument, '{value}'"
        )));
    }
    if opt.typ.as_deref().is_some_and(|previous| previous != value) {
        return Err(Error::Usage("error: only one type at a time".into()));
    }
    opt.typ = Some(value);
    Ok(())
}

fn edit(opt: &Options) -> Result<()> {
    let path = selected_file(opt, true)?.ok_or_else(|| Error::fatal("not in a git directory"))?;
    if path == Path::new("-") {
        return Err(Error::fatal("cannot edit standard input"));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !path.exists() {
        fs::write(&path, "")?;
    }
    let editor = env::var("GIT_EDITOR")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let repo = Repository::discover().ok();
            Config::read_all(repo.as_ref())
                .ok()
                .and_then(|c| c.value("core.editor").map(str::to_owned))
        })
        .or_else(|| env::var("VISUAL").ok().filter(|s| !s.is_empty()))
        .or_else(|| env::var("EDITOR").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "vi".into());
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status()?;
    if !status.success() {
        return Err(Error::Exit(status.code().unwrap_or(1), String::new()));
    }
    Ok(())
}
fn section_name(name: &str) -> Result<(String, Option<String>)> {
    let (section, subsection) = name
        .split_once('.')
        .map_or((name, None), |(s, sub)| (s, Some(sub)));
    if section.is_empty()
        || !section
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || section
            .as_bytes()
            .first()
            .is_none_or(|b| !b.is_ascii_alphanumeric())
        || subsection.is_some_and(|s| s.is_empty() || s.contains(['\n', '\0']))
    {
        return Err(Error::Exit(
            1,
            format!("error: invalid section name: {name}"),
        ));
    }
    Ok((section.to_owned(), subsection.map(str::to_owned)))
}
fn rename_section(opt: &Options, positional: &[String]) -> Result<()> {
    if positional.len() != 2 {
        return Err(Error::Exit(
            2,
            "error: section name and new section name required".into(),
        ));
    }
    let old = section_name(&positional[0])?;
    let new = section_name(&positional[1])?;
    let path = selected_file(opt, true)?.ok_or_else(|| Error::fatal("not in a git directory"))?;
    let contents = fs::read_to_string(&path).unwrap_or_default();
    let mut lines = Vec::new();
    let mut found = false;
    for (line_number, line) in contents.lines().enumerate() {
        let trimmed = line.trim();
        if line.len() > 524_288 {
            let display = opt
                .file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| path.display().to_string());
            return Err(Error::fatal(format!(
                "refusing to work with overly long line in '{}' on line {}",
                display,
                line_number + 1
            )));
        }
        if parse_header(trimmed)
            .is_some_and(|(s, sub)| s.eq_ignore_ascii_case(&old.0) && sub == old.1)
        {
            found = true;
            let close = trimmed.find(']').unwrap_or(trimmed.len() - 1);
            let rest = trimmed[close + 1..].trim();
            lines.push(section_header(&new.0, new.1.as_deref()));
            if !rest.is_empty() && !rest.starts_with(['#', ';']) {
                lines.push(format!("\t{rest}"));
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    if !found {
        return Err(Error::Exit(
            1,
            format!("error: no such section: {}", positional[0]),
        ));
    }
    write_lockfile(&path, join_lines(lines).as_bytes())
}
fn remove_section(opt: &Options, positional: &[String]) -> Result<()> {
    if positional.len() != 1 {
        return Err(Error::Exit(2, "error: section name is required".into()));
    }
    let wanted = section_name(&positional[0])?;
    let path = selected_file(opt, true)?.ok_or_else(|| Error::fatal("not in a git directory"))?;
    let contents = fs::read_to_string(&path).unwrap_or_default();
    let mut active = false;
    let mut found = false;
    let mut lines = Vec::new();
    for line in contents.lines() {
        if line.trim().starts_with('[') {
            active = parse_header(line.trim())
                .is_some_and(|(s, sub)| s.eq_ignore_ascii_case(&wanted.0) && sub == wanted.1);
            found |= active;
        }
        if !active {
            lines.push(line.to_owned());
        }
    }
    if !found {
        return Err(Error::Exit(
            5,
            format!("error: section not found: {}", positional[0]),
        ));
    }
    write_lockfile(&path, join_lines(lines).as_bytes())
}

fn selected_file(opt: &Options, write: bool) -> Result<Option<PathBuf>> {
    if let Some(path) = &opt.file {
        return Ok(Some(if path == Path::new("-") || path.is_absolute() {
            path.clone()
        } else {
            env::current_dir()?.join(path)
        }));
    }
    if !write && opt.scope.is_none() {
        if let Some(path) = env::var_os("GIT_CONFIG") {
            let path = PathBuf::from(path);
            return Ok(Some(if path.is_absolute() {
                path
            } else {
                env::current_dir()?.join(path)
            }));
        }
        return Ok(None);
    }
    if opt.scope.as_deref() == Some("global") {
        if let Some(path) = env::var_os("GIT_CONFIG_GLOBAL") {
            return Ok(Some(PathBuf::from(path)));
        }
        let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let xdg = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_file = xdg.join("git/config");
        let home_file = home.join(".gitconfig");
        return Ok(Some(if !home_file.exists() && xdg_file.exists() {
            xdg_file
        } else {
            home_file
        }));
    }
    if opt.scope.as_deref() == Some("system") {
        return Ok(Some(
            env::var_os("GIT_CONFIG_SYSTEM")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/etc/gitconfig")),
        ));
    }
    if let Some(repo) = discover_config_repo()? {
        if opt.scope.as_deref() == Some("worktree") {
            let extension = Config::read_all(Some(&repo))?
                .value("extensions.worktreeConfig")
                .is_some_and(ori_core::config::is_true);
            if !extension {
                let has_linked_worktrees = repo
                    .common_dir
                    .join("worktrees")
                    .read_dir()
                    .ok()
                    .and_then(|mut entries| entries.next())
                    .is_some();
                if has_linked_worktrees {
                    return Err(Error::fatal(
                        "--worktree cannot be used with this repository unless extensions.worktreeConfig is enabled",
                    ));
                }
                return Ok(Some(repo.common_dir.join("config")));
            }
            let worktree_config = if repo.git_dir != repo.common_dir {
                repo.git_dir.join("config.worktree")
            } else {
                repo.common_dir.join("config.worktree")
            };
            return Ok(Some(worktree_config));
        }
        return Ok(Some(repo.common_dir.join("config")));
    }
    if matches!(opt.scope.as_deref(), Some("local" | "worktree")) {
        return Err(Error::Exit(
            128,
            format!(
                "fatal: --{} can only be used inside a git repository",
                opt.scope.as_deref().unwrap_or("local")
            ),
        ));
    }
    if write {
        return Err(Error::Exit(128, "fatal: not in a git directory".into()));
    }
    Ok(None)
}
fn discover_config_repo() -> Result<Option<Repository>> {
    match Repository::discover() {
        Ok(repo) => Ok(Some(repo)),
        Err(error)
            if error
                .to_string()
                .contains("not a git repository (or any of the parent directories)")
                || env::var_os("GIT_DIR").is_some_and(|path| !Path::new(&path).exists()) =>
        {
            Ok(None)
        }
        Err(error) => Err(Error::Exit(128, error.to_string())),
    }
}
fn load(opt: &Options) -> Result<Config> {
    if let Some(blob) = &opt.blob {
        let repo = discover_config_repo()?.ok_or_else(|| Error::fatal("not a git repository"))?;
        if blob.contains(':') {
            return Err(Error::fatal("blob references are not supported by ori"));
        }
        let oid = ori_core::ObjectId::from_hex(repo.hash, blob)?;
        let object = repo.read_object(&oid)?;
        if object.kind != ori_core::object::ObjectKind::Blob {
            return Err(Error::fatal("object is not a blob"));
        }
        let contents = std::str::from_utf8(&object.data)
            .map_err(|_| Error::fatal("blob config is not UTF-8"))?;
        return Config::parse(contents, format!("blob:{blob}"), "command");
    }
    if let Some(path) = selected_file(opt, false)? {
        if path == Path::new("-") {
            let mut input = String::new();
            use std::io::Read;
            io::stdin().read_to_string(&mut input)?;
            if opt.includes {
                let repo = Repository::discover().ok();
                return Config::parse_including(
                    &input,
                    "standard input",
                    opt.scope.as_deref().unwrap_or("local"),
                    repo.as_ref(),
                );
            }
            return Config::parse(
                &input,
                "standard input",
                opt.scope.as_deref().unwrap_or("local"),
            );
        }
        if !path.exists() {
            return Err(Error::Exit(1, String::new()));
        }
        let origin = opt.file.as_ref().unwrap_or(&path).display().to_string();
        let contents = fs::read_to_string(&path)?;
        if opt.includes {
            let repo = Repository::discover().ok();
            return Config::parse_including(
                &contents,
                origin,
                opt.scope.as_deref().unwrap_or("local"),
                repo.as_ref(),
            );
        }
        return Config::parse(&contents, origin, opt.scope.as_deref().unwrap_or("local"));
    }
    let repo = discover_config_repo()?;
    Config::read_all(repo.as_ref())
}
fn get(opt: &Options, positional: &[String], action: &str) -> Result<()> {
    let Some(key) = positional.first() else {
        return Err(Error::Exit(
            2,
            "error: key does not contain a section: ".into(),
        ));
    };
    let config = load(opt)?;
    let mut effective_opt = opt.clone();
    if positional.len() > 1 && effective_opt.value_pattern.is_none() {
        effective_opt.value_pattern = Some(positional[1].clone());
    }
    let values = filter_values(config.get_all(key), &effective_opt);
    if values.is_empty() {
        if let Some(default) = &opt.default {
            return print_value(default, key, opt, None);
        }
        return Err(Error::Exit(1, String::new()));
    }
    let emit_all = opt.all || action == "get-all" || action == "get-urlmatch" || opt.show_names;
    let entries = if emit_all {
        values
    } else {
        vec![*values.last().unwrap()]
    };
    for entry in entries {
        let value = if opt.typ.is_some() {
            entry.value_or_true()
        } else {
            entry.value.as_deref().unwrap_or("")
        };
        print_value(value, &entry.name(), opt, Some(entry))?;
    }
    Ok(())
}
fn get_urlmatch(opt: &Options, positional: &[String]) -> Result<()> {
    let Some(name) = positional.first() else {
        return Err(Error::Exit(
            2,
            "error: key does not contain a section: ".into(),
        ));
    };
    let url = opt
        .url
        .as_deref()
        .or_else(|| positional.get(1).map(String::as_str))
        .ok_or_else(|| Error::Usage("error: URL required for urlmatch".into()))?;
    let config = load(opt)?;
    let (section, key) = match ori_core::config::split_name(name) {
        Ok((section, _, key)) => (section, Some(key)),
        Err(_)
            if name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
        {
            (name.to_owned(), None)
        }
        Err(_) => return Err(Error::Exit(2, format!("error: invalid key: {name}"))),
    };
    let mut selected: Vec<(usize, usize, &ConfigEntry)> = Vec::new();
    for (index, entry) in config.entries.iter().enumerate() {
        if !entry.section.eq_ignore_ascii_case(&section)
            || key
                .as_deref()
                .is_some_and(|key| !entry.key.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let specificity = match entry.subsection.as_deref() {
            None => 0,
            Some(sub) => match url_match_specificity(sub, url) {
                Some(score) => score,
                None => continue,
            },
        };
        if let Some(existing) = selected
            .iter_mut()
            .find(|(_, _, old)| old.key.eq_ignore_ascii_case(&entry.key))
        {
            if (specificity, index) > (existing.0, existing.1) {
                *existing = (specificity, index, entry);
            }
        } else {
            selected.push((specificity, index, entry));
        }
    }
    if selected.is_empty() {
        return Err(Error::Exit(1, String::new()));
    }
    selected.sort_by_key(|(_, _, entry)| entry.key.to_ascii_lowercase());
    let mut effective = opt.clone();
    if positional.len() > 2 && effective.value_pattern.is_none() {
        effective.value_pattern = Some(positional[2].clone());
    }
    let show_names = key.is_none() || opt.show_names;
    let mut found = false;
    for (_, _, entry) in selected {
        if !value_filter(&effective, entry.value.as_deref().unwrap_or("")) {
            continue;
        }
        found = true;
        let value = if opt.typ.is_some() {
            entry.value_or_true()
        } else {
            entry.value.as_deref().unwrap_or("")
        };
        let mut display_options = opt.clone();
        display_options.show_names = show_names;
        let display_name = if key.is_none() {
            format!(
                "{}.{}",
                entry.section.to_ascii_lowercase(),
                entry.key.to_ascii_lowercase()
            )
        } else {
            entry.name()
        };
        print_value(value, &display_name, &display_options, Some(entry))?;
    }
    if !found {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}
fn url_match_specificity(configured: &str, requested: &str) -> Option<usize> {
    fn glob(pattern: &[u8], text: &[u8]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        if pattern[0] == b'*' {
            return glob(&pattern[1..], text)
                || (!text.is_empty() && text[0] != b'.' && glob(pattern, &text[1..]));
        }
        !text.is_empty()
            && (pattern[0] == b'?' || pattern[0].eq_ignore_ascii_case(&text[0]))
            && glob(&pattern[1..], &text[1..])
    }
    let (scheme, configured_rest) = configured.split_once("://")?;
    let (requested_scheme, requested_rest) = requested.split_once("://")?;
    if !scheme.eq_ignore_ascii_case(requested_scheme) {
        return None;
    }
    let (configured_authority, configured_path) = configured_rest
        .split_once('/')
        .unwrap_or((configured_rest, ""));
    let (requested_authority, requested_path) = requested_rest
        .split_once('/')
        .unwrap_or((requested_rest, ""));
    let (configured_user, configured_host) = configured_authority
        .rsplit_once('@')
        .map_or((None, configured_authority), |(user, host)| {
            (Some(user), host)
        });
    let (requested_user, requested_host) = requested_authority
        .rsplit_once('@')
        .map_or((None, requested_authority), |(user, host)| {
            (Some(user), host)
        });
    if configured_user
        .is_some_and(|user| !requested_user.is_some_and(|r| user.eq_ignore_ascii_case(r)))
    {
        return None;
    }
    if !glob(configured_host.as_bytes(), requested_host.as_bytes()) {
        return None;
    }
    let configured_path = configured_path.trim_end_matches('/');
    if !configured_path.is_empty()
        && requested_path != configured_path
        && !requested_path.starts_with(&format!("{configured_path}/"))
    {
        return None;
    }
    let exact_host = !configured_host.contains('*') && !configured_host.contains('?');
    Some(
        usize::from(exact_host) * 1_000_000_000_000
            + configured_path.len() * 1_000_000
            + configured_host
                .bytes()
                .filter(|b| *b != b'*' && *b != b'?')
                .count()
                * 1_000
            + configured_user.map_or(0, str::len),
    )
}
fn list_or_regexp(opt: &Options, positional: &[String]) -> Result<()> {
    let config = load(opt)?;
    let mut filter_options = opt.clone();
    if positional.len() > 1 && filter_options.value_pattern.is_none() {
        filter_options.value_pattern = Some(positional[1].clone());
        filter_options.legacy_value_pattern = true;
    }
    let pattern = positional.first();
    let mut found = false;
    let mut out = io::stdout().lock();
    for entry in config.entries.iter().filter(|e| {
        pattern.is_none_or(|p| regex_like(p, &e.name()))
            && value_filter(&filter_options, e.value.as_deref().unwrap_or(""))
    }) {
        let prefix_separator = if opt.nul {
            b"\0".as_slice()
        } else {
            b"\t".as_slice()
        };
        if opt.show_scope {
            write!(out, "{}", entry.scope)?;
            out.write_all(prefix_separator)?;
        }
        if opt.show_origin {
            write!(out, "{}", origin_prefix(Some(entry), opt))?;
            out.write_all(prefix_separator)?;
        }
        let name = entry.name();
        let Ok(canonical) = canonicalize(entry.value_or_true(), opt, &name) else {
            continue;
        };
        found = true;
        if opt.nul {
            write!(out, "{name}")?;
            if !opt.name_only
                && let Some(value) = &entry.value
            {
                out.write_all(b"\n")?;
                write!(out, "{}", canonicalize(value, opt, &name)?)?;
            }
            out.write_all(b"\0")?;
            continue;
        }
        if opt.name_only {
            write!(out, "{name}")?;
        } else if opt.action.as_deref() == Some("get-regexp") || opt.show_names {
            if entry.value.is_none() && opt.typ.is_none() {
                write!(out, "{name}")?;
            } else {
                write!(out, "{name} {canonical}")?;
            }
        } else if entry.value.is_some() {
            write!(out, "{name}={canonical}")?;
        } else {
            write!(out, "{name}")?;
        }
        out.write_all(if opt.nul { b"\0" } else { b"\n" })?;
    }
    if !found && (opt.action.as_deref() == Some("get-regexp") || opt.regexp) {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}
fn missing_set_value(argument: &str) -> Result<()> {
    let (name, value) = argument.split_once('=').unwrap_or((argument, ""));
    let valid_name = ori_core::config::split_name(name).is_ok();
    let mut message = if valid_name {
        format!("error: missing value to set to the variable '{argument}'.")
    } else {
        format!("error: missing value to set to a variable with an invalid name '{argument}'.")
    };
    if valid_name && argument.contains('=') {
        message.push_str(&format!("\ndid you mean 'git config set {name} {value}'?"));
    }
    Err(Error::Exit(2, message))
}

fn set(opt: &Options, positional: &[String], action: &str) -> Result<()> {
    if positional.len() < 2 {
        return Err(Error::Exit(2, "error: key/value pair expected".into()));
    }
    let key = &positional[0];
    let value = &positional[1];
    let mut effective_opt = opt.clone();
    if positional.len() > 2 && effective_opt.value_pattern.is_none() {
        effective_opt.value_pattern = Some(positional[2].clone());
        effective_opt.legacy_value_pattern = true;
    }
    if opt
        .comment
        .as_ref()
        .is_some_and(|comment| comment.contains('\n'))
    {
        return Err(Error::Exit(
            1,
            "error: comment cannot contain a newline".into(),
        ));
    }
    ori_core::config::split_name(key)
        .map_err(|_| Error::Exit(1, format!("error: invalid key: {key}")))?;
    let value = if let Some(typ) = &opt.typ {
        canonicalize_type(value, typ)?
    } else {
        value.clone()
    };
    let path = selected_file(opt, true)?.ok_or_else(|| Error::fatal("not in a git directory"))?;
    if path == Path::new("-") {
        return Err(Error::Exit(
            4,
            "fatal: writing to stdin is not supported".into(),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let contents = fs::read_to_string(&path).unwrap_or_default();
    let updated = edit_config(
        &contents,
        key,
        Some(&value),
        &effective_opt,
        action == "add",
        false,
    )?;
    write_lockfile(&path, updated.as_bytes())
}
fn unset(opt: &Options, positional: &[String], _action: &str) -> Result<()> {
    let Some(key) = positional.first() else {
        return Err(Error::Exit(2, "error: key is required".into()));
    };
    let path = selected_file(opt, true)?.ok_or_else(|| Error::fatal("not in a git directory"))?;
    if path == Path::new("-") {
        return Err(Error::Exit(
            4,
            "fatal: writing to stdin is not supported".into(),
        ));
    }
    let contents = fs::read_to_string(&path).unwrap_or_default();
    let mut effective_opt = opt.clone();
    if positional.len() > 1 && effective_opt.value_pattern.is_none() {
        effective_opt.value_pattern = Some(positional[1].clone());
        effective_opt.legacy_value_pattern = true;
    }
    let updated = edit_config(&contents, key, None, &effective_opt, false, true)?;
    write_lockfile(&path, updated.as_bytes())
}

fn edit_config(
    contents: &str,
    key: &str,
    value: Option<&str>,
    opt: &Options,
    append: bool,
    remove: bool,
) -> Result<String> {
    let (section, subsection, var) = ori_core::config::split_name(key)
        .map_err(|_| Error::Exit(1, format!("error: invalid key: {key}")))?;
    let mut lines = contents.lines().map(str::to_owned).collect::<Vec<_>>();
    let mut active: Option<(String, Option<String>)> = None;
    let mut section_ranges = Vec::<(usize, usize)>::new();
    let mut current_start = None;
    let mut matching = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let entry_text = if trimmed.starts_with('[') {
            if let Some(start) = current_start.take() {
                section_ranges.push((start, i));
            }
            active = parse_header(trimmed);
            current_start = active
                .as_ref()
                .filter(|(s, sub)| s.eq_ignore_ascii_case(&section) && sub == &subsection)
                .map(|_| i);
            let rest = trimmed
                .find(']')
                .map(|close| trimmed[close + 1..].trim())
                .unwrap_or("");
            if rest.is_empty() || rest.starts_with(['#', ';']) {
                continue;
            }
            rest.to_owned()
        } else {
            trimmed.to_owned()
        };
        let Some((s, sub)) = &active else { continue };
        if !s.eq_ignore_ascii_case(&section) || sub != &subsection {
            continue;
        }
        let key_text = entry_text
            .split_once('=')
            .map(|(k, _)| k)
            .unwrap_or_else(|| entry_text.split(['#', ';']).next().unwrap_or(""))
            .trim();
        if !key_text.eq_ignore_ascii_case(&var) {
            continue;
        }
        let header = section_header(s, sub.as_deref());
        let logical = if trimmed.starts_with('[') {
            entry_text
        } else {
            logical_config_line(&lines, i)
        };
        let parsed = Config::parse(&format!("{header}\n{logical}\n"), "", "").ok();
        let current = parsed
            .and_then(|c| c.entries.last().map(|e| e.value_or_true().to_owned()))
            .unwrap_or_default();
        if value_filter(opt, &current) {
            matching.push(i);
        }
    }
    if let Some(start) = current_start {
        section_ranges.push((start, lines.len()));
    }
    if remove {
        if matching.is_empty() {
            return Err(Error::Exit(5, format!("error: no such key: {key}")));
        }
        if matching.len() > 1
            && action_requires_single(opt)
            && opt.action.as_deref() != Some("unset-all")
        {
            return Err(Error::Exit(
                5,
                format!("error: key {key} has multiple values"),
            ));
        }
        for i in matching.into_iter().rev() {
            if let Some(header) = inline_header_only(&lines[i]) {
                lines[i] = header;
            } else {
                let end = logical_line_end(&lines, i);
                lines.drain(i..=end);
            }
        }
        remove_empty_section(&mut lines, &section, subsection.as_deref());
        return Ok(join_lines(lines));
    }
    if !append && !matching.is_empty() && matching.len() > 1 && !replace_all(opt) {
        return Err(Error::Exit(
            5,
            format!("error: key {key} has multiple values"),
        ));
    }
    if !append && matching.is_empty() && opt.value_pattern.is_some() && !opt.legacy_value_pattern {
        return Ok(join_lines(lines));
    }
    let mut replacement = format!("\t{var} = {}", escape_value(value.unwrap_or_default()));
    if let Some(comment) = &opt.comment {
        if comment.starts_with([' ', '\t'])
            && comment.trim_start_matches([' ', '\t']).starts_with('#')
        {
            replacement.push_str(comment);
        } else if let Some(comment) = comment.strip_prefix('#') {
            replacement.push_str(" #");
            replacement.push_str(comment);
        } else {
            replacement.push_str(" # ");
            replacement.push_str(comment);
        }
    }
    if !append && !matching.is_empty() && opt.value_pattern.is_some() {
        if replace_all(opt) {
            let insertion = matching[0];
            for i in matching.into_iter().rev() {
                let end = logical_line_end(&lines, i);
                lines.drain(i..=end);
            }
            lines.insert(insertion.min(lines.len()), replacement);
        } else {
            for i in matching.into_iter().rev() {
                if let Some(header) = inline_header_only(&lines[i]) {
                    lines[i] = header;
                    lines.insert(i + 1, replacement.clone());
                } else {
                    let end = logical_line_end(&lines, i);
                    lines.splice(i..=end, [replacement.clone()]);
                }
            }
        }
        return Ok(join_lines(lines));
    }
    if !append && !matching.is_empty() {
        let targets = if replace_all(opt) {
            matching
        } else {
            vec![matching[0]]
        };
        for i in targets.into_iter().rev() {
            if let Some(header) = inline_header_only(&lines[i]) {
                lines[i] = header;
            } else {
                let end = logical_line_end(&lines, i);
                lines.drain(i..=end);
            }
        }
    }
    let mut previous_header: Option<&str> = None;
    let mut insertion = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            if previous_header.is_some_and(|header| {
                header_matches_for_insertion(header, &section, subsection.as_deref())
            }) {
                insertion = Some(i);
            }
            previous_header = Some(line.trim());
        }
    }
    if previous_header
        .is_some_and(|header| header_matches_for_insertion(header, &section, subsection.as_deref()))
    {
        insertion = Some(lines.len());
    }
    if let Some(index) = insertion {
        lines.insert(index, replacement);
    } else {
        lines.push(section_header(&section, subsection.as_deref()));
        lines.push(replacement);
    }
    Ok(join_lines(lines))
}
fn header_matches_for_insertion(line: &str, section: &str, subsection: Option<&str>) -> bool {
    let inside = line
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .unwrap_or("");
    let legacy_subsection = !inside.contains('"') && inside.contains('.');
    parse_header(line).is_some_and(|(found_section, found_subsection)| {
        found_section.eq_ignore_ascii_case(section)
            && (found_subsection.as_deref() == subsection
                || (legacy_subsection
                    && found_subsection
                        .as_deref()
                        .zip(subsection)
                        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))))
    })
}
fn remove_empty_section(lines: &mut Vec<String>, section: &str, subsection: Option<&str>) {
    let mut index = 0;
    while index < lines.len() {
        let Some(header) = parse_header(lines[index].trim()) else {
            index += 1;
            continue;
        };
        if !header.0.eq_ignore_ascii_case(section) || header.1.as_deref() != subsection {
            index += 1;
            continue;
        }
        let end = lines[index + 1..]
            .iter()
            .position(|line| line.trim().starts_with('['))
            .map_or(lines.len(), |offset| index + 1 + offset);
        let preceded_by_comment = index > 0
            && lines[index - 1].trim_start().starts_with(['#', ';'])
            && !(index > 1 && line_continues(lines[index - 2].trim()));
        if !preceded_by_comment
            && lines[index + 1..end]
                .iter()
                .all(|line| line.trim().is_empty())
        {
            lines.drain(index..end);
        } else {
            index = end;
        }
    }
}
fn inline_header_only(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') {
        return None;
    }
    let close = trimmed.find(']')?;
    let rest = trimmed[close + 1..].trim();
    (!rest.is_empty() && !rest.starts_with(['#', ';'])).then(|| trimmed[..=close].to_owned())
}
fn logical_line_end(lines: &[String], start: usize) -> usize {
    let mut end = start;
    while end + 1 < lines.len() && line_continues(&lines[end]) {
        end += 1;
    }
    end
}
fn line_continues(line: &str) -> bool {
    let count = line.chars().rev().take_while(|ch| *ch == '\\').count();
    count % 2 == 1
}
fn logical_config_line(lines: &[String], start: usize) -> String {
    let end = logical_line_end(lines, start);
    let mut result = String::new();
    for (offset, line) in lines[start..=end].iter().enumerate() {
        let line = line.trim();
        if offset > 0 {
            result.push(' ');
        }
        if offset < end - start && line_continues(line) {
            result.push_str(line.trim_end_matches('\\'));
        } else {
            result.push_str(line);
        }
    }
    result
}
fn replace_all(opt: &Options) -> bool {
    opt.all || opt.action.as_deref() == Some("replace-all")
}
fn action_requires_single(opt: &Options) -> bool {
    !opt.all && opt.value_pattern.is_none()
}
fn join_lines(lines: Vec<String>) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}
fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let inside = line.strip_prefix('[')?.split(']').next()?.trim();
    if let Some((sec, sub)) = inside.split_once('"') {
        Some((
            sec.trim().to_owned(),
            Some(
                sub.trim_end_matches('"')
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\"),
            ),
        ))
    } else if let Some((sec, sub)) = inside.split_once('.') {
        Some((sec.to_owned(), Some(sub.to_ascii_lowercase())))
    } else {
        Some((inside.to_owned(), None))
    }
}
fn section_header(section: &str, subsection: Option<&str>) -> String {
    match subsection {
        Some(s) => format!(
            "[{section} \"{}\"]",
            s.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        None => format!("[{section}]"),
    }
}
fn escape_value(value: &str) -> String {
    if value.starts_with(' ')
        || value.ends_with(' ')
        || value.contains(['#', ';', '\n', '\t', '"', '\\'])
    {
        format!(
            "\"{}\"",
            value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\t', "\\t")
        )
    } else {
        value.to_owned()
    }
}
fn value_filter(opt: &Options, value: &str) -> bool {
    let Some(pattern) = &opt.value_pattern else {
        return true;
    };
    if opt.fixed {
        value == pattern
    } else if let Some(needle) = pattern.strip_prefix('!') {
        !value.contains(needle)
    } else {
        regex_like(pattern, value)
    }
}
fn filter_values<'a>(values: Vec<&'a ConfigEntry>, opt: &Options) -> Vec<&'a ConfigEntry> {
    values
        .into_iter()
        .filter(|entry| value_filter(opt, entry.value.as_deref().unwrap_or("")))
        .collect()
}
fn regex_like(pattern: &str, text: &str) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let anchored = pattern.first() == Some(&b'^');
    let start = usize::from(anchored);
    (if anchored { 0..=0 } else { 0..=text.len() })
        .any(|offset| regex_match_at(pattern, start, text, offset))
}
fn regex_match_at(pattern: &[u8], mut p: usize, text: &[u8], mut t: usize) -> bool {
    if p == pattern.len() {
        return true;
    }
    if pattern[p] == b'$' && p + 1 == pattern.len() {
        return t == text.len();
    }
    let atom_start = p;
    let atom_end = if pattern[p] == b'\\' {
        p += 2;
        p
    } else if pattern[p] == b'[' {
        pattern[p + 1..]
            .iter()
            .position(|byte| *byte == b']')
            .map_or(pattern.len(), |end| p + end + 2)
    } else {
        p + 1
    };
    if atom_end > pattern.len() || atom_end == atom_start {
        return false;
    }
    let quantifier = pattern
        .get(atom_end)
        .copied()
        .filter(|byte| matches!(byte, b'*' | b'+'));
    let next = atom_end + usize::from(quantifier.is_some());
    if let Some(quantifier) = quantifier {
        let mut ends = if quantifier == b'*' {
            vec![t]
        } else {
            Vec::new()
        };
        while t < text.len() && regex_atom_matches(pattern, atom_start, atom_end, text[t]) {
            t += 1;
            ends.push(t);
        }
        ends.into_iter()
            .rev()
            .any(|end| regex_match_at(pattern, next, text, end))
    } else if t < text.len() && regex_atom_matches(pattern, atom_start, atom_end, text[t]) {
        regex_match_at(pattern, next, text, t + 1)
    } else {
        false
    }
}
fn regex_atom_matches(pattern: &[u8], start: usize, end: usize, value: u8) -> bool {
    match pattern[start] {
        b'.' => true,
        b'\\' => pattern
            .get(start + 1)
            .is_some_and(|literal| value.eq_ignore_ascii_case(literal)),
        b'[' => {
            let mut i = start + 1;
            let negated = pattern.get(i) == Some(&b'^');
            if negated {
                i += 1;
            }
            let mut found = false;
            while i + 1 < end {
                if i + 2 < end && pattern[i + 1] == b'-' {
                    found |= value >= pattern[i] && value <= pattern[i + 2];
                    i += 3;
                } else {
                    found |= value.eq_ignore_ascii_case(&pattern[i]);
                    i += 1;
                }
            }
            found != negated
        }
        literal => value.eq_ignore_ascii_case(&literal),
    }
}
fn origin_prefix(entry: Option<&ConfigEntry>, opt: &Options) -> String {
    if let Some(entry) = entry {
        if entry.origin.starts_with("blob:") {
            return entry.origin.clone();
        }
        if entry.scope == "command" {
            return "command line:".into();
        }
        if entry.origin == "standard input" {
            return "standard input:".into();
        }
        let path = Path::new(&entry.origin);
        let explicit_file = opt
            .file
            .as_deref()
            .is_some_and(|path| path != Path::new("-"));
        let local_config = entry.scope == "local" && opt.file.as_deref() != Some(Path::new("-"));
        let display = if (explicit_file || local_config)
            && path.is_absolute()
            && let Ok(cwd) = env::current_dir()
            && let Ok(relative) = path.strip_prefix(cwd)
        {
            relative.display().to_string()
        } else {
            entry.origin.clone()
        };
        return format!("file:{}", quote_origin(&display));
    }
    if let Some(path) = &opt.file {
        if path == Path::new("-") {
            return "standard input:".into();
        }
        return format!("file:{}", quote_origin(&path.display().to_string()));
    }
    "command line:".into()
}
fn quote_origin(path: &str) -> String {
    if !Path::new(path).is_absolute()
        && (path.chars().any(char::is_whitespace) || path.contains('"'))
    {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        path.to_owned()
    }
}
fn print_value(value: &str, name: &str, opt: &Options, entry: Option<&ConfigEntry>) -> Result<()> {
    if let Err(error) = canonicalize(value, opt, name) {
        if matches!(opt.typ.as_deref(), Some("bool" | "int"))
            && let Some(entry) = entry
        {
            let origin = if entry.origin.ends_with("/.git/config") {
                ".git/config"
            } else {
                &entry.origin
            };
            let message = if opt.typ.as_deref() == Some("bool") {
                format!("bad boolean config value '{value}' for '{name}' in file {origin}")
            } else {
                format!(
                    "bad numeric config value '{value}' for '{name}' in file {origin}: invalid unit"
                )
            };
            return Err(Error::fatal(message));
        }
        return Err(error);
    }
    if opt.typ.as_deref() == Some("path") && entry.is_some_and(|e| e.value.is_none()) {
        let origin = entry.map(|e| e.origin.as_str()).unwrap_or("");
        return Err(Error::fatal(format!("bad config line 2 in file {origin}")));
    }
    let mut out = io::stdout().lock();
    let prefix_separator = if opt.nul {
        b"\0".as_slice()
    } else {
        b"\t".as_slice()
    };
    if opt.show_scope {
        write!(
            out,
            "{}",
            entry.map(|e| e.scope.as_str()).unwrap_or("command")
        )?;
        out.write_all(prefix_separator)?;
    }
    if opt.show_origin {
        write!(out, "{}", origin_prefix(entry, opt))?;
        out.write_all(prefix_separator)?;
    }
    if opt.typ.as_deref() == Some("color") {
        write!(out, "{}", canonicalize(value, opt, name)?)?;
        return Ok(());
    }
    if opt.name_only {
        write!(out, "{name}")?;
    } else if opt.show_names {
        if entry.is_some_and(|e| e.value.is_none()) && opt.typ.is_none() {
            write!(out, "{name}")?;
        } else {
            write!(out, "{name} {value}")?;
        }
    } else {
        write!(out, "{}", canonicalize(value, opt, name)?)?;
    }
    out.write_all(if opt.nul { b"\0" } else { b"\n" })?;
    Ok(())
}
fn get_color(opt: &Options, positional: &[String], bool_mode: bool) -> Result<()> {
    let Some(key) = positional.first() else {
        return Err(Error::Exit(2, "error: key is required".into()));
    };
    let config = load(opt)?;
    let value = config
        .value(key)
        .map(str::to_owned)
        .or_else(|| positional.get(1).cloned())
        .unwrap_or_default();
    if bool_mode {
        let enabled = config
            .value("color.ui")
            .is_some_and(|v| v.eq_ignore_ascii_case("always"))
            || (config
                .value("color.ui")
                .is_some_and(|v| v.eq_ignore_ascii_case("auto"))
                && std::io::IsTerminal::is_terminal(&io::stdout()));
        print!(
            "{}",
            if enabled {
                color_code(&value)?
            } else {
                String::new()
            }
        );
    } else {
        print!("{}", color_code(&value)?);
    }
    Ok(())
}
fn parse_expiry_date(value: &str) -> Result<String> {
    if let Ok(timestamp) = value.parse::<i64>() {
        return Ok(timestamp.to_string());
    }
    let parts = value.split_whitespace().collect::<Vec<_>>();
    if parts.len() == 5 && parts[1].chars().all(char::is_alphabetic) {
        let month = month_number(parts[1]).ok_or_else(|| Error::fatal("invalid expiry date"))?;
        let day = parts[2]
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?;
        let time = parse_clock(parts[3], None)?;
        let year = parts[4]
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?;
        return Ok((days_from_civil(year, month, day) * 86_400 + time).to_string());
    }
    if parts.len() >= 2
        && let Some((year, month, day)) = parts[0]
            .split_once('/')
            .and_then(|(y, md)| md.split_once('/').map(|(m, d)| (y, m, d)))
    {
        let year = year
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?;
        let month = month
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?;
        let day = day
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?;
        let (clock, ampm) = if parts.len() >= 3 {
            (parts[1], Some(parts[2]))
        } else {
            (parts[1], None)
        };
        let time = parse_clock(clock, ampm)?;
        return Ok((days_from_civil(year, month, day) * 86_400 + time).to_string());
    }
    if value.contains(".weeks.") || value.contains(".days.") || value.contains(".hours.") {
        let normalized = value.replace(' ', ".");
        let fields = normalized.split('.').collect::<Vec<_>>();
        let mut seconds = 0i64;
        let mut index = 0;
        let mut clock = 0;
        while index < fields.len() {
            if fields[index].contains(':') {
                clock = parse_clock(fields[index], None)?;
                break;
            }
            if index + 1 >= fields.len() {
                return Err(Error::fatal("invalid expiry date"));
            }
            let amount = fields[index]
                .parse::<i64>()
                .map_err(|_| Error::fatal("invalid expiry date"))?;
            let factor = match fields[index + 1] {
                "weeks" | "week" => 604_800,
                "days" | "day" => 86_400,
                "hours" | "hour" => 3_600,
                "minutes" | "minute" => 60,
                "seconds" | "second" => 1,
                _ => return Err(Error::fatal("invalid expiry date")),
            };
            seconds = seconds.saturating_add(amount.saturating_mul(factor));
            index += 2;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let midnight = now.div_euclid(86_400) * 86_400;
        return Ok((midnight.saturating_sub(seconds).saturating_add(clock)).to_string());
    }
    Err(Error::fatal("invalid expiry date"))
}
fn month_number(name: &str) -> Option<i64> {
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|month| month.eq_ignore_ascii_case(&name[..3.min(name.len())]))
    .map(|i| i as i64 + 1)
}
fn parse_clock(clock: &str, ampm: Option<&str>) -> Result<i64> {
    let (clock, suffix) = if clock.ends_with("AM") || clock.ends_with("PM") {
        (&clock[..clock.len() - 2], Some(&clock[clock.len() - 2..]))
    } else {
        (clock, ampm)
    };
    let fields = clock.split(':').collect::<Vec<_>>();
    if fields.len() != 2 && fields.len() != 3 {
        return Err(Error::fatal("invalid expiry date"));
    }
    let mut hour = fields[0]
        .parse::<i64>()
        .map_err(|_| Error::fatal("invalid expiry date"))?;
    let minute = fields[1]
        .parse::<i64>()
        .map_err(|_| Error::fatal("invalid expiry date"))?;
    let second = if fields.len() == 3 {
        fields[2]
            .parse::<i64>()
            .map_err(|_| Error::fatal("invalid expiry date"))?
    } else {
        0
    };
    if let Some(suffix) = suffix {
        if suffix.eq_ignore_ascii_case("pm") {
            if hour < 12 {
                hour += 12;
            }
        } else if suffix.eq_ignore_ascii_case("am") {
            if hour == 12 {
                hour = 0;
            }
        } else {
            return Err(Error::fatal("invalid expiry date"));
        }
    }
    if hour > 23 || minute > 59 || second > 60 {
        return Err(Error::fatal("invalid expiry date"));
    }
    Ok(hour * 3_600 + minute * 60 + second)
}
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
fn color_code(value: &str) -> Result<String> {
    let mut codes = Vec::new();
    for word in value.split_whitespace() {
        let code = match word.to_ascii_lowercase().as_str() {
            "normal" | "reset" => "0".to_owned(),
            "bold" => "1".to_owned(),
            "dim" => "2".to_owned(),
            "ul" | "underline" => "4".to_owned(),
            "blink" => "5".to_owned(),
            "reverse" => "7".to_owned(),
            "italic" => "3".to_owned(),
            "strike" => "9".to_owned(),
            "black" => "30".to_owned(),
            "red" => "31".to_owned(),
            "green" => "32".to_owned(),
            "yellow" => "33".to_owned(),
            "blue" => "34".to_owned(),
            "magenta" => "35".to_owned(),
            "cyan" => "36".to_owned(),
            "white" => "37".to_owned(),
            "brightblack" => "90".to_owned(),
            "brightred" => "91".to_owned(),
            "brightgreen" => "92".to_owned(),
            "brightyellow" => "93".to_owned(),
            "brightblue" => "94".to_owned(),
            "brightmagenta" => "95".to_owned(),
            "brightcyan" => "96".to_owned(),
            "brightwhite" => "97".to_owned(),
            _ if word.starts_with("-bright") => match &word[7..] {
                "red" => "101",
                "green" => "102",
                "yellow" => "103",
                "blue" => "104",
                "magenta" => "105",
                "cyan" => "106",
                "white" => "107",
                "black" => "100",
                _ => return Err(Error::fatal(format!("cannot parse color '{value}'"))),
            }
            .to_owned(),
            _ if word.parse::<u16>().is_ok_and(|number| number <= 15) => {
                let number = word.parse::<u16>().unwrap();
                if number < 8 {
                    (30 + number).to_string()
                } else {
                    (90 + number - 8).to_string()
                }
            }
            _ if word.parse::<u16>().is_ok_and(|number| number <= 255) => {
                format!("38;5;{}", word.parse::<u16>().unwrap())
            }
            _ if word.starts_with("#") && word.len() == 7 => {
                let r = u8::from_str_radix(&word[1..3], 16)
                    .map_err(|_| Error::fatal(format!("cannot parse color '{value}'")))?;
                let g = u8::from_str_radix(&word[3..5], 16)
                    .map_err(|_| Error::fatal(format!("cannot parse color '{value}'")))?;
                let b = u8::from_str_radix(&word[5..7], 16)
                    .map_err(|_| Error::fatal(format!("cannot parse color '{value}'")))?;
                format!("38;2;{r};{g};{b}")
            }
            _ => return Err(Error::fatal(format!("cannot parse color '{value}'"))),
        };
        codes.push(code);
    }
    if codes.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("\x1b[{}m", codes.join(";")))
    }
}
fn canonicalize(value: &str, opt: &Options, _name: &str) -> Result<String> {
    match opt.typ.as_deref() {
        Some("bool") => canonical_bool(value),
        Some("int") => canonical_int(value),
        Some("bool-or-int") => canonical_bool(value).and_then(|b| {
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "true" | "false" | "yes" | "no" | "on" | "off"
            ) {
                Ok(b)
            } else {
                canonical_int(value)
            }
        }),
        Some("path") => {
            if let Some(optional) = value.strip_prefix(":(optional)") {
                if !Path::new(optional).exists() {
                    return Err(Error::fatal(format!(
                        "optional path does not exist: {optional}"
                    )));
                }
                return Ok(optional.to_owned());
            }
            if let Some(home) = env::var_os("HOME") {
                if value == "~" {
                    return Ok(home.to_string_lossy().into_owned());
                }
                if let Some(rest) = value.strip_prefix("~/") {
                    return Ok(Path::new(&home).join(rest).to_string_lossy().into_owned());
                }
            }
            if value.starts_with('~') {
                return Err(Error::fatal(format!("failed to expand '{value}'")));
            }
            Ok(value.to_owned())
        }
        Some("expiry-date") if value == "never" => Ok("0".into()),
        Some("expiry-date") => canonical_int(value).or_else(|_| parse_expiry_date(value)),
        Some("color") => color_code(value),
        _ => Ok(value.to_owned()),
    }
}
fn canonicalize_type(value: &str, typ: &str) -> Result<String> {
    match typ {
        "bool" => canonical_bool(value),
        "int" => canonical_int(value),
        "color" => {
            color_code(value)?;
            Ok(value.to_owned())
        }
        "bool-or-int" => {
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "true" | "false" | "yes" | "no" | "on" | "off"
            ) {
                canonical_bool(value)
            } else {
                canonical_int(value)
            }
        }
        _ => Ok(value.to_owned()),
    }
}
