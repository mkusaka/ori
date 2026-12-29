//! Resolve range-diff and cover commentary before opening any output file.
use super::{Context, Error, HashKind, LogDiff, Mail, Person, Result, date_value, output_error, revision};
use crate::log::notes::Selection;
use fori_core::Id;
use std::{collections::BTreeMap, io::Write};

#[derive(Default)]
pub(super) struct Comparison<'a> {
    pub factor: Option<usize>,
    pub previous: Option<&'a [u8]>,
    pub interdiff: Option<&'a [u8]>,
    pub cover: Option<bool>,
    pub auto_cover: bool,
    pub description: super::cover::Mode,
    pub description_file: Option<&'a [u8]>,
    pub numbered: Option<bool>,
    pub mboxrd: bool,
    pub thread: super::headers::Thread,
    pub reply: Option<&'a [u8]>,
    pub list: Option<Vec<u8>>,
    pub sender: super::headers::Sender,
    pub force_from: bool,
    pub version: Option<&'a [u8]>,
    pub notes: Selection,
    pub range_notes: Option<Selection>,
}
impl<'a> Comparison<'a> {
    pub(super) fn configure(&mut self, ctx: &Context<'_>, headers: &mut super::headers::Headers) -> Result<()> {
        for (_, key, value) in ctx.repo.config.entries() {
            match key {
                b"format.subjectprefix"
                | b"format.attach"
                | b"format.signature"
                | b"format.outputdirectory"
                | b"format.signaturefile"
                | b"format.filenamemaxlength"
                | b"format.suffix"
                    if value.is_some() => {}
                b"format.useautobase" | b"format.signoff" | b"format.encodeemailheaders" | b"format.noprefix" => (),
                b"format.from" => self.sender = super::headers::Sender::configured(value)?,
                b"format.forceinbodyfrom" => self.force_from = fori_repo::config_boolean(value)?,
                b"format.headers" | b"format.to" | b"format.cc" => {
                    let option = match key {
                        b"format.to" => b"--to".as_slice(),
                        b"format.cc" => b"--cc",
                        _ => b"--add-header",
                    };
                    headers.add(option, value.ok_or_else(|| Error::invalid("missing format header value"))?)?;
                }
                b"format.mboxrd" => self.mboxrd = fori_repo::config_boolean(value)?,
                b"format.thread" => self.thread = super::headers::Thread::parse(value)?,
                b"format.commitlistformat" => {
                    self.list = Some(value.ok_or_else(|| Error::invalid("missing commit list format"))?.to_vec())
                }
                b"format.numbered" => {
                    self.numbered = if value == Some(b"auto") { None } else { Some(fori_repo::config_boolean(value)?) };
                }
                b"format.coverfromdescription" => {
                    self.description = super::cover::Mode::parse(value.unwrap_or_default())?
                }
                b"format.coverletter" => {
                    self.auto_cover = value == Some(b"auto");
                    self.cover = if self.auto_cover { None } else { Some(fori_repo::config_boolean(value)?) }
                }
                b"format.notes" => match fori_repo::config_boolean(value) {
                    Ok(true) => {
                        self.notes.enabled = Some(true);
                        self.notes.defaults = true;
                    }
                    Ok(false) => self.notes = Selection::default(),
                    Err(_) => self.notes.add(value.unwrap_or_default()),
                },
                _ if key.starts_with(b"format.") => return Err(Error::unsupported("format-patch configuration")),
                _ => (),
            }
        }
        Ok(())
    }
    pub(super) fn option(&mut self, arg: &'a [u8]) -> Result<bool> {
        match arg {
            b"--cover-letter" | b"--no-cover-letter" => self.cover = Some(arg == b"--cover-letter"),
            b"--thread" => self.thread = super::headers::Thread::Shallow,
            b"--no-thread" => self.thread = super::headers::Thread::Off,
            _ if let Some(style) = arg.strip_prefix(b"--thread=") => {
                self.thread = super::headers::Thread::parse(Some(style))?
            }
            _ if let Some(id) = arg.strip_prefix(b"--in-reply-to=") => self.reply = Some(super::headers::reply_id(id)?),
            _ if let Some(fmt) = arg.strip_prefix(b"--commit-list-format=") => {
                self.cover.get_or_insert(true);
                self.list = Some(fmt.to_vec());
            }
            _ if let Some(value) = arg.strip_prefix(b"--cover-from-description=") => {
                self.description = super::cover::Mode::parse(value)?
            }
            _ if let Some(file) = arg.strip_prefix(b"--description-file=") => self.description_file = Some(file),
            b"--notes" => {
                self.notes.enabled = Some(true);
                self.notes.defaults = true;
            }
            b"--no-notes" => self.notes = Selection::default(),
            b"--no-range-diff-notes" => self.range_notes = Some(Selection::default()),
            _ if let Some(name) = arg.strip_prefix(b"--notes=") => self.notes.add(name),
            _ if let Some(name) = arg.strip_prefix(b"--range-diff-notes=") => {
                self.range_notes.get_or_insert_with(Selection::default).add(name)
            }
            _ if let Some(name) = arg.strip_prefix(b"--range-diff=") => self.previous = Some(name),
            _ if let Some(name) = arg.strip_prefix(b"--interdiff=") => self.interdiff = Some(name),
            _ if let Some(version) = arg.strip_prefix(b"-v").or_else(|| arg.strip_prefix(b"--reroll-count=")) => {
                self.reroll(version)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn reroll(&mut self, version: &'a [u8]) -> Result<()> {
        if version.is_empty() || version.len() > 32 || !version.iter().all(u8::is_ascii_graphic) {
            return Err(Error::unsupported("format-patch reroll count"));
        }
        self.version = Some(version);
        Ok(())
    }
}
type Message = (Vec<u8>, Vec<u8>, Vec<u8>);
pub(super) fn base_info<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    history: &mut fori_history::History<'_, H>,
    ids: &[Id<H>],
    name: &[u8],
    optional: bool,
) -> Result<Vec<u8>> {
    let Some(&tip) = ids.first() else { return Ok(Vec::new()) };
    let base = if name == b"auto" {
        let upstream = match crate::ranges::commit(ctx, store, b"@{upstream}") {
            Ok(id) => id,
            Err(e) if optional && matches!(e.reason(), fori_core::Reason::Invalid(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let bases = history.merge_bases(tip, &[upstream])?;
        match bases.as_slice() {
            [base] => *base,
            _ if optional => return Ok(Vec::new()),
            _ => return Err(Error::invalid("no unique merge base with upstream")),
        }
    } else {
        crate::ranges::commit(ctx, store, name)?
    };
    let included = ids.iter().copied().collect::<std::collections::HashSet<_>>();
    let mut raw = Vec::new();
    for &id in ids {
        store.read(&id, &mut raw)?;
        let parent = fori_history::Commit::<H>::parse(&raw)?.parents().next();
        if id == base || (!parent.is_some_and(|p| included.contains(&p)) && !history.is_ancestor(base, id)?) {
            if optional {
                return Ok(Vec::new());
            }
            return Err(Error::invalid("base must be an ancestor outside the patch series"));
        }
    }
    let mut patches = Vec::new();
    let mut fingerprints = crate::patch_id::Fingerprints::default();
    let mut scratch = Vec::new();
    for id in history.excluding(ids, &[base], Default::default())? {
        let id = id?;
        if included.contains(&id) {
            continue;
        }
        store.read(&id, &mut raw)?;
        let commit = fori_history::Commit::<H>::parse(&raw)?;
        if commit.parents().nth(1).is_some() {
            continue;
        }
        if patches.len() >= 65_536 {
            return Err(Error::unsupported("too many prerequisite patches"));
        }
        let parent = commit.parents().next().map(|p| revision::tree(store, p, &mut scratch)).transpose()?;
        patches.push(fingerprints.compute(store, parent, commit.tree, false)?);
    }
    let mut info = format!("\nbase-commit: {base}\n").into_bytes();
    for patch in patches.into_iter().rev() {
        writeln!(info, "prerequisite-patch-id: {patch}").map_err(output_error)?;
    }
    Ok(info)
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Mail<'_>,
    series: &mut Vec<Message>,
    ids: &[Id<H>],
    base: Option<Id<H>>,
    minimum: usize,
) -> Result<bool> {
    let spec = &opts.comparison;
    let Some(&tip) = ids.first() else { return Ok(false) };
    let comparison = spec.previous.or(spec.interdiff);
    let cover = spec.cover.unwrap_or((spec.auto_cover || comparison.is_some()) && series.len() > 1);
    if !cover && comparison.is_none() {
        return Ok(false);
    }
    if !cover && opts.multipart.is_some() {
        return Err(Error::unsupported("multipart commentary without cover letter"));
    }
    if !cover && series.len() > 1 {
        let flag = if spec.interdiff.is_some() { "--interdiff" } else { "--range-diff" };
        return Err(Error::invalid(format!("{flag} requires --cover-letter or single patch")));
    }
    let mut comment = Vec::new();
    let store = ctx.objects::<H>()?;
    if let Some(prior) = comparison {
        comment.extend_from_slice(if spec.interdiff.is_some() { b"\nInterdiff" } else { b"\nRange-diff" });
        if let Some(v) = spec.version.and_then(|v| revision::number(v).ok()).and_then(|v| v.checked_sub(1)) {
            write!(comment, " against v{v}").map_err(output_error)?;
        }
        comment.extend_from_slice(b":\n");
        if spec.interdiff.is_some() {
            let before = crate::ranges::commit(ctx, &store, prior)?;
            let tree = revision::tree(&store, tip, &mut Vec::new())?;
            let mut patch = Vec::new();
            let mut flags = vec!["-p".into(), "--no-color".into(), "--".into()];
            flags.extend_from_slice(opts.paths);
            LogDiff::mail(ctx, &flags, !opts.no_binary)?.render(&store, minimum, Some(before), tree, &mut patch)?;
            for line in patch.split_inclusive(|&c| c == b'\n') {
                if !cover {
                    comment.extend_from_slice(b"  ");
                }
                comment.extend_from_slice(line);
            }
        } else {
            let base = base.ok_or_else(|| Error::unsupported("root range-diff commentary"))?;
            comment.extend_from_slice(&crate::range_diff::commentary::<H>(
                ctx,
                prior,
                base.hex().as_bytes(),
                tip.hex().as_bytes(),
                spec.range_notes.as_ref().unwrap_or(&spec.notes),
                spec.factor.unwrap_or(999),
            )?);
        }
    }
    if !cover {
        if let Some((_, _, content)) = series.first_mut() {
            let end = if opts.signature.is_empty() {
                content.len()
            } else {
                content.windows(5).rposition(|s| s == b"\n-- \n").map_or(content.len(), |n| n + 1)
            };
            content.splice(end..end, comment);
        }
        return Ok(false);
    }
    let mut header = b"From ".to_vec();
    if opts.zero {
        header.extend(std::iter::repeat_n(b'0', H::LEN * 2));
    } else {
        header.extend_from_slice(tip.hex().as_bytes());
    }
    header.extend_from_slice(b" Mon Sep 17 00:00:00 2001\nFrom: ");
    let actor = ctx.repo.config.committer()?;
    let person = Person::parse(&actor, b"");
    header.extend_from_slice(person.name);
    header.extend_from_slice(b" <");
    header.extend_from_slice(person.email);
    header.extend_from_slice(b">\nDate: ");
    // An overridden cover sender supplies an identity without a timestamp.
    let date = if matches!(spec.sender, super::headers::Sender::Author) { person.date } else { b"0 +0000" };
    date_value(date, b"rfc", &mut header)?;
    let (cover_title, mut content) = super::cover::text(ctx, opts, tip)?;
    if let Some(format) = spec.list.as_deref().filter(|v| *v != b"shortlog") {
        let format = match format {
            b"modern" => b"%w(72)[%(count)/%(total)] %s".as_slice(),
            value if value.starts_with(b"log:") => value.strip_prefix(b"log:").unwrap_or_default(),
            value if value.contains(&b'%') => value,
            _ => return Err(Error::invalid("commit list is not a valid format string")),
        };
        let mut raw = Vec::new();
        let mut line = Vec::new();
        for (n, &id) in ids.iter().rev().enumerate() {
            let mut fmt = crate::pretty::Format { style: b"format:".to_vec(), ..Default::default() };
            let mut rest = format;
            while let Some((&byte, tail)) = rest.split_first() {
                rest = tail;
                if byte == b'%'
                    && let Some(tail) = rest.strip_prefix(b"(count)")
                {
                    write!(fmt.style, "{}", n + 1).map_err(output_error)?;
                    rest = tail;
                } else if byte == b'%'
                    && let Some(tail) = rest.strip_prefix(b"(total)")
                {
                    write!(fmt.style, "{}", ids.len()).map_err(output_error)?;
                    rest = tail;
                } else {
                    fmt.style.push(byte);
                    if byte == b'%'
                        && let Some(tail) = rest.strip_prefix(b"%")
                    {
                        fmt.style.push(b'%');
                        rest = tail;
                    }
                }
            }
            store.read(&id, &mut raw)?;
            let commit = fori_history::Commit::parse(&raw)?;
            let encoding = commit.encoding();
            line.clear();
            crate::pretty::Entry {
                id,
                commit,
                raw: &raw,
                encoding,
                store: &store,
                minimum,
                width: None,
                refs: b"",
                notes: b"",
            }
            .render(&fmt, &mut line)?;
            if content.len().saturating_add(line.len()) > 128 << 20 {
                return Err(Error::invalid("oversized commit list"));
            }
            content.extend_from_slice(&line);
            content.push(b'\n');
        }
        content.push(b'\n');
    } else {
        let mut authors = BTreeMap::<&[u8], Vec<&[u8]>>::new();
        for (head, title, _) in series.iter().rev() {
            authors.entry(Person::parse(head, b"From: ").name).or_default().push(title);
        }
        for (author, titles) in authors {
            content.extend_from_slice(author);
            writeln!(content, " ({}):", titles.len()).map_err(output_error)?;
            for title in titles {
                content.extend_from_slice(b"  ");
                let mut width = 2usize;
                for word in title.split(|c| c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
                    if width > 2 && width.saturating_add(word.len()) >= 72 {
                        content.extend_from_slice(b"\n    ");
                        width = 4;
                    } else if width > 2 {
                        content.push(b' ');
                        width = width.saturating_add(1);
                    }
                    content.extend_from_slice(word);
                    width = width.saturating_add(word.len());
                }
                content.push(b'\n');
            }
            content.push(b'\n');
        }
    }
    if let Some(base) = base {
        let mut flags = vec!["--stat".into(), "--no-color".into()];
        flags.extend(opts.diff.iter().filter(|a| *a == "--no-renames" || *a == "-M").cloned());
        flags.extend_from_slice(&opts.widths);
        flags.push("--".into());
        flags.extend_from_slice(opts.paths);
        let diff = LogDiff::parse(ctx, &flags)?.with_merge_summary();
        let mut scratch = Vec::new();
        diff.render(
            &store,
            minimum,
            Some(revision::tree(&store, base, &mut scratch)?),
            revision::tree(&store, tip, &mut scratch)?,
            &mut content,
        )?;
    }
    if comment.is_empty() && !content.ends_with(b"\n\n") {
        content.push(b'\n');
    }
    if base.is_none() && content.ends_with(b"\n\n") && comment.starts_with(b"\n") {
        content.pop();
    }
    content.extend_from_slice(&comment);
    if !opts.signature.is_empty() {
        content.extend_from_slice(b"-- \n");
        content.extend_from_slice(opts.signature);
        if !content.ends_with(b"\n") {
            content.push(b'\n');
        }
        content.push(b'\n');
    }
    series.push((header, cover_title, content));
    Ok(true)
}
