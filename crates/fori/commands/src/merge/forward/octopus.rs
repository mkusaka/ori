//! Reduce the requested parents before building the message. Keep intermediate
//! trees private until every leg of the simple, clean octopus has succeeded.
use super::Options;
use crate::{Context, merge, ranges, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::merge::Merged;
use fori_odb::ObjectStore;

pub(super) struct Group<'a, H: HashKind> {
    pub heads: Vec<Id<H>>,
    pub raw: Vec<Id<H>>,
    pub title: Vec<u8>,
    pub progress: Vec<u8>,
    pub names: Vec<&'a [u8]>,
    pub keep_head: bool,
}

pub(super) fn group<'a, H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    before: Id<H>,
    branch: &[u8],
    opts: &Options<'a>,
    mut tips: Vec<(Id<H>, Vec<u8>)>,
) -> Result<Group<'a, H>> {
    if opts.log != 0 || opts.methods.len() > 1 || ctx.repo.config.get("pull.octopus").is_some() {
        return Err(Error::unsupported("octopus strategy or log options"));
    }
    let explicit = tips.is_empty();
    if explicit {
        for &name in std::iter::once(&opts.name).chain(&opts.other) {
            let source = revision::resolve_as::<H>(ctx, name, revision::ambiguity::Hint::Committish, false)?;
            let label = match source.name.as_deref() {
                Some(s) if s.starts_with(b"refs/tags/") => b"tag '".as_slice(),
                Some(s) if s.starts_with(b"refs/heads/") => b"branch '",
                _ if name == b"HEAD"
                    || opts.message.is_some()
                    || name.ends_with(b"^0")
                    || name == source.id.hex().as_bytes() =>
                {
                    b"commit '"
                }
                _ => return Err(Error::unsupported("octopus source description")),
            };
            tips.push((source.id, [label, name, b"'"].concat()));
        }
    }
    if tips.len() > 64 {
        return Err(Error::unsupported("more than 64 octopus heads"));
    }
    let mut history = ranges::history(ctx, objects)?;
    let mut heads = Vec::new();
    let mut tags = Vec::new();
    for (id, _) in &mut tips {
        let original = *id;
        let mut message = None;
        if objects.header(id)?.0 == ObjectKind::Tag {
            let mut data = Vec::new();
            objects.read(id, &mut data)?;
            let tag = fori_history::Tag::<H>::parse(&data)?;
            if tag.kind != ObjectKind::Commit
                || !crate::verify_signature::split_tag(&tag, &data, &mut Vec::new())?.1.is_empty()
            {
                return Err(Error::unsupported("nested or signed octopus tag"));
            }
            *id = tag.target;
            message = Some(tag.message().trim_ascii_end().to_vec());
        }
        tags.push((original, message));
    }
    let mut raw = Vec::new();
    let mut annotations = Vec::new();
    let mut labels = Vec::new();
    let mut progress = Vec::new();
    let mut requested = std::iter::once(opts.name).chain(opts.other.iter().copied());
    let mut keep_head = true;
    let mut names = Vec::new();
    for ((id, label), (original, message)) in tips.iter().zip(tags) {
        let name = requested.next();
        if heads.contains(id) || history.is_ancestor(*id, before)? {
            continue;
        }
        let mut redundant = false;
        for (other, _) in &tips {
            if id != other && history.is_ancestor(*id, *other)? {
                redundant = true;
                break;
            }
        }
        if !redundant {
            if history.is_ancestor(before, *id)? && opts.ff != super::FastForward::Never {
                if !heads.is_empty() && keep_head {
                    return Err(Error::unsupported("octopus with later redundant HEAD"));
                }
                keep_head = false;
            }
            if heads.is_empty() && !keep_head {
                progress.extend_from_slice(b"Fast-forwarding to: ");
            } else {
                progress.extend_from_slice(b"Trying simple merge with ");
            }
            if explicit && let Some(name) = name {
                names.push(name);
                progress.extend_from_slice(name);
            } else {
                progress.extend_from_slice(id.hex().as_bytes());
            }
            progress.push(b'\n');
            heads.push(*id);
            raw.push(original);
            let label = label.strip_suffix(b" of .").unwrap_or(label);
            if let Some(message) = message {
                annotations.push((label, message));
            }
            labels.push(label);
        }
    }
    if opts.ours {
        progress.clear();
    }
    if heads.is_empty() || (explicit && heads.len() == 1) {
        return Ok(Group { heads, raw, title: Vec::new(), progress, names, keep_head });
    }
    if !explicit {
        // fmt-merge-msg keeps every description of each surviving parent,
        // including a named HEAD, but drops subsumed ancestors.
        labels = tips
            .iter()
            .filter(|(id, _)| heads.contains(id) || (*id == before && keep_head))
            .map(|(_, label)| label.strip_suffix(b" of .").unwrap_or(label))
            .collect();
    }
    let title = if let Some(message) = &opts.message {
        message.clone()
    } else {
        let (prefix, plural) = if labels.len() == 1 {
            (b"".as_slice(), b"Merge ".as_slice())
        } else if labels.iter().all(|s| s.starts_with(b"tag '") && s.ends_with(b"'")) {
            (b"tag ".as_slice(), b"Merge tags ".as_slice())
        } else if labels.iter().all(|s| s.starts_with(b"branch '") && s.ends_with(b"'")) {
            (b"branch ".as_slice(), b"Merge branches ".as_slice())
        } else if labels.iter().all(|s| s.starts_with(b"commit '") && s.ends_with(b"'")) {
            (b"commit ".as_slice(), b"Merge commits ".as_slice())
        } else if let [a, b] = labels.as_mut_slice()
            && ((a.starts_with(b"tag '") && b.starts_with(b"branch '"))
                || (a.starts_with(b"branch '") && b.starts_with(b"tag '")))
        {
            if a.starts_with(b"tag '") {
                std::mem::swap(a, b);
            }
            (b"".as_slice(), b"Merge ".as_slice())
        } else {
            return Err(Error::unsupported("mixed octopus descriptions"));
        };
        let mut title = plural.to_vec();
        for (i, label) in labels.iter().enumerate() {
            if i != 0 {
                title.extend_from_slice(if i + 1 == labels.len() && !prefix.is_empty() { b" and " } else { b", " });
            }
            title.extend_from_slice(label.strip_prefix(prefix).ok_or_else(|| Error::invalid("missing merge label"))?);
        }
        merge::append_destination(
            &ctx.repo.config,
            opts.into.unwrap_or_else(|| branch.strip_prefix(b"refs/heads/").unwrap_or(branch)),
            &mut title,
        );
        for (label, message) in &annotations {
            title.extend_from_slice(b"\n\n");
            if annotations.len() > 1 {
                title.extend_from_slice(crate::config::editor::comment(ctx)?);
                title.push(b' ');
                title.extend_from_slice(label);
                title.push(b'\n');
            }
            title.extend_from_slice(message);
        }
        title
    };
    Ok(Group { heads, raw, title, progress, names, keep_head })
}

