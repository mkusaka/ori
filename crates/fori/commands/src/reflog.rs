mod display;
mod expire;
use crate::{Context, ExitStatus, effects::refs, revision};
use display::show;
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{LogCut, RefName, RefStore};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => dispatch::<Sha1>(ctx, args),
        Format::Sha256 => dispatch::<Sha256>(ctx, args),
    }
}

fn dispatch<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    match args {
        [cmd, tail @ ..] if cmd == "list" => {
            if !tail.is_empty() {
                return Ok(ExitStatus::Usage);
            }
            for name in refs.reflog_names()? {
                ctx.line(&name)?;
            }
            Ok(ExitStatus::Success)
        }
        [cmd, tail @ ..] if cmd == "exists" => {
            let [name] = tail else { return Ok(ExitStatus::Usage) };
            let Ok(name) = RefName::new(name.as_bytes()) else { return Ok(ExitStatus::Failure) };
            Ok(if refs.reflog_exists(name)? { ExitStatus::Success } else { ExitStatus::Failure })
        }
        [cmd, tail @ ..] if cmd == "delete" || cmd == "expire" => prune(ctx, &*refs, tail, cmd == "delete"),
        [cmd, ..] if cmd == "drop" => Err(Error::unsupported("reflog drop")),
        [cmd, tail @ ..] if cmd == "show" => show(ctx, &*refs, tail),
        _ => show(ctx, &*refs, args),
    }
}

fn resolve<H: HashKind>(refs: &dyn RefStore<H>, input: &[u8]) -> Result<Vec<u8>> {
    let input = if matches!(input, b"" | b"@") { b"HEAD".as_slice() } else { input };
    for prefix in [b"".as_slice(), b"refs/", b"refs/tags/", b"refs/heads/", b"refs/remotes/"] {
        let full = [prefix, input].concat();
        let Ok(name) = RefName::new(&full) else { continue };
        if !name.is_root() && !full.starts_with(b"refs/") {
            continue;
        }
        if refs.reflog_exists(name)? || refs.read(name)?.is_some() {
            return Ok(full);
        }
    }
    Err(Error::invalid(format!("no reflog for '{}'", String::from_utf8_lossy(input))))
}

fn selector(input: &[u8]) -> Result<(&[u8], Option<usize>)> {
    if let Some(pos) = input.windows(2).position(|part| part == b"@{") {
        let (name, tail) = input.split_at(pos);
        let index = tail
            .strip_prefix(b"@{")
            .and_then(|v| v.strip_suffix(b"}"))
            .ok_or_else(|| Error::invalid("invalid reflog selector"))?;
        return Ok((name, Some(revision::number(index)?)));
    }
    Ok((input, None))
}

fn prune<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
    delete: bool,
) -> Result<ExitStatus> {
    let (mut all, mut rewrite, mut dry_run) = (false, false, false);
    let mut update = false;
    let mut expiry = None;
    let mut unreachable = None;
    let mut verbose = false;
    let mut single = false;
    let mut names = Vec::new();
    for arg in args {
        match arg.as_bytes() {
            b"--all" if !delete => all = true,
            b"--rewrite" => rewrite = true,
            b"--updateref" => update = true,
            b"--dry-run" | b"-n" => dry_run = true,
            b"--verbose" => verbose = true,
            b"--single-worktree" if !delete => single = true,
            value if value.starts_with(b"--expire=") && !delete => expiry = value.strip_prefix(b"--expire="),
            value if value.starts_with(b"--expire-unreachable=") && !delete => {
                unreachable = value.strip_prefix(b"--expire-unreachable=")
            }
            opt if opt.starts_with(b"-") => return Err(Error::unsupported("reflog expiry option")),
            value => names.push(value),
        }
    }
    let policy = (!delete).then(|| expire::Policy::new(ctx, [expiry, unreachable])).transpose()?;
    let mut work = Vec::new();
    if all {
        if !single
            && ctx
                .repo
                .layout
                .common_dir
                .join("worktrees")
                .try_exists()
                .map_err(|e| Error::io("stat", "worktrees", e))?
        {
            return Err(Error::unsupported("expire across linked worktrees"));
        }
        for name in refs.reflog_names()? {
            let cut = policy.as_ref().ok_or_else(|| Error::invalid("missing expiry"))?.cut(
                ctx,
                refs,
                RefName::new(&name)?,
            )?;
            work.push((name, cut));
        }
    }
    for input in names {
        let (name, pos) = selector(input)?;
        let full = resolve(refs, name)?;
        let cut = match (pos, &policy) {
            (Some(index), None) => LogCut::Index(index),
            (None, Some(policy)) => policy.cut(ctx, refs, RefName::new(&full)?)?,
            _ => return Err(Error::invalid("invalid reflog selector")),
        };
        work.push((full, cut));
    }
    if work.is_empty() && !all {
        return Ok(ExitStatus::Usage);
    }
    for (name, cut) in work {
        let name = RefName::new(&name)?;
        if verbose && refs.reflog_exists(name)? {
            let log = refs.reflog(name)?;
            let mut pos = log.entries().count();
            for entry in log.checked_entries() {
                let entry = entry?;
                pos = pos.checked_sub(1).ok_or_else(|| Error::corrupt("bad reflog length"))?;
                let status: &[u8] = if !cut.removes(pos, &entry) {
                    b"keep ".as_slice()
                } else if dry_run {
                    b"would prune "
                } else {
                    b"prune "
                };
                ctx.line(&[status, entry.message].concat())?;
            }
        }
        if !dry_run {
            if update {
                refs.prune_log_update(name, cut, rewrite)?;
            } else {
                refs.prune_log(name, cut, rewrite)?;
            }
        }
    }
    Ok(ExitStatus::Success)
}
