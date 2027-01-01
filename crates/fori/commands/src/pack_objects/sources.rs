use super::{Missing, Plan};
use crate::{Context, count_objects, fsck, prune, prune_packed};
use fori_core::{Error, HashKind, Id, ObjectKind, Reason, Result};
use fori_odb::ObjectStore;
use std::collections::{BTreeSet, HashSet};
use std::io::BufRead;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

// Loosening is independent of output membership: even without --local,
// a kept or borrowed packed copy protects an otherwise unreachable ID.
pub(super) fn loosen<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    plan: &Plan,
    ids: &[Id<H>],
    expiry: u64,
) -> Result<()> {
    let mut protected = ids.iter().copied().collect::<HashSet<_>>();
    let mut ages = crate::repack::cruft::Ages::default();
    for (i, dir) in store.dirs().enumerate() {
        for mut pack in prune_packed::midx_catalogs::<H>(&dir.join("pack"))? {
            pack.verify()?;
            if i != 0
                || pack.path.file_name().is_some_and(|name| plan.keep.contains(name))
                || prune_packed::Stamp::get(&pack.path.with_extension("keep"))?.is_some()
            {
                pack.mark(&mut protected)?;
            } else {
                ages.packed(&pack, None, &protected)?;
            }
        }
    }
    let mut recent = HashSet::new();
    if expiry != 0 {
        let mut tips = prune::recent(ctx, store)?;
        tips.extend(ages.ids().copied().filter(|id| ages.age(id).is_some_and(|t| u64::from(t) > expiry)));
        count_objects::loose_files::<H>(&ctx.repo.layout.objects_dir, |path, id| {
            if let Some(id) = id
                && let Some(stamp) = prune_packed::Stamp::get(path)?
                && !stamp.older_than_or_equal(expiry)
            {
                tips.push(id);
            }
            Ok(())
        })?;
        prune::mark(store, tips, &mut recent)?;
    }
    let mut data = Vec::new();
    let mut reader = store.reader();
    for &id in ages.ids() {
        if !protected.contains(&id) && (expiry == 0 || recent.contains(&id)) {
            let kind = reader.read(&id, &mut data)?;
            store.write_loose_copy(id, kind, &data, ages.age(&id))?;
        }
    }
    Ok(())
}

// Use the same worktree, ref/log and index readers as prune::mark_for_pack.
pub(super) fn roots<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    plan: &Plan,
    ids: &mut Vec<Id<H>>,
) -> Result<()> {
    let layout = &ctx.repo.layout;
    let dirs = fsck::worktrees(layout)?;
    if plan.all || plan.reflog {
        fsck::reference_roots(ctx, &dirs, plan.reflog, |id, source| {
            if plan.all || matches!(source, fsck::Root::Log(..)) {
                ids.push(id);
            }
        })?;
    }
    if plan.indexed {
        for dir in dirs {
            let index = if dir == layout.git_dir { layout.index_file.clone() } else { dir.join("index") };
            fsck::index_roots(store, &dir, &index, |id, _, _| {
                ids.push(id);
                Ok(())
            })?;
        }
    }
    Ok(())
}

fn recent_hooks<H: HashKind>(ctx: &Context<'_>) -> Result<HashSet<Id<H>>> {
    use std::process::{Command, Stdio};
    let mut tips = HashSet::new();
    for script in ctx.repo.config.all("gc.recentobjectshook") {
        let script = script.ok_or_else(|| Error::invalid("missing gc.recentObjectsHook command"))?;
        let root = ctx.repo.layout.worktree.as_deref().unwrap_or(&ctx.repo.layout.git_dir);
        let mut cmd = Command::new("/bin/sh");
        ctx.repo.child_env(&mut cmd);
        cmd.current_dir(root).arg("-c").arg(std::ffi::OsStr::from_bytes(script)).stderr(Stdio::inherit());
        let output = fori_core::child::output(&mut cmd).map_err(|e| Error::io("run gc.recentObjectsHook", root, e))?;
        if !output.status.success() {
            return Err(Error::invalid("unable to enumerate additional recent objects"));
        }
        for line in output.stdout.split_inclusive(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            tips.insert(
                Id::from_hex(line.strip_suffix(b"\r").unwrap_or(line))
                    .ok_or_else(|| Error::invalid("invalid extra cruft tip"))?,
            );
        }
    }
    Ok(tips)
}

