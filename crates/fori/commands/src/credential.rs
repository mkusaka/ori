//! Credentials are byte strings. Never copy a rejected record into diagnostics.
use fori_core::{Error, Result};
use std::io::{BufRead, Read};

pub(crate) mod cache;
mod client;
pub(crate) mod store;
pub(crate) use client::{http_login, run, standalone};

#[derive(Default, Clone, Copy)]
struct Capabilities {
    auth: bool,
    state: bool,
}

#[derive(Default)]
struct Metadata {
    initial: Capabilities,
    helper: Capabilities,
    auth: Option<Vec<u8>>,
    token: Option<Vec<u8>>,
    expiry: Option<u64>,
    ephemeral: bool,
    more: bool,
    quit: bool,
    headers: Vec<Vec<u8>>,
    state: Vec<Vec<u8>>,
    send: Vec<Vec<u8>>,
}

const LIMIT: u64 = 1024 * 1024;

#[derive(Default)]
struct Credential {
    protocol: Option<Vec<u8>>,
    host: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
    username: Option<Vec<u8>>,
    password: Option<Vec<u8>>,
    credential: Option<Vec<u8>>,
    meta: Metadata,
}

fn split(raw: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let (key, rest) = raw.split_at(raw.iter().position(|&b| b == delimiter)?);
    Some((key, rest.get(1..)?))
}

fn line(input: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<bool> {
    buf.clear();
    let count = input.take(LIMIT + 1).read_until(b'\n', buf).map_err(|e| Error::io("read", "credential", e))?;
    if count as u64 > LIMIT {
        return Err(Error::invalid("credential line too long"));
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(count != 0)
}

impl Credential {
    fn read(input: &mut impl BufRead) -> Result<Self> {
        let mut c = Self::default();
        c.receive(input, false)?;
        Ok(c)
    }

    fn receive(&mut self, input: &mut impl BufRead, helper: bool) -> Result<()> {
        let c = self;
        let mut buf = Vec::new();
        let mut remaining = LIMIT;
        while line(input, &mut buf)? {
            remaining =
                remaining.checked_sub(buf.len() as u64).ok_or_else(|| Error::invalid("credential record too long"))?;
            let raw = buf.strip_suffix(b"\r").unwrap_or(&buf);
            if raw.is_empty() {
                break;
            }
            if raw.contains(&0) {
                return Err(Error::invalid("unable to read credential"));
            }
            let (key, value) = split(raw, b'=').ok_or_else(|| Error::invalid("unable to read credential"))?;
            match key {
                b"protocol" => c.protocol = Some(value.to_vec()),
                b"host" => c.host = Some(value.to_vec()),
                b"path" => c.path = Some(value.to_vec()),
                b"username" => c.username = Some(value.to_vec()),
                b"credential" => c.credential = Some(value.to_vec()),
                b"password" => c.password = Some(value.to_vec()),
                b"capability[]" => {
                    let caps = if helper { &mut c.meta.helper } else { &mut c.meta.initial };
                    match value {
                        b"authtype" => caps.auth = true,
                        b"state" => caps.state = true,
                        _ => (),
                    }
                }
                b"authtype" => c.meta.auth = Some(value.to_vec()),
                b"oauth_refresh_token" => c.meta.token = Some(value.to_vec()),
                b"password_expiry_utc" => {
                    c.meta.expiry = std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .filter(|&v| v != 0 && v != u64::MAX)
                }
                b"wwwauth[]" => c.meta.headers.push(value.to_vec()),
                b"state[]" => c.meta.state.push(value.to_vec()),
                b"continue" => c.meta.more = fori_repo::config_boolean(Some(value))?,
                b"ephemeral" => c.meta.ephemeral = fori_repo::config_boolean(Some(value))?,
                b"quit" => c.meta.quit = fori_repo::config_boolean(Some(value))?,
                b"url" => {
                    c.meta = Metadata::default();
                    if !c.parse_url(value) {
                        return Err(Error::invalid("credential url cannot be parsed"));
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }

    fn matches(&self, other: &Self, password: bool) -> bool {
        let same = |a: &Option<Vec<u8>>, b: &Option<Vec<u8>>| a.is_none() || a == b;
        same(&self.protocol, &other.protocol)
            && same(&self.host, &other.host)
            && same(&self.path, &other.path)
            && same(&self.username, &other.username)
            && (!password || (same(&self.password, &other.password) && same(&self.credential, &other.credential)))
    }

    // Reuse the decoded fields across all records in a store.
    fn parse_url(&mut self, url: &[u8]) -> bool {
        let Some(pos) = url.windows(3).position(|w| w == b"://") else { return false };
        let (protocol, rest) = url.split_at(pos);
        let Some(rest) = rest.strip_prefix(b"://") else { return false };
        if protocol.is_empty() || url.contains(&0) || url.contains(&b'\n') {
            return false;
        }
        self.credential = None;
        let scheme = self.protocol.get_or_insert_default();
        scheme.clear();
        scheme.extend_from_slice(protocol);
        let (authority, path) = rest.split_at(rest.iter().position(|b| b"/?#".contains(b)).unwrap_or(rest.len()));
        let host = if let Some((user, host)) = split(authority, b'@') {
            let name = if let Some((name, pass)) = split(user, b':') {
                if !decode(&mut self.password, pass) {
                    return false;
                }
                name
            } else {
                self.password = None;
                user
            };
            if !decode(&mut self.username, name) {
                return false;
            }
            host
        } else {
            self.username = None;
            self.password = None;
            authority
        };
        if !decode(&mut self.host, host) {
            return false;
        }
        let mut path = path;
        while let Some(rest) = path.strip_prefix(b"/") {
            path = rest;
        }
        if path.is_empty() {
            self.path = None;
        } else {
            if !decode(&mut self.path, path) {
                return false;
            }
            if let Some(p) = &mut self.path {
                while p.len() > 1 && p.last() == Some(&b'/') {
                    p.pop();
                }
            }
        }
        true
    }
}

fn decode(dest: &mut Option<Vec<u8>>, mut src: &[u8]) -> bool {
    let out = dest.get_or_insert_default();
    out.clear();
    while let Some((&first, tail)) = src.split_first() {
        let byte = if let [b'%', hi, lo, rest @ ..] = src
            && let (Some(a), Some(b)) = (char::from(*hi).to_digit(16), char::from(*lo).to_digit(16))
        {
            src = rest;
            ((a << 4) | b) as u8
        } else {
            src = tail;
            first
        };
        if byte == 0 || byte == b'\n' {
            return false;
        }
        out.push(byte);
    }
    true
}
