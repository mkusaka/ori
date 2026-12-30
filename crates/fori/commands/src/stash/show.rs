use crate::{Context, ExitStatus, diff_tree, revision};
use fori_core::{Error, HashKind, Result};
use fori_refs::RefStore;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

const USAGE: &str = "usage: git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]

    -u, --[no-]include-untracked
                          include untracked files in the stash
    --only-untracked      only show untracked files in the stash

";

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
        match word {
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
    let Some((id, _)) = super::select(ctx, store, selector)? else { return Ok(ExitStatus::Fatal) };
    let objects = ctx.objects::<H>()?;
    let mut buf = Vec::new();
    let commit = super::validate(&objects, id, &mut buf)?;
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
    let bound = diff_tree::options::arguments(&options, false)?;
    let mut flags = Vec::new();
    let mut quiet = false;
    let mut exit = false;
    let mut iter = bound.iter();
    for arg in iter.by_ref() {
        match arg.as_bytes() {
            b"--" => break,
            b"-" | b"-q" | b"--no-only-untracked" => {
                eprint!("{USAGE}");
                return Ok(ExitStatus::Usage);
            }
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
    let diff = diff_tree::LogDiff::parse(ctx, &flags)?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    let mut parents = commit.parents();
    let base = parents.next().ok_or_else(|| Error::invalid("missing stash base"))?;
    let trees = match (untracked, parents.nth(1)) {
        (Untracked::Only, None) => return Ok(ExitStatus::Success),
        (Untracked::Only, Some(extra)) => (None, revision::tree(&objects, extra, &mut Vec::new())?, None),
        (Untracked::Include, Some(extra)) => {
            (Some(base), commit.tree, Some(revision::tree(&objects, extra, &mut Vec::new())?))
        }
        _ => (Some(base), commit.tree, None),
    };
    let mut out = Vec::new();
    let status = diff.render_stash(&objects, minimum, trees, &mut out)?;
    ctx.out.write_all(&out).map_err(crate::output_error)?;
    Ok(status)
}
