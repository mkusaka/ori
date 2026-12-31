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
    WithoutDate,
    Listing,
    Reflog,
}

fn canonical_name(host: &str) -> Option<String> {
    let hints = dns_lookup::AddrInfoHints { flags: nix::libc::AI_CANONNAME, ..Default::default() };
    let mut addresses = dns_lookup::getaddrinfo(Some(host), None, Some(hints)).ok()?;
    addresses.next()?.ok()?.canonname.filter(|name| name.contains('.'))
}

fn identity_hint(author: bool, purpose: Purpose) {
    if matches!(purpose, Purpose::Object | Purpose::WithoutDate) {
        let who = if author { "Author" } else { "Committer" };
        eprintln!(
            "{who} identity unknown\n\n*** Please tell me who you are.\n\nRun\n\n  \
             git config --global user.email \"you@example.com\"\n  \
             git config --global user.name \"Your Name\"\n\n\
             to set your account's default identity.\n\
             Omit --global to set the identity only in this repository.\n"
        );
    }
}

fn account_email(login: &[u8], purpose: Purpose, author: bool) -> Result<Vec<u8>> {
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
            } else {
                email.extend_from_slice(host.as_bytes());
                email.extend_from_slice(b".(none)");
                if purpose != Purpose::Reflog {
                    identity_hint(author, purpose);
                    return Err(Error::invalid(format!(
                        "unable to auto-detect email address (got '{}')",
                        String::from_utf8_lossy(&email)
                    )));
                }
            }
        }
        Err(_) if purpose == Purpose::Reflog => email.extend_from_slice(b"(none)"),
        Err(_) => {
            identity_hint(author, purpose);
            return Err(Error::invalid("missing identity email"));
        }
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
    /// Defaults for the commented user section, not an author or committer identity.
    pub fn user_defaults(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        // Role-specific configuration suppresses guessing without setting the shared default.
        let shared = |key: &str, author: &str, committer: &str| {
            self.get(key)
                .or_else(|| (self.get(author).is_some() || self.get(committer).is_some()).then_some(b"".as_slice()))
        };
        let name = shared("user.name", "author.name", "committer.name");
        let fallback = env::var_os("EMAIL").filter(|value| !value.is_empty());
        let email = shared("user.email", "author.email", "committer.email")
            .or_else(|| fallback.as_deref().map(|value| value.as_bytes().trim_ascii()));
        if let (Some(name), Some(email)) = (name, email) {
            return Ok((name.to_vec(), email.to_vec()));
        }
        let account = User::from_uid(Uid::current()).map_err(|_| Error::invalid("cannot read identity account"))?;
        let name = match name {
            Some(value) => value.to_vec(),
            None => {
                account.as_ref().map_or_else(|| b"unknown".to_vec(), |user| account_name(user).trim_ascii().to_vec())
            }
        };
        let email = match email {
            Some(value) => value.to_vec(),
            None => {
                let login = account.as_ref().map_or(b"unknown".as_slice(), |user| user.name.as_bytes());
                account_email(login, Purpose::Reflog, false)?
            }
        };
        Ok((name, email))
    }

    pub fn author(&self) -> Result<Vec<u8>> {
        self.ident(true, Purpose::Object)
    }
    pub fn committer(&self) -> Result<Vec<u8>> {
        self.ident(false, Purpose::Object)
    }
    /// Resolve a committer for mail headers or signoffs, not for writing objects.
    pub fn committer_without_date(&self) -> Result<Vec<u8>> {
        self.ident(false, Purpose::WithoutDate)
    }
    /// `var -l` probes identities without diagnosing unavailable values.
    pub fn listed_ident(&self, author: bool) -> Result<Vec<u8>> {
        self.ident(author, Purpose::Listing)
    }
    /// Git's git_committer_info(0): local logs need no configured author.
    /// Never embed this fallback in a commit or annotated tag.
    pub fn reflog_ident(&self) -> Result<Vec<u8>> {
        self.ident(false, Purpose::Reflog)
    }
    fn ident(&self, author: bool, purpose: Purpose) -> Result<Vec<u8>> {
        let (role, name_key, email_key) = if author {
            ("AUTHOR", "author.name", "author.email")
        } else {
            ("COMMITTER", "committer.name", "committer.email")
        };
        let config_only = self.boolean("user.useconfigonly", false)? && purpose != Purpose::Reflog;
        let n = env::var_os(format!("GIT_{role}_NAME"));
        let e = env::var_os(format!("GIT_{role}_EMAIL"));
        let fallback = env::var_os("EMAIL");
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
        if config_only && email.is_none() {
            identity_hint(author, purpose);
            return Err(Error::invalid("no email was given and auto-detection is disabled"));
        }
        let needs_name = name.is_none() || (purpose == Purpose::Reflog && name == Some(b""));
        let account = if !config_only && (needs_name || email.is_none()) {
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
                if account.is_none() && purpose != Purpose::Reflog {
                    return Err(Error::invalid("missing identity email"));
                }
                default_email = account_email(login, purpose, author)?;
                &default_email
            }
        };
        if name.is_empty() && purpose != Purpose::Reflog {
            if n.is_none() {
                identity_hint(author, purpose);
            }
            return Err(Error::invalid(format!(
                "empty ident name (for <{}>) not allowed",
                String::from_utf8_lossy(email)
            )));
        }
        let mut out = Vec::new();
        append(&mut out, name);
        if out.is_empty() && purpose != Purpose::Reflog {
            return Err(Error::invalid(format!(
                "name consists only of disallowed characters: {}",
                String::from_utf8_lossy(name)
            )));
        }
        out.extend_from_slice(b" <");
        append(&mut out, email);
        out.push(b'>');
        if purpose == Purpose::WithoutDate {
            return Ok(out);
        }
        out.push(b' ');
        let d = env::var_os(format!("GIT_{role}_DATE"));
        let text = d.as_deref().unwrap_or_default().to_str().ok_or_else(|| Error::invalid("invalid identity date"))?;
        out.extend_from_slice(date::parse(text)?.as_bytes());
        Ok(out)
    }
}
