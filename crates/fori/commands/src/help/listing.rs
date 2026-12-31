//! Git git.c:list_cmds applies each selector to the result of the preceding ones.
use super::{BUILTINS, GROUPS, GUIDES, SECTIONS, builtins};
use crate::{ExitStatus, bounded::Budget, output_error};
use fori_core::{Error, Reason, Result};
use fori_repo::{Config, DiscoverOptions, Repository};
use std::{collections::BTreeSet, env, ffi::OsString, io::Write, os::unix::ffi::OsStrExt, path::Path};

fn invalid(token: &[u8]) -> Error {
    if token.contains(&b'=') {
        return Error::refused("--list-cmds category");
    }
    Error::invalid(format!("unsupported command listing type '{}'", String::from_utf8_lossy(token)))
}

fn category(token: &[u8]) -> Result<&'static str> {
    // Additional classifications from Git command-list.txt, not dispatch permissions.
    match token {
        b"guide" => Ok(GUIDES),
        b"synchelpers" => Ok("http-fetch http-push receive-pack shell upload-archive upload-pack"),
        b"complete" => Ok(
            "apply blame cherry config difftool fsck help instaweb mergetool prune reflog refs remote repack replace request-pull send-email show-branch stage whatchanged",
        ),
        _ => SECTIONS
            .iter()
            .chain(GROUPS)
            .find_map(|&(id, _, names)| (id.as_bytes() == token).then_some(names))
            .ok_or_else(|| invalid(token)),
    }
}

pub(super) fn aliases<'a, T>(
    config: &'a Config,
    base: &Path,
    item: impl Fn(&'a [u8], &'a [u8]) -> T,
) -> Result<Vec<T>> {
    let mut names = Vec::new();
    crate::alias::visit(config, base, None, |name, value| names.push(item(name, value)))?;
    Ok(names)
}

fn completion<'a>(config: &'a Config, base: &Path) -> Result<Option<&'a [u8]>> {
    const KEY: &str = "completion.commands";
    match config.raw(KEY) {
        Some(None) => {
            eprintln!("error: missing value for '{KEY}'");
            if let Some((source, _, _)) = config.entries().rev().find(|(_, key, _)| *key == KEY.as_bytes())
                && let (Some(path), Some(line)) = (&source.file, config.line(KEY.as_bytes()))
            {
                let file = path.strip_prefix(base).unwrap_or(path);
                return Err(Error::invalid(format!(
                    "bad config variable '{KEY}' in file '{}' at line {line}",
                    file.display()
                )));
            }
            Err(Error::invalid(format!("unable to parse '{KEY}' from command-line config")))
        }
        other => Ok(other.flatten()),
    }
}

fn scan(dir: &Path, names: &mut BTreeSet<Vec<u8>>, budget: &mut Budget) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(entries) = dir.read_dir() else { return Ok(()) };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(name) = file.as_bytes().strip_prefix(b"git-") else { continue };
        // Git run-command.c:is_executable tests the owner execute bit on Unix.
        if !entry.path().metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0) {
            continue;
        }
        budget.charge(name.len() + size_of::<Vec<u8>>())?;
        names.insert(name.strip_suffix(b".exe").unwrap_or(name).to_vec());
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Commands {
    pub main: BTreeSet<Vec<u8>>,
    pub others: BTreeSet<Vec<u8>>,
}

pub(crate) fn commands(base: &Path, exec: &Path, needs_path: bool, budget: &mut Budget) -> Result<Commands> {
    let mut main = BUILTINS.split_ascii_whitespace().map(|s| s.as_bytes().to_vec()).collect();
    if !exec.as_os_str().is_empty() {
        scan(&base.join(exec), &mut main, budget)?;
    }
    let mut others = BTreeSet::new();
    if needs_path && let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path).filter(|p| !p.as_os_str().is_empty() && p != exec) {
            scan(&base.join(dir), &mut others, budget)?;
        }
        others.retain(|name| !main.contains(name));
    }
    Ok(Commands { main, others })
}

// Topic lookup happens after setup, when PATH already contains the original absolute exec directory.
pub(super) fn topic_commands(base: &Path, cwd: &Path, exec: &Path) -> Result<Commands> {
    let mut budget = Budget::new(64 << 20);
    let mut names = commands(base, exec, true, &mut budget)?;
    if cwd != base && exec.is_relative() && !exec.as_os_str().is_empty() {
        scan(&cwd.join(exec), &mut names.others, &mut budget)?;
    }
    Ok(names)
}

