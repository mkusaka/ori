use super::{
    Options,
    hunk::{self, Hunk},
};
use crate::hash_object::unquote;
use fori_core::{Error, RepoPath, Result};

#[derive(Default)]
pub(super) struct Patch<'a> {
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub rename: bool,
    pub score: usize,
    pub copy: bool,
    pub hunks: Vec<Hunk<'a>>,
    pub index: Option<(&'a [u8], &'a [u8])>,
    pub binary: Option<super::binary::Binary>,
}
impl Patch<'_> {
    pub(super) fn name(&self) -> Result<&[u8]> {
        self.new.as_deref().or(self.old.as_deref()).ok_or_else(bad)
    }
}
fn bad() -> Error {
    Error::invalid("invalid patch header")
}
fn line(data: &[u8]) -> (&[u8], &[u8]) {
    let Some(n) = data.iter().position(|&b| b == b'\n') else { return (data, b"") };
    let (s, tail) = data.split_at(n);
    (s, tail.strip_prefix(b"\n").unwrap_or_default())
}
fn path(value: &[u8], options: &Options, extended: bool) -> Result<Vec<u8>> {
    let mut decoded = Vec::new();
    let mut name = unquote(value, &mut decoded)?;
    let strip = options.strip.saturating_sub(usize::from(extended));
    for _ in 0..strip {
        let n = name.iter().position(|&b| b == b'/').ok_or_else(bad)?;
        name = name.get(n + 1..).ok_or_else(bad)?;
    }
    RepoPath::new(name)?;
    let mut result = options.directory.clone();
    if !result.is_empty() && !result.ends_with(b"/") {
        result.push(b'/');
    }
    result.extend_from_slice(name);
    RepoPath::new(&result)?;
    Ok(result)
}
fn side(value: &[u8], options: &Options) -> Result<Option<Vec<u8>>> {
    let value = value.split(|&c| c == b'\t').next().ok_or_else(bad)?;
    if value == b"/dev/null" { Ok(None) } else { path(value, options, false).map(Some) }
}
fn same_name(header: &[u8], options: &Options) -> Result<Vec<u8>> {
    // Without ---/+++ (e.g. chmod), the two unquoted names may contain
    // spaces. Only accept a split that gives the same stripped path.
    if header.starts_with(b"\"") {
        let mut escape = false;
        for (n, &c) in header.iter().enumerate().skip(1) {
            if escape {
                escape = false;
                continue;
            }
            if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                let (a, b) = header.split_at(n + 1);
                let a = path(a, options, false)?;
                let b = path(b.strip_prefix(b" ").ok_or_else(bad)?, options, false)?;
                if a == b {
                    return Ok(a);
                }
                return Err(bad());
            }
        }
        return Err(bad());
    }
    // Prefixes normally have equal length; also allow differing custom prefixes.
    let middle = header.len() / 2;
    let mut splits = header.iter().enumerate().filter(|(_, c)| **c == b' ').map(|(i, _)| i);
    let usual = header.get(middle).filter(|&&c| c == b' ').map(|_| middle);
    for at in usual.into_iter().chain(splits.by_ref().take(64)) {
        let (a, b) = header.split_at(at);
        let Some(b) = b.strip_prefix(b" ") else { continue };
        if let (Ok(a), Ok(b)) = (path(a, options, false), path(b, options, false))
            && a == b
        {
            return Ok(a);
        }
    }
    Err(bad())
}
fn mode(value: &[u8]) -> Result<u32> {
    let mode = std::str::from_utf8(value).ok().and_then(|s| u32::from_str_radix(s, 8).ok()).ok_or_else(bad)?;
    match mode {
        0o100644 | 0o100755 => Ok(mode),
        0o120000 | 0o160000 => Err(Error::unsupported("patch for symbolic link or submodule")),
        _ => Err(bad()),
    }
}
fn extended<'a>(patch: &mut Patch<'a>, s: &'a [u8], opts: &Options) -> Result<bool> {
    if let Some(v) = s.strip_prefix(b"old mode ") {
        patch.before = Some(mode(v)?);
    } else if let Some(v) = s.strip_prefix(b"new mode ") {
        patch.after = Some(mode(v)?);
    } else if let Some(v) = s.strip_prefix(b"new file mode ") {
        patch.before = Some(0);
        patch.after = Some(mode(v)?);
    } else if let Some(v) = s.strip_prefix(b"deleted file mode ") {
        patch.before = Some(mode(v)?);
        patch.after = Some(0);
    } else if let Some(v) = s.strip_prefix(b"rename from ").or_else(|| s.strip_prefix(b"copy from ")) {
        patch.copy = s.starts_with(b"copy ");
        patch.rename = !patch.copy;
        patch.old = Some(path(v, opts, true)?);
    } else if let Some(v) = s.strip_prefix(b"rename to ").or_else(|| s.strip_prefix(b"copy to ")) {
        patch.new = Some(path(v, opts, true)?);
    } else if let Some(v) = s.strip_prefix(b"index ") {
        let mut fields = v.split(|&c| c == b' ');
        let ids = fields.next().ok_or_else(bad)?;
        let at = ids.windows(2).position(|s| s == b"..").ok_or_else(bad)?;
        let (a, b) = ids.split_at(at);
        let b = b.strip_prefix(b"..").ok_or_else(bad)?;
        if [a, b].iter().any(|s| s.is_empty() || s.len() > 64 || !s.iter().all(u8::is_ascii_hexdigit)) {
            return Err(bad());
        }
        patch.index = Some((a, b));
        if let Some(v) = fields.next() {
            patch.before = Some(mode(v)?);
        }
    } else if let Some(score) = s.strip_prefix(b"similarity index ").or_else(|| s.strip_prefix(b"dissimilarity index "))
    {
        patch.score = crate::revision::number(score.strip_suffix(b"%").ok_or_else(bad)?)?;
        if patch.score > 100 {
            return Err(bad());
        }
    } else {
        return Ok(false);
    }
    Ok(true)
}
fn finish(p: &mut Patch<'_>, header: Option<&[u8]>, opts: &Options) -> Result<()> {
    if p.old.is_none() && p.new.is_none() {
        let name = same_name(header.ok_or_else(bad)?, opts)?;
        if p.before != Some(0) {
            p.old = Some(name.clone());
        }
        if p.after != Some(0) {
            p.new = Some(name);
        }
    }
    if (p.rename || p.copy) && (p.old.is_none() || p.new.is_none()) {
        return Err(bad());
    }
    if !p.rename && !p.copy && p.old.is_some() && p.new.is_some() && p.old != p.new {
        return Err(Error::unsupported("different paths without rename"));
    }
    if p.hunks.is_empty() && p.binary.is_none() && !p.rename && !p.copy && p.after.is_none() {
        return Err(bad());
    }
    if opts.reverse {
        if p.copy {
            return Err(Error::unsupported("reverse copy"));
        }
        std::mem::swap(&mut p.old, &mut p.new);
        std::mem::swap(&mut p.before, &mut p.after);
        p.index = p.index.map(|(a, b)| (b, a));
    }
    p.name()?;
    Ok(())
}
pub(super) fn parse<'a>(mut input: &'a [u8], opts: &Options) -> Result<Vec<Patch<'a>>> {
    let mut patches = Vec::new();
    while !input.is_empty() {
        let (first, rest) = line(input);
        let header = first.strip_prefix(b"diff --git ");
        if header.is_none() && !(first.starts_with(b"--- ") && rest.starts_with(b"+++ ")) {
            if first.starts_with(b"@@ -") {
                return Err(bad());
            }
            input = rest;
            continue;
        }
        let mut p = Patch::default();
        if header.is_some() {
            input = rest;
            while !input.is_empty() {
                let (s, tail) = line(input);
                if !extended(&mut p, s, opts)? {
                    break;
                }
                input = tail;
            }
        }
        if input.starts_with(b"GIT binary patch") || input.starts_with(b"Binary files ") {
            p.binary = Some(super::binary::Binary::parse(&mut input, opts.reverse)?);
            finish(&mut p, header, opts)?;
            patches.push(p);
            continue;
        }
        if let Some(rest) = input.strip_prefix(b"--- ") {
            let (a, rest) = line(rest);
            let (b, rest) = line(rest.strip_prefix(b"+++ ").ok_or_else(bad)?);
            let old = side(a, opts)?;
            let new = side(b, opts)?;
            if p.old.is_some() && p.old != old || p.new.is_some() && p.new != new || old.is_none() && new.is_none() {
                return Err(bad());
            }
            p.old = old;
            p.new = new;
            input = rest;
            while input.starts_with(b"@@ ") {
                p.hunks.push(hunk::parse(&mut input, opts.reverse, opts.recount)?);
            }
        }
        finish(&mut p, header, opts)?;
        patches.push(p);
    }
    if patches.is_empty() {
        return Err(Error::invalid("No valid patches in input (allow with --allow-empty)"));
    }
    Ok(patches)
}
