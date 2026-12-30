//! A reset moves the replay cursor to an earlier private commit. Resolve
//! labels to slots before publishing anything. Slot zero is the onto tip.
use super::{Journal, Ready, message, update};
use crate::{Context, effects::sequence as state};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Expected, RefName, RefStore};
use std::collections::{BTreeMap, BTreeSet};

fn name(label: &[u8]) -> Result<Vec<u8>> {
    let full = [b"refs/rewritten/".as_slice(), label].concat();
    RefName::new(&full)?;
    Ok(full)
}

pub(super) enum Join<'a> {
    Slots { base: usize, other: usize },
    Cousin { fork: &'a [u8], other: usize },
    Revision(&'a [u8]),
}

pub(super) struct Link<'a> {
    pub parent: usize,
    pub external: Option<&'a [u8]>,
    pub merge: Option<Join<'a>>,
}

/// A hand-written todo may merge stored revisions into a linear series of picks.
/// Leave labels and resets to the graph planner and folds to the linear tail.
fn direct_joins(journal: &Journal) -> Result<Vec<Link<'_>>> {
    let mut links = Vec::new();
    let mut tail = false;
    let mut through = 0;
    for i in journal.completed..journal.count() {
        let mut words = journal.line(i)?.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty());
        match words.next() {
            Some(b"noop" | b"exec" | b"x" | b"drop" | b"d" | b"break" | b"b" | b"update-ref" | b"u") => continue,
            Some(b"pick" | b"p") if !tail => {
                links.push(Link { parent: links.len(), external: None, merge: None });
            }
            Some(b"merge" | b"m") if !tail => {
                if !matches!(words.next(), Some(b"-C" | b"-c")) || words.next().is_none() {
                    return Ok(Vec::new());
                }
                let Some(target) = words.next() else { return Ok(Vec::new()) };
                links.push(Link { parent: links.len(), external: None, merge: Some(Join::Revision(target)) });
                through = links.len();
                if words.next().is_some_and(|s| s != b"#") {
                    return Err(Error::unsupported("octopus rebase"));
                }
            }
            Some(b"label" | b"l" | b"reset" | b"t" | b"merge" | b"m") => return Ok(Vec::new()),
            _ => tail = true,
        }
    }
    links.truncate(through);
    Ok(links)
}

