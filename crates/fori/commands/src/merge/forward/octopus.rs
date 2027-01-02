//! Reduce the requested parents before building the message. Keep intermediate
//! trees private until every leg has been checked.
use super::Options;
use crate::{Context, merge, ranges, stage};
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
    store: &dyn fori_refs::RefStore<H>,
    objects: &ObjectStore<H>,
    before: Id<H>,
    branch: &[u8],
    opts: &Options<'a>,
    mut tips: Vec<(Id<H>, Vec<u8>)>,
) -> Result<Option<Group<'a, H>>> {
    if opts.log != 0 || opts.methods.len() > 1 || ctx.repo.config.get("pull.octopus").is_some() {
        return Err(Error::unsupported("octopus strategy or log options"));
    }
    let explicit = tips.is_empty();
    if explicit {
        for &name in std::iter::once(&opts.name).chain(&opts.other) {
            let Some(source) = super::source(ctx, store, objects, name)? else { return Ok(None) };
            let label = match source.name.as_deref() {
                Some(s) if s.starts_with(b"refs/tags/") => b"tag '".as_slice(),
                Some(s) if s.starts_with(b"refs/heads/") => b"branch '",
                Some(s) if s.starts_with(b"refs/remotes/") => b"remote-tracking branch '",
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
            let tag = unsigned_tag::<H>(&data)?;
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
                keep_head = false;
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
        return Ok(Some(Group { heads, raw, title: Vec::new(), progress, names, keep_head }));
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
        let mut title = describe(&labels)?;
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
    Ok(Some(Group { heads, raw, title, progress, names, keep_head }))
}

fn unsigned_tag<H: HashKind>(data: &[u8]) -> Result<fori_history::Tag<'_, H>> {
    let tag = fori_history::Tag::<H>::parse(data)?;
    if tag.kind != ObjectKind::Commit {
        return Err(Error::unsupported("nested octopus tag"));
    }
    if tag.signatures().next().is_some() {
        return Err(Error::unsupported("signed tags in a multi-head merge; merge the signed tag separately"));
    }
    Ok(tag)
}

#[test]
fn signed_octopus_tag_is_not_silently_peeled() -> Result<()> {
    let mut raw = b"object 1111111111111111111111111111111111111111\ntype commit\ntag topic\n\nmessage\n".to_vec();
    unsigned_tag::<fori_core::Sha1>(&raw)?;
    raw.extend_from_slice(b"-----BEGIN PGP SIGNATURE-----\nfixture\n-----END PGP SIGNATURE-----\n");
    assert!(unsigned_tag::<fori_core::Sha1>(&raw).is_err_and(|e| e.to_string().contains("signed tags")));
    Ok(())
}

// Keep source order, but group each source's descriptions by kind.
fn describe(labels: &[&[u8]]) -> Result<Vec<u8>> {
    let kinds = [
        ("branch ", "branches "),
        ("remote-tracking branch ", "remote-tracking branches "),
        ("tag ", "tags "),
        ("commit ", "commits "),
    ];
    let mut sources = Vec::new();
    let mut entries = Vec::new();
    for &label in labels {
        let (name, source) = match label.windows(5).position(|s| s == b"' of ") {
            Some(i) => (&label[..=i], &label[i + 5..]),
            None if label.ends_with(b"'") => (label, b".".as_slice()),
            None => (b"".as_slice(), label),
        };
        if !name.is_empty() && !kinds.iter().any(|(kind, _)| name.starts_with(kind.as_bytes())) {
            return Err(Error::unsupported("octopus source description"));
        }
        if !sources.contains(&source) {
            sources.push(source);
        }
        entries.push((source, name));
    }
    let mut title = b"Merge ".to_vec();
    for (i, source) in sources.into_iter().enumerate() {
        if i != 0 {
            title.extend_from_slice(b"; ");
        }
        let mut parts = Vec::new();
        if entries.contains(&(source, b"")) {
            parts.push(b"HEAD".to_vec());
        }
        for (kind, plural) in kinds {
            let names: Vec<_> = entries
                .iter()
                .filter(|(s, _)| *s == source)
                .filter_map(|(_, n)| n.strip_prefix(kind.as_bytes()))
                .collect();
            if let Some((last, rest)) = names.split_last() {
                let mut part = if rest.is_empty() { kind } else { plural }.as_bytes().to_vec();
                if !rest.is_empty() {
                    part.extend(rest.join(b", ".as_slice()));
                    part.extend_from_slice(b" and ");
                }
                part.extend_from_slice(last);
                parts.push(part);
            }
        }
        if parts.len() == 1 && entries.contains(&(source, b"")) {
            title.extend_from_slice(source);
        } else {
            title.extend(parts.join(b", ".as_slice()));
            if source != b"." {
                title.extend_from_slice(b" of ");
                title.extend_from_slice(source);
            }
        }
    }
    Ok(title)
}

/// Octopus uses the ancestor entries independently, not ort's recursive
/// merge of the ancestors. Pick the stage-one entry path by path.
fn effective_base<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    bases: &[Id<H>],
    sides: [Id<H>; 2],
    plan: &fori_diff::merge::Plan<H>,
) -> Result<Merged<H>> {
    use fori_index::{Edit, Entry, Index};
    let materialized = stage::Store(objects).materialize(ctx)?;
    let source = merge::preflight::Proposed { trees: &materialized, plan: Some(plan) };
    let mut paths = std::collections::BTreeMap::<Vec<u8>, [Option<fori_diff::Item<H>>; 8]>::new();
    for (slot, &tree) in sides.iter().chain(bases).enumerate() {
        crate::read_tree::unpack(&source, Some(tree), |path, item| {
            paths.entry(path.to_vec()).or_default()[slot] = Some(item);
            Ok(())
        })?;
    }
    let mut entries = Vec::new();
    for (path, rows) in &paths {
        if memchr::memchr_iter(b'/', path).any(|i| paths.contains_key(&path[..i])) {
            return Err(Error::unsupported("directory/file collision with multiple octopus bases"));
        }
        let ancestors = &rows[2..2 + bases.len()];
        let [ours, theirs] = [rows[0], rows[1]];
        let ancestor = match (ancestors.contains(&ours), ancestors.contains(&theirs)) {
            (true, false) => ours,
            (false, true) => theirs,
            (true, true) if ours != theirs && ours.is_some() && theirs.is_some() => None,
            (true, true) if ours != theirs => ours.or(theirs),
            _ => ancestors.iter().copied().flatten().next(),
        };
        if let Some(item) = ancestor {
            entries.push(Edit::Put(Entry {
                path,
                stage: 0,
                id: item.id,
                mode: item.mode,
                flags: Default::default(),
                stat: Default::default(),
            }));
        }
    }
    let scratch = stage::PrivateTrees { store: stage::Store(objects), trees: Default::default(), blobs: None };
    let empty = Index::empty();
    let (root, _) = fori_diff::trees_for_splice(&scratch, &empty.splice(&entries, &Default::default())?)?;
    Ok(Merged { root, plan: fori_diff::merge::Plan { trees: scratch.trees.into_inner(), ..Default::default() } })
}

