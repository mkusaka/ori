//! Submodule URL components are relative to the superproject's remote,
//! not necessarily a filesystem path (notably ssh's host:path syntax).
use crate::{Context, revision, transfer};
use fori_core::{Error, Format, Result, Sha1, Sha256};
use std::{borrow::Cow, os::unix::ffi::OsStrExt};

pub(super) fn resolve<'a>(ctx: &Context<'_>, value: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    resolve_relative(ctx, value, false, None)
}

pub(super) fn resolve_relative<'a>(
    ctx: &Context<'_>,
    value: &'a [u8],
    warn: bool,
    planned_branch: Option<&[u8]>,
) -> Result<Cow<'a, [u8]>> {
    if !value.starts_with(b"../") && !value.starts_with(b"./") {
        return Ok(Cow::Borrowed(value));
    }
    let remote = match planned_branch {
        Some(name) => remote_for_branch(&ctx.repo, name)?,
        None => default_remote(&ctx.repo)?,
    };
    let key = [b"remote.".as_slice(), remote, b".url"].concat();
    let base = ctx.repo.config.entries().rev().find_map(|(_, k, v)| if k == key { v } else { None });
    if warn && base.is_none() {
        eprintln!(
            "warning: could not look up configuration '{}'. Assuming this repository is its own authoritative upstream.",
            String::from_utf8_lossy(&key)
        );
    }
    relative(base.unwrap_or(ctx.root()?.as_os_str().as_bytes()), value).map(Cow::Owned)
}

pub(super) fn branch(layout: &fori_repo::Layout) -> Result<Vec<u8>> {
    match layout.format {
        Format::Sha1 => Ok(revision::head::<Sha1>(layout)?.name),
        Format::Sha256 => Ok(revision::head::<Sha256>(layout)?.name),
    }
}

pub(super) fn default_remote(repo: &fori_repo::Repository) -> Result<&[u8]> {
    remote_for_branch(repo, &branch(&repo.layout)?)
}

pub(super) fn remote_for_branch<'a>(repo: &'a fori_repo::Repository, branch: &[u8]) -> Result<&'a [u8]> {
    let config = &repo.config;
    let remote = branch
        .strip_prefix(b"refs/heads/")
        .and_then(|name| {
            let key = [b"branch.".as_slice(), name, b".remote"].concat();
            config.entries().rev().find_map(|(_, k, v)| if k == key { v } else { None })
        })
        .unwrap_or_else(|| {
            let names = transfer::config::names(config);
            if names.len() == 1 { names.first().copied().unwrap_or(b"origin") } else { b"origin" }
        });
    Ok(remote)
}

pub(super) fn relative(base: &[u8], mut value: &[u8]) -> Result<Vec<u8>> {
    if base.is_empty() || base.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid superproject URL"));
    }
    let mut base = base.strip_suffix(b"/").unwrap_or(base);
    let mut separator = b'/';
    let mut prefix = b"".as_slice();
    let relative = !base.starts_with(b"/") && !base.split(|&b| b == b'/').next().is_some_and(|s| s.contains(&b':'));
    if relative && !base.starts_with(b"./") && !base.starts_with(b"../") {
        prefix = b"./";
    }
    while let Some(rest) = value.strip_prefix(b"./").or_else(|| value.strip_prefix(b"../")) {
        if value.starts_with(b"../") {
            if let Some(pos) = base.iter().rposition(|&b| b == b'/') {
                base = base.get(..pos).ok_or_else(|| Error::invalid("invalid relative URL"))?;
                if base.ends_with(b":/") {
                    return Err(Error::invalid("relative URL crosses remote authority"));
                }
            } else if let Some(pos) = base.iter().rposition(|&b| b == b':') {
                base = base.get(..pos).ok_or_else(|| Error::invalid("invalid relative URL"))?;
                separator = b':';
            } else if !prefix.is_empty() {
                base = b".";
                prefix = b"";
            } else {
                return Err(Error::invalid("cannot strip a component from remote URL"));
            }
        }
        value = rest;
    }
    let mut out = Vec::new();
    if base != b"." {
        out.extend_from_slice(base.strip_prefix(b"./").unwrap_or(base));
        out.push(separator);
    }
    out.extend_from_slice(value.strip_suffix(b"/").unwrap_or(value));
    if out.is_empty() || out.starts_with(b"-") || out.iter().any(u8::is_ascii_control) {
        return Err(Error::invalid("invalid resolved submodule URL"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolve_relative() {
        for (base, url, want) in [
            ("https://example.org/git/repo/", "../sibling/", "https://example.org/git/sibling"),
            ("host:repo", "../other", "host:other"),
            ("/work/project", "./repo", "/work/project/repo"),
            ("parent", "../other", "other"),
            ("./parent", "../other", "other"),
        ] {
            assert_eq!(super::relative(base.as_bytes(), url.as_bytes()).unwrap(), want.as_bytes());
        }
        assert!(super::relative(b"https://example.org/repo", b"../../outside").is_err());
    }
}
