//! Select settings for the original repository URL before opening a connection.
use fori_core::{Error, Result};
use fori_net::http_settings::Settings;
use fori_repo::{Config, config_boolean, config_integer};
use std::{collections::HashMap, env, os::unix::ffi::OsStrExt};

struct Target<'a> {
    user: Option<&'a str>,
    host: &'a str,
    port: u16,
    path: &'a str,
}
impl<'a> Target<'a> {
    fn parse(raw: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(raw).ok()?;
        let (scheme, tail) = text.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") || raw.iter().any(u8::is_ascii_control) {
            return None;
        }
        let (authority, path) = tail.split_once('/').unwrap_or((tail, ""));
        let (user, host) = authority
            .rsplit_once('@')
            .map_or((None, authority), |(u, h)| (Some(u.split_once(':').map_or(u, |(name, _)| name)), h));
        let (host, port) = match host.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => (name, port.parse().ok()?),
            _ => (host, 80),
        };
        if host.is_empty() || host.contains(['?', '#', '@', '\\', ' ']) {
            return None;
        }
        Some(Self { user, host, port, path: path.trim_end_matches('/') })
    }

    fn score(&self, pattern: &[u8]) -> Option<(usize, usize, bool)> {
        let scope = Target::parse(pattern)?;
        if scope.port != self.port || scope.user.is_some() && self.user != scope.user {
            return None;
        }
        let mut labels = self.host.split('.');
        let mut matched = 0;
        for label in scope.host.split('.') {
            let actual = labels.next()?;
            if label != "*" {
                if !label.eq_ignore_ascii_case(actual) {
                    return None;
                }
                matched += label.len();
            }
        }
        if labels.next().is_some() {
            return None;
        }
        let tail = self.path.strip_prefix(scope.path)?;
        if !scope.path.is_empty() && !tail.is_empty() && !tail.starts_with('/') {
            return None;
        }
        Some((matched, scope.path.len(), scope.user.is_some()))
    }

    fn bypass(&self) -> bool {
        let list = env::var("no_proxy").or_else(|_| env::var("NO_PROXY")).unwrap_or_default();
        let host = self.host.trim_matches(['[', ']']).to_ascii_lowercase();
        list.split(',').any(|entry| {
            let name = entry.trim().trim_start_matches('.').to_ascii_lowercase();
            name == "*" || name == host || host.strip_suffix(&name).is_some_and(|s| s.ends_with('.'))
        })
    }
}

