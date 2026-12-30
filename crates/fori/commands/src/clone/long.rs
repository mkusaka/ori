//! Long clone options in Git's declaration order. Each help row lists the
//! primary spelling first, then its inverse and any double negative.
use super::{Error, ExitStatus, OsStrExt, Result, Write};

fn rows() -> impl Iterator<Item = impl Iterator<Item = &'static str>> {
    include_str!("../clone.options").lines().filter_map(|line| {
        let (flags, _) = line.split_once('|')?;
        (flags != "--end-of-options").then(|| flags.split_ascii_whitespace().filter(|word| word.starts_with("--")))
    })
}

fn name(flag: &str) -> &str {
    flag.split_once('=').map_or(flag, |(key, _)| key)
}

fn canonical(key: &[u8]) -> &[u8] {
    match key {
        b"--recursive" => b"--recurse-submodules",
        b"--no-recursive" => b"--no-recurse-submodules",
        b"--ref-format" => b"--ref-storage-format",
        b"--no-ref-format" => b"--no-ref-storage-format",
        _ => key,
    }
}

pub(super) fn resolve(key: &[u8]) -> Result<Option<&'static [u8]>> {
    let mut found = None;
    let mut ambiguous = false;
    for flag in rows().flatten() {
        let candidate = name(flag).as_bytes();
        if candidate == key {
            return Ok(Some(candidate));
        }
        // Only a complete second no- can invert an originally negative name.
        if !candidate.starts_with(key) || candidate.starts_with(b"--no-no-") && !key.starts_with(b"--no-no-") {
            continue;
        }
        let candidate = canonical(candidate);
        if found.replace(candidate).is_some_and(|prior| prior != candidate) {
            ambiguous = true;
        }
    }
    if found.is_some()
        && let Some(value) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
        && fori_repo::config_boolean(Some(value.as_bytes()))?
    {
        return Err(Error::invalid(format!(
            "disallowed abbreviated or ambiguous option '{}'",
            String::from_utf8_lossy(&key[2..])
        )));
    }
    if ambiguous {
        eprintln!("error: ambiguous clone option");
        return Ok(None);
    }
    if found.is_none() {
        eprintln!("error: unknown clone option");
    }
    Ok(found)
}

// parse-options.c:check_typos runs only if the first switch left a suffix.
// In particular -branch is -b ranch, but -local is not -l -o cal.
pub(super) fn typo(arg: &[u8]) -> bool {
    arg.len() >= 3
        && !matches!(arg.first(), Some(b'b' | b'c' | b'j' | b'o' | b'u'))
        && (arg.starts_with(b"no-")
            || rows().any(|mut row| row.next().is_some_and(|flag| name(flag).as_bytes()[2..].starts_with(arg))))
}

pub(super) fn completion(arg: &[u8]) -> Option<bool> {
    match arg {
        b"--git-completion-helper" => Some(false),
        b"--git-completion-helper-all" => Some(true),
        _ => None,
    }
}

pub(super) fn complete(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    let mut words = Vec::new();
    let mut positive = Vec::new();
    let mut negative = Vec::new();
    for mut row in rows() {
        let Some(flag) = row.next() else { continue };
        let key = name(flag);
        if all || !matches!(key, "--naked" | "--recursive" | "--ref-format") {
            words.push(&flag[..key.len() + usize::from(flag.contains('='))]);
        }
        if let Some(inverse) = row.next() {
            if key.starts_with("--no-") {
                positive.push(inverse);
            } else if all || !matches!(key, "--naked" | "--ref-format") {
                negative.push(inverse);
            }
        }
    }
    // The recursive alias contributes its inverse even in ordinary completion.
    words.extend(positive);
    words.push("--");
    words.extend(negative);
    writeln!(out, "{}", words.join(" ")).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}
