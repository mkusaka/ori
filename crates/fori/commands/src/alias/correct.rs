//! Suggest only executable dashed commands, registered commands and configuration aliases.
use super::{RESERVED, Resolution};
use crate::{COMMANDS, ExitStatus};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::Path;

// Git help.c: prefix preference applies only to the common command groups.
const COMMON: &str = "add backfill bisect branch clone commit diff fetch grep history init log merge mv pull push rebase reset restore rm show status switch tag";

// Git levenshtein.c weights: adjacent transposition 0, replacement 2, insertion 1, deletion 3.
fn distance(input: &[u8], word: &[u8]) -> usize {
    if input.len().abs_diff(word.len()) > 5 || input.len() > 255 {
        return 6;
    }
    let mut last = [0usize; 262];
    let mut row = last;
    let mut next = last;
    for (i, cell) in row.iter_mut().enumerate().take(word.len() + 1) {
        *cell = i;
    }
    for (i, &a) in input.iter().enumerate() {
        next[0] = (i + 1) * 3;
        for (j, &b) in word.iter().enumerate() {
            let change = row[j] + usize::from(a != b) * 2;
            let mut cost = change.min(row[j + 1] + 3).min(next[j] + 1);
            if i > 0 && j > 0 && input[i - 1] == b && word[j - 1] == a {
                cost = cost.min(last[j - 1]);
            }
            next[j + 1] = cost;
        }
        std::mem::swap(&mut row, &mut last);
        std::mem::swap(&mut row, &mut next);
    }
    row[word.len()]
}

fn candidates(config: &Config, cwd: &Path, exec: Option<&OsStr>) -> BTreeSet<OsString> {
    let mut names: BTreeSet<_> = RESERVED.split_ascii_whitespace().map(OsString::from).collect();
    names.extend(COMMANDS.iter().map(|(name, _)| OsStr::from_bytes(name).to_owned()));
    for (_, key, _) in config.entries() {
        if let Some(name) = key.strip_prefix(b"alias.") {
            let name = name.strip_suffix(b".command").unwrap_or(name);
            names.insert(OsStr::from_bytes(name).to_owned());
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let default_exec = std::env::var_os("GIT_EXEC_PATH");
    let dirs = exec.or(default_exec.as_deref()).map(std::path::PathBuf::from);
    for dir in dirs.into_iter().chain(std::env::split_paths(&path)) {
        let Ok(entries) = cwd.join(dir).read_dir() else { continue };
        for entry in entries.flatten() {
            let file = entry.file_name();
            if let Some(name) = file.as_bytes().strip_prefix(b"git-")
                && !name.is_empty()
                && !name.starts_with(b"-")
                && entry.path().metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            {
                names.insert(OsStr::from_bytes(name).to_owned());
            }
        }
    }
    names
}

enum Action {
    Never,
    Show,
    Immediate,
}

fn action(config: &Config) -> Result<Action> {
    let Some(value) = config.raw("help.autocorrect") else { return Ok(Action::Show) };
    match value.unwrap_or(b"true").to_ascii_lowercase().as_slice() {
        b"never" => Ok(Action::Never),
        b"prompt" if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() => Ok(Action::Never),
        b"show" | b"false" | b"off" | b"no" | b"0" | b"" => Ok(Action::Show),
        b"immediate" | b"true" | b"on" | b"yes" | b"1" => Ok(Action::Immediate),
        n if std::str::from_utf8(n).ok().and_then(|s| s.parse::<i32>().ok()).is_some_and(|v| v < 0) => {
            Ok(Action::Immediate)
        }
        _ => Err(Error::unsupported("delayed or interactive help.autocorrect")),
    }
}

pub(super) fn suggest(
    name: &OsStr,
    args: &[OsString],
    config: &Config,
    cwd: &Path,
    exec: Option<&OsStr>,
) -> Result<Resolution> {
    let action = action(config)?;
    let mut best = 6;
    let mut matches = Vec::new();
    let mut prefixes = Vec::new();
    if !matches!(action, Action::Never) && !name.is_empty() && !name.as_bytes().contains(&b'/') {
        for word in candidates(config, cwd, exec) {
            let bytes = word.as_bytes();
            if word == name || bytes.starts_with(b"-") || bytes.contains(&b'/') || bytes.is_empty() {
                continue;
            }
            if bytes.starts_with(name.as_bytes()) && COMMON.split_ascii_whitespace().any(|w| w.as_bytes() == bytes) {
                prefixes.push(word);
                continue;
            }
            let score = distance(name.as_bytes(), bytes);
            if score < best {
                matches.clear();
                best = score;
            }
            if score == best && score < 6 {
                matches.push(word);
            }
        }
    }
    if !matches.is_empty() {
        prefixes.append(&mut matches);
        matches = prefixes;
    }
    let display = name.to_string_lossy();
    if let [word] = matches.as_slice()
        && matches!(action, Action::Immediate)
    {
        eprintln!("WARNING: You called a Git command named '{display}', which does not exist.");
        eprintln!("Continuing under the assumption that you meant '{}'.", word.to_string_lossy());
        matches.extend_from_slice(args);
        return Ok(Resolution::Expand(matches));
    }
    eprintln!("git: '{display}' is not a git command. See 'git --help'.");
    if !matches.is_empty() {
        eprintln!("\nThe most similar {}", if matches.len() == 1 { "command is" } else { "commands are" });
        for word in matches {
            eprintln!("\t{}", word.to_string_lossy());
        }
    }
    Ok(Resolution::Done(ExitStatus::Failure))
}

#[test]
fn edit_weights() {
    assert_eq!(distance(b"abc", b"acb"), 0);
    assert_eq!(distance(b"abc", b"abcd"), 1);
    assert_eq!(distance(b"abc", b"abd"), 2);
    assert_eq!(distance(b"abc", b"ab"), 3);
}
