//! Choose cover text before publishing any member of the series.
use super::{Context, HashKind, Mail, revision};
use fori_core::{Error, Id, Result};
use std::os::unix::ffi::OsStrExt;

/// Cover lists have two per-row fields instead of a revision source and log notes.
/// Translate once so pretty's padding, wrapping and conditional modifiers apply to the numbers.
pub(super) fn list_format(ctx: &Context<'_>, format: &[u8]) -> Result<crate::pretty::Format> {
    let mut fmt = crate::pretty::Format { style: b"format:".to_vec(), ..Default::default() };
    let mut rest = format;
    while let Some(at) = rest.iter().position(|&c| c == b'%') {
        let (literal, tail) = rest.split_at(at + 1);
        fmt.style.extend_from_slice(literal);
        rest = tail;
        if let [modifier @ (b'+' | b'-' | b' '), tail @ ..] = rest {
            fmt.style.push(*modifier);
            rest = tail;
        }
        if let Some(tail) = rest.strip_prefix(b"(count)") {
            fmt.style.push(b'S');
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix(b"(total)") {
            fmt.style.push(b'N');
            rest = tail;
        } else if let [code, tail @ ..] = rest {
            // Literal %S and %N have no source or notes in a cover context.
            if matches!(*code, b'S' | b'N') {
                fmt.style.push(b'%');
            }
            fmt.style.push(*code);
            rest = tail;
        }
    }
    fmt.style.extend_from_slice(rest);
    if fmt.mapped_identities() {
        fmt.map.load(ctx)?;
    }
    Ok(fmt)
}

#[derive(Default, PartialEq)]
pub(super) enum Mode {
    #[default]
    Message,
    None,
    Subject,
    Auto,
}

impl Mode {
    pub(super) fn parse(value: &[u8]) -> Result<Self> {
        match value {
            b"message" | b"default" => Ok(Self::Message),
            b"none" => Ok(Self::None),
            b"subject" => Ok(Self::Subject),
            b"auto" => Ok(Self::Auto),
            _ => {
                Err(Error::invalid(format!("{}: invalid cover from description mode", String::from_utf8_lossy(value))))
            }
        }
    }
}

fn description<H: HashKind>(ctx: &Context<'_>, opts: &Mail<'_>, tip: Id<H>) -> Result<Vec<u8>> {
    if let Some(file) = opts.comparison.description_file.filter(|s| !s.is_empty()) {
        if file == b"-" {
            return Err(Error::unsupported("cover description from stdin"));
        }
        return crate::bounded::Budget::new(1 << 20).file(&ctx.cwd.join(std::ffi::OsStr::from_bytes(file)));
    }
    let head = revision::head::<H>(&ctx.repo.layout)?;
    let mut branch = head.name.strip_prefix(b"refs/heads/").filter(|_| head.id == Some(tip));
    // A single revision without a limit is the base, not the branch
    // whose description should be used for the implicitly selected HEAD.
    if let Some(&last) = opts.revs.last() {
        let named = last
            .windows(2)
            .position(|w| w == b"..")
            .and_then(|i| last.get(i.saturating_add(2)..))
            .or_else(|| (opts.walk.max_count.is_some() || opts.revs.len() > 1 || opts.root).then_some(last));
        if let Some(name) = named.filter(|n| !matches!(*n, b"" | b"HEAD") && !n.starts_with(b"^")) {
            let short = name.strip_prefix(b"refs/heads/").unwrap_or(name);
            let full = [b"refs/heads/".as_slice(), short].concat();
            branch = None;
            if let Ok(reference) = fori_refs::RefName::new(&full)
                && revision::refs::<H>(&ctx.repo.layout)?.resolve(reference)?.id == Some(tip)
            {
                branch = Some(short);
            }
        }
    }
    let Some(branch) = branch else { return Ok(Vec::new()) };
    let key = [b"branch.".as_slice(), branch, b".description"].concat();
    Ok(ctx
        .repo
        .config
        .entries()
        .filter(|(_, name, _)| *name == key)
        .filter_map(|(_, _, v)| v)
        .next_back()
        .unwrap_or_default()
        .to_vec())
}

pub(super) fn text<H: HashKind>(ctx: &Context<'_>, opts: &Mail<'_>, tip: Id<H>) -> Result<(Vec<u8>, Vec<u8>)> {
    let mode = &opts.comparison.description;
    let raw = if *mode == Mode::None { Vec::new() } else { description(ctx, opts, tip)? };
    if raw.contains(&0) || raw.contains(&b'\r') || std::str::from_utf8(&raw).is_err() {
        return Err(Error::unsupported("non-UTF-8 or malformed cover description"));
    }
    let mut title = b"*** SUBJECT HERE ***".to_vec();
    let mut body = if raw.is_empty() { b"*** BLURB HERE ***".as_slice() } else { raw.as_slice() };
    if !raw.is_empty() && matches!(mode, Mode::Auto | Mode::Subject) {
        let mut subject = Vec::new();
        crate::pretty::commit_subject(&raw, &mut subject);
        if *mode == Mode::Subject || subject.len() <= 100 {
            title = subject;
            body = raw
                .windows(2)
                .position(|p| p == b"\n\n")
                .and_then(|n| raw.get(n.saturating_add(2)..))
                .unwrap_or_default();
        }
    }
    let mut content = body.trim_ascii_end().to_vec();
    if !content.is_empty() {
        content.extend_from_slice(b"\n\n");
    }
    Ok((title, content))
}
