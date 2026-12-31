//! Match HTTP configuration against the original URL, never a redirect.
use std::{env, fmt::Write, net::Ipv4Addr, os::unix::ffi::OsStrExt};

pub struct Target<'a> {
    pub secure: bool,
    pub user: Option<&'a str>,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
    normalized_path: String,
}

// Decode unreserved escapes only. An escaped slash is not a path boundary.
fn normalized(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        let escaped = b == b'%';
        let b = if escaped {
            let pair = [bytes.next()?, bytes.next()?];
            if !pair.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok()?
        } else {
            b
        };
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || !escaped && b":/?#[]@!$&'()*+,;=".contains(&b) {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").ok()?;
        }
    }
    Some(out)
}

fn normalized_path(text: &str) -> Option<String> {
    let text = normalized(text)?;
    let mut parts = Vec::new();
    for part in text.split('/') {
        match part {
            "." => (),
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

impl<'a> Target<'a> {
    pub fn parse(raw: &'a [u8]) -> Option<Self> {
        let target = Self::parse_scope(raw)?;
        (!target.host.contains('*')).then_some(target)
    }

    fn parse_scope(raw: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(raw).ok()?;
        let (scheme, tail) = text.split_once("://")?;
        let secure = scheme.eq_ignore_ascii_case("https");
        if !secure && !scheme.eq_ignore_ascii_case("http") || raw.iter().any(u8::is_ascii_control) {
            return None;
        }
        let (authority, path) = tail.split_once('/').unwrap_or((tail, ""));
        let (user, host) = match authority.rsplit_once('@') {
            Some((auth, host)) if !auth.contains('@') => (Some(auth.split_once(':').map_or(auth, |(u, _)| u)), host),
            Some(_) => return None,
            None => (None, authority),
        };
        let (host, port) = match host.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => (name, port.parse().ok()?),
            _ => (host, if secure { 443 } else { 80 }),
        };
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_[:]*".contains(&b)) {
            return None;
        }
        let path = path.trim_end_matches('/');
        Some(Self { secure, user, host, port, path, normalized_path: normalized_path(path)? })
    }

    pub fn score(&self, pattern: &[u8]) -> Option<(usize, usize, bool)> {
        let scope = Target::parse_scope(pattern)?;
        if scope.secure != self.secure || scope.port != self.port {
            return None;
        }
        if let Some(user) = scope.user
            && normalized(self.user?)? != normalized(user)?
        {
            return None;
        }
        let mut labels = self.host.split('.');
        for label in scope.host.split('.') {
            let actual = labels.next()?;
            if label != "*" && !label.eq_ignore_ascii_case(actual) {
                return None;
            }
        }
        if labels.next().is_some() {
            return None;
        }
        let prefix = scope.normalized_path;
        let tail = self.normalized_path.strip_prefix(&prefix)?;
        if !prefix.is_empty() && !tail.is_empty() && !tail.starts_with('/') {
            return None;
        }
        Some((scope.host.len(), prefix.len(), scope.user.is_some()))
    }

    pub fn bypass(&self) -> bool {
        Self::bypass_host(self.host)
    }

    /// Match a redirect host against the same proxy exclusions as the initial URL.
    pub fn bypass_host(host: &str) -> bool {
        let list = env::var("no_proxy").or_else(|_| env::var("NO_PROXY")).unwrap_or_default();
        bypasses(host, &list)
    }

    pub fn proxy_env(&self) -> Option<Vec<u8>> {
        Self::proxy_env_for(self.secure)
    }

    pub fn proxy_env_for(secure: bool) -> Option<Vec<u8>> {
        let keys: &[&str] = if secure {
            &["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
        } else {
            &["http_proxy", "all_proxy", "ALL_PROXY"]
        };
        keys.iter().find_map(|k| env::var_os(k).map(|s| s.as_bytes().to_vec()))
    }
}

fn bypasses(host: &str, list: &str) -> bool {
    if list == "*" {
        return true;
    }
    let host = host.trim_matches(['[', ']']);
    let mut entries = list.split(',').map(str::trim_ascii);
    if host.contains(':') {
        return entries.any(|entry| entry.eq_ignore_ascii_case(host));
    }
    // A literal address never matches a domain suffix. Do not resolve names to test ranges.
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return entries.any(|entry| {
            let Some((network, bits)) = entry.split_once('/') else { return entry == host };
            let Ok(network) = network.parse::<Ipv4Addr>() else { return false };
            if !bits.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            let Ok(bits) = bits.parse::<u32>() else { return false };
            // libcurl treats a zero prefix as an exact address, not a wildcard.
            let common = (ip.to_bits() ^ network.to_bits()).leading_zeros();
            if bits == 0 { ip == network } else { bits <= common }
        });
    }
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    entries.any(|entry| {
        let name = entry.strip_prefix('.').unwrap_or(entry);
        let name = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
        !name.is_empty() && (name == host || host.strip_suffix(&name).is_some_and(|s| s.ends_with('.')))
    })
}

#[test]
fn proxy_exclusions() {
    for entry in ["127.0.0.1", "127.0.0.0/8", "other, 127.0.0.0/31", "127.0.0.1/32", "*"] {
        assert!(bypasses("127.0.0.1", entry), "{entry}");
    }
    for entry in ["0.0.1", ".127.0.0.1", "127.0.0.2/31", "127.0.0.1/33", "0.0.0.0/0", "other,*", "127.0.0.1/"] {
        assert!(!bypasses("127.0.0.1", entry), "{entry}");
    }
    assert!(bypasses("build.example.org.", ".EXAMPLE.org"));
    assert!(bypasses("example.org", "example.org."));
    assert!(!bypasses("notexample.org", "example.org"));
    assert!(!bypasses("localhost", "127.0.0.0/8"));
    assert!(bypasses("[::1]", "::1"));
}

#[test]
fn urlmatch_precedence() {
    // Compared with config --get-urlmatch http.sslCAInfo for the same ordered scopes.
    let scopes = [
        "https://*.example.org/team/repo",
        "https://code.example.org",
        "https://me@code.example.org/team",
        "https://code.example.org:443/team/repo",
        "https://code.example.org/team%2frepo",
        "http://code.example.org/team/repo",
        "https://code.example.org/team/repo",
    ];
    for (url, expected) in [
        ("https://me@code.example.org/team", Some(2)),
        ("https://code.example.org/team/repo/sub", Some(6)),
        ("https://code.example.org/team%2Frepo", Some(4)),
        ("https://code.example.org:443/team/a/../%72epo", Some(6)),
        ("https://code.example.org/team/repository", Some(1)),
        ("https://a.b.example.org/team/repo", None),
        ("http://code.example.org/team/repo", Some(5)),
        ("https://code.example.org:80/team/repo", None),
        ("https://b.example.org/team/repo", Some(0)),
    ] {
        let target = Target::parse(url.as_bytes()).expect("test URL");
        let selected = scopes.iter().enumerate().filter_map(|(i, s)| Some((target.score(s.as_bytes())?, i))).max();
        assert_eq!(selected.map(|(_, i)| i), expected, "{url}");
    }
}
