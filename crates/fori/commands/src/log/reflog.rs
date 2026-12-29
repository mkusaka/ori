//! Compile the log format once. Only %g fields come from the reflog;
//! commit fields use the same renderer as log, never reparsing log messages.
use crate::{Context, ExitStatus, for_each_ref::object::date_value, pretty, revision};
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_refs::{RefName, RefStore};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

enum Field {
    Log(u8),
    Commit(Box<pretty::Format>),
}
fn compile(mut input: &[u8], date: &[u8]) -> Result<Vec<Field>> {
    let mut result = Vec::new();
    let mut style = b"format:".to_vec();
    let flush = |style: &mut Vec<u8>, result: &mut Vec<Field>| {
        if style.len() > 7 {
            let style = std::mem::replace(style, b"format:".to_vec());
            result.push(Field::Commit(Box::new(pretty::Format { style, date: date.to_vec(), ..Default::default() })));
        }
    };
    while let Some((&c, tail)) = input.split_first() {
        input = tail;
        if c != b'%' {
            style.push(c);
            continue;
        }
        match input {
            [b'g', key @ (b'D' | b'd' | b's' | b'n' | b'e'), rest @ ..] => {
                flush(&mut style, &mut result);
                result.push(Field::Log(*key));
                input = rest;
            }
            [
                key @ (b'%' | b'n' | b'h' | b'H' | b't' | b'T' | b'p' | b'P' | b's' | b'b' | b'B' | b'e' | b'f'),
                rest @ ..,
            ] => {
                style.extend_from_slice(&[b'%', *key]);
                input = rest;
            }
            [who @ (b'a' | b'c'), key @ (b'n' | b'e' | b't' | b'i' | b'I' | b's' | b'd' | b'r'), rest @ ..] => {
                style.extend_from_slice(&[b'%', *who, *key]);
                input = rest;
            }
            [b'x', a, b, rest @ ..] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() => {
                style.extend_from_slice(&[b'%', b'x', *a, *b]);
                input = rest;
            }
            _ => return Err(Error::unsupported("reflog format atom")),
        }
    }
    flush(&mut style, &mut result);
    Ok(result)
}

pub(crate) fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut arg = None;
    let mut limit = usize::MAX;
    let mut template = None;
    let mut abbreviate = true;
    let mut date = b"".as_slice();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(value) = args.next() {
        match value {
            b"--oneline" | b"--pretty=oneline" | b"--no-color" => (),
            b"--no-abbrev" | b"--no-abbrev-commit" => abbreviate = false,
            b"--abbrev-commit" => abbreviate = true,
            b"-n" | b"--max-count" => {
                limit = revision::number(args.next().ok_or_else(|| Error::invalid("missing count"))?)?
            }
            [b'-', digits @ ..] if digits.first().is_some_and(u8::is_ascii_digit) => limit = revision::number(digits)?,
            _ if value.starts_with(b"--format=") => template = value.strip_prefix(b"--format="),
            _ if value.starts_with(b"--pretty=tformat:") => template = value.strip_prefix(b"--pretty=tformat:"),
            _ if value.starts_with(b"--date=") => date = value.strip_prefix(b"--date=").unwrap_or_default(),
            _ if value.starts_with(b"--max-count=") => {
                limit = revision::number(value.strip_prefix(b"--max-count=").unwrap_or_default())?
            }
            _ if value.starts_with(b"-") || arg.is_some() => return Err(Error::unsupported("reflog show option")),
            _ => arg = Some(value),
        }
    }
    let template = template.unwrap_or(if abbreviate { b"%h %gD: %gs" } else { b"%H %gD: %gs" });
    if !date.is_empty() {
        date_value(b"1700000000 +0000", date, &mut Vec::new())?;
    }
    let fields = compile(template, date)?;
    let (label, start) = crate::reflog::selector(arg.unwrap_or(b"HEAD"))?;
    let current;
    let label = if label.is_empty() {
        current = refs.resolve(RefName::new(b"HEAD")?)?.name;
        &current
    } else {
        label
    };
    let full = crate::reflog::resolve(refs, label)?;
    let reference = RefName::new(&full)?;
    if !refs.reflog_exists(reference)? {
        return Ok(ExitStatus::Success);
    }
    let log = refs.reflog(reference)?;
    let store = ctx.display_objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let mut line = Vec::new();
    let mut raw = Vec::new();
    let output_encoding = super::Encoding::parse(
        ctx.repo
            .config
            .get("i18n.logoutputencoding")
            .or_else(|| ctx.repo.config.get("i18n.commitencoding"))
            .unwrap_or(b"UTF-8"),
    )?;
    let mut converted = Vec::new();
    let mut stamp = Vec::new();
    for (index, record) in log.entries().rev().enumerate().skip(start.unwrap_or(0)) {
        if limit == 0 {
            break;
        }
        if record.new.is_null() {
            continue;
        }
        let (id, kind) = fori_history::peel(&store, record.new, fori_history::Peel::Tags, &mut raw)?;
        if kind != ObjectKind::Commit {
            continue;
        }
        store.read(&id, &mut raw)?;
        let original = fori_history::Commit::<H>::parse(&raw)?;
        let encoding = original.encoding();
        let bytes = output_encoding.convert(encoding, &raw, &mut converted)?;
        let commit = if std::ptr::eq(bytes, raw.as_slice()) { original } else { fori_history::Commit::parse(bytes)? };
        let entry = pretty::Entry {
            encoding,
            width: None,
            id,
            commit,
            raw: bytes,
            store: &store,
            minimum,
            refs: b"",
            notes: b"",
        };
        let who = pretty::Person::parse(record.committer, b"");
        line.clear();
        for field in &fields {
            match field {
                Field::Commit(fmt) => entry.render(fmt, &mut line)?,
                Field::Log(b's') => line.extend_from_slice(record.message),
                Field::Log(b'n') => line.extend_from_slice(who.name),
                Field::Log(b'e') => line.extend_from_slice(who.email),
                Field::Log(key) => {
                    let name = if *key == b'd' {
                        full.strip_prefix(b"refs/heads/")
                            .or_else(|| full.strip_prefix(b"refs/remotes/"))
                            .or_else(|| full.strip_prefix(b"refs/tags/"))
                            .unwrap_or(label)
                    } else {
                        label
                    };
                    line.extend_from_slice(name);
                    line.extend_from_slice(b"@{");
                    if date.is_empty() {
                        write!(line, "{index}").map_err(crate::output_error)?;
                    } else {
                        stamp.clear();
                        write!(stamp, "{} ", record.timestamp).map_err(crate::output_error)?;
                        stamp.extend_from_slice(record.timezone);
                        date_value(&stamp, date, &mut line)?;
                    }
                    line.push(b'}');
                }
            }
        }
        ctx.line(&line)?;
        limit = limit.saturating_sub(1);
    }
    Ok(ExitStatus::Success)
}
