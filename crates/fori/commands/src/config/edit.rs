//! Compute byte splices against the exact image read after acquiring config.lock.
use super::{Matcher, canonical, section_name};
use fori_core::{Error, FileMode, Lock, Result};
use fori_repo::{Config, Scope, Source};
use std::{
    fs,
    io::{ErrorKind, Write},
    ops::Range,
    path::Path,
};

/// One command transition. Git gives an interactive editor the real path,
/// not a lockfile: it may itself run a config writer or save by rename.
pub(super) enum Transition<'a> {
    Editor,
    Rewrite(Request<'a>),
}

impl Transition<'_> {
    pub(super) fn execute(
        self,
        ctx: &super::Command<'_>,
        path: &Path,
        display: &Path,
        comment: Option<&[u8]>,
    ) -> Result<Outcome> {
        match self {
            Self::Editor => {
                super::editor::edit_config(ctx.config, ctx.cwd, path)?;
                Ok(Outcome::Changed)
            }
            Self::Rewrite(request) => {
                let timeout = ctx.config.integer("core.configlocktimeout", 1000)?;
                apply_annotated(path, request, timeout, display, comment)
            }
        }
    }
}

pub(crate) enum Request<'a> {
    Pair { key: &'a [u8], value: Option<&'a [u8]>, matcher: Matcher<'a>, all: bool, append: bool },
    Section { old: &'a [u8], new: Option<&'a [u8]> },
    Copy { old: &'a [u8], new: &'a [u8] },
}

#[derive(PartialEq, Debug)]
pub(crate) enum Outcome {
    Changed,
    Missing,
    Multiple,
}

/// Keep the format change invisible until the replacement store is in place.
pub(crate) fn format_lock(path: &Path, tables: bool, version_one: bool) -> Result<fori_core::ClosedLock> {
    let mut lock = Lock::take(path, FileMode::Normal)?;
    let metadata = fs::symlink_metadata(path).map_err(|e| Error::io("stat config", path, e))?;
    if !metadata.is_file() {
        return Err(Error::invalid("migration needs a regular config file"));
    }
    lock.file().set_permissions(metadata.permissions()).map_err(|e| Error::io("chmod config", path, e))?;
    let mut bytes = fs::read(path).map_err(|e| Error::io("read config", path, e))?;
    let version = if version_one { b"1".as_slice() } else { b"0" };
    for (key, value) in [
        (b"core.repositoryformatversion".as_slice(), Some(version)),
        (b"extensions.refstorage", tables.then_some(b"reftable".as_slice())),
    ] {
        let mut out = Vec::new();
        let request = Request::Pair { key, value, matcher: Matcher::Any, all: true, append: false };
        match rewrite(&bytes, request, &mut out)? {
            Outcome::Changed => bytes = out,
            Outcome::Missing if value.is_none() => (),
            _ => return Err(Error::invalid("cannot update repository format")),
        }
    }
    fori_repo::parse(&bytes, |_, _| Ok(()))?;
    lock.write_all(&bytes).map_err(|e| Error::io("write config", path, e))?;
    lock.close()
}

pub(crate) fn apply(path: &Path, request: Request<'_>) -> Result<Outcome> {
    apply_with(path, request, 1000, path)
}

pub(super) fn apply_with(path: &Path, request: Request<'_>, timeout: i64, display: &Path) -> Result<Outcome> {
    apply_annotated(path, request, timeout, display, None)
}

fn apply_annotated(
    path: &Path,
    request: Request<'_>,
    timeout: i64,
    display: &Path,
    comment: Option<&[u8]>,
) -> Result<Outcome> {
    let mut target = path.to_owned();
    for _ in 0..5 {
        if !target.is_symlink() {
            break;
        }
        let link = fs::read_link(&target).map_err(|e| Error::io("resolve config", path, e))?;
        target = target.with_file_name(link);
    }
    if target.is_symlink() {
        return Err(Error::invalid("too many symbolic links in config path"));
    }
    if let Ok(meta) = fs::metadata(&target) {
        if !meta.is_file() {
            return Err(Error::unsupported("non-regular config file"));
        }
        if matches!(request, Request::Pair { .. }) {
            fs::OpenOptions::new().write(true).open(&target).map_err(|e| Error::io("write config", display, e))?;
        }
    }
    let mut lock = fori_refs::LockTimeout::from_millis(timeout)?.take(&target)?;
    let bytes = match fs::read(&target) {
        Ok(bytes) => {
            let permissions = fs::metadata(&target).map_err(|e| Error::io("stat config", path, e))?.permissions();
            lock.file().set_permissions(permissions).map_err(|e| Error::io("chmod config", path, e))?;
            bytes
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(Error::io("read config", path, e)),
    };
    if !matches!(request, Request::Pair { .. })
        && let Some(index) = bytes.split_inclusive(|&b| b == b'\n').position(|line| line.len() >= 512 * 1024)
    {
        return Err(Error::invalid(format!(
            "refusing to work with overly long line in '{}' on line {}",
            display.display(),
            index + 1
        )));
    }
    let mut output = Vec::with_capacity(bytes.len());
    let result = rewrite_annotated(&bytes, request, &mut output, comment)?;
    if result == Outcome::Changed {
        fori_repo::parse(&output, |_, _| Ok(()))?;
        lock.write_all(&output).map_err(|e| Error::io("write config", path, e))?;
        lock.commit()?;
    }
    Ok(result)
}

struct Section {
    name: Vec<u8>,
    dotted: bool,
    header: Range<usize>,
    inline: Option<usize>,
    end: usize,
    insertion: usize,
    entries: usize,
    matches: Vec<Range<usize>>,
    comments: bool,
}

fn invalid() -> Error {
    Error::invalid("inconsistent configuration span")
}

fn header_name(line: &[u8]) -> Result<Vec<u8>> {
    let mut name = None;
    let input = [line, b"\nx\n"].concat();
    fori_repo::parse(&input, |key, _| {
        if name.is_some() {
            return Err(invalid());
        }
        name = Some(key.strip_suffix(b".x").ok_or_else(invalid)?.to_vec());
        Ok(())
    })?;
    name.ok_or_else(invalid)
}

// Locate the closing bracket without mistaking quoted subsection bytes for
// delimiters. The parser already checked the quoting and escapes.
fn header_end(line: &[u8]) -> Result<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (i, &byte) in line.iter().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b']' if !quoted => return i.checked_add(1).ok_or_else(invalid),
            _ => (),
        }
    }
    Err(invalid())
}

