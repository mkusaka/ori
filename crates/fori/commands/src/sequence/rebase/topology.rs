//! A reset moves the replay cursor to an earlier private commit. Resolve
//! labels to slots before publishing anything. Slot zero is the onto tip.
use super::{Journal, Ready, journal::Instructions, update};
use crate::{Context, effects::sequence as state, prune_packed::Stamp};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Expected, RefName, RefStore};
use std::collections::{BTreeMap, BTreeSet};

type RewriteChecks<H> = BTreeMap<Id<H>, (Id<H>, Option<Id<H>>)>;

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
            Some(b"pick" | b"p" | b"reword" | b"r") if !tail => {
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

pub(super) const NEW_ROOT: &[u8] = b"[new root]";

pub(super) fn reset_key(args: &[u8]) -> &[u8] {
    if args == NEW_ROOT { NEW_ROOT } else { super::edit::word(args).0 }
}

pub(super) struct Graph<'a, H: HashKind> {
    pub links: Vec<Link<'a>>,
    pub resets: BTreeMap<Vec<u8>, Id<H>>,
    pub end: Option<Link<'a>>,
}

pub(super) fn links<'a, H: HashKind>(
    ctx: &Context<'_>,
    journal: &'a Journal,
    store: &dyn RefStore<H>,
    objects: &ObjectStore<H>,
    start: &Ready<H>,
    slots: &mut Vec<Option<Ready<H>>>,
    sentinel: Option<Id<H>>,
) -> Result<Graph<'a, H>> {
    let mut graph = Graph { links: Vec::new(), resets: BTreeMap::new(), end: None };
    let stored = |key: &[u8]| {
        if key == NEW_ROOT {
            sentinel.ok_or_else(|| Error::unsupported("new root without a root checkpoint"))
        } else {
            crate::ranges::commit(ctx, objects, key)
        }
    };
    if !journal.has_labels() {
        return Ok(graph);
    }
    let (done, _) = journal.split(journal.completed)?;
    if !done.split(|&b| b == b'\n').any(|s| s.starts_with(b"label ") || s.starts_with(b"l ")) {
        let direct = direct_joins(journal)?;
        if !direct.is_empty() {
            slots.push(Some(Ready { tip: start.tip, tree: start.tree }));
            graph.links = direct;
            return Ok(graph);
        }
    }
    // A graph command after an edit belongs to a later invocation. Its
    // labels may not exist yet and its parents can change during the stop.
    for i in journal.completed..journal.count() {
        match journal.line(i)?.split(u8::is_ascii_whitespace).next() {
            Some(b"edit" | b"e") => return Ok(graph),
            Some(b"label" | b"l" | b"reset" | b"t" | b"merge" | b"m") => break,
            _ => (),
        }
    }
    let mut labels = BTreeMap::new();
    let mut folded = BTreeSet::new();
    let fold_case = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files
        && ctx.repo.config.boolean("core.ignorecase", false)?;
    let mut links: Vec<Link> = Vec::new();
    let mut point: usize = 0;
    let mut external = None;
    // Recover ancestry from done, but obtain the already published tips
    // from their labels, not the pre-rebase object names in done.
    let mut published = BTreeMap::new();
    let mut resumed_reset = false;
    for i in 0..journal.count() {
        // A break after reset leaves HEAD at the reset target, not at the
        // last produced slot. Keep that slot available through its label.
        if i == journal.completed && (point != links.len() || external.is_some()) {
            let expected = match external {
                Some(key) => stored(key)?,
                None => *published.get(&point).ok_or_else(|| Error::invalid("missing reset label"))?,
            };
            if expected != start.tip {
                return Err(Error::invalid("HEAD changed after rebase reset"));
            }
            resumed_reset = true;
        }
        let mut words = journal.line(i)?.split(u8::is_ascii_whitespace).filter(|x| !x.is_empty());
        let mut arg = || words.next().ok_or_else(|| Error::invalid("missing rebase argument"));
        let op = arg()?;
        let merge = match op {
            b"label" | b"l" => {
                let key = arg()?;
                let full = name(key)?;
                if labels.insert(key, (point, external)).is_some()
                    || (fold_case && !folded.insert(key.to_ascii_lowercase()))
                {
                    return Err(Error::invalid("rebase label already exists"));
                }
                match (i < journal.completed, store.read(RefName::new(&full)?)?) {
                    (true, Some(fori_refs::Target::Direct(tip, _))) => {
                        if let Some(fork) = external {
                            if stored(fork)? != tip {
                                return Err(Error::invalid("rebase label no longer matches its external fork"));
                            }
                            graph.resets.insert(fork.to_vec(), tip);
                        } else if published.insert(point, tip).is_some_and(|old| old != tip) {
                            return Err(Error::invalid("rebase labels disagree about the same commit"));
                        }
                    }
                    (true, _) => return Err(Error::invalid("missing rebase label")),
                    (false, Some(_)) => return Err(Error::invalid("rebase label already exists")),
                    (false, None) => (),
                }
                continue;
            }
            b"reset" | b"t" => {
                let key = reset_key(super::edit::word(journal.line(i)?).1);
                if key == NEW_ROOT {
                    graph.resets.insert(key.to_vec(), stored(key)?);
                }
                if let Some(&location) = labels.get(key) {
                    (point, external) = location;
                } else if !matches!(key, b"HEAD" | b"@") {
                    // A reset to a stored fork starts a new side, not a child of
                    // the previous side. Retain its fork through done as well.
                    point = 0;
                    external = Some(key);
                    if i < journal.completed {
                        continue;
                    }
                    if !graph.resets.contains_key(key) {
                        let rev = crate::revision::resolve::<H>(ctx, key).map_err(|_| {
                            Error::invalid(format!("could not resolve '{}'", String::from_utf8_lossy(key)))
                        })?;
                        let (id, kind) =
                            fori_history::peel(objects, rev.id, fori_history::Peel::Tags, &mut Vec::new())?;
                        if kind == fori_core::ObjectKind::Tree {
                            return Err(Error::invalid(format!("object {id} is a tree, not a commit")));
                        }
                        if kind != fori_core::ObjectKind::Commit {
                            return Err(Error::invalid("expected commit"));
                        }
                        if let Ok(full) = name(key)
                            && store.read(RefName::new(&full)?)?.is_some()
                        {
                            return Err(Error::invalid("external reset shadowed by an existing rebase label"));
                        }
                        graph.resets.insert(key.to_vec(), id);
                    }
                }
                continue;
            }
            b"merge" | b"m" => {
                match arg()? {
                    b"-C" | b"-c" => (),
                    _ => return Err(Error::unsupported("merge without original message")),
                }
                arg()?;
                let (other, fork) = *labels.get(arg()?).ok_or_else(|| Error::invalid("unknown merge label"))?;
                if fork.is_some() {
                    return Err(Error::unsupported("merge of an external reset label"));
                }
                if words.next().is_some_and(|s| s != b"#") {
                    return Err(Error::unsupported("octopus rebase"));
                }
                let (mut a, mut b) = (point, other);
                let (mut left, mut right) = (external, None);
                while a != b {
                    let (later, root) = if a > b { (&mut a, &mut left) } else { (&mut b, &mut right) };
                    let link =
                        links.get(later.saturating_sub(1)).ok_or_else(|| Error::corrupt("invalid replay parent"))?;
                    *later = link.parent;
                    *root = link.external;
                }
                if left.is_some() && left != right {
                    return Err(Error::unsupported("merging from a different external rebase fork"));
                }
                if let Some(fork) = right {
                    Some(Join::Cousin { fork, other })
                } else if a == other || (a == point && point != 0) {
                    return Err(Error::unsupported("redundant rebase merge"));
                } else {
                    Some(Join::Slots { base: a, other })
                }
            }
            b"pick" | b"p" | b"edit" | b"e" | b"reword" | b"r" => None,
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
        graph.end = Some(Link { parent: point, external, merge: None });
    }
    let completed = slots.len();
    if resumed_reset {
        slots.push(None);
    }
    let mut scratch = Vec::new();
    for (pos, tip) in published {
        if let Some(slot) = slots.get_mut(pos) {
            let tree = crate::revision::tree(objects, tip, &mut scratch)?;
            *slot = Some(Ready { tip, tree });
        }
    }
    if !resumed_reset {
        slots.push(Some(Ready { tip: start.tip, tree: start.tree }));
    }
    graph.links = links.into_iter().skip(completed).collect();
    Ok(graph)
}