pub(crate) fn setup(cwd: &Path, options: &DiscoverOptions<'_>) -> Result<(Config, std::path::PathBuf)> {
    match Repository::discover_with(cwd, options) {
        Ok(repo) => Ok((repo.config, repo.layout.config_base(cwd).to_owned())),
        Err(e) if matches!(e.reason(), Reason::Invalid(msg) if msg == "not a git repository" || msg == "invalid GIT_DIR") => {
            Ok((Config::standalone(cwd, options.overrides)?, cwd.to_owned()))
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn run(
    out: &mut dyn Write,
    mut spec: &[u8],
    cwd: &Path,
    options: &DiscoverOptions<'_>,
    exec_path: Option<OsString>,
) -> Result<ExitStatus> {
    if matches!(spec, b"builtins" | b"parseopt") {
        return builtins(out, spec == b"parseopt");
    }
    let mut selectors = spec.split(|&b| b == b',');
    let needs_path = selectors.clone().any(|word| word == b"others");
    let scan_main = needs_path || selectors.clone().any(|word| word == b"main");
    // Git sets up the repository before resolving relative helper directories.
    let (config, base) = if scan_main || selectors.any(|word| matches!(word, b"alias" | b"config")) {
        setup(cwd, options)?
    } else {
        (Config::default(), cwd.to_owned())
    };
    let mut budget = Budget::new(64 << 20);
    let Commands { main, others } = if scan_main {
        let exec = crate::options::executable_dir(exec_path)?;
        commands(&base, Path::new(&exec), needs_path, &mut budget)?
    } else {
        Commands::default()
    };
    let mut names: Vec<&[u8]> = Vec::new();
    let mut cached_aliases = None;
    while !spec.is_empty() {
        let mut parts = spec.splitn(2, |&b| b == b',');
        let token = parts.next().unwrap_or_default();
        let start = names.len();
        match token {
            b"builtins" => names.extend(BUILTINS.split_ascii_whitespace().map(str::as_bytes)),
            b"deprecated" => names.extend([b"pack-redundant".as_slice(), b"whatchanged"]),
            b"alias" => {
                if cached_aliases.is_none() {
                    cached_aliases = Some(aliases(&config, &base, |name, _| name)?);
                }
                names.extend_from_slice(cached_aliases.as_deref().unwrap_or_default());
            }
            b"nohelpers" => {
                budget.charge(std::mem::size_of_val(names.as_slice()))?;
                // Git removes each helper by moving the last element into its slot.
                let mut i = 0;
                while i < names.len() {
                    budget.charge(names[i].len())?;
                    if names[i].windows(2).any(|part| part == b"--") {
                        names.swap_remove(i);
                    } else {
                        i += 1;
                    }
                }
            }
            b"config" => {
                if let Some(commands) = completion(&config, &base)? {
                    budget.charge(commands.len() + std::mem::size_of_val(names.as_slice()))?;
                    let mut sorted: BTreeSet<_> = names.drain(..).collect();
                    for (i, word) in commands.split(|&b| b == b' ').enumerate() {
                        if word.is_empty() && (i != 0 || commands.is_empty()) {
                            continue;
                        }
                        budget.charge(size_of::<&[u8]>())?;
                        if let Some(remove) = word.strip_prefix(b"-") {
                            sorted.remove(remove);
                        } else {
                            sorted.insert(word);
                        }
                    }
                    names.extend(sorted);
                }
            }
            b"main" => names.extend(main.iter().map(Vec::as_slice)),
            b"others" => names.extend(others.iter().map(Vec::as_slice)),
            token if token.starts_with(b"list-") && token.len() > 5 => {
                // Unlike help -a, this order is by full documentation name before stripping git-.
                let words = category(&token[5..])?.split_ascii_whitespace();
                let standalone = |name: &&str| matches!(*name, "gitk" | "gitweb" | "scalar");
                names.extend(
                    words.clone().filter(|n| !standalone(n)).chain(words.filter(standalone)).map(str::as_bytes),
                );
            }
            _ => return Err(invalid(spec)),
        }
        for name in names.get(start..).unwrap_or_default() {
            budget.charge(name.len() + size_of::<&[u8]>())?;
        }
        spec = parts.next().unwrap_or_default();
    }
    for name in names {
        out.write_all(name).and_then(|_| out.write_all(b"\n")).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