// The repository parser owns interpretation. Only locate physical lines here;
// refuse to splice if the parser and the line map do not agree.
fn sections(bytes: &[u8], mut matches: impl FnMut(&[u8], Option<&[u8]>) -> bool) -> Result<Vec<Section>> {
    let mut config = Config::default();
    config.parse(Source { scope: Scope::Command, file: None }, bytes)?;
    let mut values = config.entries();
    let mut result: Vec<Section> = Vec::new();
    let mut offset = 0usize;
    let mut comment = false;
    let mut lines = bytes.split_inclusive(|&b| b == b'\n');
    while let Some(line) = lines.next() {
        let start = offset;
        offset = offset.checked_add(line.len()).ok_or_else(invalid)?;
        let content = line.trim_ascii_start();
        if content.is_empty() {
            continue;
        }
        if matches!(content.first(), Some(b'#' | b';')) {
            comment = true;
            if let Some(section) = result.last_mut() {
                section.comments = true;
            }
            continue;
        }
        let mut entry_start = start;
        if content.starts_with(b"[") {
            if let Some(section) = result.last_mut() {
                section.end = start;
            }
            let (head, tail) = content.split_at_checked(header_end(content)?).ok_or_else(invalid)?;
            let rest = tail.trim_ascii_start();
            let end = offset.checked_sub(tail.len()).ok_or_else(invalid)?;
            let inline = (!rest.is_empty()).then_some(offset.checked_sub(rest.len()).ok_or_else(invalid)?);
            result.push(Section {
                name: header_name(head)?,
                dotted: head.contains(&b'.') && !head.contains(&b'"'),
                header: start..if inline.is_some() { end } else { offset },
                inline,
                end: bytes.len(),
                insertion: offset,
                entries: 0,
                matches: Vec::new(),
                comments: comment,
            });
            comment = false;
            if matches!(rest.first(), None | Some(b'#' | b';')) {
                continue;
            }
            entry_start = end;
        }
        let (_, key, value) = values.next().ok_or_else(invalid)?;
        let mut physical = line;
        while continued(physical) {
            physical = lines.next().ok_or_else(invalid)?;
            offset = offset.checked_add(physical.len()).ok_or_else(invalid)?;
        }
        comment = false;
        // Unsectioned keys cannot match a writable, qualified key.
        let Some(section) = result.last_mut() else { continue };
        section.entries = section.entries.checked_add(1).ok_or_else(invalid)?;
        section.insertion = offset;
        if matches(key, value) {
            section.matches.push(entry_start..offset);
        }
    }
    if values.next().is_some() {
        return Err(invalid());
    }
    Ok(result)
}

fn continued(line: &[u8]) -> bool {
    let Some(text) = line.strip_suffix(b"\n") else { return false };
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    text.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1
}

pub(crate) fn rewrite(bytes: &[u8], request: Request<'_>, out: &mut Vec<u8>) -> Result<Outcome> {
    rewrite_annotated(bytes, request, out, None)
}

