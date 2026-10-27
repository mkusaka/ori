use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::fsync::{self, Component as FsyncComponent, Policy as FsyncPolicy};
use crate::repo::Repository;
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigEntry {
    pub section: String,
    pub subsection: Option<String>,
    pub key: String,
    pub value: Option<String>,
    pub origin: String,
    pub scope: String,
}

impl ConfigEntry {
    pub fn name(&self) -> String {
        let section = self.section.to_ascii_lowercase();
        let key = self.key.to_ascii_lowercase();
        match &self.subsection {
            Some(sub) => format!("{section}.{sub}.{key}"),
            None => format!("{section}.{key}"),
        }
    }

    pub fn value_or_true(&self) -> &str {
        self.value.as_deref().unwrap_or("true")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub entries: Vec<ConfigEntry>,
}

/// Split a Git configuration command line using its quoting and escaping rules.
pub fn split_cmdline(value: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escape = false;
    let mut started = false;
    for ch in value.chars() {
        if escape {
            word.push(ch);
            escape = false;
            started = true;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escape = true;
            started = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                word.push(ch);
            }
            started = true;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            started = true;
        } else if ch.is_whitespace() {
            if started {
                result.push(std::mem::take(&mut word));
                started = false;
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if quote.is_some() || escape {
        return Err("unclosed quote".into());
    }
    if started {
        result.push(word);
    }
    Ok(result)
}

impl Config {
    pub fn parse(
        contents: &str,
        origin: impl Into<String>,
        scope: impl Into<String>,
    ) -> Result<Self> {
        parse_config(contents, origin.into(), scope.into())
    }

    pub fn parse_including(
        contents: &str,
        origin: impl Into<String>,
        scope: impl Into<String>,
        repo: Option<&Repository>,
    ) -> Result<Self> {
        let origin = origin.into();
        let scope = scope.into();
        let parsed = parse_config(contents, origin.clone(), scope.clone())?;
        let condition_config = parsed.clone();
        let mut config = Config::default();
        for entry in parsed.entries {
            let is_include = entry.section.eq_ignore_ascii_case("include")
                && entry.key.eq_ignore_ascii_case("path");
            let is_conditional = entry.section.eq_ignore_ascii_case("includeif")
                && entry.key.eq_ignore_ascii_case("path");
            let active = is_include
                || (is_conditional
                    && include_condition(
                        entry.subsection.as_deref().unwrap_or(""),
                        repo,
                        &condition_config,
                        Path::new(&origin),
                    ));
            if active {
                if let Some(value) = entry.value {
                    let include = expand_path(&value);
                    let base = if origin == "standard input" {
                        env::current_dir().unwrap_or_default()
                    } else {
                        Path::new(&origin)
                            .parent()
                            .unwrap_or(Path::new("."))
                            .to_path_buf()
                    };
                    let include = if include.is_absolute() {
                        include
                    } else {
                        base.join(include)
                    };
                    let first_new_entry = config.entries.len();
                    read_config_path(&mut config, &include, &scope, false, repo)?;
                    if is_conditional
                        && entry
                            .subsection
                            .as_deref()
                            .is_some_and(|s| s.to_ascii_lowercase().starts_with("hasconfig:"))
                        && config.entries[first_new_entry..].iter().any(|included| {
                            included.section.eq_ignore_ascii_case("remote")
                                && included.key.eq_ignore_ascii_case("url")
                        })
                    {
                        return Err(Error::fatal(
                            "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url",
                        ));
                    }
                }
            } else if !is_conditional {
                config.entries.push(entry);
            }
        }
        Ok(config)
    }

    pub fn get_all(&self, name: &str) -> Vec<&ConfigEntry> {
        let Ok((section, subsection, key)) = split_name(name) else {
            return Vec::new();
        };
        self.entries
            .iter()
            .filter(|entry| {
                entry.section.eq_ignore_ascii_case(&section)
                    && entry.key.eq_ignore_ascii_case(&key)
                    && entry.subsection == subsection
            })
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&ConfigEntry> {
        self.get_all(name).last().copied()
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.get(name).map(ConfigEntry::value_or_true)
    }

    pub fn push_pair(
        &mut self,
        name: &str,
        value: Option<String>,
        origin: &str,
        scope: &str,
    ) -> Result<()> {
        let (section, subsection, key) = split_name(name)?;
        self.entries.push(ConfigEntry {
            section,
            subsection,
            key,
            value,
            origin: origin.to_owned(),
            scope: scope.to_owned(),
        });
        Ok(())
    }

    pub fn read_all(repo: Option<&Repository>) -> Result<Self> {
        let mut config = Self::default();
        if !env::var("GIT_CONFIG_NOSYSTEM").is_ok_and(|value| is_true(&value)) {
            if let Some(path) = env::var_os("GIT_CONFIG_SYSTEM") {
                read_config_path(&mut config, Path::new(&path), "system", false, repo)?;
            } else {
                read_config_path(
                    &mut config,
                    Path::new("/etc/gitconfig"),
                    "system",
                    false,
                    repo,
                )?;
            }
        }
        if let Some(path) = env::var_os("GIT_CONFIG_GLOBAL") {
            read_config_path(&mut config, Path::new(&path), "global", false, repo)?;
        } else {
            let home = env::var_os("HOME").map(PathBuf::from);
            let xdg = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|p| p.join(".config")));
            if let Some(xdg) = xdg {
                read_config_path(&mut config, &xdg.join("git/config"), "global", false, repo)?;
            }
            if let Some(home) = home {
                read_config_path(&mut config, &home.join(".gitconfig"), "global", false, repo)?;
            }
        }
        if let Some(repo) = repo {
            read_config_path(
                &mut config,
                &repo.common_dir.join("config"),
                "local",
                false,
                Some(repo),
            )?;
            if config
                .value("extensions.worktreeConfig")
                .is_some_and(is_true)
                && repo.worktree.is_some()
            {
                let worktree_config = if repo.git_dir != repo.common_dir {
                    repo.git_dir.join("config.worktree")
                } else {
                    repo.common_dir.join("config.worktree")
                };
                read_config_path(&mut config, &worktree_config, "worktree", false, Some(repo))?;
            }
        }
        append_environment_pairs(&mut config)?;
        process_command_includes(&mut config, repo)?;
        Ok(config)
    }
}

pub fn split_name(name: &str) -> Result<(String, Option<String>, String)> {
    if name.contains('\n') || name.contains('\0') {
        return Err("invalid key".into());
    }
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return Err("invalid key".into());
    }
    let section = parts[0];
    let key = parts[parts.len() - 1];
    if !section
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !section
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    {
        return Err("invalid key".into());
    }
    let subsection = (parts.len() > 2).then(|| parts[1..parts.len() - 1].join("."));
    Ok((section.to_owned(), subsection, key.to_owned()))
}

fn parse_config(contents: &str, origin: String, scope: String) -> Result<Config> {
    let mut config = Config::default();
    let mut section: Option<(String, Option<String>)> = None;
    let mut lines = contents.split_terminator('\n').enumerate().peekable();
    while let Some((line_index, raw)) = lines.next() {
        let mut line = raw.to_owned();
        if line.trim_start().starts_with(['#', ';']) {
            continue;
        }
        while has_continuation(&line) {
            line.pop();
            let Some((_, next)) = lines.next() else { break };
            line.push_str(next.trim_start_matches([' ', '\t']));
        }
        let trimmed = line.trim_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            let (sec, sub, rest) =
                parse_section(trimmed).map_err(|_| bad_config(&origin, line_index + 1))?;
            section = Some((sec, sub));
            let rest = rest.trim();
            if !rest.is_empty() && !rest.starts_with(['#', ';']) {
                parse_variable(rest, &section, &origin, &scope, &mut config)
                    .map_err(|_| bad_config(&origin, line_index + 1))?;
            }
            continue;
        }
        parse_variable(trimmed, &section, &origin, &scope, &mut config)
            .map_err(|_| bad_config(&origin, line_index + 1))?;
    }
    Ok(config)
}

