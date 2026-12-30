//! Resolve long names only after Flags has separated options from operands.
use fori_core::{Error, Result};
use std::os::unix::ffi::OsStrExt;

type Flag<'a> = (&'a [u8], Option<&'a [u8]>);

pub(super) fn resolve(arg: &[u8], plumbing: bool) -> Result<Option<Flag<'_>>> {
    if !arg.starts_with(b"--") {
        return Ok(Some((arg, None)));
    }
    let usage = || crate::help::usage_error(if plumbing { b"send-pack" } else { b"push" }).map(|_| None);
    // Git handles help before prefix matching; never turn it into helper-status.
    if arg == b"--help" {
        return usage();
    }
    let mut fields = arg.splitn(2, |b| *b == b'=');
    let key = fields.next().unwrap_or_default();
    let value = fields.next();
    // Git reports the last two matches in declaration order. Keep the help
    // tables in that order, including the positions of unsupported spellings.
    let table = if plumbing { include_str!("plumbing.options") } else { include_str!("../push.options") };
    let names = table.lines().filter_map(|line| line.split_once('|').map(|(flags, _)| flags));
    let negative = key.starts_with(b"--no-") || matches!(arg, b"--n" | b"--no");
    let mut found = None;
    let mut previous = None;
    for flag in names.flat_map(str::split_ascii_whitespace) {
        let name = match flag.split(['[', '=']).next().unwrap_or_default() {
            "--no-stateless-rpc" if !negative => "--stateless-rpc",
            "--receive-pack" if plumbing && negative => "--no-receive-pack",
            "--exec" if plumbing && negative => "--no-exec",
            "--verify" if key.starts_with(b"--no-no-") => "--no-no-verify",
            name => name,
        }
        .as_bytes();
        if name.starts_with(b"--no-") != negative || !name.starts_with(key) {
            continue;
        }
        previous = found.replace((name, !negative && flag.contains('=')));
        if key == name {
            previous = None;
            break;
        }
    }
    let Some((name, takes_value)) = found else {
        eprintln!("error: unknown option `{}'", String::from_utf8_lossy(&arg[2..]));
        return usage();
    };
    if key != name
        && let Some(v) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
        && fori_repo::config_boolean(Some(v.as_bytes()))?
    {
        return Err(Error::invalid(format!(
            "disallowed abbreviated or ambiguous option '{}'",
            String::from_utf8_lossy(&key[2..])
        )));
    }
    if let Some((other, _)) = previous {
        // Bare no- matches both an empty negated name and the negation prefix.
        let other = if arg == b"--no-" { name } else { other };
        eprintln!(
            "error: ambiguous option: {} (could be --{} or --{})",
            String::from_utf8_lossy(&arg[2..]),
            diagnostic(other),
            diagnostic(name),
        );
        return usage();
    }
    if value.is_some() && !takes_value {
        eprintln!("error: option `{}' takes no value", diagnostic(name));
        return Ok(None);
    }
    Ok(Some((if name == b"--no-no-verify" { b"--verify" } else { name }, value)))
}

fn diagnostic(name: &[u8]) -> std::borrow::Cow<'_, str> {
    // Git declares no-verify, so its negated form is printed with two prefixes.
    String::from_utf8_lossy(if name == b"--verify" { b"no-no-verify" } else { &name[2..] })
}

#[test]
fn help_cannot_enable_send_pack_helper_status() -> Result<()> {
    assert_eq!(resolve(b"--help", true)?, None);
    assert_eq!(resolve(b"--helper-status", true)?, Some((b"--helper-status".as_slice(), None)));
    Ok(())
}