fn rewrite_annotated(bytes: &[u8], request: Request<'_>, out: &mut Vec<u8>, comment: Option<&[u8]>) -> Result<Outcome> {
    let (key, value, matcher, all, append) = match request {
        Request::Section { old, new } => return rewrite_section(bytes, old, new, false, out),
        Request::Copy { old, new } => return rewrite_section(bytes, old, Some(new), true, out),
        Request::Pair { key, value, matcher, all, append } => (key, value, matcher, all, append),
    };
    let normalized = canonical(key)?;
    let (section, _) = split(&normalized)?;
    let (raw_section, field) = split(key)?;
    let spans = sections(bytes, |k, v| !append && normalized == k && matcher.accepts(v))?;
    let count = spans.iter().flat_map(|s| &s.matches).count();
    if !all && count > 1 {
        return Ok(Outcome::Multiple);
    }
    if count == 0 && value.is_none() {
        return Ok(Outcome::Missing);
    }
    let mut cursor = 0;
    if count == 0 {
        let existing =
            spans.iter().rev().find(|s| s.name == section || s.dotted && s.name.eq_ignore_ascii_case(section));
        cursor = existing.map_or(bytes.len(), |s| s.insertion);
        out.extend_from_slice(bytes.get(..cursor).ok_or_else(invalid)?);
        newline(out);
        if existing.is_none() {
            header(raw_section, out);
        }
    } else {
        // Git's maybe_remove_section treats adjacent headers for the same
        // section as one run, including empty headers on either side.
        for group in spans.chunk_by(|a, b| a.name == b.name) {
            if group.iter().all(|span| span.matches.is_empty()) {
                continue;
            }
            if value.is_none() && group.iter().all(|s| !s.comments && s.entries == s.matches.len()) {
                let first = group.first().ok_or_else(invalid)?;
                out.extend_from_slice(bytes.get(cursor..first.header.start).ok_or_else(invalid)?);
                cursor = group.last().ok_or_else(invalid)?.end;
                continue;
            }
            for span in group {
                for range in &span.matches {
                    out.extend_from_slice(bytes.get(cursor..range.start).ok_or_else(invalid)?);
                    if span.inline.is_some() && range.start == span.header.end {
                        newline(out);
                    }
                    cursor = range.end;
                }
            }
        }
    }
    if let Some(value) = value {
        pair_annotated(field, value, out, comment);
    }
    out.extend_from_slice(bytes.get(cursor..).ok_or_else(invalid)?);
    Ok(Outcome::Changed)
}

fn rewrite_section(bytes: &[u8], old: &[u8], new: Option<&[u8]>, copy: bool, out: &mut Vec<u8>) -> Result<Outcome> {
    let name = section_name(old)?;
    if let Some(new) = new {
        section_name(new)?;
    }
    let mut cursor = 0;
    for span in sections(bytes, |_, _| false)? {
        if span.name != name {
            continue;
        }
        out.extend_from_slice(bytes.get(cursor..span.header.start).ok_or_else(invalid)?);
        if copy {
            out.extend_from_slice(bytes.get(span.header.start..span.end).ok_or_else(invalid)?);
            newline(out);
        }
        if let Some(new) = new {
            header(new, out);
            if let Some(start) = span.inline {
                out.push(b'\t');
                cursor = start;
            } else {
                cursor = span.header.end;
            }
        } else {
            cursor = span.end;
        }
    }
    if cursor == 0 {
        return Ok(Outcome::Missing);
    }
    out.extend_from_slice(bytes.get(cursor..).ok_or_else(invalid)?);
    Ok(Outcome::Changed)
}

pub(super) fn split(key: &[u8]) -> Result<(&[u8], &[u8])> {
    let mut parts = key.rsplitn(2, |&b| b == b'.');
    let field = parts.next().ok_or_else(invalid)?;
    let section = parts.next().ok_or_else(|| Error::invalid("key does not contain a section"))?;
    Ok((section, field))
}

fn newline(out: &mut Vec<u8>) {
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
}

fn header(section: &[u8], out: &mut Vec<u8>) {
    let mut parts = section.splitn(2, |&b| b == b'.');
    out.push(b'[');
    out.extend_from_slice(parts.next().unwrap_or_default());
    if let Some(sub) = parts.next() {
        out.extend_from_slice(b" \"");
        escape(sub, out);
        out.push(b'"');
    }
    out.extend_from_slice(b"]\n");
}

fn pair_annotated(field: &[u8], value: &[u8], out: &mut Vec<u8>, comment: Option<&[u8]>) {
    out.push(b'\t');
    out.extend_from_slice(field);
    out.extend_from_slice(b" = ");
    let quote =
        value.starts_with(b" ") || value.ends_with(b" ") || value.iter().any(|b| matches!(b, b';' | b'#' | b'\r'));
    if quote {
        out.push(b'"');
    }
    escape(value, out);
    if quote {
        out.push(b'"');
    }
    if let Some(comment) = comment {
        // Git config.c:git_config_prepare_comment_string preserves an indented '#'.
        match comment.iter().position(|b| !matches!(b, b' ' | b'\t')) {
            Some(0) if comment.starts_with(b"#") => out.push(b' '),
            Some(i) if comment.get(i) == Some(&b'#') => (),
            _ => out.extend_from_slice(b" # "),
        }
        out.extend_from_slice(comment);
    }
    out.push(b'\n');
}

fn escape(value: &[u8], out: &mut Vec<u8>) {
    for &byte in value {
        match byte {
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'"' | b'\\' => out.extend_from_slice(&[b'\\', byte]),
            _ => out.push(byte),
        }
    }
}