fn has_continuation(line: &str) -> bool {
    let trimmed = line.trim_end_matches([' ', '\t']);
    if !trimmed.ends_with('\\')
        || trimmed.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 0
    {
        return false;
    }
    let mut quoted = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if !quoted && matches!(ch, '#' | ';') {
            return false;
        }
    }
    true
}

fn parse_section(line: &str) -> std::result::Result<(String, Option<String>, &str), ()> {
    let close = line.find(']').ok_or(())?;
    let inside = line[1..close].trim();
    if inside.is_empty() {
        return Err(());
    }
    let (section, subsection) = if let Some(open) = inside.find('"') {
        let sec = inside[..open].trim();
        let tail = &inside[open + 1..];
        let mut escaped = false;
        let mut end = None;
        for (index, ch) in tail.char_indices() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(index);
                break;
            }
        }
        let end = end.ok_or(())?;
        let sub = unescape_subsection(&tail[..end]);
        if !tail[end + 1..].trim().is_empty() {
            return Err(());
        }
        (sec, Some(sub))
    } else if let Some((sec, sub)) = inside.split_once('.') {
        (sec.trim(), Some(sub.trim().to_ascii_lowercase()))
    } else {
        (inside, None)
    };
    if section.is_empty()
        || !section
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(());
    }
    Ok((section.to_owned(), subsection, &line[close + 1..]))
}

