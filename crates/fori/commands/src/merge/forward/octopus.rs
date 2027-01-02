//! Reduce the requested parents before building the message. Keep intermediate
//! trees private until every leg has been checked.
use super::Options;
use crate::{Context, merge, ranges, stage};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_diff::{
    Item,
    merge::{Merged, Stages},
};
use fori_odb::ObjectStore;

pub(super) struct Group<'a, H: HashKind> {
    pub heads: Vec<Id<H>>,
    pub raw: Vec<Id<H>>,
    pub title: Vec<u8>,
    pub progress: Vec<u8>,
    pub names: Vec<&'a [u8]>,
    pub keep_head: bool,
    /// More strategies follow octopus, so Git announces each one.
    pub fallback: bool,
    pub signed_tags: Vec<(Vec<u8>, Option<usize>)>,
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
    if opts.log != 0 {
        return Err(Error::unsupported("octopus log option"));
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
                // An integrated or redundant head never contributes a title.
                _ => {
                    tips.push((source.id, Vec::new()));
                    continue;
                }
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
        let mut signed = None;
        if objects.header(id)?.0 == ObjectKind::Tag {
            let mut data = Vec::new();
            objects.read(id, &mut data)?;
            let tag = fori_history::Tag::<H>::parse(&data)?;
            if tag.kind != ObjectKind::Commit {
                return Err(Error::unsupported("nested octopus tag"));
            }
            *id = tag.target;
            let mut unsigned = Vec::new();
            let (payload, armor) = crate::verify_signature::split_tag(&tag, &data, &mut unsigned)?;
            message = Some(fori_history::Tag::<H>::parse(payload)?.message().trim_ascii_end().to_vec());
            if !armor.is_empty() {
                signed = Some(data);
            }
        }
        tags.push((original, message, signed));
    }
    let mut raw = Vec::new();
    let mut annotations = Vec::new();
    let mut labels = Vec::new();
    let mut progress = Vec::new();
    let mut requested = std::iter::once(opts.name).chain(opts.other.iter().copied());
    let mut keep_head = true;
    let mut names = Vec::new();
    for ((id, label), (original, message, signed)) in tips.iter().zip(tags) {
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
                annotations.push((label, message, signed));
            }
            labels.push(label);
        }
    }
    if opts.ours {
        progress.clear();
    }
    if heads.is_empty() || (explicit && heads.len() == 1) {
        // FETCH_HEAD reduced to one head loses the tag on the two-head path.
        if !explicit && annotations.iter().any(|(_, _, signed)| signed.is_some()) {
            return Err(Error::unsupported("signed tag in a reduced FETCH_HEAD merge"));
        }
        return Ok(Some(Group {
            heads,
            raw,
            title: Vec::new(),
            progress,
            names,
            keep_head,
            fallback: false,
            signed_tags: Vec::new(),
        }));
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
    // pull.octopus applies only when two or more heads are left. A list is
    // supported while its first strategy, octopus, succeeds.
    let mut strategies = opts.methods.clone();
    if strategies.is_empty()
        && let Some(configured) = ctx.repo.config.get("pull.octopus")
    {
        strategies = configured.split(|&b| b == b' ').filter(|name| !name.is_empty()).collect();
        if strategies.first() != Some(&b"octopus".as_slice()) {
            return Err(Error::unsupported("configured octopus strategy"));
        }
    }
    let fallback = strategies.len() > 1;
    if fallback
        && (strategies.first() != Some(&b"octopus".as_slice())
            || strategies.iter().any(|&name| !matches!(name, b"octopus" | b"resolve" | b"ort" | b"recursive")))
    {
        return Err(Error::unsupported("octopus strategy list"));
    }
    let mut signed_tags = Vec::new();
    let title = if let Some(message) = &opts.message {
        message.clone()
    } else {
        if explicit && labels.iter().any(|label| label.is_empty()) {
            return Err(Error::unsupported("octopus source description"));
        }
        let mut title = describe(&labels)?;
        merge::append_destination(
            &ctx.repo.config,
            opts.into.unwrap_or_else(|| branch.strip_prefix(b"refs/heads/").unwrap_or(branch)),
            &mut title,
        );
        for (label, message, signed) in &annotations {
            title.extend_from_slice(b"\n\n");
            if annotations.len() > 1 {
                title.extend_from_slice(crate::config::editor::comment(ctx)?);
                title.push(b' ');
                title.extend_from_slice(label);
                title.push(b'\n');
            }
            title.extend_from_slice(message);
            if signed.is_some() {
                signed_tags.push(crate::merge::describe::report_at(ctx, opts, &title)?);
            }
        }
        title
    };
    let signed_tags = annotations
        .into_iter()
        .filter_map(|(_, _, signed)| signed)
        .zip(signed_tags.into_iter().chain(std::iter::repeat(None)))
        .collect();
    Ok(Some(Group { heads, raw, title, progress, names, keep_head, fallback, signed_tags }))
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

/// A path in one input of `read-tree -m`: absent, a file, or (`Some(None)`)
/// a directory or file in the way, which unpack-trees treats differently.
type Slot<H> = Option<Option<Item<H>>>;

/// `read-tree -m --aggressive` for one path: the stage-zero result, or the
/// stages it leaves for merge-one-file.
fn trivial<H: HashKind>(
    ancestors: &[Slot<H>],
    ours: Slot<H>,
    theirs: Slot<H>,
) -> std::result::Result<Option<Item<H>>, Stages<H>> {
    let [head, remote] = [ours.flatten(), theirs.flatten()];
    let matches = |side: Option<Item<H>>| {
        head != remote && ancestors.iter().any(|a| if side.is_none() { a.is_none() } else { a.flatten() == side })
    };
    let [head_match, remote_match] = [matches(head), matches(remote)];
    if remote.is_some() && ours != Some(None) && head_match && !remote_match {
        return Ok(remote);
    }
    if head.is_some() && (head == remote || theirs != Some(None) && remote_match && !head_match) {
        return Ok(head);
    }
    let gone = match (head, remote) {
        (None, None) => true,
        (None, Some(_)) => remote_match,
        (Some(_), None) => head_match,
        _ => false,
    };
    if gone {
        return Ok(None);
    }
    let ancestor = ancestors.iter().find_map(|a| a.flatten()).filter(|_| !head_match || !remote_match);
    Err([ancestor, head, remote])
}

/// Both a file and a directory would be needed to add `path` to `entries`.
fn collides<T>(entries: &std::collections::BTreeMap<Vec<u8>, T>, path: &[u8]) -> bool {
    let below = [path, b"/"].concat();
    memchr::memchr_iter(b'/', path).any(|i| entries.contains_key(&path[..i]))
        || entries.range(below.clone()..).next().is_some_and(|(next, _)| next.starts_with(&below))
}

#[derive(Default)]
pub(super) struct Automatic<H: HashKind> {
    pub paths: std::collections::BTreeMap<Vec<u8>, Stages<H>>,
    /// Errors of a leg that stops the merge before the remaining heads.
    pub failed: Vec<u8>,
    pub prior: fori_diff::merge::Plan<H>,
}

/// Follow git-merge-octopus: trivially merge the trees of each head and run
/// git-merge-one-file on what is left, privately. Only the last head may leave
/// unmerged paths; the caller publishes those.
pub(super) fn fold<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    index: &fori_index::Image<H>,
    (before, old): (Id<H>, Id<H>),
    heads: &[Id<H>],
    progress: &mut Vec<u8>,
) -> Result<(Merged<H>, Automatic<H>)> {
    use fori_index::{Edit, Entry, Index};
    use std::collections::BTreeMap;
    let mut automatic = Automatic::default();
    let lines = std::mem::take(progress);
    let mut history = ranges::history(ctx, objects)?;
    let mut parents = vec![before];
    let mut result = Merged { root: old, plan: fori_diff::merge::Plan::default() };
    let mut scratch = Vec::new();
    let mut cleaner = fori_work::Cleaner::with_blobs(&ctx.repo, index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    let mut lines = lines.split_inclusive(|b| *b == b'\n');
    let mut non_ff = false;
    let mut data = Vec::new();
    let policy = crate::effects::index::policy(ctx)?;
    // Each read-tree refuses to move a path with an unstaged edit, even when a
    // later head moves it back. A missing file may be replaced.
    let mut edited =
        |path: &[u8], current: Option<Item<H>>, cleaner: &mut fori_work::Cleaner<'_, H, _>| -> Result<bool> {
            let Some(entry) = index.cursor().get(path, 0)? else { return Ok(false) };
            if current != Some(Item { id: entry.id, mode: entry.mode }) || entry.mode == 0o160000 {
                return Ok(false);
            }
            let Some(stat) = cleaner.stat(path)? else { return Ok(false) };
            if crate::effects::index::mode(&stat, Some(entry.mode), policy).ok() != Some(entry.mode) {
                return Ok(true);
            }
            cleaner.read_observed(path, &stat, &mut data)?;
            Ok(fori_core::hash_object::<H>(ObjectKind::Blob, &data)? != entry.id)
        };
    let not_uptodate = |path: &[u8]| [b"error: Entry '".as_slice(), path, b"' not uptodate. Cannot merge.\n"].concat();
    for &head in heads {
        let pretty = lines.next().ok_or_else(|| Error::invalid("missing octopus description"))?;
        let bases = history.merge_bases(head, &parents)?;
        if bases.is_empty() {
            return Err(Error::unsupported("octopus leg without a merge base"));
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
            let materialized = stage::Store(objects).materialize(ctx)?;
            let source = merge::preflight::Proposed { trees: &materialized, plan: Some(&result.plan) };
            let mut moved = Vec::new();
            fori_diff::tree_to_tree(&source, Some(result.root), Some(tree), |change| {
                moved.push((change.path.to_vec(), change.before));
                Ok(())
            })?;
            for (path, before) in moved {
                if edited(&path, before, &mut cleaner)? {
                    automatic.failed = not_uptodate(&path);
                    break;
                }
            }
            if !automatic.failed.is_empty() {
                break;
            }
            result.root = tree;
            continue;
        }
        non_ff = true;
        progress.extend_from_slice(&[b"Trying simple merge with ".as_slice(), pretty].concat());
        // read-tree takes at most eight trees: the bases and both sides.
        if bases.len() > 6 {
            automatic.failed = b"fatal: I cannot read more than 8 trees\n".to_vec();
            break;
        }
        let mut trees = vec![result.root, tree];
        for id in bases {
            let pos = history.position(id)?;
            trees.push(history.get(pos)?.tree);
        }
        let materialized = stage::Store(objects).materialize(ctx)?;
        let source = merge::preflight::Proposed { trees: &materialized, plan: Some(&result.plan) };
        let mut paths = BTreeMap::<Vec<u8>, Vec<Option<Item<H>>>>::new();
        for (slot, &tree) in trees.iter().enumerate() {
            crate::read_tree::unpack(&source, Some(tree), |path, item| {
                paths.entry(path.to_vec()).or_insert_with(|| vec![None; trees.len()])[slot] = Some(item);
                Ok(())
            })?;
        }
        let mut merged = BTreeMap::<Vec<u8>, Item<H>>::new();
        let mut unmerged = BTreeMap::new();
        for (path, row) in &paths {
            let slots: Vec<Slot<H>> = (0..trees.len())
                .map(|t| {
                    row[t].map(Some).or_else(|| {
                        let below = [path.as_slice(), b"/"].concat();
                        let parent = memchr::memchr_iter(b'/', path)
                            .any(|i| paths.get(&path[..i]).is_some_and(|row| row[t].is_some()));
                        let child = paths
                            .range(below.clone()..)
                            .take_while(|(next, _)| next.starts_with(&below))
                            .any(|(_, row)| row[t].is_some());
                        (parent || child).then_some(None)
                    })
                })
                .collect();
            match trivial(&slots[2..], slots[0], slots[1]) {
                Ok(Some(item)) => _ = merged.insert(path.clone(), item),
                Ok(None) => (),
                Err(stages) => _ = unmerged.insert(path.clone(), stages),
            }
        }
        for (path, row) in &paths {
            if (merged.get(path) != row[0].as_ref() || unmerged.contains_key(path))
                && edited(path, row[0], &mut cleaner)?
            {
                automatic.failed = not_uptodate(path);
                break;
            }
        }
        if !automatic.failed.is_empty() {
            break;
        }
        let mut blobs = BTreeMap::new();
        let (mut output, mut errors, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        if !unmerged.is_empty() {
            progress.extend_from_slice(b"Simple merge did not work, trying automatic merge.\n");
            if index.extension(b"sdir").is_some() || ctx.repo.config.boolean("core.sparsecheckout", false)? {
                return Err(Error::unsupported("sparse automatic octopus"));
            }
            crate::merge_one_file::style(ctx)?;
        }
        for (path, &stages) in &unmerged {
            let label = String::from_utf8_lossy(path);
            if let Some(error) = crate::merge_one_file::refused(path, stages) {
                errors.extend_from_slice(error.as_bytes());
                failed.push(path);
                continue;
            }
            let item = match stages {
                [Some(_), ours, theirs] if ours.is_none() || theirs.is_none() => {
                    if ours.is_some() {
                        output.extend_from_slice(&[b"Removing ".as_slice(), path, b"\n"].concat());
                    }
                    None
                }
                [None, Some(ours), None] => Some(ours),
                [None, ours, Some(theirs)] if ours.is_none_or(|o| o.id == theirs.id) => {
                    if !matches!(theirs.mode, 0o100644 | 0o100755) || cleaner.would_convert_observed(path)? {
                        return Err(Error::unsupported("octopus mode or conversion"));
                    }
                    output.extend_from_slice(&[b"Adding ".as_slice(), path, b"\n"].concat());
                    Some(theirs)
                }
                [ancestor, Some(ours), Some(theirs)] => {
                    if !matches!(ours.mode, 0o100644 | 0o100755) || cleaner.would_convert_observed(path)? {
                        return Err(Error::unsupported("octopus mode or conversion"));
                    }
                    let mut data = [Vec::new(), Vec::new(), Vec::new()];
                    for (item, body) in [ancestor, Some(ours), Some(theirs)].into_iter().zip(&mut data) {
                        let Some(item) = item else { continue };
                        if let Some(blob) = result.plan.blobs.get(&item.id) {
                            body.clone_from(blob);
                        } else {
                            objects.read(&item.id, &mut scratch)?;
                            std::mem::swap(body, &mut scratch);
                        }
                        if body.iter().take(8000).any(|&b| b == 0) {
                            return Err(Error::unsupported("binary one-file merge"));
                        }
                    }
                    let [old, left, right] = data;
                    let outcome = fori_diff::text::merge::Merger::default().merge_file(
                        &old,
                        &left,
                        &right,
                        Default::default(),
                    )?;
                    output.extend_from_slice(&match ancestor {
                        Some(_) => [b"Auto-merging ".as_slice(), path, b"\n"].concat(),
                        None => [b"Added ".as_slice(), path, b" in both, but differently.\n"].concat(),
                    });
                    let conflict = outcome.conflicts != 0 || ancestor.is_none();
                    if conflict || ours.mode != theirs.mode {
                        errors.extend_from_slice(
                            crate::merge_one_file::failure(&label, conflict, ancestor, ours, theirs).as_bytes(),
                        );
                        failed.push(path);
                        continue;
                    }
                    let id = fori_core::hash_object::<H>(ObjectKind::Blob, &outcome.data)?;
                    blobs.insert(id, outcome.data);
                    Some(Item { id, mode: ours.mode })
                }
                _ => return Err(Error::invalid("missing merge stages")),
            };
            let Some(item) = item else { continue };
            if collides(&merged, path) {
                errors.extend_from_slice(crate::merge_one_file::collision(&label).as_bytes());
                failed.push(path);
            } else {
                merged.insert(path.clone(), item);
            }
        }
        let last = heads.last() == Some(&head);
        if !failed.is_empty() && !last {
            progress.append(&mut output);
            progress.extend_from_slice(b"Automated merge did not work.\nShould not be doing an octopus.\n");
            errors.extend_from_slice(b"fatal: merge program failed\n");
            automatic.failed = errors;
            break;
        }
        // An unmerged file keeps our version unless an added path displaced it.
        for &path in &failed {
            if let Some(ours) = unmerged[path][1]
                && !collides(&merged, path)
            {
                merged.insert(path.clone(), ours);
            }
        }
        let entries: Vec<_> = merged
            .iter()
            .map(|(path, item)| {
                let flags = Default::default();
                Edit::Put(Entry { path, stage: 0, id: item.id, mode: item.mode, flags, stat: Default::default() })
            })
            .collect();
        result.plan.blobs.append(&mut blobs);
        let private = stage::PrivateTrees {
            store: stage::Store(objects),
            trees: Default::default(),
            blobs: Some(&result.plan.blobs),
        };
        let (root, _) = fori_diff::trees_for_splice(&private, &Index::empty().splice(&entries, &Default::default())?)?;
        let built = private.trees.into_inner();
        if last {
            if !failed.is_empty() {
                automatic.prior = std::mem::take(&mut result.plan);
                result.plan.trees.clone_from(&automatic.prior.trees);
                result.plan.blobs.clone_from(&automatic.prior.blobs);
            }
            result.plan.conflicts = failed.into_iter().map(|path| (path.clone(), unmerged[path])).collect();
            automatic.paths = unmerged;
        } else {
            progress.append(&mut output);
        }
        result.root = root;
        result.plan.trees.extend(built);
        parents.push(head);
    }
    if !automatic.paths.is_empty() {
        merge::checkout::check_attributes(ctx, objects, old, &result)?;
    }
    Ok((result, automatic))
}
