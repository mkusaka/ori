use super::{Config, Error, ExitStatus, Output, Result, Row, Source};
use std::{borrow::Cow, collections::BTreeMap};

#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    host: usize,
    path: usize,
    user: bool,
}

struct Url<'a> {
    scheme: &'a [u8],
    user: Option<Vec<u8>>,
    host: &'a [u8],
    port: Option<u16>,
    path: Cow<'a, [u8]>,
}

fn before<'a>(input: &'a [u8], delimiters: &[u8]) -> (&'a [u8], &'a [u8]) {
    input.split_at(input.iter().position(|b| delimiters.contains(b)).unwrap_or(input.len()))
}

// An escaped delimiter stays data, even when its literal form would separate components.
fn append(out: &mut Vec<u8>, input: &[u8]) -> Result<()> {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut bytes = input.iter().copied();
    while let Some(mut b) = bytes.next() {
        let escaped = b == b'%';
        if escaped {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|d| char::from(d).to_digit(16))
                    .ok_or_else(|| Error::invalid("invalid %XX escape sequence"))
            };
            b = (digit()? * 16 + digit()?) as u8;
        }
        if !b.is_ascii_graphic() || b"<>\"%{}|\\^`".contains(&b) || escaped && b":/?#[]@!$&'()*+,;=".contains(&b) {
            out.extend_from_slice(&[b'%', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]]);
        } else {
            out.push(b);
        }
    }
    Ok(())
}

fn normalize_path(raw: &[u8]) -> Result<Cow<'_, [u8]>> {
    if raw.is_empty() {
        return Ok(Cow::Borrowed(b"/"));
    }
    if raw.starts_with(b"/") && raw.iter().all(|b| b.is_ascii_alphanumeric() || b"/-_~".contains(b)) {
        return Ok(Cow::Borrowed(raw));
    }
    let (path, suffix) = before(raw, b"?#");
    let mut out = vec![b'/'];
    let mut segments = path.strip_prefix(b"/").unwrap_or(path).split(|&b| b == b'/').peekable();
    while let Some(segment) = segments.next() {
        let start = out.len();
        append(&mut out, segment)?;
        match &out[start..] {
            dot @ (b"." | b"..") => {
                if dot == b".." {
                    let Some(slash) = out[..start - 1].iter().rposition(|&b| b == b'/') else {
                        return Err(Error::invalid("invalid '..' path segment"));
                    };
                    out.truncate(slash + 1);
                } else {
                    out.truncate(start);
                }
                if segments.peek().is_none() && out.len() > 1 {
                    out.pop();
                }
            }
            _ if segments.peek().is_some() => out.push(b'/'),
            _ => {}
        }
    }
    append(&mut out, suffix)?;
    Ok(Cow::Owned(out))
}

impl<'a> Url<'a> {
    fn parse(raw: &'a [u8], pattern: bool) -> Result<Self> {
        let (scheme, rest) = before(raw, b":");
        let Some(rest) = rest.strip_prefix(b"://").filter(|_| {
            scheme.first().is_some_and(u8::is_ascii_alphabetic)
                && scheme.iter().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(b))
        }) else {
            return Err(Error::invalid("invalid URL scheme name or missing '://' suffix"));
        };
        let (authority, path) = before(rest, b"/?#");
        let (auth, tail) = before(authority, b"@");
        let (user, address) = if let Some(host) = tail.strip_prefix(b"@") {
            let mut user = Vec::new();
            append(&mut user, auth)?;
            if let Some(pos) = user.iter().position(|&b| b == b':') {
                user.truncate(pos);
            }
            (Some(user), host)
        } else {
            (None, authority)
        };
        let missing = address.is_empty() || address.starts_with(b":");
        if missing && !scheme.eq_ignore_ascii_case(b"file") {
            return Err(Error::invalid("missing host and scheme is not 'file:'"));
        }
        let (host, port) = match address.iter().rposition(|&b| b == b':' || b == b']') {
            Some(i) if address[i] == b':' => (&address[..i], &address[i + 1..]),
            _ => (address, &[][..]),
        };
        if missing && !port.is_empty() {
            return Err(Error::invalid("a 'file:' URL may not have a port number"));
        }
        if !host.iter().all(|b| b.is_ascii_alphanumeric() || b".-_[:]".contains(b) || pattern && *b == b'*') {
            return Err(Error::invalid("invalid characters in host name"));
        }
        let port = if port.is_empty() {
            None
        } else {
            let number = std::str::from_utf8(port)
                .ok()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|&p| p != 0)
                .ok_or_else(|| Error::invalid("invalid port number"))?;
            Some(number).filter(|&p| {
                !(p == 80 && scheme.eq_ignore_ascii_case(b"http") || p == 443 && scheme.eq_ignore_ascii_case(b"https"))
            })
        };
        Ok(Self { scheme, user, host, port, path: normalize_path(path)? })
    }

    fn rank(&self, pattern: &Self) -> Option<Rank> {
        if !self.scheme.eq_ignore_ascii_case(pattern.scheme)
            || self.port != pattern.port
            || pattern.user.is_some() && self.user != pattern.user
        {
            return None;
        }
        let mut host = self.host;
        let mut prefix = pattern.host;
        while !host.is_empty() && !prefix.is_empty() {
            let (label, next) = before(host, b".");
            let (part, rest) = before(prefix, b".");
            host = next.strip_prefix(b".").unwrap_or(next);
            prefix = rest.strip_prefix(b".").unwrap_or(rest);
            if part != b"*" && !part.eq_ignore_ascii_case(label) {
                return None;
            }
        }
        if !host.is_empty() || !prefix.is_empty() {
            return None;
        }
        let path = pattern.path.strip_suffix(b"/").unwrap_or(&pattern.path);
        let rest = self.path.strip_prefix(path)?;
        if !rest.is_empty() && !rest.starts_with(b"/") {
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
    let target = Url::parse(url, false)?;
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
            let prefix = match Url::parse(pattern, true) {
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
        // URL queries select winners first. A formatting diagnostic skips only that field.
        match output.render(Some(choice.source), &name, choice.value) {
            Ok(Row::Value(value)) => output.write(choice.source, &name, value.as_deref())?,
            Ok(Row::Skip) => {}
            Err(error) if output.args.conversion_diagnostic(choice.value) => eprintln!("error: {error}"),
            Err(error) => return Err(error),
        }
    }
    Ok(ExitStatus::Success)
}
