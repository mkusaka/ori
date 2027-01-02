use crate::{Context, ExitStatus, diff_tree, revision};
use fori_core::{Error, HashKind, Result};
use fori_refs::RefStore;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

const USAGE: &str = "usage: git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]

    -u, --[no-]include-untracked
                          include untracked files in the stash
    --only-untracked      only show untracked files in the stash

";

fn unknown(flag: &std::ffi::OsStr) -> bool {
    let Some(name) = flag.to_str().and_then(|f| f.strip_prefix("--")) else { return false };
    let name = name.split('=').next().unwrap_or_default();
    let name = name.strip_prefix("no-").unwrap_or(name);
    // Also keeps abbreviations Git accepts.
    !name.is_empty() && !include_str!("../log.options").contains(&format!("-{name}"))
}

enum Untracked {
    None,
    Include,
    Only,
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut untracked = if ctx.repo.config.boolean("stash.showincludeuntracked", false)? {
        Untracked::Include
    } else {
        Untracked::None
    };
    let mut options = Vec::new();
    let mut selector = None;
    let mut end = false;
    let mut literal = false;
    for arg in args {
        let word = arg.as_bytes();
        if !word.starts_with(b"-") {
            selector = Some(word);
            continue;
        }
        if end || word == b"--" {
            end = true;
            options.push(arg.clone());
            continue;
        }
        if literal {
            return Err(Error::invalid(format!(
                "option '{}' must come before non-option arguments",
                arg.to_string_lossy()
            )));
        }
        match word {
            b"--end-of-options" => {
                literal = true;
                options.push(arg.clone());
            }
            b"--help" | b"--help-all" => {
                ctx.out.write_all(USAGE.as_bytes()).map_err(crate::output_error)?;
                return Ok(ExitStatus::Success);
            }
            b"--include-untracked" => untracked = Untracked::Include,
            b"--no-include-untracked" => untracked = Untracked::None,
            b"--only-untracked" => untracked = Untracked::Only,
            _ if let Some(eq) = word.iter().position(|&c| c == b'=')
                && matches!(&word[..eq], b"--include-untracked" | b"--no-include-untracked" | b"--only-untracked") =>
            {
                eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(&word[2..eq]));
                return Ok(ExitStatus::Usage);
            }
            [b'-', b'u' | b'h', ..] => {
                // The stash parser consumes leading -u switches only. In -pu the
                // entire cluster reaches diff, where -u means unified output.
                let mut tail = &word[1..];
                while let Some(rest) = tail.strip_prefix(b"u") {
                    untracked = Untracked::Include;
                    tail = rest;
                }
                if tail.starts_with(b"h") {
                    ctx.out.write_all(USAGE.as_bytes()).map_err(crate::output_error)?;
                    return Ok(ExitStatus::Success);
                }
                if !tail.is_empty() {
                    options.push(std::ffi::OsStr::from_bytes(&[b"-", tail].concat()).to_owned());
                }
            }
            _ => options.push(arg.clone()),
        }
    }
    if super::too_many_revisions(args) {
        return Ok(ExitStatus::Fatal);
    }
    let Some(selected) = super::select(ctx, store, selector, b"show")? else { return Ok(ExitStatus::Fatal) };
    let objects = ctx.objects::<H>()?;
    let commit = super::validate(&objects, selected.id, Some(selector.unwrap_or(b"0")))?;
    if options.is_empty() {
        if ctx.repo.config.boolean("stash.showstat", true)? {
            options.push("--stat".into());
        }
        if ctx.repo.config.boolean("stash.showpatch", false)? {
            options.push("-p".into());
        }
        if options.is_empty() {
            return Ok(ExitStatus::Success);
        }
    }
    let bound = match diff_tree::options::arguments(&options, false) {
        Ok(args) => args,
        Err(err) => return diff_tree::option_error(err),
    };
    let mut flags = Vec::new();
    let mut prefix = b"".as_slice();
    let mut quiet = false;
    let mut exit = false;
    let mut iter = bound.iter();
    let mut limits = fori_history::Options::default();
    while let Some(arg) = iter.next() {
        let word = arg.as_bytes();
        if let Some(option) = word.strip_prefix(b"--") {
            let mut parts = option.splitn(2, |&b| b == b'=');
            let key = parts.next().unwrap_or_default();
            let output = |name: &[u8]| {
                matches!(
                    name,
                    b"name-only"
                        | b"name-status"
                        | b"raw"
                        | b"numstat"
                        | b"shortstat"
                        | b"summary"
                        | b"check"
                        | b"patch-with-stat"
                        | b"patch-with-raw"
                        | b"binary"
                )
            };
            if let Some(name) = key.strip_prefix(b"no-")
                && (output(name) || matches!(name, b"stat" | b"line-prefix" | b"dirstat"))
            {
                eprint!("{USAGE}");
                return Ok(ExitStatus::Usage);
            }
            if parts.next().is_some()
                && (output(key)
                    || matches!(
                        key,
                        b"patch"
                            | b"no-patch"
                            | b"quiet"
                            | b"no-quiet"
                            | b"exit-code"
                            | b"no-exit-code"
                            | b"compact-summary"
                            | b"full-index"
                    ))
            {
                eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(key));
                return Ok(ExitStatus::Usage);
            }
        }
        match word {
            b"--" => break,
            // setup_revisions validates walk options, but show compares two trees
            // directly. These options still displace the configured stat default.
            b"--first-parent"
            | b"--reverse"
            | b"--oneline"
            | b"--pretty"
            | b"--abbrev-commit"
            | b"--no-abbrev-commit"
            | b"-c"
            | b"--cc"
            | b"--end-of-options"
            | b"--no-walk"
            | b"--no-walk=sorted"
            | b"--no-walk=unsorted" => (),
            word if word.starts_with(b"--no-walk=") => {
                eprint!("error: invalid argument to --no-walk\n{USAGE}");
                return Ok(ExitStatus::Usage);
            }
            word if let Some(value) = word.strip_prefix(b"--format=").or_else(|| word.strip_prefix(b"--pretty=")) => {
                crate::pretty::Format::default().select(&ctx.repo.config, value).map_err(|err| {
                    if matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
                        Error::invalid(format!("invalid --pretty format: {}", String::from_utf8_lossy(value)))
                    } else {
                        err
                    }
                })?;
            }
            b"-n" if iter.as_slice().is_empty() => {
                eprintln!("error: -n requires an argument");
                return Ok(ExitStatus::Fatal);
            }
            b"--max-count" | b"--skip" if iter.as_slice().is_empty() => {
                return Err(Error::invalid(format!("Option '{}' requires a value", arg.to_string_lossy())));
            }
            word if crate::rev_list::walk_limit(&mut limits, word, &mut iter.by_ref().map(|s| s.as_bytes()))? => (),
            b"-" | b"-q" | b"--no-only-untracked" => {
                eprint!("{USAGE}");
                return Ok(ExitStatus::Usage);
            }
            word if let Some(value) = word.strip_prefix(b"--line-prefix=") => prefix = value,
            b"--quiet" | b"--no-quiet" => quiet = arg == "--quiet",
            b"--exit-code" | b"--no-exit-code" => exit = arg == "--exit-code",
            word if let Some(value) = word.strip_prefix(b"--abbrev=") => {
                let n = (revision::abbreviation_value(value) as usize).clamp(4, H::LEN * 2);
                flags.push(format!("--abbrev={n}").into());
            }
            [b'-', letters @ ..] if letters.len() > 1 && letters.iter().all(|c| b"puszR".contains(c)) => {
                flags.extend(letters.iter().map(|&c| std::ffi::OsStr::from_bytes(&[b'-', c]).to_owned()));
            }
            _ => flags.push(arg.clone()),
        }
    }
    if quiet {
        flags.push("--quiet".into());
    } else if exit {
        flags.push("--exit-code".into());
    }
    if end {
        flags.push("--".into());
        flags.extend_from_slice(iter.as_slice());
    }
    let diff = match diff_tree::LogDiff::parse(ctx, &flags) {
        Ok(diff) => diff,
        // A word that is no option of Git's log is a usage error, not a missing feature.
        Err(err) if matches!(err.reason(), fori_core::Reason::Unsupported(_)) && flags.iter().any(|f| unknown(f)) => {
            eprint!("{USAGE}");
            return Ok(ExitStatus::Usage);
        }
        Err(err) => return diff_tree::option_error(err),
    };
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let base = commit.base;
    let trees = match (untracked, commit.extra) {
        (Untracked::Only, None) => return Ok(ExitStatus::Success),
        (Untracked::Only, Some(extra)) => (None, revision::tree(&objects, extra, &mut Vec::new())?, None),
        (Untracked::Include, Some(extra)) => {
            (Some(base), commit.tree, Some(revision::tree(&objects, extra, &mut Vec::new())?))
        }
        _ => (Some(base), commit.tree, None),
    };
    diff.render_stash(&objects, minimum, trees, prefix, ctx.out)
}
