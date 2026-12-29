//! Parse as data, never as repository configuration (no includes).
use super::{Config, Error, Result};
use fori_net::endpoint::Endpoint;

pub(super) struct List {
    pub any: bool,
    pub tokens: bool,
    pub entries: Vec<(u64, Vec<u8>)>,
}

fn origin(url: &[u8]) -> Option<&[u8]> {
    let rest = url.strip_prefix(b"http://")?;
    let host = rest.split(|c| matches!(c, b'/' | b'?' | b'#')).next()?;
    (!host.is_empty() && !host.contains(&b'@')).then_some(host)
}

fn resolve(base: &[u8], uri: &[u8]) -> Result<Vec<u8>> {
    let fail = || Error::invalid("bundle list entry outside source origin");
    if base.starts_with(b"http://") {
        let host = origin(base).ok_or_else(fail)?;
        if uri.starts_with(b"http://") && origin(uri) == Some(host) {
            return Ok(uri.to_vec());
        }
        if uri.starts_with(b"/") && !uri.starts_with(b"//") {
            return Ok([b"http://".as_slice(), host, uri].concat());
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
    if cfg.get("bundle.version") != Some(b"1") {
        return Err(Error::invalid("invalid bundle list version"));
    }
    let any = match cfg.get("bundle.mode") {
        Some(b"all") => false,
        Some(b"any") => true,
        _ => return Err(Error::invalid("invalid bundle list mode")),
    };
    let tokens = match cfg.get("bundle.heuristic") {
        Some(h) if h.eq_ignore_ascii_case(b"creationToken") => true,
        None => false,
        _ => return Err(Error::invalid("unknown bundle list heuristic")),
    };
    let mut entries = Vec::new();
    for (_, key, value) in cfg.entries() {
        let Some(id) = key.strip_prefix(b"bundle.").and_then(|k| k.strip_suffix(b".uri")) else { continue };
        if entries.len() >= 64 || id.len() > 256 {
            return Err(Error::invalid("bundle list exceeds limit"));
        }
        let token = if tokens {
            let id = std::str::from_utf8(id).map_err(|_| Error::invalid("invalid bundle ID"))?;
            cfg.get(&format!("bundle.{id}.creationtoken"))
                .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u64>().ok())
                .ok_or_else(|| Error::invalid("invalid bundle creation token"))?
        } else {
            0
        };
        let uri = resolve(base, value.unwrap_or_default())?;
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
