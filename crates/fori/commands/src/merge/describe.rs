use super::options::Options;
use crate::{Context, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Need, Page, Tag};
use fori_odb::ObjectStore;
use std::io::Write;

/// MERGE_HEAD retains the unpeeled tag, while the second parent must be
/// the commit it names. The two IDs differ even for an unsigned tag.
pub(super) struct Source<H: HashKind> {
    pub heads: Vec<Id<H>>,
    pub parents: Vec<Id<H>>,
    /// Each signed tag, with where its verification report goes in the draft.
    pub signed_tags: Vec<(Vec<u8>, Option<usize>)>,
}

impl<H: HashKind> Source<H> {
    /// Run the configured provider only after the merge preflights. Unlike
    /// --verify-signatures on the tip, a bad tag is reported in the draft.
    pub(super) fn annotate(&self, ctx: &Context<'_>, title: &mut Vec<u8>) -> Result<()> {
        let mut reports = Vec::new();
        for (raw, at) in &self.signed_tags {
            let Some(at) = *at else { continue };
            let tag = Tag::<H>::parse(raw)?;
            let mut unsigned = Vec::new();
            let (payload, armor) = crate::verify_signature::split_tag(&tag, raw, &mut unsigned)?;
            let mut diagnostics = armor.to_vec();
            if !crate::signature::verify_to(ctx, payload, armor, tag.time, &mut diagnostics)?
                && diagnostics.len() == armor.len()
            {
                diagnostics.extend_from_slice(b"gpg verification failed.\n");
            }
            let prefix = crate::config::editor::comment(ctx)?;
            let mut text = b"\n".to_vec();
            for line in diagnostics.strip_suffix(b"\n").unwrap_or(&diagnostics).split(|&b| b == b'\n') {
                text.push(b'\n');
                text.extend_from_slice(prefix);
                if !line.is_empty() && !line.starts_with(b"\t") {
                    text.push(b' ');
                }
                text.extend_from_slice(line);
            }
            if at > title.len() {
                return Err(Error::corrupt("missing signed tag message"));
            }
            reports.push((at, text));
        }
        // Insert from the end so that the earlier positions stay valid.
        for (at, text) in reports.into_iter().rev() {
            title.splice(at..at, text);
        }
        Ok(())
    }
}

// Git recognizes only a run of carets or one trailing ~[0-9]*, and
// only if the remaining spelling names an existing local branch.
fn ancestor_title<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<Option<Vec<u8>>> {
    let (base, early) = if name.ends_with(b"^") {
        let end = name.iter().rposition(|&b| b != b'^').map_or(0, |i| i + 1);
        (name.get(..end).unwrap_or_default(), true)
    } else if let Some(pos) = name.iter().rposition(|&b| b == b'~') {
        let (base, suffix) = name.split_at(pos);
        let digits = suffix.strip_prefix(b"~").unwrap_or_default();
        if !digits.iter().all(u8::is_ascii_digit) {
            return Ok(None);
        }
        (base, digits.is_empty() || digits.iter().any(|&d| d != b'0'))
    } else {
        return Ok(None);
    };
    let full = [b"refs/heads/".as_slice(), base].concat();
    let Ok(branch) = fori_refs::RefName::new(&full) else { return Ok(None) };
    if revision::refs::<H>(&ctx.repo.layout)?.resolve(branch)?.id.is_none() {
        return Ok(None);
    }
    let suffix = if early { b"' (early part)".as_slice() } else { b"'" };
    Ok(Some([b"Merge branch '".as_slice(), base, suffix].concat()))
}

/// Where a signed tag's verification report goes, if the draft takes one.
pub(super) fn report_at(ctx: &Context<'_>, opts: &Options<'_>, title: &[u8]) -> Result<Option<usize>> {
    if opts.message.is_some() {
        return Ok(None);
    }
    crate::signature::check_verification(ctx)?;
    crate::config::editor::comment(ctx)?;
    Ok(Some(title.len()))
}

pub(super) fn throwaway<H: HashKind>(
    store: &dyn fori_refs::RefStore<H>,
    objects: &ObjectStore<H>,
    id: Id<H>,
) -> Result<bool> {
    let mut raw = Vec::new();
    if objects.read(&id, &mut raw)? != ObjectKind::Tag {
        return Ok(false);
    }
    let tag = Tag::<H>::parse(&raw)?;
    let full = [b"refs/tags/".as_slice(), tag.name].concat();
    let Ok(name) = fori_refs::RefName::new(&full) else { return Ok(true) };
    Ok(store.resolve(name)?.id != Some(id))
}

