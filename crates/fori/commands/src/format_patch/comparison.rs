//! Resolve range-diff and cover commentary before opening any output file.
use super::{Context, Error, HashKind, LogDiff, Mail, Person, Result, headers::Sender, output_error, revision};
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
    pub sender: Option<Vec<u8>>,
    pub force_from: bool,
    pub version: Option<&'a [u8]>,
    pub notes: Selection,
    pub range_notes: Option<Selection>,
}
impl<'a> Comparison<'a> {
    pub(super) fn configure(&mut self, ctx: &Context<'_>, headers: &mut super::headers::Headers) -> Result<Sender> {
        let mut sender = Sender::Author;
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
                b"format.from" => sender = Sender::configured(value),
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
                    if value.is_some_and(|v| v.eq_ignore_ascii_case(b"auto")) {
                        // Auto enables numbering for series without clearing a previous true.
                        self.numbered = self.numbered.filter(|&n| n);
                    } else {
                        self.numbered = Some(fori_repo::config_boolean(value)?);
                    }
                }
                b"format.coverfromdescription" => {
                    self.description = super::cover::Mode::parse(value.unwrap_or_default())?
                }
                b"format.coverletter" => {
                    self.auto_cover = value.is_some_and(|v| v.eq_ignore_ascii_case(b"auto"));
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
        Ok(sender)
    }
    pub(super) fn option(&mut self, arg: &'a [u8]) -> Result<bool> {
        match arg {
            b"--cover-letter" | b"--no-cover-letter" => self.cover = Some(arg == b"--cover-letter"),
            b"--thread" => self.thread = super::headers::Thread::Shallow,
            b"--no-thread" => self.thread = super::headers::Thread::Off,
            _ if let Some(style) = arg.strip_prefix(b"--thread=") => {
                self.thread = super::headers::Thread::parse(Some(style))?
            }
            b"--no-commit-list-format" => self.list = None,
            b"--no-range-diff-notes" => self.range_notes = Some(Selection::default()),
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
        let pos = history.position(id)?;
        let parent = history.get(pos)?.parents.first().copied().map(|p| history.id(p)).transpose()?;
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
    let mut walk = history.excluding(ids, &[base], Default::default())?;
    while let Some(id) = walk.next() {
        let id = id?;
        if included.contains(&id) {
            continue;
        }
        store.read(&walk.overrides().resolve(id)?, &mut raw)?;
        let commit = fori_history::Commit::<H>::parse(&raw)?;
        if crate::pretty::display_parents(&commit, walk.graft_parents(id)).nth(1).is_some() {
            continue;
        }
        if patches.len() >= 65_536 {
            return Err(Error::unsupported("too many prerequisite patches"));
        }
        let parent = crate::patch_id::parent_tree(store, walk.overrides(), id, &commit, &mut scratch)?;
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
    (ids, parents): (&[Id<H>], Vec<Id<H>>),
    overrides: &fori_history::Overrides<H>,
    minimum: usize,
    mut diff: LogDiff,
) -> Result<bool> {
    let spec = &opts.comparison;
    let Some(&tip) = ids.first() else { return Ok(false) };
    let comparison = spec.previous.or(spec.interdiff);
    let cover = spec.cover.unwrap_or((spec.auto_cover || comparison.is_some()) && series.len() > 1);
    if !cover && comparison.is_none() {
        return Ok(false);
    }
    if !cover && series.len() > 1 {
        let flag = if spec.interdiff.is_some() { "--interdiff" } else { "--range-diff" };
        return Err(Error::invalid(format!("{flag} requires --cover-letter or single patch")));
    }
    // A cover diff needs exactly one distinct parent outside the selected commits.
    let selected: std::collections::HashSet<_> = ids.iter().copied().collect();
    let mut edges = parents.into_iter().filter(|id| !selected.contains(id));
    let base = edges.next().filter(|first| edges.all(|id| id == *first));
    let mut comment = Vec::new();
    let store = ctx.objects::<H>()?;
    for (prior, interdiff) in [(spec.interdiff, true), (spec.previous, false)] {
        let Some(prior) = prior else { continue };
        if !cover || comment.is_empty() {
            comment.push(b'\n');
        }
        comment.extend_from_slice(if interdiff { b"Interdiff" } else { b"Range-diff" });
        if let Some(v) = spec.version.and_then(|v| revision::number(v).ok()).and_then(|v| v.checked_sub(1)) {
            write!(comment, " against v{v}").map_err(output_error)?;
        }
        comment.extend_from_slice(b":\n");
        if interdiff {
            let before = overrides.resolve(crate::ranges::commit(ctx, &store, prior)?)?;
            let tree = revision::tree(&store, overrides.resolve(tip)?, &mut Vec::new())?;
            let mut patch = Vec::new();
            diff.mail_comparison(false);
            diff.render(&store, minimum, Some(before), tree, &mut patch)?;
            for line in patch.split_inclusive(|&c| c == b'\n') {
                if !cover {
                    comment.extend_from_slice(b"  ");
                }
                comment.extend_from_slice(line);
            }
        } else {
            // Unlike interdiff, range-diff compares full commits even for path-limited mail.
            comment.extend_from_slice(&crate::range_diff::commentary::<H>(
                ctx,
                prior,
                base,
                tip.hex().as_bytes(),
                spec.range_notes.as_ref().unwrap_or(&spec.notes),
                spec.factor.unwrap_or(999),
            )?);
        }
    }
    if !cover {
        if let Some((_, _, content)) = series.first_mut() {
            content.append(&mut comment);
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
    let actor;
    let person = if let Some(sender) = &spec.sender {
        Person::parse(sender, b"")
    } else {
        actor = ctx.repo.config.committer()?;
        Person::parse(&actor, b"")
    };
    super::headers::sender(&mut header, &person, opts.encode, b"UTF-8")?;
    header.extend_from_slice(b"\nDate: ");
    super::headers::cover_date(person.date, &mut header)?;
    let (cover_title, mut content) = super::cover::text::<H>(ctx, opts)?;
    if let Some(format) = spec.list.as_deref().filter(|v| *v != b"shortlog") {
        let format = match format {
            b"modern" => b"%w(72)[%(count)/%(total)] %s".as_slice(),
            value if value.starts_with(b"log:") => value.strip_prefix(b"log:").unwrap_or_default(),
            value if value.contains(&b'%') => value,
            _ => {
                return Err(Error::invalid(format!(
                    "'{}' is not a valid format string",
                    String::from_utf8_lossy(format)
                )));
            }
        };
        let mut fmt = super::cover::list_format(ctx, format)?;
        // Cover placeholders use plain short labels, independently of log decoration settings.
        let labels = if fmt.decorations() { crate::log::cover_labels(ctx, &store, ids)? } else { Default::default() };
        let total = ids.len().to_string();
        let digits = total.len();
        let mut raw = Vec::new();
        let mut line = Vec::new();
        for (n, &id) in ids.iter().rev().enumerate() {
            fmt.source.clear();
            write!(fmt.source, "{:0digits$}", n + 1).map_err(output_error)?;
            store.read(&overrides.resolve(id)?, &mut raw)?;
            let commit = fori_history::Commit::parse(&raw)?;
            let encoding = commit.encoding();
            line.clear();
            crate::pretty::Entry {
                id,
                commit,
                raw: &raw,
                encoding,
                store: &store,
                // The cover's pretty context has no log abbreviation limit.
                minimum: usize::MAX,
                width: None,
                refs: labels.get(&id).map_or(&[], Vec::as_slice),
                notes: total.as_bytes(),
            }
            .render_with_parents(&fmt, &mut line, overrides.parents(id))?;
            if content.len().saturating_add(line.len()) > 128 << 20 {
                return Err(Error::invalid("oversized commit list"));
            }
            content.extend_from_slice(&line);
            content.push(b'\n');
        }
        content.push(b'\n');
    } else {
        let mut map = crate::pretty::mailmap::Map::default();
        map.load(ctx)?;
        let mut authors = BTreeMap::<&[u8], Vec<&[u8]>>::new();
        for (head, title, _) in series.iter().rev() {
            let author = map.apply(Person::parse(head, b"From: "));
            let title = if title.is_empty() { b"<none>".as_slice() } else { title.trim_ascii_start() };
            let subject = title
                .strip_prefix(b"[PATCH")
                .and_then(|rest| rest.splitn(2, |&c| c == b']').nth(1))
                .map_or(title, <[u8]>::trim_ascii_start);
            authors.entry(author.name).or_default().push(subject);
        }
        let wrap = crate::shortlog::wrap::Wrap { width: 72, first: 2, later: 4 };
        for (author, titles) in authors {
            content.extend_from_slice(author);
            writeln!(content, " ({}):", titles.len()).map_err(output_error)?;
            for title in titles {
                wrap.write(&mut content, title).map_err(output_error)?;
                content.push(b'\n');
            }
            content.push(b'\n');
        }
    }
    if let Some(base) = base {
        diff.mail_comparison(true);
        let mut scratch = Vec::new();
        let old = Some(revision::tree(&store, overrides.resolve(base)?, &mut scratch)?);
        let new = revision::tree(&store, overrides.resolve(tip)?, &mut scratch)?;
        if diff.needs_attributes() {
            diff.render_mail(Some(ctx), &store, minimum, old, new, &mut content)?;
        } else {
            diff.render(&store, minimum, old, new, &mut content)?;
        }
    }
    // A unique base adds a diffstat separator even when the filter removed every pair.
    if comment.is_empty() && base.is_some() {
        content.push(b'\n');
    }
    if base.is_none() && content.ends_with(b"\n\n") && comment.starts_with(b"\n") {
        content.pop();
    }
    content.extend_from_slice(&comment);
    series.push((header, cover_title, content));
    Ok(true)
}