fn unescape_subsection(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_variable(
    line: &str,
    section: &Option<(String, Option<String>)>,
    origin: &str,
    scope: &str,
    config: &mut Config,
) -> std::result::Result<(), ()> {
    let (name, raw_value) = if let Some((key, value)) = line.split_once('=') {
        (key.trim(), Some(value.trim_matches([' ', '\t'])))
    } else {
        let end = line.find(['#', ';']).unwrap_or(line.len());
        (line[..end].trim(), None)
    };
    let (sec, subsection) = section.as_ref().ok_or(())?;
    if name.is_empty()
        || !name.as_bytes()[0].is_ascii_alphabetic()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(());
    }
    let value = raw_value.map(parse_value).transpose()?;
    config.entries.push(ConfigEntry {
        section: sec.clone(),
        subsection: subsection.clone(),
        key: name.to_owned(),
        value,
        origin: origin.to_owned(),
        scope: scope.to_owned(),
    });
    Ok(())
}

fn parse_value(raw: &str) -> std::result::Result<String, ()> {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => {
                let escaped = chars.next().ok_or(())?;
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'b' => '\u{8}',
                    '"' => '"',
                    '\\' => '\\',
                    _ if !quoted => escaped,
                    _ => return Err(()),
                });
            }
            '#' | ';' if !quoted => {
                while out.ends_with([' ', '\t']) {
                    out.pop();
                }
                break;
            }
            _ => out.push(c),
        }
    }
    if quoted {
        return Err(());
    }
    Ok(out)
}

fn bad_config(origin: &str, line: usize) -> Error {
    if origin == "standard input" {
        Error::Exit(
            3,
            format!("fatal: bad config line {line} in standard input"),
        )
    } else {
        Error::Exit(3, format!("fatal: bad config line {line} in file {origin}"))
    }
}

