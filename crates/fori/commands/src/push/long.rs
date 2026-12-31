//! Resolve long names only after Flags has separated options from operands.
use fori_core::{Error, Result};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

fn rows(plumbing: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    let table = if plumbing { include_str!("plumbing.options") } else { include_str!("../push.options") };
    table.lines().filter_map(|line| line.split_once('|'))
}

fn flags(plumbing: bool) -> impl Iterator<Item = &'static str> {
    rows(plumbing).flat_map(|(names, _)| names.split_ascii_whitespace())
}

// Only a whole single-dash word can be a typo. In particular, -force is
// not permission to force an update and transmit "rce" as a push option.
pub(super) fn typo_names(args: &[OsString], plumbing: bool) -> Vec<&'static [u8]> {
    if !args.iter().any(|arg| matches!(arg.as_bytes(), [b'-', second, _, _, ..] if *second != b'-')) {
        return Vec::new();
    }
    flags(plumbing)
        .filter_map(|flag| flag.strip_prefix("--"))
        .filter_map(|flag| match flag.split(['[', '=']).next()? {
            "no-stateless-rpc" => Some(b"stateless-rpc".as_slice()),
            "verify" => None,
            name if name.starts_with("no-") => None,
            name => Some(name.as_bytes()),
        })
        .collect()
}

pub(super) fn help(arg: &[u8]) -> bool {
    matches!(arg, b"h" | b"--help" | b"--help-all")
}

pub(super) fn completion(out: &mut dyn Write, args: &[OsString], plumbing: bool) -> Result<bool> {
    let [arg] = args else { return Ok(false) };
    let all = match arg.as_bytes() {
        b"--git-completion-helper" => false,
        b"--git-completion-helper-all" => true,
        _ => return Ok(false),
    };
    let mut positive = Vec::new();
    let mut negative = Vec::new();
    for flag in flags(plumbing).filter(|flag| flag.starts_with("--")) {
        let name = flag.split(['[', '=']).next().unwrap_or_default();
        if name == "--verify" || !plumbing && !all && matches!(name, "--branches" | "--thin" | "--no-thin") {
            continue;
        }
        if name.starts_with("--no-") && name != "--no-verify" {
            negative.push(name);
        } else {
            // Only required arguments get a trailing '='.
            positive.push(if flag[name.len()..].starts_with('=') { &flag[..=name.len()] } else { name });
        }
    }
    // Git puts the first negation before the separator. For push this is
    // the inverse of the declared --no-verify, not --no-verbose.
    let mut negative = negative.into_iter();
    if plumbing {
        positive.extend(negative.next());
    } else {
        positive.push("--verify");
    }
    positive.push("--");
    positive.extend(negative);
    writeln!(out, "{}", positive.join(" ")).map_err(crate::output_error)?;
    Ok(true)
}

pub(crate) fn write_options(out: &mut dyn Write, plumbing: bool) -> std::io::Result<()> {
    writeln!(out)?;
    for (names, description) in rows(plumbing) {
        let mut label = String::new();
        for flag in names.split_ascii_whitespace() {
            let Some(long) = flag.strip_prefix("--") else {
                label.push_str(flag);
                label.push_str(", ");
                continue;
            };
            let name = long.split(['[', '=']).next().unwrap_or_default();
            label.push_str(if names.contains(" --no-") && !name.starts_with("no-") { "--[no-]" } else { "--" });
            label.push_str(name);
            label.push_str(match name {
                "repo" => " <repository>",
                "remote" => " <remote>",
                "force-with-lease" => "[=<refname>:<expect>]",
                "recurse-submodules" => " (check|on-demand|no)",
                "receive-pack" | "exec" => " <receive-pack>",
                "signed" => "[=(yes|no|if-asked)]",
                "push-option" => " <server-specific>",
                _ => "",
            });
            break;
        }
        if label.len() > 20 {
            writeln!(out, "    {label}")?;
            label.clear();
        }
        writeln!(out, "    {label:22}{description}")?;
    }
    writeln!(out)
}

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
    let negative = key.starts_with(b"--no-") || matches!(arg, b"--n" | b"--no");
    let mut found = None;
    let mut previous = None;
    for flag in flags(plumbing) {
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
