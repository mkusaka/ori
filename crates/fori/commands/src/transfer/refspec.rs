//! A refspec binds at most one wildcard. Captures may include slashes, but the
//! substituted destination must still be a valid reference in its own right.
use fori_core::{Error, Format, Result};
use fori_refs::RefName;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Normal,
    Force,
    Exclude,
}

#[derive(Clone, Copy)]
pub(crate) struct Spec<'a> {
    pub mode: Mode,
    pub source: &'a [u8],
    pub destination: Option<&'a [u8]>,
}

fn parts(pattern: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut parts = pattern.splitn(2, |&b| b == b'*');
    Some((parts.next()?, parts.next()?))
}

fn capture<'a>(pattern: &[u8], name: &'a [u8]) -> Option<&'a [u8]> {
    match parts(pattern) {
        Some((left, right)) => name.strip_prefix(left)?.strip_suffix(right),
        None => (pattern == name).then_some(&[]),
    }
}

fn check(name: &[u8]) -> Result<()> {
    if name.contains(&b'*') {
        if name.contains(&b'/') {
            RefName::check_pattern(name)
        } else {
            RefName::check_pattern(&[b"refs/", name].concat())
        }
    } else {
        RefName::new(name).map(|_| ())
    }
}

pub(crate) fn diagnostic_name(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).chars().map(|c| if c.is_ascii_control() { '?' } else { c }).collect()
}

pub(crate) fn invalid(raw: &[u8]) -> Error {
    Error::invalid(format!("invalid refspec '{}'", diagnostic_name(raw)))
}

pub(crate) fn check_push(raw: &[u8]) -> Result<()> {
    check_push_in(raw, None)
}

/// A push source paired with an explicit destination can be a revision
/// expression. Wildcards must instead map a reference pattern to a pattern.
pub(crate) fn check_push_in(raw: &[u8], format: Option<Format>) -> Result<()> {
    if raw.starts_with(b"^") {
        return Spec::fetch_in(raw, format).map(|_| ());
    }
    let rest = raw.strip_prefix(b"+").unwrap_or(raw);
    if rest == b":" {
        return Ok(());
    }
    let mut parts = rest.rsplitn(2, |&b| b == b':');
    let dst = parts.next().unwrap_or_default();
    let src = parts.next();
    if dst.is_empty() || rest == b"::" {
        return Err(Error::invalid("invalid push destination"));
    }
    if src.is_none() && dst == b"@" {
        return Ok(());
    }
    check(dst)?;
    if let Some(src) = src {
        if src.contains(&b'*') != dst.contains(&b'*') {
            return Err(Error::invalid("unpaired push wildcard"));
        }
        if src.contains(&b'*') {
            check(src)?;
        }
    }
    Ok(())
}

impl<'a> Spec<'a> {
    pub(crate) fn fetch(raw: &'a [u8]) -> Result<Self> {
        Self::fetch_in(raw, None)
    }

    pub(crate) fn fetch_in(raw: &'a [u8], format: Option<Format>) -> Result<Self> {
        let (mode, rest) = match raw {
            [b'+', rest @ ..] => (Mode::Force, rest),
            [b'^', rest @ ..] => (Mode::Exclude, rest),
            _ => (Mode::Normal, raw),
        };
        let mut fields = rest.splitn(2, |&b| b == b':');
        let source = fields.next().unwrap_or_default();
        let destination = fields.next();
        if mode == Mode::Exclude {
            // A hex name of the other width is a ref, not an exact object ID.
            // Callers without repository context conservatively reject both.
            let full_width = match format {
                Some(Format::Sha1) => source.len() == 40,
                Some(Format::Sha256) => source.len() == 64,
                None => matches!(source.len(), 40 | 64),
            };
            if source.is_empty() || destination.is_some() || full_width && source.iter().all(u8::is_ascii_hexdigit) {
                return Err(Error::invalid("invalid negative fetch refspec"));
            }
        } else if source.contains(&b'*') != destination.is_some_and(|d| d.contains(&b'*')) {
            return Err(Error::invalid("unpaired wildcard in fetch refspec"));
        }
        let source = if source.is_empty() || source == b"@" { b"HEAD" } else { source };
        let destination = destination.filter(|name| !name.is_empty());
        check(source)?;
        if let Some(name) = destination {
            check(name)?;
        }
        Ok(Self { mode, source, destination })
    }

    pub(crate) fn wildcard(self) -> bool {
        self.source.contains(&b'*')
    }

    pub(crate) fn matches(self, name: &[u8]) -> bool {
        capture(self.source, name).is_some()
    }

    pub(crate) fn mapped(self, name: &[u8]) -> Result<Option<Vec<u8>>> {
        if self.destination.is_none() || !self.matches(name) {
            return Ok(None);
        }
        let mut out = Vec::new();
        self.expand(name, &mut out)?;
        Ok(Some(out))
    }

    /// `out` is reused across remote rows. A shorthand source may already
    /// have been disambiguated by the caller before mapping.
    pub(crate) fn expand(self, name: &[u8], out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        let Some(dst) = self.destination else { return Ok(()) };
        if !dst.starts_with(b"refs/") {
            if dst.starts_with(b"heads/") || dst.starts_with(b"tags/") || dst.starts_with(b"remotes/") {
                out.extend_from_slice(b"refs/");
            } else {
                out.extend_from_slice(b"refs/heads/");
            }
        }
        self.expand_pattern(name, out)?;
        RefName::qualified(out)?;
        Ok(())
    }

    /// Append the literal substitution. Only fetch supplies a default namespace.
    pub(crate) fn expand_pattern(self, name: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let dst = self.destination.ok_or_else(|| Error::invalid("missing refspec destination"))?;
        if let Some((left, right)) = parts(dst) {
            let middle = capture(self.source, name).ok_or_else(|| Error::invalid("source does not match refspec"))?;
            out.extend_from_slice(left);
            out.extend_from_slice(middle);
            out.extend_from_slice(right);
        } else {
            out.extend_from_slice(dst);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_and_validate() -> Result<()> {
        let spec = Spec::fetch(b"+refs/heads/t-*-dev:refs/remotes/up/*")?;
        assert_eq!(spec.mode, Mode::Force);
        let mut out = Vec::new();
        spec.expand(b"refs/heads/t-a/b-dev", &mut out)?;
        assert_eq!(out, b"refs/remotes/up/a/b");
        assert!(spec.expand(b"refs/heads/t-.bad-dev", &mut out).is_err());
        let short = Spec::fetch(b"refs/heads/*:tags/*")?;
        short.expand(b"refs/heads/a/b", &mut out)?;
        assert_eq!(out, b"refs/tags/a/b");
        out.clear();
        short.expand_pattern(b"refs/heads/a/b", &mut out)?;
        assert_eq!(out, b"tags/a/b");
        assert!(Spec::fetch(b"^refs/heads/private/*")?.matches(b"refs/heads/private/x"));
        for spec in [b"^".as_slice(), b"^a:", b"*:main", b"main:*", b"a*:b**", b"a:../x", b"refs/*"] {
            assert!(Spec::fetch(spec).is_err());
        }
        Ok(())
    }
}
