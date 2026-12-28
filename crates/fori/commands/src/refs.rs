use crate::{Context, ExitStatus, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::RefName;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match args.split_first() {
        Some((cmd, tail)) if cmd == "list" => crate::for_each_ref::run(ctx, tail),
        Some(_) => Err(Error::unsupported("refs subcommand")),
        None => Ok(ExitStatus::Usage),
    }
}

pub(crate) fn var(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [key] = args else { return Ok(ExitStatus::Usage) };
    let ident = match key.as_bytes() {
        b"GIT_AUTHOR_IDENT" => ctx.repo.config.author()?,
        b"GIT_COMMITTER_IDENT" => ctx.repo.config.committer()?,
        _ => return Err(Error::unsupported("var name")),
    };
    ctx.line(&ident)?;
    Ok(ExitStatus::Success)
}

fn previous<H: HashKind>(ctx: &Context<'_>, count: usize) -> Result<Option<Vec<u8>>> {
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let log = refs.reflog(RefName::new(b"HEAD")?)?;
    let mut moves = log.entries().rev().filter_map(|entry| {
        let tail = entry.message.strip_prefix(b"checkout: moving from ")?;
        let end = tail.windows(4).position(|w| w == b" to ")?;
        tail.get(..end)
    });
    Ok(moves.nth(count).map(<[u8]>::to_vec))
}

pub(crate) fn branch_name(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    let expanded = if let Some(digits) = input.strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}"))
        && let Some(n) = revision::number(digits).ok().and_then(|n| n.checked_sub(1))
    {
        match ctx.repo.layout.format {
            Format::Sha1 => previous::<Sha1>(ctx, n)?,
            Format::Sha256 => previous::<Sha256>(ctx, n)?,
        }
    } else {
        None
    };
    let name = expanded.as_deref().unwrap_or(input);
    let full = [b"refs/heads/".as_slice(), name].concat();
    if input.starts_with(b"-") || name == b"HEAD" || RefName::new(&full).is_err() {
        return Err(Error::invalid(format!("'{}' is not a valid branch name", String::from_utf8_lossy(input))));
    }
    Ok(full)
}

pub(crate) fn check(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [flag, value] = args
        && flag == "--branch"
    {
        let full = branch_name(ctx, value.as_bytes())?;
        ctx.line(full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch"))?)?;
        return Ok(ExitStatus::Success);
    }
    let Some((value, options)) = args.split_last() else { return Ok(ExitStatus::Usage) };
    if value.as_bytes().starts_with(b"-") {
        return Ok(ExitStatus::Usage);
    }
    let (mut normalize, mut single, mut pattern) = (false, false, false);
    for option in options {
        match option.as_bytes() {
            b"--normalize" | b"--print" => normalize = true,
            b"--allow-onelevel" => single = true,
            b"--no-allow-onelevel" => single = false,
            b"--refspec-pattern" => pattern = true,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let mut collapsed = Vec::new();
    let mut name = value.as_bytes();
    if normalize {
        for &byte in name {
            if byte != b'/' || (!collapsed.is_empty() && collapsed.last() != Some(&b'/')) {
                collapsed.push(byte);
            }
        }
        name = &collapsed;
    }
    let valid = match (pattern, single) {
        (true, true) => RefName::check_onelevel_pattern(name),
        (true, false) => RefName::check_pattern(name),
        (false, true) => RefName::new(name).map(drop),
        (false, false) => RefName::qualified(name).map(drop),
    };
    if valid.is_err() {
        return Ok(ExitStatus::Failure);
    }
    if normalize {
        ctx.line(name)?;
    }
    Ok(ExitStatus::Success)
}
