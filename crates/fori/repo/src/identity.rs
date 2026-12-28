use crate::{Config, date};
use fori_core::{Error, Result};
use std::{env, os::unix::ffi::OsStrExt};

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
            .or_else(|| self.get("user.name"))
            .ok_or_else(|| Error::invalid("missing identity name"))?;
        let email = e
            .as_deref()
            .map(OsStrExt::as_bytes)
            .or_else(|| self.get(email_key).filter(|s| !s.is_empty()))
            .or_else(|| self.get("user.email"))
            .or_else(|| fallback.as_deref().map(OsStrExt::as_bytes).filter(|s| !s.is_empty() && !config_only))
            .ok_or_else(|| Error::invalid("missing identity email"))?;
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