fn read_config_path(
    config: &mut Config,
    path: &Path,
    scope: &str,
    required: bool,
    repo: Option<&Repository>,
) -> Result<()> {
    let contents = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(()),
        Err(e) => {
            return Err(Error::Exit(
                3,
                format!(
                    "fatal: unable to read config file '{}': {e}",
                    path.display()
                ),
            ));
        }
    };
    let parsed = Config::parse(&contents, path.display().to_string(), scope)?;
    let mut condition_config = config.clone();
    condition_config
        .entries
        .extend(parsed.entries.iter().cloned());
    for entry in parsed.entries {
        let is_hasconfig = entry.section.eq_ignore_ascii_case("includeif")
            && entry
                .subsection
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("hasconfig:"));
        if is_hasconfig && let Some(value) = &entry.value {
            let include = expand_path(value);
            let include = if include.is_absolute() {
                include
            } else {
                path.parent().unwrap_or(Path::new(".")).join(include)
            };
            if let Ok(contents) = fs::read_to_string(include)
                && Config::parse(&contents, "", scope)?
                    .entries
                    .iter()
                    .any(|included| {
                        included.section.eq_ignore_ascii_case("remote")
                            && included.key.eq_ignore_ascii_case("url")
                    })
            {
                return Err(Error::fatal(
                    "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url",
                ));
            }
        }
        let include = if entry.section.eq_ignore_ascii_case("include")
            && entry.key.eq_ignore_ascii_case("path")
        {
            entry.value.clone()
        } else if entry.section.eq_ignore_ascii_case("includeif")
            && entry.key.eq_ignore_ascii_case("path")
        {
            entry.value.clone().filter(|_| {
                let condition = entry.subsection.as_deref().unwrap_or("");
                let source = if condition.to_ascii_lowercase().starts_with("hasconfig:") {
                    &condition_config
                } else {
                    &*config
                };
                include_condition(condition, repo, source, path)
            })
        } else {
            None
        };
        if let Some(include) = include {
            let include = expand_path(&include);
            let include = if include.is_absolute() {
                include
            } else {
                path.parent().unwrap_or(Path::new(".")).join(include)
            };
            let is_hasconfig = entry.section.eq_ignore_ascii_case("includeif")
                && entry
                    .subsection
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().starts_with("hasconfig:"));
            config.entries.push(entry.clone());
            let first_new_entry = config.entries.len();
            read_config_path(config, &include, scope, false, repo)?;
            if is_hasconfig
                && config.entries[first_new_entry..].iter().any(|included| {
                    included.section.eq_ignore_ascii_case("remote")
                        && included.key.eq_ignore_ascii_case("url")
                })
            {
                return Err(Error::fatal(
                    "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url",
                ));
            }
        } else {
            config.entries.push(entry);
        }
    }
    Ok(())
}

fn process_command_includes(config: &mut Config, repo: Option<&Repository>) -> Result<()> {
    let entries = std::mem::take(&mut config.entries);
    for entry in entries {
        if entry.scope != "command" {
            config.entries.push(entry);
            continue;
        }
        let is_include =
            entry.section.eq_ignore_ascii_case("include") && entry.key.eq_ignore_ascii_case("path");
        let is_conditional = entry.section.eq_ignore_ascii_case("includeif")
            && entry.key.eq_ignore_ascii_case("path");
        if !is_include && !is_conditional {
            config.entries.push(entry);
            continue;
        }
        let active = is_include
            || include_condition(
                entry.subsection.as_deref().unwrap_or(""),
                repo,
                config,
                Path::new("command line"),
            );
        if !active {
            continue;
        }
        if let Some(value) = entry.value {
            let include = expand_path(&value);
            let include = if include.is_absolute() {
                include
            } else {
                env::current_dir().unwrap_or_default().join(include)
            };
            read_config_path(config, &include, "command", false, repo)?;
        }
    }
    Ok(())
}

fn include_condition(
    condition: &str,
    repo: Option<&Repository>,
    config: &Config,
    origin: &Path,
) -> bool {
    let Some(repo) = repo else { return false };
    let Some((kind, pattern)) = condition.split_once(':') else {
        return false;
    };
    let kind_lower = kind.to_ascii_lowercase();
    if kind_lower == "onbranch" {
        let Ok(head) = fs::read_to_string(repo.git_dir.join("HEAD")) else {
            return false;
        };
        let Some(branch) = head.trim().strip_prefix("ref: refs/heads/") else {
            return false;
        };
        return glob_match(pattern, branch, false);
    }
    if kind_lower == "hasconfig" {
        let Some((key, value_pattern)) = pattern.split_once(':') else {
            return false;
        };
        if !key.eq_ignore_ascii_case("remote.*.url") {
            return false;
        }
        return config
            .entries
            .iter()
            .filter(|e| {
                e.section.eq_ignore_ascii_case("remote") && e.key.eq_ignore_ascii_case("url")
            })
            .any(|e| glob_match(value_pattern, e.value_or_true(), false));
    }
    let mut target = match kind_lower.as_str() {
        "gitdir" | "gitdir/i" => repo.git_dir.to_string_lossy().into_owned(),
        "worktree" | "worktree/i" => repo
            .worktree
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        _ => return false,
    };
    if !target.ends_with('/') {
        target.push('/');
    }
    let mut p = expand_path(pattern);
    if pattern.starts_with("./") {
        p = origin
            .parent()
            .unwrap_or(Path::new("."))
            .join(pattern.trim_start_matches("./"));
    }
    let mut p = p.to_string_lossy().into_owned();
    if !p.starts_with('/') && !p.starts_with("**/") {
        p = format!("**/{p}");
    }
    let insensitive = kind_lower.ends_with("/i");
    glob_match(&p, &target, insensitive)
}