pub(super) fn cruft<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    expiry: u64,
    honor_keep: bool,
    input: &mut impl BufRead,
) -> Result<crate::repack::cruft::Cruft<H>> {
    if store.dirs().nth(1).is_some() || fsck::has_promisor(ctx)? {
        return Err(Error::unsupported("cruft with alternates or promises"));
    }
    let mut fresh = BTreeSet::new();
    let mut discard = BTreeSet::new();
    for line in input.split(b'\n') {
        let line = line.map_err(|e| Error::io("read pack list", "stdin", e))?;
        let name = line.strip_suffix(b"\r").unwrap_or(&line);
        if let Some(name) = name.strip_prefix(b"-") {
            discard.insert(name.to_vec());
        } else if !name.is_empty() {
            fresh.insert(name.to_vec());
        }
    }
    let root = &ctx.repo.layout.objects_dir;
    let packs = prune_packed::midx_catalogs::<H>(&root.join("pack"))?;
    let mut live = HashSet::new();
    let mut unlisted = HashSet::new();
    let mut ages = crate::repack::cruft::Ages::default();
    for pack in &packs {
        let name = pack.path.file_name().ok_or_else(|| Error::invalid("missing pack name"))?.as_bytes();
        let skip = if fresh.remove(name) {
            &mut live
        } else if discard.remove(name) {
            // Explicit discard overrides --keep-pack's in-memory mark. On-disk
            // keeps are unconditional without expiry, opt-in during traversal.
            if (expiry == 0 || honor_keep) && prune_packed::Stamp::get(&pack.path.with_extension("keep"))?.is_some() {
                &mut live
            } else {
                let stamp = prune_packed::Stamp::get(&pack.path.with_extension("mtimes"))?;
                ages.packed(pack, stamp, &live)?;
                continue;
            }
        } else {
            // Unknown packs do not seed expiry, but do not stop rescue either.
            &mut unlisted
        };
        pack.mark(skip)?;
    }
    // Git repack passes its completed, not-yet-renamed output on stdin.
    // Only an explicit fresh name may exclude it here, never from pruning.
    let unknown = |name: &[u8]| Error::invalid(format!("could not find pack '{}'", String::from_utf8_lossy(name)));
    if let Some(name) = discard.first() {
        return Err(unknown(name));
    }
    let mut staged = Vec::new();
    for name in &fresh {
        let catalog = staged_pack::<H>(root, name, &mut staged)?.ok_or_else(|| unknown(name))?;
        for row in 0..catalog.count() {
            live.insert(catalog.id(row)?);
        }
    }
    ages.loose(root, &live, &unlisted)?;
    let tips = if expiry != 0
        && ages.ids().any(|id| !live.contains(id) && ages.age(id).is_some_and(|age| u64::from(age) <= expiry))
    {
        recent_hooks(ctx)?
    } else {
        HashSet::new()
    };
    let result = ages.for_pack(store, &mut live, expiry, &tips)?;
    if !packs.iter().all(|p| p.unchanged()) || !staged.iter().all(|(path, stamp)| stamp.matches(path)) {
        return Err(Error::invalid("pack changed during cruft selection"));
    }
    Ok(result)
}

// Git repack-filtered.c names its finished but unpublished output as a negative input.
fn staged_pack<H: HashKind>(
    root: &std::path::Path,
    name: &[u8],
    stamps: &mut Vec<(PathBuf, prune_packed::Stamp)>,
) -> Result<Option<fori_odb::PackIndex<H>>> {
    let Some(rest) = name.strip_prefix(b".tmp-").and_then(|n| n.strip_suffix(b".pack")) else { return Ok(None) };
    let mut parts = rest.splitn(2, |&c| c == b'-');
    let (Some(pid), Some(hash)) = (parts.next(), parts.next().and_then(|n| n.strip_prefix(b"pack-"))) else {
        return Ok(None);
    };
    if pid.is_empty() || !pid.iter().all(u8::is_ascii_digit) || Id::<H>::from_hex(hash).is_none() {
        return Ok(None);
    }
    let path = root.join("pack").join(std::ffi::OsStr::from_bytes(name));
    for file in [path.clone(), path.with_extension("idx")] {
        let stamp = prune_packed::Stamp::get(&file)?.ok_or_else(|| Error::invalid("missing staged pack"))?;
        stamps.push((file, stamp));
    }
    let catalog = crate::verify_pack::index::<H>(&path)?;
    if catalog.checksum().hex().as_bytes() != hash {
        return Err(Error::corrupt("staged pack name mismatch"));
    }
    catalog.verify_checksum()?;
    catalog.verify_contents()?;
    Ok(Some(catalog))
}

