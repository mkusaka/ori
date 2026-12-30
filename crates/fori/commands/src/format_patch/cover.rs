//! Choose cover text before publishing any member of the series.
use super::{Context, HashKind, Mail, revision};
use fori_core::{Error, Result};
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

// The description belongs to the requested branch, not the first commit left after filtering.
fn branch_name<'a>(opts: &Mail<'a>) -> Option<&'a [u8]> {
    let mut positive = opts.revs.iter().copied().filter(|rev| !rev.starts_with(b"^"));
    let Some(name) = positive.next() else { return Some(b"HEAD") };
    if positive.next().is_some() {
        return None;
    }
    if let Some(at) = name.windows(2).position(|w| w == b"..") {
        let right = name.get(at.saturating_add(2)..)?;
        return if right.is_empty() { Some(b"HEAD") } else { Some(right) };
    }
    // A lone revision without a limit is a base for implicit HEAD.
    if !opts.root && opts.walk.max_count.is_none() && opts.revs.len() == 1 {
        return Some(b"HEAD");
    }
    Some(name)
}

fn description<H: HashKind>(ctx: &Context<'_>, opts: &Mail<'_>) -> Result<Vec<u8>> {
    if let Some(file) = opts.comparison.description_file.filter(|s| !s.is_empty()) {
        // Unlike mailsplit, --description-file treats '-' as a literal filename.
        let path = ctx.cwd.join(std::ffi::OsStr::from_bytes(file));
        return crate::bounded::Budget::new(1 << 20).file(&path).map_err(|err| {
            let fori_core::Reason::Io { source, .. } = err.reason() else { return err };
            let message = source.to_string();
            let detail = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
            Error::invalid(format!(
                "unable to read branch description file '{}': {detail}",
                String::from_utf8_lossy(file)
            ))
        });
    }
    let Some(name) = branch_name(opts) else { return Ok(Vec::new()) };
    if !ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"branch.") && key.ends_with(b".description")) {
        return Ok(Vec::new());
    }
    let resolved = if matches!(name, b"HEAD" | b"@") {
        revision::head::<H>(&ctx.repo.layout)?.name
    } else {
        // A revision expression such as topic~0 does not name a branch for this purpose.
        if fori_refs::RefName::new(&[b"refs/heads/".as_slice(), name].concat()).is_err() {
            return Ok(Vec::new());
        }
        let Some(full) = revision::resolve::<H>(ctx, name)?.name else { return Ok(Vec::new()) };
        full
    };
    let Some(branch) = resolved.strip_prefix(b"refs/heads/") else { return Ok(Vec::new()) };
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

pub(super) fn text<H: HashKind>(ctx: &Context<'_>, opts: &Mail<'_>) -> Result<(Vec<u8>, Vec<u8>)> {
    let mode = &opts.comparison.description;
    let raw = if *mode == Mode::None { Vec::new() } else { description::<H>(ctx, opts)? };
    if raw.contains(&0)
        || raw.ends_with(b"\r")
        || raw.windows(2).any(|w| w.starts_with(b"\r") && w != b"\r\n")
        || std::str::from_utf8(&raw).is_err()
    {
        return Err(Error::unsupported("non-UTF-8 or malformed cover description"));
    }
    let mut title = b"*** SUBJECT HERE ***".to_vec();
    let body = if raw.is_empty() { b"*** BLURB HERE ***".as_slice() } else { raw.as_slice() };
    let mut lines = body.split_inclusive(|&b| b == b'\n').map(<[u8]>::trim_ascii_end);
    if !raw.is_empty() && matches!(mode, Mode::Auto | Mode::Subject) {
        // format_subject stops at the first blank, even when it is the first line.
        let mut subject = Vec::new();
        let mut rest = lines.clone();
        for line in rest.by_ref().take_while(|line| !line.is_empty()) {
            if !subject.is_empty() {
                subject.push(b' ');
            }
            subject.extend_from_slice(line);
        }
        if *mode == Mode::Subject || subject.len() <= 100 {
            title = subject;
            lines = rest;
        }
    }
    // pp_remainder skips leading blanks but keeps all subsequent line boundaries.
    let mut content = Vec::new();
    for line in lines.skip_while(|line| line.is_empty()) {
        content.extend_from_slice(line);
        content.push(b'\n');
    }
    content.push(b'\n');
    Ok((title, content))
}
