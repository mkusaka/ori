//! Mail options only: revision and diff switches belong to the second pass.
use super::{ExitStatus, Result, Write, output_error};

enum Value {
    Flag,
    Required,
    Optional,
}
use Value::{Flag, Optional, Required};

// Declaration order is visible in completion. The last column allows negation.
const OPTIONS: &[(&str, Value, bool)] = &[
    ("numbered", Flag, true),
    ("no-numbered", Flag, false),
    ("signoff", Flag, true),
    ("stdout", Flag, true),
    ("cover-letter", Flag, true),
    ("commit-list-format", Required, true),
    ("numbered-files", Flag, true),
    ("suffix", Required, true),
    ("start-number", Required, true),
    ("reroll-count", Required, true),
    ("filename-max-length", Required, true),
    ("rfc", Optional, true),
    ("cover-from-description", Required, true),
    ("description-file", Required, true),
    ("subject-prefix", Required, false),
    ("output-directory", Required, false),
    ("keep-subject", Flag, false),
    ("no-binary", Flag, true),
    ("zero-commit", Flag, true),
    ("ignore-if-in-upstream", Flag, true),
    ("no-stat", Flag, false),
    ("add-header", Required, true),
    ("to", Required, true),
    ("cc", Required, true),
    ("from", Optional, true),
    ("in-reply-to", Required, true),
    ("attach", Optional, true),
    ("inline", Optional, false),
    ("thread", Optional, true),
    ("signature", Required, true),
    ("base", Required, true),
    ("signature-file", Required, true),
    ("quiet", Flag, true),
    ("progress", Flag, true),
    ("interdiff", Required, true),
    ("range-diff", Required, true),
    ("range-diff-notes", Required, true),
    ("creation-factor", Required, true),
    ("force-in-body-from", Flag, true),
];

pub(super) fn complete(out: &mut dyn Write) -> Result<ExitStatus> {
    let mut words = Vec::new();
    let mut inverse = Vec::new();
    for (name, value, negate) in OPTIONS {
        let suffix = if matches!(value, Required) { "=" } else { "" };
        words.push(format!("--{name}{suffix}"));
        if *negate && let Some(positive) = name.strip_prefix("no-") {
            inverse.push(format!("--{positive}"));
        }
    }
    words.extend(inverse);
    words.push("--".into());
    for (name, _, negate) in OPTIONS {
        if *negate && !name.starts_with("no-") {
            words.push(format!("--no-{name}"));
        }
    }
    writeln!(out, "{}", words.join(" ")).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

pub(super) fn walk_limit<'a>(
    mail: &mut super::Mail<'_>,
    word: &'a [u8],
    args: &mut impl Iterator<Item = &'a std::ffi::OsString>,
) -> Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let incompatible = |name: &str| {
        super::Error::invalid(format!("options '{name}' and '--max-count-oldest' cannot be used together"))
    };
    let walk = &mut mail.walk;
    if word == b"--max-count-oldest" || word.starts_with(b"--max-count-oldest=") {
        if !mail.oldest && walk.max_count.is_some() {
            return Err(incompatible("--max-count"));
        }
        if walk.skip != 0 {
            return Err(incompatible("--skip"));
        }
        let Some(count) = word.strip_prefix(b"--max-count-oldest=") else {
            if args.next().is_none() {
                return Err(super::Error::invalid("Option '--max-count-oldest' requires a value"));
            }
            return Err(super::Error::unsupported("detached --max-count-oldest value"));
        };
        crate::rev_list::walk_limit(walk, b"--max-count", &mut std::iter::once(count))?;
        if walk.max_count.is_none() {
            return Err(super::Error::unsupported("negative --max-count-oldest"));
        }
        mail.oldest = true;
        mail.no_walk = None;
        return Ok(true);
    }
    if word == b"--max-count" || word.starts_with(b"--max-count=") {
        if mail.oldest {
            return Err(incompatible("--max-count"));
        }
        mail.no_walk = None;
    } else if matches!(word, [b'-', b'0'..=b'9', ..]) {
        mail.no_walk = None;
    } else if mail.oldest && (word == b"--skip" || word.starts_with(b"--skip=")) {
        return Err(incompatible("--skip"));
    }
    let value = match word {
        b"--max-count" | b"--skip" | b"--since" | b"--after" | b"--since-as-filter" | b"--until" | b"--before"
        | b"--max-age" | b"--min-age" => Some(
            args.next()
                .ok_or_else(|| super::Error::invalid(format!("Option '{}' requires a value", word.escape_ascii())))?
                .as_bytes(),
        ),
        _ => None,
    };
    crate::rev_list::walk_limit(walk, word, &mut value.into_iter())
}

pub(super) fn diff_value(word: &[u8]) -> bool {
    matches!(word, b"-I" | b"-O" | b"-l" | b"-S" | b"-G")
        || matches!(
            word.split(|&b| b == b'=').next(),
            Some(
                b"--inter-hunk-context"
                    | b"--diff-algorithm"
                    | b"--anchored"
                    | b"--ignore-matching-lines"
                    | b"--src-prefix"
                    | b"--dst-prefix"
                    | b"--ws-error-highlight"
                    | b"--word-diff-regex"
                    | b"--output-indicator-new"
                    | b"--output-indicator-old"
                    | b"--output-indicator-context"
                    | b"--rotate-to"
                    | b"--skip-to"
                    | b"--diff-filter"
                    | b"--find-object"
                    | b"--stat-width"
                    | b"--stat-count"
                    | b"--stat-name-width"
                    | b"--stat-graph-width"
            )
        )
}

pub(super) fn typo(word: &[u8]) -> bool {
    word.len() >= 3
        && !matches!(word.first(), Some(b'o' | b'v'))
        && (word.starts_with(b"no-") || OPTIONS.iter().any(|(name, ..)| name.as_bytes().starts_with(word)))
}

pub(super) fn invalid_negation(word: &[u8]) -> bool {
    let Some(rest) = word.strip_prefix(b"--no-") else { return false };
    let name = rest.split(|&b| b == b'=').next().unwrap_or_default();
    OPTIONS.iter().any(|(option, _, negate)| !negate && name == option.as_bytes())
}

pub(super) fn flag_with_value(key: &[u8]) -> Option<&[u8]> {
    let name = key.strip_prefix(b"--")?;
    if matches!(name, b"binary" | b"no-no-binary") {
        return Some(b"no-no-binary");
    }
    OPTIONS
        .iter()
        .any(|(option, value, negate)| {
            matches!(value, Flag) && name == option.as_bytes()
                || *negate && name.strip_prefix(b"no-") == Some(option.as_bytes())
        })
        .then_some(name)
}
