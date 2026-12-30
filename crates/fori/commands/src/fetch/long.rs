//! Keep builtin/fetch.c option order: both completion and ambiguity use it.
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

// Include hidden aliases and unsupported address families in prefix matching.
const OPTIONS: &str = "--verbose --quiet --all --set-upstream --append --atomic --upload-pack= --force
    --multiple --tags --jobs= --prefetch --prune --prune-tags --recurse-submodules --dry-run --porcelain
    --write-fetch-head --keep --update-head-ok --progress --depth= --shallow-since= --shallow-exclude=
    --deepen= --unshallow --refetch --submodule-prefix= --recurse-submodules-default= --update-shallow
    --refmap= --server-option= --ipv4 --ipv6 --negotiation-restrict= --negotiation-tip= --negotiation-include=
    --negotiate-only --filter= --auto-maintenance --auto-gc --show-forced-updates --write-commit-graph --stdin";

fn negatable(name: &str) -> bool {
    !matches!(name, "--unshallow" | "--refetch" | "--refmap" | "--ipv4" | "--ipv6")
}

// Completion is a standalone protocol request, not a flag inherited by pull.
pub(super) fn completion(out: &mut dyn Write, args: &[OsString]) -> Result<Option<ExitStatus>> {
    let [arg] = args else { return Ok(None) };
    let all = match arg.as_bytes() {
        b"--git-completion-helper" => false,
        b"--git-completion-helper-all" => true,
        _ => return Ok(None),
    };
    let mut words = Vec::new();
    let mut negative = Vec::new();
    for option in OPTIONS.split_ascii_whitespace() {
        let name = option.trim_end_matches('=');
        if !all && matches!(name, "--submodule-prefix" | "--recurse-submodules-default") {
            continue;
        }
        if all || name != "--negotiation-tip" {
            words.push(option);
        }
        if negatable(name) {
            negative.push(format!("--no-{}", &name[2..]));
            if negative.len() == 1 {
                negative.push("--".into());
            }
        }
    }
    writeln!(out, "{} {}", words.join(" "), negative.join(" ")).map_err(output_error)?;
    Ok(Some(ExitStatus::Success))
}

pub(super) fn short_typo(arg: &[u8]) -> bool {
    arg.len() >= 3
        && !matches!(arg[0], b'j' | b'o')
        && (arg.starts_with(b"no-")
            || OPTIONS.split_ascii_whitespace().any(|flag| flag.trim_end_matches('=').as_bytes()[2..].starts_with(arg)))
}

pub(super) struct Flag<'a> {
    pub name: &'static [u8],
    pub enabled: bool,
    pub value: &'a [u8],
}

pub(super) fn parse<'a>(
    arg: &'a [u8],
    argv: &mut impl Iterator<Item = &'a [u8]>,
    allow_prefix: bool,
) -> Result<Option<Flag<'a>>> {
    let mut fields = arg.splitn(2, |&b| b == b'=');
    let key = fields.next().unwrap_or_default();
    let attached = fields.next();
    let negative = key.starts_with(b"no-") || matches!(arg, b"n" | b"no");
    let prefix = if negative { key.strip_prefix(b"no-").unwrap_or_default() } else { key };
    let mut found = None;
    let mut other = None;
    for option in OPTIONS.split_ascii_whitespace() {
        let name = option.trim_end_matches('=');
        let bare = &name.as_bytes()[2..];
        if !bare.starts_with(prefix) || negative && !negatable(name) {
            continue;
        }
        other = found.replace((name, option.ends_with('=')));
        if bare == prefix {
            break;
        }
    }
    // Never include an attached value in diagnostics.
    let label = String::from_utf8_lossy(key);
    let Some((name, required)) = found else {
        eprintln!("error: unknown option `{label}'");
        return Ok(None);
    };
    let neg = if negative { "no-" } else { "" };
    let bare = &name[2..];
    if bare.as_bytes() != prefix {
        if !allow_prefix {
            return Err(Error::unsupported("abbreviated pull option"));
        }
        if let Some(flag) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
            && fori_repo::config_boolean(Some(flag.as_bytes()))?
        {
            return Err(Error::invalid(format!("disallowed abbreviated or ambiguous option '{label}'")));
        }
        if let Some((previous, _)) = other {
            let previous = if arg == b"no-" { bare } else { &previous[2..] };
            eprintln!("error: ambiguous option: {label} (could be --{neg}{previous} or --{neg}{bare})");
            return Ok(None);
        }
    }
    let value = if !negative && required {
        let Some(value) = attached.or_else(|| argv.next()) else {
            eprintln!("error: option `{bare}' requires a value");
            return Ok(None);
        };
        value
    } else if !negative && name == "--recurse-submodules" {
        attached.unwrap_or(b"yes")
    } else if attached.is_some() {
        eprintln!("error: option `{neg}{bare}' takes no value");
        return Ok(None);
    } else {
        b"".as_slice()
    };
    Ok(Some(Flag { name: name.as_bytes(), enabled: !negative, value }))
}

#[test]
fn pull_cannot_skip_its_receipt_by_abbreviation() {
    assert!(parse(b"no-write-f", &mut std::iter::empty(), false).is_err());
}