pub(super) fn settings(config: &Config, url: &[u8]) -> Result<Settings> {
    let target = Target::parse(url).ok_or_else(|| Error::invalid("invalid HTTP URL"))?;
    if let Some(user) = target.user
        && let Some((auth, rest)) =
            std::str::from_utf8(url).ok().and_then(|s| s.strip_prefix("http://")).and_then(|s| s.split_once('@'))
        && auth.contains(':')
    {
        let message = || format!("URL 'http://{user}:<redacted>@{rest}' uses plaintext credentials");
        match config.get("transfer.credentialsInUrl") {
            Some(b"die") => return Err(Error::invalid(message())),
            Some(b"warn") => eprintln!("warning: {}", message()),
            _ => (),
        }
    }
    if url.len() > 65536 || url.contains(&b'#') || url.contains(&b'?') {
        return Err(Error::unsupported("HTTP URL length, query or fragment"));
    }
    if !env::current_exe().and_then(|p| p.canonicalize()).is_ok_and(|p| p.with_file_name("fori-http").is_file()) {
        return Err(Error::unsupported("HTTP transport helper is not installed"));
    }
    if let Some(smart) = env::var_os("GIT_SMART_HTTP")
        && !config_boolean(Some(smart.as_bytes()))?
    {
        return Err(Error::unsupported("dumb HTTP"));
    }
    let mut prefs = Settings::default();
    let mut best = HashMap::new();
    let mut proxy = None;
    for (_, key, value) in config.entries() {
        let Some(rest) = key.strip_prefix(b"http.") else { continue };
        let mut parts = rest.rsplitn(2, |&c| c == b'.');
        let Some(name) = parts.next() else { continue };
        let score = if let Some(scope) = parts.next() {
            let Some(score) = target.score(scope) else { continue };
            score
        } else {
            (0, 0, false)
        };
        if best.get(name).is_some_and(|&prev| prev > score) {
            continue;
        }
        best.insert(name, score);
        let required = || value.ok_or_else(|| Error::invalid("HTTP setting needs a value"));
        match name {
            b"followredirects" => {
                prefs.follow = match value {
                    Some(v) if v.eq_ignore_ascii_case(b"initial") => 1,
                    _ if config_boolean(value)? => 2,
                    _ => 0,
                }
            }
            b"postbuffer" => prefs.post_buffer = config_integer(required()?)?.max(65520) as u64,
            b"extraheader" => {
                let line = required()?;
                if line.is_empty() {
                    prefs.headers.clear();
                    continue;
                }
                let key = line.split(|&b| b == b':').next().unwrap_or_default();
                if key.is_empty()
                    || key == line
                    || line.iter().any(|b| b.is_ascii_control() && *b != b'\t')
                    || line.len() > 65536
                    || prefs.headers.len() >= 128
                {
                    return Err(Error::invalid("invalid HTTP header"));
                }
                if [b"host".as_slice(), b"transfer-encoding", b"content-length", b"proxy-authorization"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                {
                    return Err(Error::unsupported("HTTP routing or framing header"));
                }
                prefs.headers.push(line.to_vec());
            }
            b"cookiefile" => {
                let value = required()?;
                if value == b"-" || value.starts_with(b"~") || value.len() > 65536 {
                    return Err(Error::unsupported("HTTP cookie path"));
                }
                prefs.cookie_file = value.to_vec();
            }
            b"savecookies" => prefs.save_cookies = config_boolean(value)?,
            b"lowspeedlimit" => prefs.speed = config_integer(required()?)?.max(0) as u64,
            b"lowspeedtime" => prefs.seconds = config_integer(required()?)?.max(0) as u64,
            b"proactiveauth" => {
                prefs.proactive = match required()? {
                    b"basic" => Some(true),
                    b"auto" => Some(false),
                    b"none" => None,
                    _ => return Err(Error::unsupported("HTTP proactive authentication scheme")),
                }
            }
            b"emptyauth" if value.is_some_and(|v| v.eq_ignore_ascii_case(b"auto")) => {
                return Err(Error::unsupported("automatic HTTP Negotiate authentication"));
            }
            b"emptyauth" if !config_boolean(value)? => (),
            b"curloptresolve" => {
                let bad = || Error::unsupported("HTTP resolve entry (expected host:port:address)");
                let line = std::str::from_utf8(required()?).map_err(|_| bad())?;
                if line.is_empty() {
                    prefs.resolve = None;
                    continue;
                }
                let mut parts = line.splitn(3, ':');
                let host = parts.next().ok_or_else(bad)?;
                let port = parts.next().and_then(|s| s.parse::<u16>().ok()).ok_or_else(bad)?;
                let address = parts.next().ok_or_else(bad)?;
                let address = address.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(address);
                let ip = address.parse().map_err(|_| bad())?;
                if host.is_empty() || host.starts_with(['*', '+', '-']) {
                    return Err(bad());
                }
                if target.host.eq_ignore_ascii_case(host) && port == target.port {
                    prefs.resolve = Some(ip);
                }
            }
            b"proxy" => proxy = Some(required()?.to_vec()),
            b"proxyauthmethod" if required()?.eq_ignore_ascii_case(b"basic") => (),
            b"version" if value == Some(b"HTTP/1.1") => (),
            b"receivepack" | b"uploadpack" | b"getanyfile" | b"maxrequestbuffer" => (),
            _ => return Err(Error::unsupported("HTTP configuration")),
        }
    }
    for (name, setting) in
        [("GIT_HTTP_LOW_SPEED_LIMIT", &mut prefs.speed), ("GIT_HTTP_LOW_SPEED_TIME", &mut prefs.seconds)]
    {
        if let Some(value) = env::var_os(name) {
            *setting = config_integer(value.as_bytes())?.max(0) as u64;
        }
    }
    if prefs.seconds > u64::from(u32::MAX) {
        return Err(Error::invalid("invalid HTTP low speed time"));
    }
    if !target.bypass() {
        prefs.proxy = proxy
            .or_else(|| {
                ["http_proxy", "all_proxy", "ALL_PROXY"]
                    .iter()
                    .find_map(|k| env::var_os(k).map(|s| s.as_bytes().to_vec()))
            })
            .unwrap_or_default();
        if !prefs.proxy.is_empty() {
            if !prefs.proxy.windows(3).any(|w| w == b"://") {
                prefs.proxy = [b"http://".as_slice(), &prefs.proxy].concat();
            }
            if fori_net::http_settings::socks_socket(&prefs.proxy).map_err(super::transport_error)?.is_none() {
                let Some(p) = Target::parse(&prefs.proxy) else { return Err(Error::unsupported("HTTP proxy scheme")) };
                if !p.path.is_empty() || prefs.proxy.contains(&b'?') || prefs.proxy.contains(&b'#') {
                    return Err(Error::unsupported("HTTP proxy path"));
                }
            }
            if env::var_os("GIT_HTTP_PROXY_AUTHMETHOD").is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"basic")) {
                return Err(Error::unsupported("HTTP proxy authentication method"));
            }
        }
    }
    Ok(prefs)
}

pub(super) fn open(
    config: &Config,
    cwd: &std::path::Path,
    url: &[u8],
    version: fori_net::process::Version,
    push: Option<u8>,
) -> Result<fori_net::session::Negotiated> {
    if push.is_none() && config.raw("fetch.uriprotocols").is_some() {
        return Err(Error::unsupported("HTTP packfile URI downloads"));
    }
    let mut options = authenticated(config, cwd, url)?;
    options.report_post = push.is_some_and(|verbosity| verbosity >= 2);
    fori_net::session::Negotiated::http(cwd, &super::anonymize(url), version, push.is_some(), options)
        .map_err(super::transport_error)
}

pub(crate) fn authenticated(config: &Config, cwd: &std::path::Path, url: &[u8]) -> Result<Settings> {
    let mut options = settings(config, url)?;
    options.credentials = Some(crate::credential::http_login(config, cwd, url)?);
    if options.proxy.contains(&b'@') {
        let mut proxy = crate::credential::http_login(config, cwd, &options.proxy)?;
        options.proxy_login = proxy.fill(b"Basic").map_err(super::transport_error)?;
        options.proxy = super::anonymize(&options.proxy).into_owned();
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_and_path_boundaries() {
        let Some(url) = Target::parse(b"http://git.example.org:80/foo/bar") else { panic!("URL") };
        assert!(url.score(b"http://*.example.org/foo").is_some());
        assert!(url.score(b"http://GIT.example.org/fo").is_none());
        assert!(url.score(b"http://*.org/foo").is_none());
        assert!(url.score(b"http://git.example.org:81/foo").is_none());
    }
}