pub(super) fn links<'a, H: HashKind>(
    ctx: &Context<'_>,
    journal: &'a Journal,
    store: &dyn RefStore<H>,
    objects: &ObjectStore<H>,
    slots: &mut Vec<Option<Ready<H>>>,
) -> Result<Vec<Link<'a>>> {
    if !journal.has_labels() {
        return Ok(Vec::new());
    }
    let (done, _) = journal.split(journal.completed)?;
    if !done.split(|&b| b == b'\n').any(|s| s.starts_with(b"label ") || s.starts_with(b"l ")) {
        let direct = direct_joins(journal)?;
        if !direct.is_empty() {
            return Ok(direct);
        }
    }
    // A graph command after an edit belongs to a later invocation. Its
    // labels may not exist yet and its parents can change during the stop.
    for i in journal.completed..journal.count() {
        match journal.line(i)?.split(u8::is_ascii_whitespace).next() {
            Some(b"edit" | b"e") => return Ok(Vec::new()),
            Some(b"label" | b"l" | b"reset" | b"t" | b"merge" | b"m") => break,
            _ => (),
        }
    }
    let mut labels = BTreeMap::new();
    let mut links: Vec<Link> = Vec::new();
    let mut point: usize = 0;
    let mut edited_join = false;
    let mut external = None;
    // Recover ancestry from done, but obtain the already published tips
    // from their labels, not the pre-rebase object names in done.
    let mut published = BTreeMap::new();
    for i in 0..journal.count() {
        let mut words = journal.line(i)?.split(u8::is_ascii_whitespace).filter(|x| !x.is_empty());
        let mut arg = || words.next().ok_or_else(|| Error::invalid("missing rebase argument"));
        let op = arg()?;
        // An amendment changes the parent of each subsequent pick. The
        // linear relinker cannot follow a second fork or join.
        if edited_join && matches!(op, b"reset" | b"t" | b"merge" | b"m") {
            return Err(Error::unsupported("branching after an edited merge"));
        }
        let merge = match op {
            b"label" | b"l" => {
                let key = arg()?;
                let full = name(key)?;
                if labels.insert(key, point).is_some() {
                    return Err(Error::invalid("rebase label already exists"));
                }
                match (i < journal.completed, store.read(RefName::new(&full)?)?) {
                    (true, Some(fori_refs::Target::Direct(tip, _))) => {
                        published.insert(point, tip);
                    }
                    (true, _) => return Err(Error::invalid("missing rebase label")),
                    (false, Some(_)) => return Err(Error::invalid("rebase label already exists")),
                    (false, None) => (),
                }
                continue;
            }
            b"reset" | b"t" => {
                let key = arg()?;
                external = None;
                let Some(&slot) = labels.get(key) else {
                    if i < journal.completed {
                        continue;
                    }
                    if let Ok(rev) = crate::revision::resolve::<H>(ctx, key) {
                        if objects.header(&rev.id)?.0 == fori_core::ObjectKind::Tree {
                            return Err(Error::invalid(format!("object {} is a tree, not a commit", rev.id)));
                        }
                        external = Some(key);
                        continue;
                    }
                    return Err(Error::invalid(format!("could not resolve '{}'", String::from_utf8_lossy(key))));
                };
                point = slot;
                continue;
            }
            b"merge" | b"m" => {
                match arg()? {
                    b"-C" => (),
                    b"-c" => edited_join = true,
                    _ => return Err(Error::unsupported("merge without original message")),
                }
                arg()?;
                let other = *labels.get(arg()?).ok_or_else(|| Error::invalid("unknown merge label"))?;
                if words.next().is_some_and(|s| s != b"#") {
                    return Err(Error::unsupported("octopus rebase"));
                }
                let (mut a, mut b) = (point, other);
                while a != b {
                    let later = if a > b { &mut a } else { &mut b };
                    *later = links
                        .get(later.saturating_sub(1))
                        .ok_or_else(|| Error::corrupt("invalid replay parent"))?
                        .parent;
                }
                if point == 0
                    && other > 0
                    && let Some(fork) = links.first().and_then(|link| link.external)
                {
                    Some(Join::Cousin { fork, other })
                } else if a == other || (a == point && point != 0) {
                    return Err(Error::unsupported("redundant rebase merge"));
                } else {
                    Some(Join::Slots { base: a, other })
                }
            }
            b"pick" | b"p" | b"edit" | b"e" => None,
            b"noop" | b"drop" | b"d" | b"update-ref" | b"u" | b"exec" | b"x" | b"break" | b"b" => continue,
            _ => return Err(Error::unsupported("observed rebase graph")),
        };
        links.push(Link { parent: point, external: external.take(), merge });
        if i < journal.completed {
            slots.push(None);
        }
        point = links.len();
        if i >= journal.completed && matches!(op, b"edit" | b"e") {
            break;
        }
    }
    if point != links.len() || external.is_some() {
        return Err(Error::unsupported("final rebase reset"));
    }
    let mut scratch = Vec::new();
    for (pos, tip) in published {
        if let Some(slot) = slots.get_mut(pos) {
            let tree = crate::revision::tree(objects, tip, &mut scratch)?;
            *slot = Some(Ready { tip, tree });
        }
    }
    Ok(links.into_iter().skip(slots.len()).collect())
}

