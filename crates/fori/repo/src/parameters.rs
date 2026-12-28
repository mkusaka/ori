use crate::{Config, Scope, Source};
use fori_core::{Error, Result};
use std::{env, ffi::OsString, os::unix::ffi::OsStrExt};

fn invalid() -> Error {
    Error::invalid("invalid command configuration")
}
fn quoted(input: &mut &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let rest = input.strip_prefix(b"'").ok_or_else(invalid)?;
        let (text, tail) = rest.split_at(memchr::memchr(b'\'', rest).ok_or_else(invalid)?);
        out.extend_from_slice(text);
        *input = tail.strip_prefix(b"'").ok_or_else(invalid)?;
        match input {
            [b'\\', c @ (b'!' | b'\''), rest @ ..] => {
                out.push(*c);
                *input = rest
            }
            _ => return Ok(out),
        }
    }
}
fn pair(c: &mut Config, id: usize, key: &[u8], value: Option<&[u8]>) -> Result<()> {
    let mut key = key.to_vec();
    let first = memchr::memchr(b'.', &key).ok_or_else(invalid)?;
    let last = memchr::memrchr(b'.', &key).ok_or_else(invalid)?;
    if first == 0 || !key.get(last + 1).is_some_and(u8::is_ascii_alphabetic) {
        return Err(invalid());
    }
    for (i, b) in key.iter_mut().enumerate() {
        if i < first || i > last {
            if !b.is_ascii_alphanumeric() && *b != b'-' {
                return Err(invalid());
            }
            b.make_ascii_lowercase()
        } else if *b == b'\n' {
            return Err(invalid());
        }
    }
    c.push(id, &key, value);
    Ok(())
}
fn assignment(c: &mut Config, id: usize, arg: &[u8]) -> Result<()> {
    let mut parts = arg.splitn(2, |b| *b == b'=');
    pair(c, id, parts.next().ok_or_else(invalid)?, parts.next())
}
fn parameters(c: &mut Config, id: usize, mut input: &[u8]) -> Result<()> {
    while !input.is_empty() {
        let key = quoted(&mut input)?;
        if let Some(rest) = input.strip_prefix(b"=") {
            input = rest;
            let value = if input.starts_with(b"'") { Some(quoted(&mut input)?) } else { None };
            pair(c, id, &key, value.as_deref())?
        } else {
            assignment(c, id, &key)?
        }
        if input.first().is_some_and(|b| !b.is_ascii_whitespace()) {
            return Err(invalid());
        }
        input = input.trim_ascii_start();
    }
    Ok(())
}
pub(crate) fn command(args: &[OsString]) -> Result<Config> {
    let mut c = Config::default();
    let id = c.source(Source { scope: Scope::Command, file: None });
    if let Some(count) = env::var_os("GIT_CONFIG_COUNT").filter(|v| !v.is_empty()) {
        let n = count.to_str().ok_or_else(invalid)?.trim_ascii_start().parse::<i32>().map_err(|_| invalid())?;
        if n < 0 {
            return Err(invalid());
        }
        for i in 0..n {
            let k = env::var_os(format!("GIT_CONFIG_KEY_{i}")).ok_or_else(invalid)?;
            let v = env::var_os(format!("GIT_CONFIG_VALUE_{i}")).ok_or_else(invalid)?;
            pair(&mut c, id, k.as_bytes(), Some(v.as_bytes()))?
        }
    }
    if let Some(v) = env::var_os("GIT_CONFIG_PARAMETERS") {
        parameters(&mut c, id, v.as_bytes())?
    }
    for arg in args {
        assignment(&mut c, id, arg.as_bytes())?
    }
    Ok(c)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed() -> Result<()> {
        let mut c = Config::default();
        let id = c.source(Source { scope: Scope::Command, file: None });
        parameters(&mut c, id, br"'A.B=old' 'a.b'='it'\''s' 'a.c'= 'a.d'='' 'remote.A=B.URL'='test'")?;
        assert_eq!(c.get("a.b"), Some(b"it's".as_slice()));
        assert_eq!(c.raw("a.c"), Some(None));
        assert_eq!(c.get("a.d"), Some(b"".as_slice()));
        assert_eq!(c.get("remote.A=B.url"), Some(b"test".as_slice()));
        Ok(())
    }
}