pub(super) fn fold<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    index: &fori_index::Image<H>,
    before: Id<H>,
    old: Id<H>,
    heads: &[Id<H>],
    opts: &Options<'_>,
) -> Result<Merged<H>> {
    let mut history = ranges::history(ctx, objects)?;
    let mut parents = vec![before];
    let mut merge = merge::replay_trees(&ctx.repo, objects, index, old)?;
    let mut result = Merged { root: old, plan: Default::default() };
    let mut scratch = Vec::new();
    let strategy = fori_diff::merge::Options { renames: None, ..opts.strategy };
    for &head in heads {
        let bases = history.merge_bases(head, &parents)?;
        let [base] = bases.as_slice() else {
            return Err(Error::unsupported("octopus needs one merge base per leg"));
        };
        let base = revision::tree(objects, *base, &mut scratch)?;
        let tree = revision::tree(objects, head, &mut scratch)?;
        let next = merge([base, result.root, tree], &strategy, &result.plan)?;
        if !next.plan.clean() || !next.plan.gitlink_forwards.is_empty() {
            return Err(Error::unsupported("conflicted or recursive octopus"));
        }
        result.root = next.root;
        result.plan.trees.extend(next.plan.trees);
        result.plan.blobs.extend(next.plan.blobs);
        parents.push(head);
    }
    Ok(result)
}