#[derive(Default)]
pub(super) struct Sources<H: HashKind> {
    excluded: Vec<prune_packed::Pack<H>>,
    staged: Vec<fori_odb::PackIndex<H>>,
    stamps: Vec<(PathBuf, prune_packed::Stamp)>,
    pub(super) promised: HashSet<Id<H>>,
}

impl<H: HashKind> Sources<H> {
    pub(super) fn load(
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        plan: &Plan,
        input: &mut impl BufRead,
        selection: &mut super::Selection<H>,
    ) -> Result<Self> {
        let ids = &mut selection.ids;
        let mut sources = Self::default();
        let promises = (plan.exclude_promisor
            || plan.missing == Missing::Promisor
            || (plan.stdout
                && plan.revs
                && plan.missing == Missing::Error
                && plan.filter.as_ref().is_none_or(super::Filters::needs_size)))
            && fsck::has_promisor(ctx)?;
        let mut positive = BTreeSet::new();
        let mut negative = BTreeSet::new();
        let mut open = BTreeSet::new();
        let mut closed = HashSet::new();
        if plan.stdin_packs {
            for line in input.split(b'\n') {
                let line = line.map_err(|e| Error::io("read pack list", "stdin", e))?;
                let name = line.strip_suffix(b"\r").unwrap_or(&line);
                if let Some(name) = name.strip_prefix(b"^") {
                    negative.insert(name.to_vec());
                } else if plan.follow
                    && let Some(name) = name.strip_prefix(b"!")
                {
                    open.insert(name.to_vec());
                } else if !name.is_empty() {
                    positive.insert(name.to_vec());
                }
            }
        }
        let mut found = HashSet::new();
        let mut bytes = Vec::new();
        let mut links = BTreeSet::new();
        for (i, dir) in store.dirs().enumerate() {
            let borrowed = plan.local && i != 0;
            if !borrowed && !plan.honor_keep && plan.keep.is_empty() && !plan.stdin_packs && !promises {
                continue;
            }
            for mut pack in prune_packed::midx_catalogs::<H>(&dir.join("pack"))? {
                let name = pack.path.file_name().ok_or_else(|| Error::invalid("missing pack name"))?;
                let include = positive.contains(name.as_bytes());
                let traverse = open.contains(name.as_bytes());
                let stop = negative.contains(name.as_bytes());
                let exclude = traverse || stop;
                if include || exclude {
                    found.insert(name.as_bytes().to_vec());
                }
                let marker = |ext| prune_packed::Stamp::get(&pack.path.with_extension(ext)).map(|s| s.is_some());
                let omit = borrowed || exclude || plan.keep.contains(name) || (plan.honor_keep && marker("keep")?);
                if (promises || (include && plan.exclude_promisor)) && marker("promisor")? {
                    if include && plan.exclude_promisor {
                        return Err(Error::invalid(format!(
                            "packfile {} is a promisor but --exclude-promisor-objects was given",
                            pack.path.display()
                        )));
                    }
                    // Only verified pack members and their direct links are promised.
                    pack.verify()?;
                    for row in 0..pack.catalog.count() {
                        let id = pack.catalog.id(row)?;
                        sources.promised.insert(id);
                        if store.header(&id)?.0 != ObjectKind::Blob {
                            let kind = store.read(&id, &mut bytes)?;
                            fsck::links(kind, &bytes, false, |child, _| {
                                links.insert(child);
                            })?;
                        }
                    }
                }
                if plan.follow && !open.is_empty() && stop {
                    pack.mark(&mut closed)?;
                } else if traverse || (include && !plan.incremental && (!omit || plan.follow)) {
                    for row in 0..pack.catalog.count() {
                        ids.push(pack.catalog.id(row)?);
                    }
                }
                if omit {
                    sources.excluded.push(pack);
                }
            }
        }
        // A direct link is a promise if absent, not a reason to hide a
        // present local object reached independently of the promisor pack.
        for id in links {
            if plan.exclude_promisor && !sources.promised.contains(&id) {
                match store.header(&id) {
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => (),
                    Err(e) => return Err(e),
                    Ok(_) => continue,
                }
            }
            sources.promised.insert(id);
        }
        for name in &negative {
            if !plan.follow
                && !positive.contains(name)
                && !found.contains(name)
                && let Some(pack) = staged_pack(&ctx.repo.layout.objects_dir, name, &mut sources.stamps)?
            {
                sources.staged.push(pack);
                found.insert(name.clone());
            }
        }
        if let Some(name) = positive.union(&negative).chain(&open).find(|name| !found.contains(*name)) {
            return Err(Error::invalid(format!("could not find pack '{}'", String::from_utf8_lossy(name))));
        }
        if plan.stdin_packs && plan.unpacked {
            let packed = plan.incremental.then(|| store.pack_membership()).transpose()?;
            count_objects::loose_files::<H>(&ctx.repo.layout.objects_dir, |_, id| {
                if let Some(id) = id {
                    if let Some(contains) = &packed
                        && contains(&id)?
                    {
                        return Ok(());
                    }
                    ids.push(id);
                }
                Ok(())
            })?;
        }
        if plan.stdin_packs {
            if plan.exclude_promisor {
                closed.extend(sources.promised.iter().copied());
            }
            let mut commits = Vec::new();
            let mut extra = Vec::new();
            let mut reader = store.reader();
            for &id in ids.iter() {
                if reader.header(&id)?.0 == ObjectKind::Commit {
                    commits.push(id);
                } else if plan.follow {
                    extra.push(id);
                }
            }
            // Visit commits first so a subtree also listed on stdin keeps its full path.
            let mut history = crate::ranges::history_with(ctx, store, crate::ranges::replacements(ctx)?)?;
            let mut hints = 0usize;
            let members = if plan.follow { HashSet::new() } else { ids.iter().copied().collect() };
            let snapshot = (plan.follow && ctx.repo.layout.worktree.is_some())
                .then(|| crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file))
                .transpose()?;
            let mut attrs = snapshot
                .as_ref()
                .map(|s| {
                    fori_work::Cleaner::with_blobs(&ctx.repo, &s.index, |id, bytes| store.read(id, bytes).map(|_| ()))
                })
                .transpose()?;
            let mut check = |path: &[u8]| {
                if !selection.no_delta
                    && let Some(attrs) = &mut attrs
                {
                    selection.no_delta = attrs.checkout_attributes(path)?.get(b"delta") == fori_repo::Attribute::Unset;
                }
                Ok(())
            };
            if plan.follow {
                ids.clear();
            }
            for roots in [&commits, &extra] {
                let reached = super::walk(
                    store,
                    &mut history,
                    roots,
                    &mut closed,
                    Some(&mut selection.hints),
                    |id| {
                        if plan.follow { store.contains(id) } else { Ok(members.contains(id)) }
                    },
                    if plan.follow { super::Walk::Follow(&mut check) } else { super::Walk::Have },
                )?;
                if plan.follow {
                    ids.extend(reached);
                } else {
                    for id in reached {
                        if reader.header(&id)?.0 != ObjectKind::Commit {
                            hints += 1;
                        }
                    }
                }
            }
            fori_core::trace::number("pack-objects", "stdin_packs_hints", hints);
        }
        Ok(sources)
    }

    // Exclusions affect output membership, not traversal. A local copy does
    // not override a duplicate in a kept pack or an alternate.
    pub(super) fn filter(&self, store: &ObjectStore<H>, plan: &Plan, ids: &mut Vec<Id<H>>) -> Result<()> {
        // The best-effort walk already checks leaves, including for index-pack.
        let missing = plan.revs && !plan.best_effort && plan.missing != Missing::Error;
        if !missing && self.excluded.is_empty() && self.staged.is_empty() && !plan.local {
            return Ok(());
        }
        let mut path = PathBuf::new();
        let mut reader = store.reader();
        let mut kept = 0;
        'objects: for i in 0..ids.len() {
            let id = ids[i];
            if plan.local {
                for dir in store.dirs().skip(1) {
                    prune::loose_path(dir, id, &mut path)?;
                    if path.try_exists().map_err(|e| Error::io("stat", &path, e))? {
                        continue 'objects;
                    }
                }
            }
            for catalog in self.excluded.iter().map(|p| &p.catalog).chain(&self.staged) {
                if catalog.find(&id)?.is_some() {
                    continue 'objects;
                }
            }
            if missing && (plan.missing == Missing::Any || self.promised.contains(&id)) {
                match reader.header(&id) {
                    Err(e) if matches!(e.reason(), Reason::Missing(_)) => continue,
                    result => {
                        result?;
                    }
                }
            }
            ids[kept] = id;
            kept += 1;
        }
        ids.truncate(kept);
        if !self.excluded.iter().all(|p| p.unchanged()) || !self.stamps.iter().all(|(path, stamp)| stamp.matches(path))
        {
            return Err(Error::invalid("excluded pack changed during selection"));
        }
        Ok(())
    }
}
