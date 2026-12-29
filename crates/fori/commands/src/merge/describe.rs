use super::options::Options;
use crate::{Context, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Need, Page, Tag};
use fori_odb::ObjectStore;
use std::io::Write;

/// MERGE_HEAD retains the unpeeled tag, while the second parent must be
/// the commit it names. The two IDs differ even for an unsigned tag.
pub(super) struct Source<H: HashKind> {
    pub head: Id<H>,
    pub parent: Id<H>,
}

pub(super) fn describe<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    branch: &[u8],
    before: Id<H>,
    next: Id<H>,
) -> Result<(Source<H>, Vec<u8>)> {
    let source = revision::resolve::<H>(ctx, opts.name)?;
    let kind = match source.name.as_deref() {
        Some(s) if s.starts_with(b"refs/heads/") => b"branch".as_slice(),
        Some(s) if s.starts_with(b"refs/remotes/") => b"remote-tracking branch",
        Some(s) if s.starts_with(b"refs/tags/") => b"tag",
        _ if source.name.is_none() || opts.message.is_some() || opts.squash => b"commit",
        _ => return Err(Error::unsupported("merge source description")),
    };
    let mut title = if let Some(msg) = &opts.message {
        msg.clone()
    } else {
        let mut title = if let Some(description) = &opts.fetched {
            [b"Merge ".as_slice(), description].concat()
        } else {
            let name = if revision::upstream_selector(opts.name) {
                source
                    .name
                    .as_deref()
                    .and_then(|s| s.strip_prefix(b"refs/heads/").or_else(|| s.strip_prefix(b"refs/remotes/")))
                    .unwrap_or(opts.name)
            } else {
                opts.name
            };
            [b"Merge ".as_slice(), kind, b" '", name, b"'"].concat()
        };
        // A detached HEAD is itself the destination name.
        let dest = opts.into.unwrap_or_else(|| branch.strip_prefix(b"refs/heads/").unwrap_or(branch));
        super::append_destination(&ctx.repo.config, dest, &mut title);
        title
    };
    if source.id != next {
        let mut raw = Vec::new();
        if objects.read(&source.id, &mut raw)? != ObjectKind::Tag {
            return Err(Error::unsupported("non-commit merge source"));
        }
        let tag = Tag::<H>::parse(&raw)?;
        if tag.signatures().next().is_some() || tag.message().windows(11).any(|part| part == b"-----BEGIN ") {
            return Err(Error::unsupported("signed merge tag"));
        }
        if opts.message.is_none() && !tag.message().is_empty() {
            title.extend_from_slice(b"\n\n");
            title.extend_from_slice(tag.message().trim_ascii_end());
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
        if kind == b"tag" {
            title.extend_from_slice(b"tag '");
            title.extend_from_slice(opts.name);
            title.push(b'\'');
        } else {
            title.extend_from_slice(opts.name);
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
    Ok((Source { head: source.id, parent: next }, title))
}