pub(super) fn describe<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    branch: &[u8],
    before: Id<H>,
    next: Id<H>,
    source: revision::Revision<H>,
) -> Result<(Source<H>, Vec<u8>)> {
    let expanded;
    let name = if let Some(rest) = opts.name.strip_prefix(b"@{-")
        && let Some(end) = rest.iter().position(|&b| b == b'}')
        && let Some(n) = revision::number(rest.get(..end).unwrap_or_default())?.checked_sub(1)
        && let Some(mut branch) = crate::refs::previous::<H>(ctx, n)?
    {
        branch.extend_from_slice(rest.get(end + 1..).unwrap_or_default());
        expanded = branch;
        expanded.as_slice()
    } else {
        opts.name
    };
    let kind = match source.name.as_deref() {
        Some(s) if s.starts_with(b"refs/heads/") => b"branch".as_slice(),
        Some(s) if s.starts_with(b"refs/remotes/") => b"remote-tracking branch",
        Some(s) if s.starts_with(b"refs/tags/") => b"tag",
        None if source.id != next => b"tag",
        _ if source.name.is_none() || opts.message.is_some() || opts.squash => b"commit",
        _ => return Err(Error::unsupported("merge source description")),
    };
    let mut title = if let Some(msg) = &opts.message {
        msg.clone()
    } else {
        let mut title = if let Some(description) = &opts.fetched {
            // FETCH_HEAD names the local repository too, but fmt-merge-msg
            // omits the source suffix when merging a branch from `.`.
            let label = if description.starts_with(b"branch '") && description.ends_with(b"' of .") {
                description.strip_suffix(b" of .").unwrap_or(description)
            } else {
                description.as_slice()
            };
            [b"Merge ".as_slice(), label].concat()
        } else if let Some(title) = ancestor_title::<H>(ctx, name)? {
            title
        } else {
            let name = if revision::upstream_selector(name) {
                source
                    .name
                    .as_deref()
                    .and_then(|s| s.strip_prefix(b"refs/heads/").or_else(|| s.strip_prefix(b"refs/remotes/")))
                    .unwrap_or(name)
            } else {
                name
            };
            [b"Merge ".as_slice(), kind, b" '", name, b"'"].concat()
        };
        // A detached HEAD is itself the destination name.
        let dest = opts.into.unwrap_or_else(|| branch.strip_prefix(b"refs/heads/").unwrap_or(branch));
        super::append_destination(&ctx.repo.config, dest, &mut title);
        title
    };
    let mut signed_tags = Vec::new();
    if source.id != next {
        let mut raw = Vec::new();
        if objects.read(&source.id, &mut raw)? != ObjectKind::Tag {
            return Err(Error::unsupported("non-commit merge source"));
        }
        let tag = Tag::<H>::parse(&raw)?;
        let mut unsigned = Vec::new();
        let (payload, armor) = crate::verify_signature::split_tag(&tag, &raw, &mut unsigned)?;
        let message = Tag::<H>::parse(payload)?.message();
        if opts.message.is_none() && !message.is_empty() {
            title.extend_from_slice(b"\n\n");
            title.extend_from_slice(message.trim_ascii_end());
        }
        if !armor.is_empty() {
            let at = if opts.squash { None } else { report_at(ctx, opts, &title)? };
            signed_tags.push((raw, at));
        }
    }
    if opts.log != 0 && !opts.squash {
        let mut graph = ranges::history(ctx, objects)?;
        let mut walk = graph.excluding(&[next], &[before], Default::default())?;
        let mut page = Page::default();
        let mut subjects = Vec::new();
        let mut count = 0usize;
        while walk.read_page(Need::Bodies, 256, &mut page)? {
            for (_, raw) in page.bodies() {
                let commit = Commit::<H>::parse(raw)?;
                if commit.parents().nth(1).is_some() {
                    continue;
                }
                count = count.saturating_add(1);
                if count > opts.log {
                    continue;
                }
                subjects.extend_from_slice(b"\n  ");
                subjects.extend_from_slice(
                    commit
                        .message()
                        .trim_ascii_start()
                        .split(|b| *b == b'\n')
                        .next()
                        .unwrap_or_default()
                        .trim_ascii_end(),
                );
            }
        }
        title.extend_from_slice(b"\n\n* ");
        if let Some(description) = &opts.fetched {
            let label = description
                .strip_prefix(b"branch '")
                .and_then(|s| s.strip_suffix(b"' of ."))
                .or_else(|| description.strip_prefix(b"branch "))
                .unwrap_or(description);
            title.extend_from_slice(label);
        } else if kind == b"tag" {
            title.extend_from_slice(b"tag '");
            title.extend_from_slice(name);
            title.push(b'\'');
        } else {
            title.extend_from_slice(name);
        }
        title.push(b':');
        if count > opts.log {
            write!(title, " ({count} commits)").map_err(crate::output_error)?;
            subjects.extend_from_slice(b"\n  ...");
        }
        title.extend_from_slice(&subjects);
    }
    if opts.squash {
        title.clear();
    }
    Ok((Source { heads: vec![source.id], parents: vec![next], signed_tags }, title))
}
