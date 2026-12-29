//! Compute byte splices against the exact image read after acquiring config.lock.
use super::{Matcher, canonical, section_name};
use crate::effects;
use fori_core::{Error, Result};
use fori_repo::{Config, Scope, Source};
use std::{ops::Range, path::Path};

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
                effects::config::apply(path, request, timeout, display, comment)
            }
        }
    }
}

pub(crate) enum Request<'a> {
    Pair { key: &'a [u8], value: Option<&'a [u8]>, matcher: Matcher<'a>, all: bool, append: bool },
    Section { old: &'a [u8], new: Option<&'a [u8]> },
    Copy { old: &'a [u8], new: &'a [u8] },
    AddSection { name: &'a [u8], fields: &'a [(&'a [u8], &'a [Vec<u8>])] },
}

#[derive(PartialEq, Debug)]
pub(crate) enum Outcome {
    Changed,
    Missing,
    Multiple,
}

pub(crate) fn apply(path: &Path, request: Request<'_>) -> Result<Outcome> {
    apply_with(path, request, 1000, path)
}

pub(super) fn apply_with(path: &Path, request: Request<'_>, timeout: i64, display: &Path) -> Result<Outcome> {
    effects::config::apply(path, request, timeout, display, None)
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
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut offset = bytes.len() - text.len();
    let mut comment = false;
    let mut lines = text.split_inclusive(|&b| b == b'\n');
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
                comments: comment || matches!(rest.first(), Some(b'#' | b';')),
            });
            comment = false;
            if matches!(rest.first(), None | Some(b'#' | b';')) {
                continue;
            }
            entry_start = end;
        }
        let (_, key, value) = values.next().ok_or_else(invalid)?;
        let mut physical = line;
        let mut quoted = false;
        while continued(physical, &mut quoted) {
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

fn continued(line: &[u8], quoted: &mut bool) -> bool {
    let Some(text) = line.strip_suffix(b"\n") else { return false };
    let mut chars = text.strip_suffix(b"\r").unwrap_or(text).iter();
    while let Some(byte) = chars.next() {
        match byte {
            b'\\' if chars.next().is_none() => return true,
            b'"' => *quoted = !*quoted,
            b'#' | b';' if !*quoted => return false,
            _ => (),
        }
    }
    false
}

pub(crate) fn rewrite(bytes: &[u8], request: Request<'_>, out: &mut Vec<u8>) -> Result<Outcome> {
    rewrite_annotated(bytes, request, out, None)
}

pub(crate) fn rewrite_annotated(
    bytes: &[u8],
    request: Request<'_>,
    out: &mut Vec<u8>,
    comment: Option<&[u8]>,
) -> Result<Outcome> {
    let (key, value, matcher, all, append) = match request {
        Request::AddSection { name, fields } => {
            fori_repo::parse(bytes, |key, _| {
                if key.rsplitn(2, |&b| b == b'.').nth(1) == Some(name) {
                    return Err(Error::invalid("configuration section already exists"));
                }
                Ok(())
            })?;
            out.extend_from_slice(bytes);
            newline(out);
            header(name, out);
            for (key, values) in fields {
                for value in *values {
                    pair_annotated(key, value, out, None);
                }
            }
            return Ok(Outcome::Changed);
        }
        Request::Section { old, new } => return rewrite_section(bytes, old, new, false, out),
        Request::Copy { old, new } => return rewrite_section(bytes, old, Some(new), true, out),
        Request::Pair { key, value, matcher, all, append } => (key, value, matcher, all, append),
    };
    let normalized = canonical(key)?;
    let (section, _) = split(&normalized)?;
    let (raw_section, field) = split(key)?;
    let absent = matches!(matcher, Matcher::Absent);
    let spans = sections(bytes, |k, v| (!append || absent) && normalized == k && matcher.accepts(v))?;
    let count = spans.iter().flat_map(|s| &s.matches).count();
    if absent && count != 0 {
        return Ok(Outcome::Missing);
    }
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
                newline(out);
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

#[test]
fn local_default_preserves_existing_entries() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::{fs, os::unix::fs::MetadataExt};
    let dir = crate::effects::claim::Claimed::create(&std::env::temp_dir())?;
    let path = dir.path().join("config");
    let install = || {
        apply(
            &path,
            Request::Pair {
                key: b"remote.Origin.partialCloneFilter",
                value: Some(b"blob:none"),
                matcher: Matcher::Absent,
                all: true,
                append: false,
            },
        )
    };
    fs::write(&path, b"[remote \"origin\"]\n\tpartialclonefilter = tree:1\n")?;
    assert!(install()? == Outcome::Changed);
    assert!(fs::read_to_string(&path)?.ends_with("[remote \"Origin\"]\n\tpartialCloneFilter = blob:none\n"));
    for fields in
        ["partialclonefilter", "partialclonefilter =", "PartialCloneFilter = tree:2\npartialclonefilter = blob:limit=8"]
    {
        let peer = format!("[Remote \"Origin\"]\n{fields}\n");
        fs::write(&path, &peer)?;
        let original = fs::File::open(&path)?;
        assert!(install()? == Outcome::Missing);
        assert_eq!(fs::metadata(&path)?.ino(), original.metadata()?.ino());
        assert_eq!(fs::read_to_string(&path)?, peer);
        assert!(!path.with_extension("lock").exists());
    }
    Ok(())
}

fn rewrite_section(bytes: &[u8], old: &[u8], new: Option<&[u8]>, copy: bool, out: &mut Vec<u8>) -> Result<Outcome> {
    let name = section_name(old)?;
    if let Some(new) = new {
        section_name(new)?;
    }
    let mut cursor = 0;
    for span in sections(bytes, |_, _| false)? {
        // Section commands match physical headers, not the decoded first key.
        if span.name != name || span.header.start == 3 && bytes.starts_with(b"\xef\xbb\xbf") {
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
