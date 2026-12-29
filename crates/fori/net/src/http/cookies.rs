//! Session cookies are bound to the original origin by the caller. Only
//! accept host cookies from the server; a peer may not set sibling cookies.
use super::invalid;
use fori_core::{FileMode, Lock};
use hyper::Uri;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: u64 = 1 << 20;
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[derive(Default)]
pub(super) struct Jar {
    entries: Vec<Cookie>,
    save: Option<PathBuf>,
}
struct Cookie {
    domain: String,
    path: String,
    secure: bool,
    expires: u64,
    name: String,
    value: String,
    children: bool,
    http_only: bool,
}
impl Cookie {
    fn matches(&self, url: &Uri) -> bool {
        let host = url.host().unwrap_or_default().to_ascii_lowercase();
        let domain = self.domain.trim_start_matches('.').to_ascii_lowercase();
        (!self.secure || url.scheme_str() == Some("https"))
            && (self.expires == 0 || self.expires > now())
            && (host == domain || self.children && host.strip_suffix(&domain).is_some_and(|s| s.ends_with('.')))
            && url
                .path()
                .strip_prefix(&self.path)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/') || self.path.ends_with('/'))
    }
}
#[test]
fn secure_cookie_requires_https() -> io::Result<()> {
    let https = Uri::from_static("https://example.org/");
    let http = Uri::from_static("http://example.org/");
    let mut jar = Jar::default();
    jar.set(&https, "id=test; Secure");
    assert_eq!(jar.header(&https)?, "id=test");
    assert!(jar.header(&http)?.is_empty());
    Ok(())
}

impl Jar {
    pub(super) fn load(url: &Uri, path: &Path, save: bool) -> io::Result<Self> {
        let mut jar = Self { entries: Vec::new(), save: save.then(|| path.to_owned()) };
        if path.as_os_str().is_empty() {
            return Ok(Self::default());
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(jar),
            Err(e) => return Err(e),
        };
        let mut text = String::new();
        file.take(LIMIT + 1).read_to_string(&mut text)?;
        if text.len() as u64 > LIMIT {
            return Err(invalid("cookie file too large"));
        }
        for line in text.lines() {
            if let Some(cookie) = line.strip_prefix("Set-Cookie:") {
                jar.set(url, cookie.trim());
                continue;
            }
            let http_only = line.starts_with("#HttpOnly_");
            if !http_only && line.starts_with('#') || line.is_empty() {
                continue;
            }
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            let fields = line.split('\t').collect::<Vec<_>>();
            if let [domain, children, path, secure, expires, name, value] = fields.as_slice()
                && let Ok(expires) = expires.parse()
            {
                jar.entries.push(Cookie {
                    domain: domain.to_string(),
                    children: *children == "TRUE",
                    path: path.to_string(),
                    secure: *secure == "TRUE",
                    expires,
                    name: name.to_string(),
                    value: value.to_string(),
                    http_only,
                });
            } else if save {
                return Err(invalid("invalid cookie file"));
            }
        }
        if jar.entries.len() > 1024 {
            return Err(invalid("too many cookies"));
        }
        Ok(jar)
    }
    pub(super) fn set(&mut self, url: &Uri, line: &str) {
        if line.len() > 4096 || line.bytes().any(|b| b.is_ascii_control()) {
            return;
        }
        let mut parts = line.split(';').map(str::trim);
        let Some((name, value)) = parts.next().and_then(|v| v.split_once('=')) else { return };
        if name.is_empty() || name.starts_with("__Secure-") || name.starts_with("__Host-") {
            return;
        }
        let Some(host) = url.host() else { return };
        let mut path = url.path().rsplit_once('/').map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir });
        let mut expires = 0;
        let mut http_only = false;
        let mut secure = false;
        for part in parts {
            let (key, val) = part.split_once('=').unwrap_or((part, ""));
            match key.to_ascii_lowercase().as_str() {
                "path" if val.starts_with('/') => path = val,
                "domain" if !val.trim_start_matches('.').eq_ignore_ascii_case(host) => return,
                "secure" if url.scheme_str() == Some("https") => secure = true,
                "secure" => return,
                "httponly" => http_only = true,
                "max-age" => {
                    if let Ok(age) = val.parse::<i64>() {
                        expires = now().saturating_add(age.max(0) as u64);
                    }
                }
                _ => (),
            }
        }
        self.entries.retain(|e| {
            e.secure && !secure || e.name != name || e.path != path || !e.domain.eq_ignore_ascii_case(host)
        });
        if self.entries.len() >= 1024 || expires != 0 && expires <= now() {
            return;
        }
        self.entries.push(Cookie {
            domain: host.to_owned(),
            children: false,
            path: path.to_owned(),
            secure,
            expires,
            name: name.to_owned(),
            value: value.to_owned(),
            http_only,
        });
    }
    pub(super) fn header(&self, url: &Uri) -> io::Result<String> {
        let mut matches: Vec<_> = self.entries.iter().filter(|c| c.matches(url)).collect();
        matches.sort_by_key(|e| std::cmp::Reverse(e.path.len()));
        let mut result = String::new();
        for c in matches {
            if !result.is_empty() {
                result.push_str("; ");
            }
            result.push_str(&c.name);
            result.push('=');
            result.push_str(&c.value);
            if result.len() > 65536 {
                return Err(invalid("cookie header too large"));
            }
        }
        Ok(result)
    }
    pub(super) fn save(&self) -> io::Result<()> {
        let Some(path) = &self.save else { return Ok(()) };
        let mut file = Lock::take(path, FileMode::Private).map_err(io::Error::other)?;
        writeln!(file, "# Netscape HTTP Cookie File")?;
        let flag = |b| if b { "TRUE" } else { "FALSE" };
        for c in &self.entries {
            if c.expires != 0 && c.expires <= now() {
                continue;
            }
            let prefix = if c.http_only { "#HttpOnly_" } else { "" };
            writeln!(
                file,
                "{prefix}{}\t{}\t{}\t{}\t{}\t{}\t{}",
                c.domain,
                flag(c.children),
                c.path,
                flag(c.secure),
                c.expires,
                c.name,
                c.value
            )?;
        }
        file.commit().map_err(io::Error::other)
    }
}
