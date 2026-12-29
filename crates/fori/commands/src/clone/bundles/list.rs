//! Parse as data, never as repository configuration (no includes).
use super::{Config, Error, Result};
use fori_net::endpoint::Endpoint;

pub(super) struct List {
    pub any: bool,
    pub tokens: bool,
    pub entries: Vec<(u64, Vec<u8>)>,
}

pub(crate) fn origin(url: &[u8]) -> Option<&[u8]> {
    let rest = url.strip_prefix(b"https://").or_else(|| url.strip_prefix(b"http://"))?;
    let host = rest.split(|c| matches!(c, b'/' | b'?' | b'#')).next()?;
    if host.is_empty() || host.contains(&b'@') || host.contains(&b'\\') {
        return None;
    }
    url.get(..url.len() - rest.len() + host.len())
}

fn resolve(base: &[u8], uri: &[u8]) -> Result<Vec<u8>> {
    let fail = || Error::invalid("bundle list entry outside source origin");
    if base.starts_with(b"http://") || base.starts_with(b"https://") {
        let root = origin(base).ok_or_else(fail)?;
        if uri.contains(&b'\\') {
            return Err(fail());
        }
        if origin(uri) == Some(root) {
            return Ok(uri.to_vec());
        }
        if uri.starts_with(b"/") && !uri.starts_with(b"//") {
            return Ok([root, uri].concat());
        }
    } else if uri.starts_with(b"file://") || uri.starts_with(b"/") {
        return Ok(uri.to_vec());
    }
    if uri.is_empty() || uri.starts_with(b"/") || uri.contains(&b':') || uri.contains(&b'\\') {
        return Err(fail());
    }
    let path = base.split(|c| matches!(c, b'?' | b'#')).next().ok_or_else(fail)?;
    let dir = path.iter().rposition(|&c| c == b'/').and_then(|n| path.get(..=n)).unwrap_or_default();
    let url = [dir, uri].concat();
    if Endpoint::parse(base)?.protocol() != Endpoint::parse(&url)?.protocol() || origin(base) != origin(&url) {
        return Err(fail());
    }
    Ok(url)
}

pub(super) fn parse(base: &[u8], bytes: &[u8]) -> Result<List> {
    let mut cfg = Config::default();
    cfg.parse(fori_repo::Source { scope: fori_repo::Scope::Command, file: None }, bytes)?;
    decode(base, cfg.entries().map(|(_, k, v)| (k, v.unwrap_or_default())))
}

pub(super) fn advertised(base: &[u8], lines: &[Vec<u8>]) -> Result<List> {
    let mut pairs = Vec::new();
    for line in lines {
        let mut parts = line.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next().ok_or_else(|| Error::invalid("invalid bundle advertisement"))?;
        pairs.push((key, value));
    }
    decode(base, pairs.into_iter())
}

#[derive(Default)]
struct Item<'a> {
    uri: &'a [u8],
    token: &'a [u8],
}

fn decode<'a>(base: &[u8], pairs: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Result<List> {
    let (mut version, mut mode, mut heuristic) = (None, None, None);
    let mut items = std::collections::HashMap::new();
    let mut order = Vec::new();
    for (key, value) in pairs {
        let Some(key) = key.strip_prefix(b"bundle.") else { continue };
        match key {
            b"version" => version = Some(value),
            b"mode" => mode = Some(value),
            b"heuristic" => heuristic = Some(value),
            _ => {
                let mut parts = key.rsplitn(2, |&b| b == b'.');
                let field = parts.next().unwrap_or_default();
                let Some(id) = parts.next() else { continue };
                if id.is_empty() || id.len() > 256 || id.iter().any(u8::is_ascii_control) {
                    return Err(Error::invalid("invalid bundle ID"));
                }
                let item = items.entry(id).or_insert_with(|| {
                    order.push(id);
                    Item::default()
                });
                if order.len() > 64 {
                    return Err(Error::invalid("bundle list exceeds limit"));
                }
                if field.eq_ignore_ascii_case(b"uri") {
                    item.uri = value;
                }
                if field.eq_ignore_ascii_case(b"creationtoken") {
                    item.token = value;
                }
            }
        }
    }
    if version != Some(b"1") {
        return Err(Error::invalid("invalid bundle list version"));
    }
    let any = match mode {
        Some(b"all") => false,
        Some(b"any") => true,
        _ => return Err(Error::invalid("invalid bundle list mode")),
    };
    let tokens = match heuristic {
        Some(h) if h.eq_ignore_ascii_case(b"creationToken") => true,
        None => false,
        _ => return Err(Error::invalid("unknown bundle list heuristic")),
    };
    let mut entries = Vec::new();
    for id in order {
        let Some(item) = items.get(id) else { continue };
        if item.uri.is_empty() {
            // Git bundle-uri.c: missing URI diagnostic.
            eprintln!("warning: bundle '{}' has no uri", String::from_utf8_lossy(id));
            continue;
        }
        let token = if tokens {
            std::str::from_utf8(item.token)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| Error::invalid("invalid bundle creation token"))?
        } else {
            0
        };
        let uri = resolve(base, item.uri)?;
        entries.push((token, uri));
    }
    if tokens {
        entries.sort_by_key(|(token, _)| std::cmp::Reverse(*token));
    }
    Ok(List { any, tokens, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secure_children_keep_scheme_and_authority() -> Result<()> {
        let base = b"https://example/a/list";
        assert_eq!(resolve(base, b"child")?, b"https://example/a/child");
        assert_eq!(resolve(base, b"/child")?, b"https://example/child");
        assert_eq!(resolve(base, b"https://example/x")?, b"https://example/x");
        for bad in [b"http://example/x".as_slice(), b"https://other/x", b"//other/x", b"/\\other/x", b"file:///x"] {
            assert!(resolve(base, bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn remote_list_stays_on_origin() -> Result<()> {
        let base = b"http://example/a/list";
        assert_eq!(resolve(base, b"child")?, b"http://example/a/child");
        for bad in [
            b"file:///tmp/local".as_slice(),
            b"//other/x",
            b"http://example@other/x",
            b"http://example:81/x",
            b"https://example/x",
        ] {
            assert!(resolve(base, bad).is_err());
        }
        Ok(())
    }
}
