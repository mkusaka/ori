use crate::revision;
use fori_core::{Error, Format, Result, Sha1, Sha256};
use fori_repo::{Config, Layout};
use std::collections::BTreeSet;

pub(crate) fn names(config: &Config) -> BTreeSet<&[u8]> {
    config
        .entries()
        .filter_map(|(_, key, _)| {
            let mut fields = key.strip_prefix(b"remote.")?.rsplitn(2, |&c| c == b'.');
            fields.next()?;
            fields.next().filter(|n| !n.is_empty())
        })
        .collect()
}

fn rewrite(config: &Config, url: &[u8], suffix: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut best = None;
    for (_, key, value) in config.entries() {
        let Some(base) = key.strip_prefix(b"url.").and_then(|k| k.strip_suffix(suffix)) else { continue };
        let from = value.ok_or_else(|| Error::invalid("URL rewrite without a value"))?;
        if let Some(rest) = url.strip_prefix(from)
            && best.is_none_or(|(_, tail): (&[u8], &[u8])| rest.len() < tail.len())
        {
            best = Some((base, rest));
        }
    }
    Ok(best.map(|(base, rest)| [base, rest].concat()))
}

fn values<'a>(config: &'a Config, name: &[u8], field: &[u8]) -> Result<Vec<&'a [u8]>> {
    let key = [b"remote.", name, field].concat();
    let mut urls = Vec::new();
    for (_, k, value) in config.entries() {
        if k == key {
            match value {
                None => return Err(Error::invalid("remote URL without a value")),
                Some(b"") => urls.clear(),
                Some(url) => urls.push(url),
            }
        }
    }
    Ok(urls)
}

pub(crate) fn urls(config: &Config, name: &[u8], push: bool, literal_fallback: bool) -> Result<Vec<Vec<u8>>> {
    let mut raw = if push { values(config, name, b".pushurl")? } else { Vec::new() };
    if raw.is_empty() {
        raw = values(config, name, b".url")?;
        if raw.is_empty() && literal_fallback {
            raw.push(name);
        }
        if push {
            let aliases: Vec<_> = raw
                .iter()
                .filter_map(|url| rewrite(config, url, b".pushinsteadof").transpose())
                .collect::<Result<_>>()?;
            if !aliases.is_empty() {
                return Ok(aliases);
            }
        }
    }
    raw.into_iter().map(|url| Ok(rewrite(config, url, b".insteadof")?.unwrap_or_else(|| url.to_vec()))).collect()
}

pub(crate) fn fetch_url(config: &Config, layout: Option<&Layout>, requested: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut name = requested;
    if name.is_none()
        && let Some(layout) = layout
    {
        let head = match layout.format {
            Format::Sha1 => revision::head::<Sha1>(layout)?.name,
            Format::Sha256 => revision::head::<Sha256>(layout)?.name,
        };
        if let Some(branch) = head.strip_prefix(b"refs/heads/") {
            let key = [b"branch.", branch, b".remote"].concat();
            if let Some((_, _, value)) = config.entries().rev().find(|(_, k, _)| *k == key) {
                name = Some(value.ok_or_else(|| Error::invalid("branch remote without a value"))?);
            }
        }
    }
    let remote = name.unwrap_or_else(|| {
        let remotes = names(config);
        if remotes.len() == 1 { remotes.first().copied().unwrap_or(b"origin") } else { b"origin" }
    });
    urls(config, remote, false, name.is_some())?
        .into_iter()
        .next()
        .ok_or_else(|| Error::invalid("no remote configured"))
}
