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
fn account_email(user: &User) -> Result<Vec<u8>> {
    let mut email = user.name.as_bytes().to_vec();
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
    let host = gethostname().map_err(|_| Error::invalid("missing identity hostname"))?;
    if !host.as_bytes().contains(&b'.') {
        return Err(Error::invalid("missing identity email"));
    }
    email.extend_from_slice(host.as_bytes());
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
        self.ident("AUTHOR", "author.name", "author.email")
    }
    pub fn committer(&self) -> Result<Vec<u8>> {
        self.ident("COMMITTER", "committer.name", "committer.email")
    }
    fn ident(&self, role: &str, name_key: &str, email_key: &str) -> Result<Vec<u8>> {
        let config_only = self.boolean("user.useconfigonly", false)?;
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
        let account = if !config_only && (name.is_none() || email.is_none()) {
            User::from_uid(Uid::current()).map_err(|_| Error::invalid("cannot read identity account"))?
        } else {
            None
        };
        let default_name;
        let default_email;
        let name = match name {
            Some(name) => name,
            None => {
                default_name = account_name(account.as_ref().ok_or_else(|| Error::invalid("missing identity name"))?);
                &default_name
            }
        };
        let email = match email {
            Some(email) => email,
            None => {
                default_email =
                    account_email(account.as_ref().ok_or_else(|| Error::invalid("missing identity email"))?)?;
                &default_email
            }
        };
        let mut out = Vec::new();
        append(&mut out, name);
        if out.is_empty() {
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
