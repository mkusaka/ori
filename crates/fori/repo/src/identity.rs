use crate::{Config, date};
use fori_core::{Error, Result};
use nix::unistd::{Uid, User, gethostname};
use std::{
    env,
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::ffi::OsStrExt,
};

fn account_name(user: &User) -> Vec<u8> {
    let mut name = Vec::new();
    for &b in user.gecos.as_bytes().iter().take_while(|&&b| b != b',') {
        if b == b'&'
            && let Some((first, rest)) = user.name.as_bytes().split_first()
        {
            name.push(first.to_ascii_uppercase());
            name.extend_from_slice(rest)
        } else {
            name.push(b)
        }
    }
    name
}
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Object,
    Reflog,
}

fn canonical_name(host: &str) -> Option<String> {
    let hints = dns_lookup::AddrInfoHints { flags: nix::libc::AI_CANONNAME, ..Default::default() };
    let mut addresses = dns_lookup::getaddrinfo(Some(host), None, Some(hints)).ok()?;
    addresses.next()?.ok()?.canonname.filter(|name| name.contains('.'))
}

fn account_email(login: &[u8], purpose: Purpose) -> Result<Vec<u8>> {
    let mut email = login.to_vec();
    email.push(b'@');
    if let Ok(file) = File::open("/etc/mailname") {
        let mut line = Vec::new();
        if BufReader::new(file.take(4096)).read_until(b'\n', &mut line).is_ok() && !line.is_empty() {
            if line.len() == 4096 {
                return Err(Error::unsupported("oversized mailname"));
            }
            email.extend_from_slice(line.trim_ascii_end());
            return Ok(email);
        }
    }
    match gethostname() {
        Ok(host) if host.as_bytes().contains(&b'.') => email.extend_from_slice(host.as_bytes()),
        Ok(host) => {
            if let Some(name) = host.to_str().and_then(canonical_name) {
                email.extend_from_slice(name.as_bytes());
            } else if purpose == Purpose::Reflog {
                email.extend_from_slice(host.as_bytes());
                email.extend_from_slice(b".(none)");
            } else {
                return Err(Error::invalid("missing identity email"));
            }
        }
        Err(_) if purpose == Purpose::Reflog => email.extend_from_slice(b"(none)"),
        _ => return Err(Error::invalid("missing identity email")),
    }
    Ok(email)
}

fn trim(b: u8) -> bool {
    matches!(b, 0..=32 | b',' | b':' | b';' | b'<' | b'>' | b'"' | b'\\' | b'\'')
}
fn append(out: &mut Vec<u8>, s: &[u8]) {
    let mut it = s.iter().copied().skip_while(|b| trim(*b));
    let start = out.len();
    let mut end = start;
    for c in it.by_ref() {
        if matches!(c, b'\n' | b'<' | b'>') {
            continue;
        }
        out.push(c);
        if !trim(c) {
            end = out.len()
        }
    }
    out.truncate(end)
}
impl Config {
    pub fn author(&self) -> Result<Vec<u8>> {
        self.ident("AUTHOR", "author.name", "author.email", Purpose::Object)
    }
    pub fn committer(&self) -> Result<Vec<u8>> {
        self.ident("COMMITTER", "committer.name", "committer.email", Purpose::Object)
    }
    /// Git's git_committer_info(0): local logs need no configured author.
    /// Never embed this fallback in a commit or annotated tag.
    pub fn reflog_ident(&self) -> Result<Vec<u8>> {
        self.ident("COMMITTER", "committer.name", "committer.email", Purpose::Reflog)
    }
    fn ident(&self, role: &str, name_key: &str, email_key: &str, purpose: Purpose) -> Result<Vec<u8>> {
        let config_only = self.boolean("user.useconfigonly", false)? && purpose == Purpose::Object;
        let n = env::var_os(format!("GIT_{role}_NAME"));
        let e = env::var_os(format!("GIT_{role}_EMAIL"));
        let fallback = env::var_os("EMAIL");
        let d = env::var_os(format!("GIT_{role}_DATE"));
        let name = n
            .as_deref()
            .map(OsStrExt::as_bytes)
            .or_else(|| self.get(name_key).filter(|s| !s.is_empty()))
            .or_else(|| self.get("user.name"));
        let email = e
            .as_deref()
            .map(OsStrExt::as_bytes)
            .or_else(|| self.get(email_key).filter(|s| !s.is_empty()))
            .or_else(|| self.get("user.email"))
            .or_else(|| fallback.as_deref().map(OsStrExt::as_bytes).filter(|s| !s.is_empty() && !config_only));
        let account = if !config_only && (name.is_none_or(<[u8]>::is_empty) || email.is_none()) {
            match User::from_uid(Uid::current()) {
                Ok(user) => user,
                Err(_) if purpose == Purpose::Reflog => None,
                Err(_) => return Err(Error::invalid("cannot read identity account")),
            }
        } else {
            None
        };
        let login = account.as_ref().map_or(b"unknown".as_slice(), |user| user.name.as_bytes());
        let default_name = account.as_ref().map(account_name);
        let name = match name.or(default_name.as_deref()) {
            None | Some(b"") if purpose == Purpose::Reflog => login,
            Some(name) => name,
            None => return Err(Error::invalid("missing identity name")),
        };
        let default_email;
        let email = match email {
            Some(email) => email,
            None => {
                if account.is_none() && purpose == Purpose::Object {
                    return Err(Error::invalid("missing identity email"));
                }
                default_email = account_email(login, purpose)?;
                &default_email
            }
        };
        let mut out = Vec::new();
        append(&mut out, name);
        if out.is_empty() && purpose == Purpose::Object {
            return Err(Error::invalid("empty identity name"));
        }
        out.extend_from_slice(b" <");
        append(&mut out, email);
        out.extend_from_slice(b"> ");
        let text = d.as_deref().unwrap_or_default().to_str().ok_or_else(|| Error::invalid("invalid identity date"))?;
        out.extend_from_slice(date::parse(text)?.as_bytes());
        Ok(out)
    }
}