const CLEANUP: &str = "rebase-merge/refs-to-delete";

pub(super) struct Labels<H: HashKind> {
    list: Vec<(Vec<u8>, Id<H>)>,
    remove: Vec<u8>,
    stamp: Option<Stamp>,
}
impl<H: HashKind> Labels<H> {
    pub(super) fn new() -> Self {
        Self { list: Vec::new(), remove: Vec::new(), stamp: None }
    }
    fn read(ctx: &Context<'_>) -> Result<(Vec<u8>, Stamp)> {
        let path = ctx.repo.layout.git_dir.join(CLEANUP);
        let (bytes, meta) = crate::bounded::Budget::new(64 * 1024 * 1024).regular_file(&path)?;
        let stamp = Stamp::from_metadata(&meta);
        if !stamp.matches(&path) {
            return Err(Error::invalid("refs-to-delete changed while reading rebase labels"));
        }
        Ok((bytes, stamp))
    }
    pub(super) fn load(ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<Self> {
        if Stamp::get(&ctx.repo.layout.git_dir.join(CLEANUP))?.is_none() {
            return Ok(Self::new());
        }
        let (remove, stamp) = Self::read(ctx)?;
        if !remove.is_empty() && !remove.ends_with(b"\n") {
            return Err(Error::invalid("incomplete refs-to-delete; inspect the rebase labels"));
        }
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
        Ok(Self { list, remove, stamp: Some(stamp) })
    }
    // A cleanup entry alone does not authorize deleting an arbitrary refs/rewritten ref.
    pub(super) fn check_history(&self, ctx: &Context<'_>, done: &[u8], replay: bool) -> Result<()> {
        let mut pending = BTreeMap::new();
        for (full, tip) in &self.list {
            let key =
                full.strip_prefix(b"refs/rewritten/").ok_or_else(|| Error::invalid("invalid rebase cleanup ref"))?;
            if pending.insert(key, *tip).is_some() {
                return Err(Error::invalid("duplicate rebase cleanup ref"));
            }
        }
        let mut initial = true;
        let mut expected = None;
        let mut source = None;
        let mut mapped = BTreeMap::new();
        for line in done.split_inclusive(|&b| b == b'\n') {
            let (op, key) = super::edit::word(line.trim_ascii());
            match super::edit::command(op) {
                Some(b"" | b"update-ref" | b"noop") => continue,
                Some(b"label") => (),
                command => {
                    initial = false;
                    expected = None;
                    // An exec, edit stop or reset can put an unrelated commit under the next label.
                    source = match command {
                        Some(b"pick" | b"reword" | b"merge") if !pending.is_empty() => {
                            super::missing::entry::<H>(line.trim_ascii()).map(|(id, _)| id)
                        }
                        _ => None,
                    };
                    continue;
                }
            }
            let Some(tip) = pending.remove(key) else {
                // Abort and quit may be resuming a partially completed cleanup.
                if replay {
                    return Err(Error::invalid(
                        "missing rebase label or cleanup entry; inspect done and refs-to-delete",
                    ));
                }
                continue;
            };
            if !line.ends_with(b"\n") {
                return Err(Error::invalid("incomplete rebase label in done"));
            }
            if initial {
                let dir = ctx.repo.layout.git_dir.join("rebase-merge");
                expected = Some(
                    super::Receipt::<H>::load(&dir, "onto")?.ok_or_else(|| Error::invalid("missing rebase onto"))?.id,
                );
                initial = false;
            }
            // Consecutive labels name one checkout, even after a rewritten pick.
            if expected.is_some_and(|id| id != tip) {
                return Err(Error::invalid(
                    "rebase label changed since it was recorded; inspect done and refs-to-delete",
                ));
            }
            if let Some(old) = source.take() {
                mapped.insert(old, (tip, None));
            }
            expected = Some(tip);
        }
        if !pending.is_empty() {
            return Err(Error::invalid("rebase cleanup ref has no completed label; inspect done and refs-to-delete"));
        }
        Self::check_mappings(ctx, mapped, "rebase label")
    }
    fn check_mappings(ctx: &Context<'_>, mut mapped: RewriteChecks<H>, action: &str) -> Result<()> {
        // Ignore ambiguous mappings when a source was deliberately replayed more than once.
        if !mapped.is_empty() {
            let dir = ctx.repo.layout.git_dir.join("rebase-merge");
            let rewritten = crate::sequence::resume::read(&dir, "rewritten-list")?.unwrap_or_default();
            for line in rewritten.split(|&b| b == b'\n') {
                let (from, to) = super::edit::word(line.trim_ascii());
                if let Some(old) = Id::<H>::from_hex(from)
                    && let Some((_, seen)) = mapped.get_mut(&old)
                {
                    if seen.is_some() {
                        mapped.remove(&old);
                    } else {
                        *seen = Some(Id::<H>::parse(to)?);
                    }
                }
            }
            if mapped.values().any(|(tip, seen)| seen.is_some_and(|id| id != *tip)) {
                return Err(Error::invalid(format!(
                    "{action} disagrees with rewritten-list; inspect the journal before recovering"
                )));
            }
        }
        Ok(())
    }
    // An update-ref records HEAD without moving it. Only the last completed row for a
    // given ref survives in update-refs, even if another update is still pending.
    pub(super) fn check_updates(
        &self,
        ctx: &Context<'_>,
        journal: &Journal,
        onto: Id<H>,
        checkpoints: &BTreeMap<usize, Id<H>>,
    ) -> Result<()> {
        if checkpoints.is_empty() {
            return Ok(());
        }
        let tips: BTreeMap<_, _> = self.list.iter().map(|(full, tip)| (full.as_slice(), *tip)).collect();
        let mut labels = BTreeMap::new();
        let mut expected = Some(onto);
        let mut source = None;
        let mut mapped = BTreeMap::new();
        for i in 0..journal.completed {
            let line = journal.line(i)?;
            let (verb, arg) = super::edit::word(line);
            let tip = match super::edit::command(verb) {
                Some(b"" | b"noop") => continue,
                Some(b"update-ref") => {
                    let Some(&tip) = checkpoints.get(&i) else { continue };
                    if let Some(old) = source.take() {
                        mapped.insert(old, (tip, None));
                    }
                    tip
                }
                Some(b"label") => {
                    let tip = *tips.get(name(arg)?.as_slice()).ok_or_else(|| Error::invalid("missing rebase label"))?;
                    labels.insert(arg, tip);
                    tip
                }
                Some(b"reset") => {
                    let key = reset_key(arg);
                    if !matches!(key, b"HEAD" | b"@") {
                        expected = labels.get(key).copied();
                        source = None;
                    }
                    continue;
                }
                op => {
                    // Exec and edit can replace HEAD; a source ID alone is not a result.
                    source = match op {
                        Some(b"pick" | b"reword" | b"merge") => super::missing::entry::<H>(line).map(|(id, _)| id),
                        _ => None,
                    };
                    expected = None;
                    continue;
                }
            };
            if expected.is_some_and(|prior| prior != tip) {
                return Err(Error::invalid(
                    "update-ref checkpoint disagrees with rebase history; inspect done and update-refs",
                ));
            }
            expected = Some(tip);
        }
        Self::check_mappings(ctx, mapped, "update-ref checkpoint")
    }
    pub(super) fn check_removal(&self, ctx: &Context<'_>) -> Result<()> {
        if !self.list.is_empty() {
            let dir = ctx.repo.layout.git_dir.join("rebase-merge");
            let done = crate::sequence::resume::read(&dir, "done")?.unwrap_or_default();
            self.check_history(ctx, &done, false)?;
        }
        Ok(())
    }
    pub(super) fn check_cleanup(&self, ctx: &Context<'_>, action: &str) -> Result<()> {
        if Stamp::get(&ctx.repo.layout.git_dir.join(CLEANUP))? != self.stamp {
            return Err(Error::invalid(format!(
                "refs-to-delete changed during {action}; inspect the journal before recovering"
            )));
        }
        Ok(())
    }
    pub(super) fn mark(&mut self, ctx: &Context<'_>, store: &dyn RefStore<H>, key: &[u8], head: Id<H>) -> Result<()> {
        let full = name(key)?;
        self.check_cleanup(ctx, "label")?;
        update(ctx, store, &full, Expected::Missing, Change::Set(head), b"rebase (label)")?;
        // A reference-transaction hook may have displaced the cleanup list.
        self.check_cleanup(ctx, "label")?;
        self.remove.extend_from_slice(&full);
        self.remove.push(b'\n');
        self.list.push((full, head));
        state::state(ctx, CLEANUP, &self.remove)?;
        let (bytes, stamp) = Self::read(ctx)?;
        if bytes != self.remove {
            return Err(Error::invalid("refs-to-delete changed after publishing rebase label"));
        }
        self.stamp = Some(stamp);
        Ok(())
    }
    pub(super) fn check(&self, store: &dyn RefStore<H>, action: &str) -> Result<()> {
        for (full, id) in &self.list {
            if !matches!(store.read(RefName::new(full)?)?, Some(fori_refs::Target::Direct(actual, _)) if actual == *id)
            {
                return Err(Error::invalid(format!(
                    "rebase label changed during {action}; inspect the journal before recovering"
                )));
            }
        }
        Ok(())
    }
    pub(super) fn reset(&self, store: &dyn RefStore<H>, key: &[u8]) -> Result<Option<Id<H>>> {
        // Revision expressions such as topic^ need not be valid label names.
        let Ok(full) = name(key) else { return Ok(None) };
        let expected = self.list.iter().find_map(|(label, id)| (label == &full).then_some(*id));
        match (expected, store.read(RefName::new(&full)?)?) {
            (None, None) => Ok(None),
            (Some(id), Some(fori_refs::Target::Direct(actual, _))) if id == actual => Ok(Some(id)),
            _ => Err(Error::invalid("rebase label changed before reset")),
        }
    }
    pub(super) fn finish(&self, ctx: &Context<'_>, store: &dyn RefStore<H>) -> Result<()> {
        if self.list.is_empty() {
            return Ok(());
        }
        let head = RefName::new(b"HEAD")?;
        let checkout = store.resolve(head)?;
        for (full, id) in &self.list {
            update(ctx, store, full, Expected::Direct(*id), Change::Delete, b"")?;
            let current = store.resolve(head)?;
            if current.name != checkout.name || current.id != checkout.id {
                return Err(Error::invalid(
                    "HEAD changed during rebase label cleanup; inspect the checkout and remaining labels",
                ));
            }
        }
        // A committed hook can recreate even a label deleted by an earlier transaction.
        for (full, _) in &self.list {
            if store.read(RefName::new(full)?)?.is_some() {
                return Err(Error::invalid(format!(
                    "{} reappeared during rebase label cleanup; inspect the remaining labels",
                    String::from_utf8_lossy(full)
                )));
            }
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

fn pick<H: HashKind>(out: &mut Vec<u8>, id: Id<H>, raw: &[u8], lines: &Instructions<'_, H>) -> Result<()> {
    out.extend_from_slice(format!("pick {id} ").as_bytes());
    lines.render(id, raw, Some(&mut Vec::new()), out)?;
    out.push(b'\n');
    Ok(())
}

fn decorations<H: HashKind>(store: &dyn RefStore<H>, sides: &mut BTreeMap<Id<H>, Option<Vec<u8>>>) -> Result<()> {
    crate::ranges::ref_pages(store, b"refs/heads/", |page| {
        for row in page.rows() {
            if let Some(label) = sides.get_mut(&row.id) {
                *label = row.name.strip_prefix(b"refs/heads/").map(<[u8]>::to_vec);
            }
        }
        Ok(())
    })
}

fn merge_label(title: &[u8]) -> &[u8] {
    if let Some(rest) = title.strip_prefix(b"# Merge ") {
        let mut parts = rest.splitn(3, |&b| b == b'\'');
        if let (Some(name), Some(_)) = (parts.nth(1), parts.next()) {
            return name;
        }
        if let Some(request) = rest.strip_prefix(b"pull request ")
            && let Some(pos) = request.windows(6).position(|s| s == b" from ")
        {
            return request.get(pos.saturating_add(6)..).unwrap_or_default();
        }
    }
    title
}

fn label<H: HashKind>(
    machine: &super::Replay<'_, H>,
    used: &mut BTreeSet<Vec<u8>>,
    id: Id<H>,
    text: &[u8],
    limit: usize,
) -> Result<Vec<u8>> {
    // Stop once even an unsuffixed loose ref would have no room for .lock.
    let limit = limit.min(252);
    let mut key = Vec::new();
    let mut utf8 = true;
    let mut rest = text;
    while let Some((&byte, tail)) = rest.split_first() {
        if key.len().saturating_add(1) >= limit {
            break;
        }
        if utf8 && !byte.is_ascii() {
            let prefix = rest.get(..4).unwrap_or(rest);
            if let Some(ch) = prefix.utf8_chunks().next().and_then(|c| c.valid().chars().next()) {
                if key.len().saturating_add(ch.len_utf8()) > limit {
                    break;
                }
                let (bytes, tail) =
                    rest.split_at_checked(ch.len_utf8()).ok_or_else(|| Error::invalid("invalid label"))?;
                key.extend_from_slice(bytes);
                rest = tail;
                continue;
            }
            // After a malformed sequence Git treats high bytes individually.
            utf8 = false;
        }
        if byte.is_ascii_alphanumeric() || !byte.is_ascii() {
            key.push(byte);
        } else if !key.is_empty() && !key.ends_with(b"-") {
            key.push(b'-');
        }
        rest = tail;
    }
    if key.is_empty() {
        key.extend_from_slice(b"rev-");
        key.extend_from_slice(crate::revision::abbreviated(machine.objects, id, &id.hex(), machine.minimum)?);
    }
    let len = key.len();
    if (len == id.hex().as_bytes().len() && key.iter().all(u8::is_ascii_hexdigit)) || used.contains(&key) {
        for n in 2.. {
            key.truncate(len);
            key.extend_from_slice(format!("-{n}").as_bytes());
            if !used.contains(&key) {
                break;
            }
        }
    }
    if key.len() > 250 {
        return Err(Error::unsupported("oversized rebase label"));
    }
    name(&key)?;
    used.insert(key.clone());
    Ok(key)
}

fn reset<H: HashKind>(
    out: &mut Vec<u8>,
    machine: &super::Replay<'_, H>,
    fork: Id<H>,
    used: &BTreeSet<Vec<u8>>,
    lines: &Instructions<'_, H>,
) -> Result<()> {
    let hex = fork.hex();
    let short = crate::revision::abbreviated(machine.objects, fork, &hex, machine.minimum)?;
    let prefix = (short.len()..=hex.as_bytes().len())
        .filter_map(|width| hex.as_bytes().get(..width))
        .find(|s| !used.contains(*s))
        .ok_or_else(|| Error::invalid("ambiguous reset target"))?;
    out.extend_from_slice(prefix);
    let mut data = Vec::new();
    machine.objects.read(&fork, &mut data)?;
    out.push(b' ');
    lines.render(fork, &data, None, out)
}

fn initial_reset(request: &super::Request<'_>) -> &'static [u8] {
    if request.root && request.onto.is_empty() && !request.cousins { NEW_ROOT } else { b"onto" }
}

/// Visit side tips in merge order, then HEAD. Each side may bring along a
/// prefix of the first-parent spine that later paths reset back to.
pub(super) fn branches<H: HashKind>(
    machine: &super::Replay<'_, H>,
    (ids, replay): (&[Id<H>], &[Id<H>]),
    (head, upstream): (Id<H>, Option<Id<H>>),
    count: usize,
    request: &super::Request<'_>,
    history: &mut fori_history::History<'_, H>,
    lines: &Instructions<'_, H>,
) -> Result<Vec<u8>> {
    // Bound ancestry checks for external forks.
    if count > 64 {
        return Err(Error::unsupported("more than 64 rewritten rebase branches"));
    }
    let objects = machine.objects;
    let mut remaining: BTreeSet<_> = ids.iter().copied().collect();
    let mut omitted = BTreeSet::new();
    if ids != replay {
        omitted.clone_from(&remaining);
        for id in replay {
            omitted.remove(id);
        }
    }
    let mut spine = BTreeMap::new();
    let mut sides = BTreeMap::new();
    let mut joins = Vec::new();
    let mut cursor = Some(head);
    let mut boundary = upstream;
    let mut raw = Vec::new();
    while let Some(id) = cursor.filter(|id| Some(*id) != upstream) {
        // A divergent destination excludes the common ancestor, not the destination itself.
        if sides.len() == count && !remaining.contains(&id) {
            if let Some(base) = upstream
                && history.is_ancestor(id, base)?
            {
                boundary = Some(id);
                break;
            }
            return Err(Error::unsupported("merge spine outside the replay range"));
        }
        objects.read(&id, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let mut parents = commit.parents();
        cursor = parents.next();
        if cursor.is_none() && !request.root {
            return Err(Error::unsupported("moving a merge spine"));
        }
        let side = parents.next();
        if let Some(tip) = side {
            if parents.next().is_some() || sides.len() >= count || sides.insert(tip, None).is_some() {
                return Err(Error::unsupported("nonlinear rebase merges"));
            }
            joins.push((id, tip));
        } else if !remaining.remove(&id) {
            return Err(Error::unsupported("merge spine outside the replay range"));
        }
        spine.insert(id, (cursor, false));
    }
    if sides.len() != count {
        return Err(Error::unsupported("nested rebase merge"));
    }
    decorations(machine.refs, &mut sides)?;
    let mut body = b"label onto\n".to_vec();
    // Reserve all side labels before allocating branch points.
    let mut used = BTreeSet::from([b"onto".to_vec()]);
    for &(id, side) in joins.iter().rev() {
        let key = sides.get_mut(&side).ok_or_else(|| Error::corrupt("missing merge side"))?;
        let mut title = Vec::new();
        let text = if let Some(branch) = key.as_deref() {
            branch
        } else {
            objects.read(&id, &mut raw)?;
            lines.render(id, &raw, None, &mut title)?;
            merge_label(&title)
        };
        *key = Some(label(machine, &mut used, side, text, lines.limit)?);
    }
    let side_name = |id| sides.get(&id).and_then(Option::as_deref).ok_or_else(|| Error::corrupt("missing side label"));
    let mut points = BTreeMap::new();
    let mut paths = Vec::new();
    for tip in joins.iter().rev().map(|&(_, side)| side).chain([head]) {
        let mut path = Vec::new();
        let mut fork = Some(tip);
        while let Some(id) = fork.filter(|id| remaining.remove(id)) {
            path.push(id);
            objects.read(&id, &mut raw)?;
            fork = Commit::<H>::parse(&raw)?.parents().next();
        }
        if tip != head {
            if path.is_empty() {
                return Err(Error::unsupported("shared rebase side"));
            }
            if let Some(id) = fork.filter(|id| spine.contains_key(id) && !points.contains_key(id)) {
                points.insert(id, label(machine, &mut used, id, b"branch-point", lines.limit)?);
            }
        }
        while let Some(id) = fork
            && let Some((parent, shown)) = spine.get_mut(&id)
            && !*shown
        {
            *shown = true;
            path.push(id);
            fork = *parent;
        }
        paths.push((tip, fork, path));
    }
    if !remaining.is_empty() || spine.values().any(|(_, shown)| !shown) {
        return Err(Error::unsupported("unaccounted rebase side"));
    }
    if omitted.iter().any(|id| sides.contains_key(id) || points.contains_key(id)) {
        return Err(Error::unsupported("filtered rebase branch label"));
    }
    for (tip, fork, path) in paths {
        body.push(b'\n');
        if tip != head {
            body.extend_from_slice(b"# Branch ");
            body.extend_from_slice(side_name(tip)?);
            body.push(b'\n');
        }
        body.extend_from_slice(b"reset ");
        if let Some(id) = fork {
            if let Some(point) = points.get(&id) {
                body.extend_from_slice(point);
                body.push(b' ');
                objects.read(&id, &mut raw)?;
                lines.render(id, &raw, None, &mut body)?;
            } else {
                let base = upstream.ok_or_else(|| Error::unsupported("shared rebase side"))?;
                if id != base && !history.is_ancestor(id, base)? {
                    return Err(Error::unsupported("shared rebase side"));
                }
                if request.cousins || Some(id) == boundary || id == base {
                    body.extend_from_slice(b"onto");
                } else {
                    reset(&mut body, machine, id, &used, lines)?;
                }
            }
        } else if request.root {
            body.extend_from_slice(initial_reset(request));
        } else {
            return Err(Error::unsupported("root cousin"));
        }
        body.push(b'\n');
        for id in path.into_iter().rev().filter(|id| !omitted.contains(id)) {
            objects.read(&id, &mut raw)?;
            if let Some(side) = Commit::<H>::parse(&raw)?.parents().nth(1) {
                body.extend_from_slice(format!("merge -C {id} ").as_bytes());
                body.extend_from_slice(side_name(side)?);
                body.push(b' ');
                lines.render(id, &raw, None, &mut body)?;
                body.push(b'\n');
            } else {
                pick(&mut body, id, &raw, lines)?;
            }
            if let Some(key) = points.get(&id).or_else(|| sides.get(&id).and_then(Option::as_ref)) {
                body.extend_from_slice(b"label ");
                body.extend_from_slice(key);
                body.push(b'\n');
            }
        }
    }
    Ok(body)
}

/// Consecutive unchanged joins can reuse the original, already published side tips.
pub(super) fn spine<H: HashKind>(
    instructions: &Instructions<'_, H>,
    head: Id<H>,
    onto: Id<H>,
    count: usize,
) -> Result<Vec<u8>> {
    let objects = instructions.objects;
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
        let mut line = format!("merge -C {cursor} {other} ").into_bytes();
        instructions.render(cursor, &raw, None, &mut line)?;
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
    base: (Option<Id<H>>, &super::Request<'_>),
    lines: &Instructions<'_, H>,
) -> Result<Vec<u8>> {
    let objects = machine.objects;
    let (upstream, request) = base;
    let initial = initial_reset(request);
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
    let first = parents.next().unwrap_or(head);
    let side = parents.next();
    if parents.next().is_some() {
        return Err(Error::unsupported("octopus rebase"));
    }
    let main = chain(objects, &selected, if side.is_some() { first } else { head }, request.root)?;
    let mut body = [b"label onto\n\nreset ".as_slice(), initial, b"\n"].concat();
    let mut buf = Vec::new();
    // Walk the full topology even when an equivalent patch drops a branch tip.
    let replay: BTreeSet<_> = replay.iter().copied().collect();
    let mut picks = |out: &mut Vec<u8>, steps: &[Id<H>]| -> Result<()> {
        for &id in steps.iter().filter(|id| replay.contains(*id)) {
            objects.read(&id, &mut buf)?;
            pick(out, id, &buf, lines)?;
        }
        Ok(())
    };
    if let Some(side) = side {
        let other = chain(objects, &selected, side, request.root || upstream.is_none())?;
        let shared = main.iter().zip(&other).take_while(|(a, b)| a == b).count();
        if main.len().saturating_add(other.len()).saturating_sub(shared).saturating_add(tail.len()) != ids.len() {
            return Err(Error::unsupported("complex rebase graph"));
        }
        if !other.iter().skip(shared).any(|id| replay.contains(id)) {
            picks(&mut body, &main)?;
            picks(&mut body, &tail)?;
            return Ok(body);
        }
        let mut title = Vec::new();
        lines.render(merge, &raw, None, &mut title)?;
        let mut sides = BTreeMap::from([(side, None)]);
        decorations(machine.refs, &mut sides)?;
        let mut used = BTreeSet::from([b"onto".to_vec()]);
        let text = sides.get(&side).and_then(Option::as_deref).unwrap_or_else(|| merge_label(&title));
        let side_label = label(machine, &mut used, side, text, lines.limit)?;
        let (common, left) = main.split_at_checked(shared).ok_or_else(|| Error::corrupt("invalid merge fork"))?;
        let point = common.last().map(|&id| label(machine, &mut used, id, b"branch-point", lines.limit)).transpose()?;
        let label = side_label.as_slice();
        body = [b"label onto\n\n# Branch ".as_slice(), label, b"\nreset "].concat();
        // A cousin starts below the upstream, not at the new mainline tip.
        if shared == 0
            && let (Some(upstream), Some(id)) = (upstream, other.first())
        {
            let mut data = Vec::new();
            let boundary = if let Some(start) = main.first() {
                objects.read(start, &mut data)?;
                Commit::<H>::parse(&data)?.parents().next()
            } else {
                Some(first)
            };
            objects.read(id, &mut data)?;
            if let Some(fork) = Commit::<H>::parse(&data)?.parents().next()
                && Some(fork) != boundary
                && fork != upstream
            {
                reset(&mut body, machine, fork, &used, lines)?;
            } else {
                body.extend_from_slice(b"onto");
            }
        } else {
            body.extend_from_slice(initial);
        }
        body.push(b'\n');
        picks(&mut body, common)?;
        if let Some(point) = &point {
            body.extend_from_slice(b"label ");
            body.extend_from_slice(point);
            body.push(b'\n');
        }
        picks(&mut body, other.get(shared..).ok_or_else(|| Error::corrupt("invalid merge side"))?)?;
        body.extend_from_slice(b"label ");
        body.extend_from_slice(label);
        body.extend_from_slice(b"\n\nreset ");
        body.extend_from_slice(point.as_deref().unwrap_or(initial));
        if let Some(id) = common.last() {
            let mut data = Vec::new();
            objects.read(id, &mut data)?;
            body.push(b' ');
            lines.render(*id, &data, None, &mut body)?;
        }
        body.push(b'\n');
        picks(&mut body, left)?;
        body.extend_from_slice(b"merge -C ");
        body.extend_from_slice(merge.hex().as_bytes());
        body.push(b' ');
        body.extend_from_slice(label);
        body.push(b' ');
        body.extend_from_slice(&title);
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
