use super::{Config, Error, ExitStatus, Output, Result, Row, Source};
use std::collections::BTreeMap;

#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    host: usize,
    path: usize,
    user: bool,
}

struct Url<'a> {
    scheme: &'a str,
    user: Option<&'a str>,
    host: &'a str,
    port: Option<u16>,
    path: &'a str,
}

impl<'a> Url<'a> {
    fn parse(raw: &'a [u8]) -> Result<Self> {
        let invalid = || Error::invalid("invalid URL");
        let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
        let (scheme, rest) = text.split_once("://").ok_or_else(invalid)?;
        if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            return Err(invalid());
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if text.contains(['%', '?', '#', '[', ']']) || path.split('/').any(|p| matches!(p, "." | "..")) {
            return Err(Error::unsupported("config URL normalization"));
        }
        let (user, address) = match authority.split_once('@') {
            Some((auth, host)) => (Some(auth.split_once(':').map_or(auth, |(u, _)| u)), host),
            None => (None, authority),
        };
        let (host, port) = match address.split_once(':') {
            Some((host, value)) if !value.is_empty() => (host, Some(value.parse::<u16>().map_err(|_| invalid())?)),
            Some((host, _)) => (host, None),
            None => (address, None),
        };
        if host.is_empty() && !scheme.eq_ignore_ascii_case("file") || port == Some(0) {
            return Err(invalid());
        }
        let port = port.filter(|&p| {
            !(p == 80 && scheme.eq_ignore_ascii_case("http") || p == 443 && scheme.eq_ignore_ascii_case("https"))
        });
        Ok(Self { scheme, user, host, port, path })
    }

    fn rank(&self, pattern: &Self) -> Option<Rank> {
        if !self.scheme.eq_ignore_ascii_case(pattern.scheme)
            || self.port != pattern.port
            || pattern.user.is_some() && self.user != pattern.user
        {
            return None;
        }
        let mut labels = self.host.split('.');
        for part in pattern.host.split('.') {
            let label = labels.next()?;
            if part != "*" && !part.eq_ignore_ascii_case(label) {
                return None;
            }
        }
        if labels.next().is_some() {
            return None;
        }
        let path = pattern.path.strip_suffix('/').unwrap_or(pattern.path);
        let rest = self.path.strip_prefix(path)?;
        if !path.is_empty() && !rest.is_empty() && !rest.starts_with('/') {
            return None;
        }
        Some(Rank { host: pattern.host.len(), path: path.len() + 1, user: pattern.user.is_some() })
    }
}

struct Choice<'a> {
    rank: Rank,
    source: &'a Source,
    value: Option<&'a [u8]>,
}

pub(super) fn get(output: &mut Output<'_, '_>, config: &Config, key: &[u8], url: &[u8]) -> Result<ExitStatus> {
    let target = Url::parse(url)?;
    let mut parts = key.splitn(2, |&b| b == b'.');
    let section = parts.next().unwrap_or_default().to_ascii_lowercase();
    let wanted = parts.next();
    let mut selected = BTreeMap::<&[u8], Choice<'_>>::new();
    for (source, name, value) in config.entries() {
        let Some(tail) = name.strip_prefix(section.as_slice()).and_then(|k| k.strip_prefix(b".")) else { continue };
        let mut parts = tail.rsplitn(2, |&b| b == b'.');
        let field = parts.next().unwrap_or_default();
        if wanted.is_some_and(|key| !field.eq_ignore_ascii_case(key)) {
            continue;
        }
        let rank = if let Some(pattern) = parts.next() {
            let prefix = match Url::parse(pattern) {
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => continue,
                other => other?,
            };
            let Some(rank) = target.rank(&prefix) else { continue };
            rank
        } else {
            Rank::default()
        };
        if selected.get(field).is_none_or(|old| old.rank <= rank) {
            selected.insert(field, Choice { rank, source, value });
        }
    }
    if selected.is_empty() {
        return Ok(ExitStatus::Failure);
    }
    let mut name = section;
    name.push(b'.');
    let start = name.len();
    for (field, choice) in selected {
        name.truncate(start);
        name.extend_from_slice(field);
        if let Row::Value(value) = output.render(Some(choice.source), &name, choice.value)? {
            output.write(choice.source, &name, value.as_deref())?;
        }
    }
    Ok(ExitStatus::Success)
}