fn glob_match(pattern: &str, text: &str, insensitive: bool) -> bool {
    let (p, t) = if insensitive {
        (pattern.to_ascii_lowercase(), text.to_ascii_lowercase())
    } else {
        (pattern.to_owned(), text.to_owned())
    };
    fn go(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        if p == b"**" {
            return true;
        }
        if p.starts_with(b"**/") {
            return go(&p[3..], t)
                || t.iter()
                    .enumerate()
                    .any(|(i, b)| *b == b'/' && go(p, &t[i + 1..]));
        }
        if p[0] == b'*' {
            return go(&p[1..], t) || (!t.is_empty() && t[0] != b'/' && go(p, &t[1..]));
        }
        !t.is_empty() && (p[0] == b'?' || p[0] == t[0]) && go(&p[1..], &t[1..])
    }
    go(p.as_bytes(), t.as_bytes())
}

fn expand_path(value: &str) -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        if value == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = value.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(value)
}

fn parameter_tokens(input: &str) -> Result<Vec<(String, Vec<usize>)>> {
    let mut result = Vec::new();
    let mut token = String::new();
    let mut outside_equals = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut started = false;
    for (byte_index, ch) in input.char_indices() {
        if escaped {
            token.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        if ch == '\\' {
            if !quoted && input[byte_index..].starts_with("\\' ") {
                return Err("bogus format in GIT_CONFIG_PARAMETERS".into());
            }
            escaped = true;
            started = true;
            continue;
        }
        if ch == '\'' {
            quoted = !quoted;
            started = true;
            continue;
        }
        if ch.is_whitespace() && !quoted {
            if started {
                result.push((
                    std::mem::take(&mut token),
                    std::mem::take(&mut outside_equals),
                ));
                started = false;
            }
            continue;
        }
        if ch == '=' && !quoted {
            outside_equals.push(token.len());
        }
        token.push(ch);
        started = true;
    }
    if quoted || escaped {
        return Err("bogus format in GIT_CONFIG_PARAMETERS".into());
    }
    if started {
        result.push((token, outside_equals));
    }
    Ok(result)
}

fn append_environment_pairs(config: &mut Config) -> Result<()> {
    let count = env::var("GIT_CONFIG_COUNT").unwrap_or_default();
    let n = if count.is_empty() {
        0
    } else {
        count
            .parse::<usize>()
            .map_err(|_| "bogus count in GIT_CONFIG_COUNT")?
    };
    if n > 100_000 {
        return Err("too many entries in GIT_CONFIG_COUNT".into());
    }
    for i in 0..n {
        let key = env::var(format!("GIT_CONFIG_KEY_{i}")).map_err(|_| "missing config key")?;
        let value =
            env::var(format!("GIT_CONFIG_VALUE_{i}")).map_err(|_| "missing config value")?;
        config.push_pair(&key, Some(value), "command line", "command")?;
    }
    if let Ok(parameters) = env::var("GIT_CONFIG_PARAMETERS") {
        for (token, outside_equals) in parameter_tokens(&parameters)? {
            let split = outside_equals.first().copied().or_else(|| token.find('='));
            if let Some(index) = split {
                config.push_pair(
                    &token[..index],
                    (!token[index + 1..].is_empty()).then(|| token[index + 1..].to_owned()),
                    "command line",
                    "command",
                )?;
            } else {
                config.push_pair(&token, None, "command line", "command")?;
            }
        }
    }
    let cli_count = env::var("ORI_CONFIG_CMD_COUNT")
        .unwrap_or_default()
        .parse::<usize>()
        .unwrap_or(0);
    for i in 0..cli_count {
        let key = env::var(format!("ORI_CONFIG_CMD_KEY_{i}")).map_err(|e| e.to_string())?;
        let value = env::var(format!("ORI_CONFIG_CMD_VALUE_{i}")).map_err(|e| e.to_string())?;
        config.push_pair(&key, Some(value), "command line", "command")?;
    }
    Ok(())
}

pub fn is_true(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on")
        || value.parse::<i64>().is_ok_and(|n| n != 0)
}

pub fn canonical_bool(value: &str) -> Result<String> {
    let low = value.to_ascii_lowercase();
    if matches!(low.as_str(), "true" | "yes" | "on")
        || canonical_int(value)
            .ok()
            .and_then(|number| number.parse::<i64>().ok())
            .is_some_and(|n| n != 0)
    {
        return Ok("true".into());
    }
    if matches!(low.as_str(), "false" | "no" | "off" | "")
        || canonical_int(value)
            .ok()
            .and_then(|number| number.parse::<i64>().ok())
            .is_some_and(|n| n == 0)
    {
        return Ok("false".into());
    }
    Err(format!("bad boolean config value '{value}'").into())
}

/// `core.maxTreeDepth`: how many trees deep Git walks before giving up.
pub fn max_tree_depth(config: &Config) -> usize {
    config
        .value("core.maxTreeDepth")
        .and_then(|value| canonical_int(value).ok()?.parse().ok())
        .unwrap_or(2048)
}

pub fn canonical_int(value: &str) -> Result<String> {
    let (digits, factor) = match value.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&value[..value.len() - 1], 1024i64),
        Some(b'm' | b'M') => (&value[..value.len() - 1], 1024i64.pow(2)),
        Some(b'g' | b'G') => (&value[..value.len() - 1], 1024i64.pow(3)),
        _ => (value, 1),
    };
    let number = digits
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("bad numeric config value '{value}'"))?;
    Ok(number.saturating_mul(factor).to_string())
}

