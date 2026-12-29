use super::Person;
use crate::Context;
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

#[derive(Default)]
pub(crate) struct Map {
    bytes: Vec<u8>,
    rules: Vec<Rule>,
    heads: Vec<Option<usize>>,
}
struct Rule {
    old_name: std::ops::Range<usize>,
    old_email: std::ops::Range<usize>,
    name: std::ops::Range<usize>,
    email: std::ops::Range<usize>,
    previous: Option<usize>,
}
// Index by length and first byte, leaving the full case-insensitive
// comparison to the few candidates in the bucket. Latest rule wins.
fn bucket(email: &[u8]) -> usize {
    (email.len().wrapping_mul(31) ^ usize::from(email.first().map_or(0, u8::to_ascii_lowercase))) & 255
}
fn address(s: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (name, rest) = s.split_at(s.iter().position(|&b| b == b'<')?);
    let rest = rest.strip_prefix(b"<")?;
    let (email, tail) = rest.split_at(rest.iter().position(|&b| b == b'>')?);
    Some((name.trim_ascii(), email, tail.strip_prefix(b">")?))
}
impl Map {
    pub(crate) fn load(&mut self, ctx: &Context<'_>) -> Result<()> {
        let root = ctx.repo.layout.worktree.as_deref();
        if let Some(dir) = root {
            self.file(&dir.join(".mailmap"), false)?;
        }
        let default = root.is_none().then_some(b"HEAD:.mailmap".as_slice());
        if let Some(name) = ctx.repo.config.get("mailmap.blob").or(default) {
            match ctx.repo.layout.format {
                Format::Sha1 => self.blob::<Sha1>(ctx, name)?,
                Format::Sha256 => self.blob::<Sha256>(ctx, name)?,
            }
        }
        if let Some(file) = ctx.repo.config.get("mailmap.file") {
            let base = root.unwrap_or(&ctx.cwd);
            let path = if let Some(relative) = file.strip_prefix(b"~/")
                && let Some(home) = std::env::var_os("HOME")
            {
                Path::new(&home).join(OsStr::from_bytes(relative))
            } else {
                base.join(OsStr::from_bytes(file))
            };
            self.file(&path, true)?;
        }
        Ok(())
    }
    fn blob<H: HashKind>(&mut self, ctx: &Context<'_>, name: &[u8]) -> Result<()> {
        let Ok(rev) = crate::revision::resolve::<H>(ctx, name) else { return Ok(()) };
        let mut data = Vec::new();
        if ctx.objects::<H>()?.read(&rev.id, &mut data)? == ObjectKind::Blob {
            self.parse(data);
        } else {
            eprintln!("error: mailmap is not a blob: {}", String::from_utf8_lossy(name));
        }
        Ok(())
    }
    fn file(&mut self, path: &Path, follow: bool) -> Result<()> {
        match if follow { path.metadata() } else { path.symlink_metadata() } {
            Ok(meta) if !meta.is_file() => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io("inspect mailmap", path, e)),
            _ => {}
        }
        let bytes = std::fs::read(path).map_err(|e| Error::io("read mailmap", path, e))?;
        self.parse(bytes);
        Ok(())
    }
    fn parse(&mut self, bytes: Vec<u8>) {
        let start = self.bytes.len();
        if start == 0 {
            self.bytes = bytes;
        } else {
            self.bytes.extend(bytes);
        }
        let Some(input) = self.bytes.get(start..) else { return };
        self.heads.resize(256, None);
        self.rules.reserve(input.len() / 64);
        // Keep file storage rather than allocating four strings per rule.
        let span = |field: &[u8]| {
            if field.is_empty() {
                return 0..0;
            }
            let at = field.as_ptr().addr().saturating_sub(self.bytes.as_ptr().addr());
            at..at.saturating_add(field.len())
        };
        for line in input.split(|&b| b == b'\n') {
            let line = line.split(|&b| b == b'#').next().unwrap_or_default();
            let Some((name, email, rest)) = address(line) else { continue };
            let (old_name, old_email, email) = match address(rest) {
                Some((old, addr, _)) => (old, addr, email),
                None => (b"".as_slice(), email, b"".as_slice()),
            };
            let Some(head) = self.heads.get_mut(bucket(old_email)) else { continue };
            self.rules.push(Rule {
                old_name: span(old_name),
                old_email: span(old_email),
                name: span(name),
                email: span(email),
                previous: head.replace(self.rules.len()),
            });
        }
    }
    pub(crate) fn apply<'a>(&'a self, p: Person<'a>) -> Person<'a> {
        let mut result = p;
        let field = |span: &std::ops::Range<usize>| self.bytes.get(span.clone()).unwrap_or_default();
        let mut next = self.heads.get(bucket(p.email)).copied().flatten();
        while let Some(rule) = next.and_then(|i| self.rules.get(i)) {
            next = rule.previous;
            if !field(&rule.old_email).eq_ignore_ascii_case(p.email)
                || !rule.old_name.is_empty() && !field(&rule.old_name).eq_ignore_ascii_case(p.name)
            {
                continue;
            }
            if !rule.name.is_empty() {
                result.name = field(&rule.name);
            }
            if !rule.email.is_empty() {
                result.email = field(&rule.email);
            }
            break;
        }
        result
    }
}