pub(super) struct Labels<H: HashKind> {
    list: Vec<(Vec<u8>, Id<H>)>,
    remove: Vec<u8>,
}
impl<H: HashKind> Labels<H> {
    pub(super) fn new() -> Self {
        Self { list: Vec::new(), remove: Vec::new() }
    }
    pub(super) fn load(store: &dyn RefStore<H>, remove: Vec<u8>) -> Result<Self> {
        let mut list = Vec::new();
        for full in remove.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
            if !full.starts_with(b"refs/rewritten/") {
                return Err(Error::invalid("invalid rebase cleanup ref"));
            }
            match store.read(RefName::new(full)?)? {
                Some(fori_refs::Target::Direct(id, _)) => list.push((full.to_vec(), id)),
                None => (),
                _ => return Err(Error::invalid("symbolic rebase label")),
            }
        }
        Ok(Self { list, remove })
    }
    pub(super) fn mark(&mut self, ctx: &Context<'_>, store: &dyn RefStore<H>, key: &[u8], head: Id<H>) -> Result<()> {
        let full = name(key)?;
        update(ctx, store, &full, Expected::Missing, Change::Set(head), b"rebase (label)")?;
        self.remove.extend_from_slice(&full);
        self.remove.push(b'\n');
        self.list.push((full, head));
        state::state(ctx, "rebase-merge/refs-to-delete", &self.remove)
    }
    pub(super) fn reset(&self, key: &[u8]) -> Result<Option<Id<H>>> {
        let full = name(key)?;
        Ok(self.list.iter().find_map(|(label, id)| (label == &full).then_some(*id)))
    }
    pub(super) fn finish(self, ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
        for (full, id) in self.list {
            update(ctx, store, &full, Expected::Direct(id), Change::Delete, b"")?;
        }
        Ok(())
    }
}