fn resolve_write_path(path: &Path, depth: usize) -> Result<PathBuf> {
    if depth > 40 {
        return Err("too many symbolic links".into());
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(path.to_path_buf());
    };
    if !metadata.file_type().is_symlink() {
        return Ok(path.to_path_buf());
    }
    let link = fs::read_link(path).map_err(|e| e.to_string())?;
    let target = if link.is_absolute() {
        link
    } else {
        path.parent().unwrap_or(Path::new(".")).join(link)
    };
    resolve_write_path(&target, depth + 1)
}

/// Atomically replace a file using Git's exclusive lockfile convention.
pub fn write_lockfile(path: &Path, contents: &[u8]) -> Result<()> {
    let resolved_path = resolve_write_path(path, 0)?;
    let path = resolved_path.as_path();
    let lock = PathBuf::from(format!("{}.lock", path.display()));
    let timeout_ms = Repository::discover()
        .ok()
        .and_then(|repo| Config::read_all(Some(&repo)).ok())
        .and_then(|config| {
            config
                .value("core.configLockTimeout")
                .and_then(|value| value.parse::<u64>().ok())
        })
        .unwrap_or(0);
    let started = Instant::now();
    let mut file = loop {
        match OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(file) => break file,
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && started.elapsed() < Duration::from_millis(timeout_ms) =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => {
                return Err(
                    format!("could not lock config file '{}': {error}", path.display()).into(),
                );
            }
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(contents)?;
        fsync::sync(&file, FsyncComponent::Other, &FsyncPolicy::disabled())?;
        fs::rename(&lock, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(lock);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_sections_multiline_escapes_and_boolean_values() {
        let c = Config::parse(
            "[Core]\n bare\n[remote \"A\\\"B\"]\n url = \"x\\ny\" ; comment\n",
            "x",
            "local",
        )
        .unwrap();
        assert_eq!(c.value("core.bare"), Some("true"));
        assert_eq!(c.value("remote.A\"B.url"), Some("x\ny"));
    }

    #[test]
    fn canonicalizes_types() {
        assert_eq!(canonical_bool("YES").unwrap(), "true");
        assert_eq!(canonical_int("2k").unwrap(), "2048");
    }
}
