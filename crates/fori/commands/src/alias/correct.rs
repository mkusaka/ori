//! Rank the same commands as --list-cmds before considering automatic dispatch.
use super::Resolution;
use crate::{ExitStatus, bounded::Budget, help::listing, output_error};
use fori_core::{Error, Result};
use fori_repo::Config;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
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

fn candidates<'a>(
    config: &'a Config,
    commands: &'a listing::Commands,
    budget: &mut Budget,
) -> Result<BTreeSet<&'a [u8]>> {
    let mut names: BTreeSet<_> = commands.main.iter().chain(&commands.others).map(Vec::as_slice).collect();
    for (_, key, _) in config.entries() {
        if let Some(name) = key.strip_prefix(b"alias.") {
            budget.charge(name.len() + size_of::<&[u8]>())?;
            names.insert(name.strip_suffix(b".command").unwrap_or(name));
        }
    }
    Ok(names)
}

enum Action {
    Never,
    Show,
    Prompt,
    Run(u32),
}

fn action(config: &Config, cwd: &Path) -> Result<Action> {
    let mut action = Action::Show;
    for (source, key, value) in config.entries() {
        if key != b"help.autocorrect" {
            continue;
        }
        // Only boolean text is case-insensitive. Validate earlier assignments before overrides.
        action = match value.unwrap_or(b"true") {
            b"never" => Action::Never,
            b"show" => Action::Show,
            b"immediate" => Action::Run(0),
            b"prompt" if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() => Action::Never,
            b"prompt" => Action::Prompt,
            word if crate::config::boolean_word(word) => {
                if fori_repo::config_boolean(value)? {
                    Action::Run(0)
                } else {
                    Action::Show
                }
            }
            raw => {
                let n = crate::config::number::<i32>(key, raw, || {
                    source
                        .file
                        .as_ref()
                        .map(|file| format!(" in file {}", file.strip_prefix(cwd).unwrap_or(file).display()))
                        .unwrap_or_default()
                })?;
                match n {
                    0 => Action::Show,
                    ..=1 => Action::Run(0),
                    _ => Action::Run(n.unsigned_abs()),
                }
            }
        };
    }
    Ok(action)
}

fn diagnostic(parts: &[&[u8]]) -> Result<()> {
    let mut err = std::io::stderr().lock();
    for part in parts {
        err.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

pub(super) fn suggest(
    name: &OsStr,
    args: &[OsString],
    config: &Config,
    cwd: &Path,
    exec: Option<&OsStr>,
    inventory: Option<&listing::Commands>,
) -> Result<Resolution> {
    let action = action(config, cwd)?;
    let name = name.as_bytes();
    let scanned;
    let mut best = 6;
    let mut matches = Vec::new();
    let mut prefixes = Vec::new();
    if !matches!(action, Action::Never) && !name.is_empty() && !name.contains(&b'/') {
        let mut budget = Budget::new(64 << 20);
        let commands = if let Some(commands) = inventory {
            commands
        } else {
            let dir = crate::options::executable_dir(exec.map(OsStr::to_owned))?;
            scanned = listing::commands(cwd, Path::new(&dir), true, &mut budget)?;
            &scanned
        };
        for word in candidates(config, commands, &mut budget)? {
            if word == name {
                let cmd = String::from_utf8_lossy(name);
                return Err(Error::invalid(format!(
                    "'{cmd}' appears to be a git command, but we were not\nable to execute it. Maybe git-{cmd} is broken?"
                )));
            }
            if word.starts_with(name) && COMMON.split_ascii_whitespace().any(|w| w.as_bytes() == word) {
                prefixes.push(word);
                continue;
            }
            let score = distance(name, word);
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
    if let [word] = matches.as_slice() {
        match action {
            Action::Run(delay) => {
                // Count every name in ties, but never turn one into an option or a path.
                if word.is_empty() || word.starts_with(b"-") || word.contains(&b'/') {
                    return Err(Error::refused("unsafe corrected command"));
                }
                if delay > 600 {
                    return Err(Error::refused("help.autoCorrect wait over one minute"));
                }
                diagnostic(&[b"WARNING: You called a Git command named '", name, b"', which does not exist.\n"])?;
                if delay == 0 {
                    diagnostic(&[b"Continuing under the assumption that you meant '", word, b"'.\n"])?;
                } else {
                    let wait =
                        format!("Continuing in {}.{} seconds, assuming that you meant '", delay / 10, delay % 10);
                    diagnostic(&[wait.as_bytes(), word, b"'.\n"])?;
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(delay) * 100));
                }
                let mut expanded = vec![OsStr::from_bytes(word).to_owned()];
                expanded.extend_from_slice(args);
                return Ok(Resolution::Expand(expanded));
            }
            Action::Prompt => return Err(Error::refused("interactive help.autoCorrect")),
            _ => (),
        }
    }
    diagnostic(&[b"git: '", name, b"' is not a git command. See 'git --help'.\n"])?;
    if !matches.is_empty() {
        diagnostic(&[if matches.len() == 1 {
            b"\nThe most similar command is\n"
        } else {
            b"\nThe most similar commands are\n"
        }])?;
        for word in matches {
            diagnostic(&[b"\t", word, b"\n"])?;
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
