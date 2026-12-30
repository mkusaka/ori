use super::{
    Options,
    hunk::{self, Hunk},
};
use crate::hash_object::unquote;
use fori_core::{Error, RepoPath, Result};

#[derive(Default)]
pub(super) struct Patch<'a> {
    pub source: &'a [u8],
    pub input: &'a [u8],
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub rename: bool,
    pub may_create: bool,
    pub score: usize,
    pub copy: bool,
    pub hunks: Vec<Hunk<'a>>,
    pub index: Option<(&'a [u8], &'a [u8])>,
    pub binary: Option<super::binary::Binary>,
}
impl Patch<'_> {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.old.iter().chain(self.new.iter().filter(|_| self.old != self.new))
    }
    pub(super) fn progress(&self, out: &mut Vec<u8>, prefix: &[u8], suffix: &[u8], quote: bool) {
        out.extend_from_slice(prefix);
        for (i, name) in self.paths().enumerate() {
            if i != 0 {
                out.extend_from_slice(b" => ");
            }
            fori_diff::quote_path(out, name, quote);
        }
        out.extend_from_slice(suffix);
    }
    pub(super) fn link_source(&self) -> bool {
        // Exact renames and copies normally have no mode header.
        self.before == Some(0o120000) || self.before.is_none() && (self.rename || self.copy)
    }
    pub(super) fn gitlink(&self) -> bool {
        self.before == Some(0o160000) || self.after == Some(0o160000)
    }
    pub(super) fn simple_gitlink(&self) -> bool {
        !self.copy
            && !self.rename
            && self.binary.is_none()
            && matches!(self.hunks.as_slice(), [h] if h.removed == usize::from(self.old.is_some()) && h.added == usize::from(self.new.is_some()) && h.lines.len() == h.removed + h.added)
    }
    pub(super) fn link_id<H: fori_core::HashKind>(&self, old: bool) -> Result<fori_core::Id<H>> {
        use super::hunk::Kind;
        let [hunk] = self.hunks.as_slice() else { return Err(bad()) };
        let (a, b) = self.index.ok_or_else(bad)?;
        let (kind, prefix) = if old { (Kind::Remove, a) } else { (Kind::Add, b) };
        let hex = hunk
            .lines
            .iter()
            .find(|l| l.kind == kind)
            .and_then(|l| l.bytes.strip_prefix(b"Subproject commit "))
            .and_then(|s| s.strip_suffix(b"\n"))
            .filter(|s| s.starts_with(prefix))
            .ok_or_else(bad)?;
        let id = fori_core::Id::<H>::from_hex(hex).ok_or_else(bad)?;
        if id == fori_core::Id::null() {
            return Err(bad());
        }
        Ok(id)
    }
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
    // Traditional diff can quote just a prefix ("a/"sub/file). A partial
    // quotation is literal input, not a complete Git C-quoted path.
    let mut name =
        if value.starts_with(b"\"") && !value.ends_with(b"\"") { value } else { unquote(value, &mut decoded)? };
    let strip = options.strip.saturating_sub(usize::from(extended));
    for _ in 0..strip {
        let n = name.iter().position(|&b| b == b'/').ok_or_else(|| {
            Error::invalid(format!(
                "git diff header lacks filename information when removing {} leading pathname components",
                options.strip
            ))
        })?;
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
// A mailer may have expanded the separator tab. Require the whole
// timestamp shape before taking anything away from a spaced filename.
fn traditional(marker: &[u8]) -> (&[u8], &[u8]) {
    if let Some(tab) = marker.iter().rposition(|&c| c == b'\t') {
        let (name, stamp) = marker.split_at(tab);
        return (name, stamp.trim_ascii_start());
    }
    let mut fields = marker.rsplitn(4, |&c| c == b' ');
    let (Some(zone), Some(clock), Some(date), Some(name)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return (marker, b"");
    };
    let matches = |value: &[u8], pattern: &[u8]| {
        value.len() == pattern.len()
            && value.iter().zip(pattern).all(|(&v, &p)| if p == b'#' { v.is_ascii_digit() } else { v == p })
    };
    let [b'+' | b'-', offset @ ..] = zone else { return (marker, b"") };
    let mut time = clock.splitn(2, |&c| c == b'.');
    if !(matches(offset, b"####") || matches(offset, b"##:##"))
        || !matches(date, b"####-##-##")
        || !matches(time.next().unwrap_or_default(), b"##:##:##")
        || time.next().is_some_and(|digits| digits.is_empty() || !digits.iter().all(u8::is_ascii_digit))
    {
        return (marker, b"");
    }
    (name.trim_ascii_end(), marker.get(name.len()..).unwrap_or_default().trim_ascii_start())
}

// GNU diff -N marks an absent file with the Unix epoch in the local zone.
fn epoch(stamp: &[u8]) -> bool {
    let (base, time) = if let Some(t) = stamp.strip_prefix(b"1969-12-31 ") {
        (1440, t)
    } else if let Some(t) = stamp.strip_prefix(b"1970-01-01 ") {
        (0, t)
    } else {
        return false;
    };
    let [h, i, b':', m, n, b':', b'0', b'0', rest @ ..] = time else { return false };
    let mut fields = rest.split(|&b| b == b' ');
    match fields.next() {
        Some([]) => (),
        Some([b'.', digits @ ..]) if !digits.is_empty() && digits.iter().all(|&b| b == b'0') => (),
        _ => return false,
    }
    let (sign, a, b, c, d) = match fields.next() {
        Some([sign, a, b, c, d] | [sign, a, b, b':', c, d]) => (sign, a, b, c, d),
        _ => return false,
    };
    if fields.next().is_some() || !matches!(sign, b'+' | b'-') {
        return false;
    }
    let minutes = |&a: &u8, &b: &u8, &c: &u8, &d: &u8| {
        if ![a, b, c, d].iter().all(u8::is_ascii_digit) || a > b'2' || c > b'5' {
            return None;
        }
        Some(i32::from((a - b'0') * 10 + b - b'0') * 60 + i32::from((c - b'0') * 10 + d - b'0'))
    };
    matches!((minutes(h,i,m,n), minutes(a,b,c,d)), (Some(local), Some(zone)) if local - base == if *sign == b'-' { -zone } else { zone })
}
fn side(value: &[u8], options: &Options) -> Result<Option<Vec<u8>>> {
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
    let invalid = || Error::invalid(format!("invalid mode: {}", String::from_utf8_lossy(value)));
    let mode = std::str::from_utf8(value).ok().and_then(|s| u32::from_str_radix(s, 8).ok()).ok_or_else(invalid)?;
    match mode & !0o7777 {
        0o100000 => Ok(if mode & 0o100 != 0 { 0o100755 } else { 0o100644 }),
        0o120000 => Ok(0o120000),
        0o160000 => Ok(0o160000),
        _ => Err(invalid()),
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
    if (p.before == Some(0o120000) || p.after == Some(0o120000)) && opts.three {
        return Err(Error::unsupported("three-way patch for symbolic link"));
    }
    if p.old.is_none() && p.new.is_none() {
        let name = same_name(header.ok_or_else(bad)?, opts)?;
        if p.before != Some(0) {
            p.old = Some(name.clone());
        }
        if p.after != Some(0) {
            p.new = Some(name);
        }
    }
    if (p.rename || p.copy) && (p.old.is_none() || p.new.is_none() || p.before == Some(0) || p.after == Some(0)) {
        return Err(bad());
    }
    if p.hunks.is_empty() && p.binary.is_none() && !p.rename && !p.copy && p.after.is_none() {
        return Err(bad());
    }
    if opts.reverse {
        if p.copy {
            return Err(Error::unsupported("reverse copy"));
        }
        std::mem::swap(&mut p.old, &mut p.new);
        // An index-line mode is an expectation, not a chmod. Reversing
        // the patch must not turn it into an explicit destination mode.
        if p.after.is_some() {
            std::mem::swap(&mut p.before, &mut p.after);
        }
        p.index = p.index.map(|(a, b)| (b, a));
    }
    p.name()?;
    Ok(())
}
pub(super) fn parse<'a>(input: &'a [u8], opts: &Options) -> Result<Vec<Patch<'a>>> {
    named(input, opts, b"<stdin>")
}
pub(super) fn named<'a>(mut input: &'a [u8], opts: &Options, source: &'a [u8]) -> Result<Vec<Patch<'a>>> {
    let original = input;
    // Compute line numbers on the error path only. All slices here are
    // unconsumed suffixes of this particular input, not patch line counts.
    let at = |rest: &[u8]| {
        let prefix = original.get(..original.len().saturating_sub(rest.len())).unwrap_or_default();
        let number = prefix.iter().filter(|&&b| b == b'\n').count() + 1;
        format!("{}:{number}", String::from_utf8_lossy(source))
    };
    let mut patches = Vec::new();
    while !input.is_empty() {
        let header_start = input;
        let (first, rest) = line(input);
        // CRLF transport affects the headers, but a hunk's CR is file data under --keep-cr.
        let crlf = first.ends_with(b"\r");
        let metadata = |line: &'a [u8]| if crlf { line.strip_suffix(b"\r").unwrap_or(line) } else { line };
        let header = metadata(first).strip_prefix(b"diff --git ");
        if header.is_none() && !(first.starts_with(b"--- ") && rest.starts_with(b"+++ ")) {
            if first.starts_with(b"@@ -") {
                return Err(Error::invalid(format!(
                    "patch fragment without header at {}: {}",
                    at(input),
                    String::from_utf8_lossy(first)
                )));
            }
            input = rest;
            continue;
        }
        let mut p = Patch { source, input: original, ..Patch::default() };
        if header.is_some() {
            input = rest;
            while !input.is_empty() {
                let (s, tail) = line(input);
                let recognized = extended(&mut p, metadata(s), opts).map_err(|e| {
                    if let fori_core::Reason::Invalid(msg) = e.reason()
                        && let Some(mode) = msg.strip_prefix("invalid mode: ")
                    {
                        Error::invalid(format!("invalid mode at {}: {mode}\n", at(input)))
                    } else {
                        e
                    }
                })?;
                if !recognized {
                    break;
                }
                input = tail;
            }
        }
        if header.is_some() && input.starts_with(b"+++ ") {
            return Err(Error::invalid(format!("git diff header lacks filename information at {}", at(line(input).1))));
        }
        if input.starts_with(b"GIT binary patch") || input.starts_with(b"Binary files ") {
            let missing = if patches.is_empty() && !opts.allow_empty {
                "\nerror: No valid patches in input (allow with \"--allow-empty\")"
            } else {
                ""
            };
            if let Some(block) = input.strip_prefix(b"GIT binary patch\n")
                && !block.starts_with(b"literal ")
                && !block.starts_with(b"delta ")
            {
                return Err(Error::invalid(format!("unrecognized binary patch at {}{missing}", at(input))));
            }
            p.binary = Some(super::binary::Binary::parse(&mut input, opts.reverse).map_err(|error| {
                if matches!(error.reason(), fori_core::Reason::Invalid(_)) {
                    let mut number = original.split_inclusive(|&b| b == b'\n').count() + 1;
                    if input.contains(&b'\n') {
                        number -= input.split_inclusive(|&b| b == b'\n').count();
                    }
                    Error::invalid(format!(
                        "corrupt binary patch at {}:{number}: {}{missing}",
                        String::from_utf8_lossy(source),
                        String::from_utf8_lossy(line(input).0)
                    ))
                } else {
                    error
                }
            })?);
            finish(&mut p, header, opts)?;
            patches.push(p);
            continue;
        }
        if header.is_some() && input.len() == rest.len() && !input.starts_with(b"--- ") {
            return Err(Error::invalid(format!("corrupt patch: empty \"diff --git\" header at {}", at(header_start))));
        }
        if let Some(rest) = input.strip_prefix(b"--- ") {
            let (a, rest) = line(rest);
            let new_marker = rest;
            let (b, rest) = line(rest.strip_prefix(b"+++ ").ok_or_else(|| {
                Error::invalid(format!("git diff header lacks filename information at {}", at(rest)))
            })?);
            let (a, b) = (metadata(a), metadata(b));
            let ((a, old_stamp), (b, new_stamp)) = if header.is_none() {
                (traditional(a), traditional(b))
            } else {
                let a = a.split(|&c| c == b'\t').next().ok_or_else(bad)?;
                let b = b.split(|&c| c == b'\t').next().ok_or_else(bad)?;
                ((a, b"".as_slice()), (b, b"".as_slice()))
            };
            // Early Git rewrites omit the a/ and b/ prefixes on both
            // marker lines. Accept them only if the git header agrees.
            let (old, new) = if header.is_none() && !opts.prefix.is_empty() {
                let mut strip = opts.strip;
                if !opts.explicit_strip {
                    let name = if a.starts_with(b"/dev/null") { b } else { a };
                    let depth = opts.prefix.iter().filter(|&&c| c == b'/').count();
                    if !name.contains(&b'/') {
                        strip = 0;
                    } else if name.starts_with(&opts.prefix) {
                        strip = depth;
                    } else if name.splitn(2, |&c| c == b'/').nth(1).is_some_and(|rest| rest.starts_with(&opts.prefix)) {
                        strip = depth + 1;
                    }
                }
                let directory = [opts.prefix.as_slice(), &opts.directory].concat();
                let local = Options { strip, directory, ..Default::default() };
                (side(a, &local)?, side(b, &local)?)
            } else if header.is_none()
                && !opts.explicit_strip
                && (!a.contains(&b'/') || a == b"/dev/null")
                && (!b.contains(&b'/') || b == b"/dev/null")
            {
                // A traditional unified diff often uses file.orig/file with
                // no directory component. The shorter name is the target.
                let bare = Options { strip: 0, directory: opts.directory.clone(), ..Default::default() };
                let mut old = side(a, &bare)?;
                let mut new = side(b, &bare)?;
                if let (Some(left), Some(right)) = (&old, &new) {
                    if left.strip_suffix(b".orig") == Some(right.as_slice()) {
                        old = new.clone();
                    } else if right.strip_suffix(b".orig") == Some(left.as_slice()) {
                        new = old.clone();
                    }
                }
                (old, new)
            } else if let Some(header) = header
                && opts.strip == 1
                && a == b
                && !a.contains(&b'/')
                && p.score != 0
            {
                let name = same_name(header, opts)?;
                if path(a, opts, true)? != name {
                    return Err(bad());
                }
                (Some(name.clone()), Some(name))
            } else {
                (side(a, opts)?, side(b, opts)?)
            };
            if let Some(header) = header {
                let misplaced = if rest.starts_with(b"new file mode ") {
                    Some(("---", "new"))
                } else if rest.starts_with(b"deleted file mode ") {
                    Some(("+++", "deleted"))
                } else {
                    None
                };
                if let Some((marker, kind)) = misplaced {
                    return Err(Error::invalid(format!(
                        "git diff header has \"{marker}\" before \"{kind} file mode\" at {}",
                        at(rest)
                    )));
                }
                // A create/delete extension binds the surviving name before the marker lines.
                if (p.before == Some(0) || p.after == Some(0))
                    && let Ok(expected) = same_name(header, opts)
                {
                    let (side, marker, actual) =
                        if p.before == Some(0) { ("new", new_marker, &new) } else { ("old", input, &old) };
                    if Some(&expected) != actual.as_ref() {
                        return Err(Error::invalid(format!(
                            "git apply: bad git-diff - inconsistent {side} filename at {}",
                            at(marker)
                        )));
                    }
                }
            }
            if p.old.is_some() && p.old != old || p.new.is_some() && p.new != new || old.is_none() && new.is_none() {
                return Err(bad());
            }
            if header.is_none() && old.is_some() && new.is_some() && epoch(old_stamp) {
                p.new = new;
            } else if header.is_none() && old.is_some() && new.is_some() && epoch(new_stamp) {
                p.old = old;
            } else {
                p.old = old;
                p.new = new;
                if header.is_none()
                    && let (Some(left), Some(right)) = (&p.old, &p.new)
                {
                    // A traditional diff does not encode a rename. Git
                    // prefers the shorter of the two candidate names.
                    if left.len() <= right.len() {
                        p.new = p.old.clone();
                    } else {
                        p.old = p.new.clone();
                    }
                }
            }
            input = rest;
            // A metadata-only change can be followed by non-patch text.
            // Only the unified old-range introducer starts a fragment.
            while input.starts_with(b"@@ -") {
                let mut hunk = hunk::parse(&mut input, opts.reverse, opts.recount)
                    .map_err(|_| Error::invalid(format!("corrupt patch at {}", at(input))))?;
                if opts.inaccurate_eof {
                    // Trim both final records or neither. A context record can end both sides.
                    let last = |skip| {
                        hunk.lines
                            .iter()
                            .enumerate()
                            .rev()
                            .find(|(_, l)| l.kind != skip)
                            .and_then(|(i, l)| l.bytes.strip_suffix(b"\n").map(|bytes| (i, bytes)))
                    };
                    if let (Some((i, old)), Some((j, new))) = (last(hunk::Kind::Add), last(hunk::Kind::Remove)) {
                        hunk.lines.get_mut(i).ok_or_else(bad)?.bytes = old;
                        hunk.lines.get_mut(j).ok_or_else(bad)?.bytes = new;
                    }
                }
                p.hunks.push(hunk);
            }
        }
        p.may_create =
            header.is_none() && !opts.reverse && p.hunks.first().is_some_and(|h| h.old == 0 && h.removed == 0);
        if p.hunks.is_empty() && !p.rename && !p.copy && p.after.is_none() {
            return Err(Error::invalid(format!("patch with only garbage at {}", at(input))));
        }
        finish(&mut p, header, opts)?;
        patches.push(p);
    }
    if patches.is_empty() && !opts.allow_empty {
        return Err(Error::invalid("No valid patches in input (allow with --allow-empty)"));
    }
    Ok(patches)
}