fn chain<H: HashKind>(
    objects: &ObjectStore<H>,
    selected: &BTreeSet<Id<H>>,
    mut id: Id<H>,
    move_root: bool,
) -> Result<Vec<Id<H>>> {
    let mut out = Vec::new();
    let mut raw = Vec::new();
    while selected.contains(&id) {
        objects.read(&id, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        if commit.parents().nth(1).is_some() {
            return Err(Error::unsupported("nested rebase merge"));
        }
        out.push(id);
        match commit.parents().next() {
            Some(parent) => id = parent,
            None if move_root => break,
            None => return Err(Error::unsupported("rebasing unrelated roots")),
        }
    }
    out.reverse();
    Ok(out)
}

/// Consecutive unchanged joins can reuse the original, already published side tips.
pub(super) fn spine<H: HashKind>(objects: &ObjectStore<H>, head: Id<H>, onto: Id<H>, count: usize) -> Result<Vec<u8>> {
    let mut cursor = head;
    let mut lines = Vec::new();
    let mut raw = Vec::new();
    for _ in 0..count {
        objects.read(&cursor, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let mut parents = commit.parents();
        let (Some(first), Some(other), None) = (parents.next(), parents.next(), parents.next()) else {
            return Err(Error::unsupported("nonlinear rebase merges"));
        };
        let mut line = format!("merge -C {cursor} {other} # ").into_bytes();
        line.extend_from_slice(message::subject(commit.message()));
        line.push(b'\n');
        lines.push(line);
        cursor = first;
    }
    if cursor != onto {
        return Err(Error::unsupported("moving a merge spine"));
    }
    Ok(lines.into_iter().rev().flatten().collect())
}

/// A single fork and join. Emit the side first so each shared pick appears once.
pub(super) fn generate<H: HashKind>(
    machine: &super::Replay<'_, H>,
    ids: &[Id<H>],
    replay: &[Id<H>],
    head: Id<H>,
    join: Option<Id<H>>,
    upstream: Option<Id<H>>,
) -> Result<Vec<u8>> {
    let objects = machine.objects;
    let minimum = machine.minimum;
    let selected: BTreeSet<_> = ids.iter().copied().collect();
    let mut raw = Vec::new();
    // The graph walk omits merge commits from `selected`, so the first
    // parent chain above the join naturally stops just before it.
    let merge = join.unwrap_or(head);
    let tail = if merge != head { chain(objects, &selected, head, false)? } else { Vec::new() };
    if let Some(first) = tail.first() {
        objects.read(first, &mut raw)?;
        if Commit::<H>::parse(&raw)?.parents().next() != Some(merge) {
            return Err(Error::unsupported("merge outside the first-parent chain"));
        }
    }
    objects.read(&merge, &mut raw)?;
    let tip = Commit::<H>::parse(&raw)?;
    let mut parents = tip.parents();
    let first = parents.next().ok_or_else(|| Error::unsupported("root merge"))?;
    let side = parents.next();
    if parents.next().is_some() {
        return Err(Error::unsupported("octopus rebase"));
    }
    let main = chain(objects, &selected, if side.is_some() { first } else { head }, false)?;
    let mut body = b"label onto\n\nreset onto\n".to_vec();
    let mut buf = Vec::new();
    // Walk the full topology even when an equivalent patch drops a branch tip.
    let replay: BTreeSet<_> = replay.iter().copied().collect();
    let mut picks = |out: &mut Vec<u8>, steps: &[Id<H>]| -> Result<()> {
        for &id in steps.iter().filter(|id| replay.contains(*id)) {
            objects.read(&id, &mut buf)?;
            let commit = Commit::<H>::parse(&buf)?;
            out.extend_from_slice(b"pick ");
            out.extend_from_slice(id.hex().as_bytes());
            out.extend_from_slice(b" # ");
            out.extend_from_slice(message::subject(commit.message()));
            out.push(b'\n');
        }
        Ok(())
    };
    if let Some(side) = side {
        let other = chain(objects, &selected, side, upstream.is_none())?;
        let shared = main.iter().zip(&other).take_while(|(a, b)| a == b).count();
        if main.len().saturating_add(other.len()).saturating_sub(shared).saturating_add(tail.len()) != ids.len() {
            return Err(Error::unsupported("complex rebase graph"));
        }
        if !other.iter().skip(shared).any(|id| replay.contains(id)) {
            picks(&mut body, &main)?;
            picks(&mut body, &tail)?;
            return Ok(body);
        }
        let title = message::subject(tip.message());
        let mut decoration = None;
        crate::ranges::ref_pages(machine.refs, b"refs/heads/", |page| {
            for row in page.rows().filter(|row| row.id == side) {
                decoration = row.name.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec);
            }
            Ok(())
        })?;
        let label = decoration
            .as_deref()
            .or_else(|| title.strip_prefix(b"Merge branch '").and_then(|s| s.split(|&b| b == b'\'').next()))
            .unwrap_or(b"side");
        if matches!(label, b"onto" | b"branch-point") || label.contains(&b'/') {
            return Err(Error::unsupported("rebase label needs disambiguation"));
        }
        name(label)?;
        body = [b"label onto\n\n# Branch ".as_slice(), label, b"\nreset "].concat();
        // A cousin starts below the upstream, not at the new mainline tip.
        if main.is_empty()
            && let (Some(upstream), Some(id)) = (upstream, other.first())
        {
            let mut data = Vec::new();
            objects.read(id, &mut data)?;
            let fork = Commit::<H>::parse(&data)?.parents().next().ok_or_else(|| Error::unsupported("root cousin"))?;
            if fork == first || fork == upstream {
                body.extend_from_slice(b"onto");
            } else {
                body.extend_from_slice(crate::revision::abbreviated(objects, fork, &fork.hex(), minimum)?);
                objects.read(&fork, &mut data)?;
                body.extend_from_slice(b" # ");
                body.extend_from_slice(message::subject(Commit::<H>::parse(&data)?.message()));
            }
        } else {
            body.extend_from_slice(b"onto");
        }
        body.push(b'\n');
        let (common, left) = main.split_at_checked(shared).ok_or_else(|| Error::corrupt("invalid merge fork"))?;
        picks(&mut body, common)?;
        let base = if common.is_empty() {
            b"onto".as_slice()
        } else {
            body.extend_from_slice(b"label branch-point\n");
            b"branch-point"
        };
        picks(&mut body, other.get(shared..).ok_or_else(|| Error::corrupt("invalid merge side"))?)?;
        body.extend_from_slice(b"label ");
        body.extend_from_slice(label);
        body.extend_from_slice(b"\n\nreset ");
        body.extend_from_slice(base);
        body.push(b'\n');
        picks(&mut body, left)?;
        body.extend_from_slice(b"merge -C ");
        body.extend_from_slice(merge.hex().as_bytes());
        body.push(b' ');
        body.extend_from_slice(label);
        body.extend_from_slice(b" # ");
        body.extend_from_slice(title);
        body.push(b'\n');
        picks(&mut body, &tail)?;
    } else {
        if main.len() != ids.len() {
            return Err(Error::unsupported("merge below branch tip"));
        }
        picks(&mut body, &main)?;
    }
    Ok(body)
}