#[derive(Default)]
pub(super) struct Automatic<H: HashKind> {
    pub paths: std::collections::BTreeMap<Vec<u8>, fori_diff::merge::Stages<H>>,
    pub failed: Vec<Vec<u8>>,
    pub prior: fori_diff::merge::Plan<H>,
}

pub(super) fn fold<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    index: &fori_index::Image<H>,
    (before, old): (Id<H>, Id<H>),
    heads: &[Id<H>],
    opts: &Options<'_>,
    progress: &mut Vec<u8>,
) -> Result<(Merged<H>, Automatic<H>)> {
    use fori_diff::merge::Kind;
    let mut automatic = Automatic::default();
    let lines = std::mem::take(progress);
    let mut history = ranges::history(ctx, objects)?;
    let mut parents = vec![before];
    let mut merge = merge::replay_trees(&ctx.repo, objects, index, old)?;
    let mut result = Merged { root: old, plan: Default::default() };
    let mut scratch = Vec::new();
    let strategy = fori_diff::merge::Options { renames: None, ..opts.strategy };
    let mut lines = lines.split_inclusive(|b| *b == b'\n');
    let mut non_ff = false;
    for &head in heads {
        let pretty = lines.next().ok_or_else(|| Error::invalid("missing octopus description"))?;
        let bases = history.merge_bases(head, &parents)?;
        if bases.is_empty() || bases.len() > 6 {
            return Err(Error::unsupported("octopus requires one to six merge bases per leg"));
        }
        if bases.contains(&head) {
            progress.extend_from_slice(&[b"Already up to date with ".as_slice(), pretty].concat());
            continue;
        }
        let pos = history.position(head)?;
        let tree = history.get(pos)?.tree;
        if !non_ff && bases == parents {
            progress.extend_from_slice(&[b"Fast-forwarding to: ".as_slice(), pretty].concat());
            parents[0] = head;
            result.root = tree;
            continue;
        }
        non_ff = true;
        progress.extend_from_slice(&[b"Trying simple merge with ".as_slice(), pretty].concat());
        let trees = bases
            .into_iter()
            .map(|id| {
                let pos = history.position(id)?;
                Ok(history.get(pos)?.tree)
            })
            .collect::<Result<Vec<_>>>()?;
        let Merged { root: base, plan: synthetic } = if let [base] = trees.as_slice() {
            Merged { root: *base, plan: Default::default() }
        } else {
            effective_base(ctx, objects, &trees, [result.root, tree], &result.plan)?
        };
        let mut temporary = Vec::new();
        for (id, data) in synthetic.trees {
            if let std::collections::btree_map::Entry::Vacant(slot) = result.plan.trees.entry(id) {
                slot.insert(data);
                temporary.push(id);
            }
        }
        let next = merge([base, result.root, tree], &strategy, &result.plan)?;
        if !next.plan.gitlink_forwards.is_empty() {
            return Err(Error::unsupported("octopus submodule update"));
        }
        let needs_auto = !next.plan.messages.is_empty() || !next.plan.clean();
        if needs_auto {
            progress.extend_from_slice(b"Simple merge did not work, trying automatic merge.\n");
            for message in &next.plan.messages {
                let [path] = message.paths.as_slice() else {
                    return Err(Error::unsupported("multi-path octopus conflict"));
                };
                if !matches!(message.kind, Kind::AutoMerging | Kind::Contents) {
                    return Err(Error::unsupported("non-content octopus conflict"));
                }
                automatic.paths.entry(path.clone()).or_default();
            }
            if !next.plan.conflicts.keys().all(|path| automatic.paths.contains_key(path)) {
                return Err(Error::unsupported("unclassified octopus conflict"));
            }
            let materialized = crate::stage::Store(objects).materialize(ctx)?;
            let source = merge::preflight::Proposed { trees: &materialized, plan: Some(&result.plan) };
            for (slot, id) in [base, result.root, tree].into_iter().enumerate() {
                crate::read_tree::unpack(&source, Some(id), |path, item| {
                    if let Some(stages) = automatic.paths.get_mut(path) {
                        stages[slot] = Some(item);
                    }
                    Ok(())
                })?;
            }
            let mut cleaner =
                fori_work::Cleaner::with_blobs(&ctx.repo, index, |id, buf| objects.read(id, buf).map(|_| ()))?;
            if index.extension(b"sdir").is_some() || ctx.repo.config.boolean("core.sparsecheckout", false)? {
                return Err(Error::unsupported("sparse automatic octopus"));
            }
            for (path, stages) in &automatic.paths {
                let [a, Some(b), Some(c)] = stages else {
                    return Err(Error::unsupported("missing octopus stage"));
                };
                if a.is_some_and(|a| a.mode != b.mode)
                    || b.mode != c.mode
                    || !matches!(b.mode, 0o100644 | 0o100755)
                    || cleaner.would_convert(path)?
                {
                    return Err(Error::unsupported("octopus mode or conversion"));
                }
                for item in stages.iter().flatten() {
                    let data = if let Some(blob) = result.plan.blobs.get(&item.id) {
                        blob
                    } else {
                        objects.read(&item.id, &mut scratch)?;
                        &scratch
                    };
                    if data.iter().take(8000).any(|&b| b == 0) {
                        return Err(Error::unsupported("binary one-file merge"));
                    }
                }
            }
        }
        for id in temporary {
            result.plan.trees.remove(&id);
        }
        if needs_auto {
            if heads.last() == Some(&head) {
                if !next.plan.clean() {
                    automatic.prior = std::mem::take(&mut result.plan);
                    result.plan.trees.clone_from(&automatic.prior.trees);
                }
                result.plan.conflicts = next.plan.conflicts;
            } else {
                for path in automatic.paths.keys() {
                    progress.extend_from_slice(&[b"Auto-merging ".as_slice(), path, b"\n"].concat());
                }
                automatic.paths.clear();
                if !next.plan.clean() {
                    automatic.failed = next.plan.conflicts.into_keys().collect();
                    progress.extend_from_slice(b"Automated merge did not work.\nShould not be doing an octopus.\n");
                    break;
                }
            }
        }
        result.root = next.root;
        result.plan.trees.extend(next.plan.trees);
        result.plan.blobs.extend(next.plan.blobs);
        parents.push(head);
    }
    if !automatic.paths.is_empty() {
        merge::checkout::check_attributes(ctx, objects, old, &result)?;
    }
    Ok((result, automatic))
}
