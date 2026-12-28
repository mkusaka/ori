use crate::{Context, stage::Snapshot};
use fori_core::{Error, HashKind, Id, Lock, Result};
use fori_index::{Edit, Entry, Flags, StatData, StatOptions, Timestamp, WriteOptions};
use fori_work::FileStat;
use std::{io::Write, ops::Range};

pub(super) fn policy(ctx: &Context<'_>) -> Result<StatOptions> {
    let config = &ctx.repo.config;
    if config.get("core.fsmonitor").is_some() {
        return Err(Error::unsupported("fsmonitor"));
    }
    Ok(StatOptions {
        check_stat: !config.get("core.checkstat").is_some_and(|s| s.eq_ignore_ascii_case(b"minimal")),
        trust_ctime: config.boolean("core.trustctime", true)?,
        file_mode: config.boolean("core.filemode", true)?,
        symlinks: config.boolean("core.symlinks", true)?,
        nanoseconds: config.boolean("core.usenanosec", false)?,
        check_device: false,
    })
}

pub(super) fn mode(file: &FileStat, prior: Option<u32>, opts: StatOptions) -> Result<u32> {
    match file.mode & 0o170000 {
        0o120000 => Ok(0o120000),
        0o100000 if prior == Some(0o120000) && !opts.symlinks => Ok(0o120000),
        0o100000 if !opts.file_mode => Ok(if prior == Some(0o100755) { 0o100755 } else { 0o100644 }),
        0o100000 => Ok(if file.mode & 0o100 != 0 { 0o100755 } else { 0o100644 }),
        _ => Err(Error::unsupported("non-regular worktree entry")),
    }
}

pub(super) enum Action<H: HashKind> {
    Remove,
    Stage(u8, Id<H>, u32, StatData, Flags),
    Refresh(StatData),
    Racy,
}

#[derive(Default)]
pub(super) struct Updates<H: HashKind> {
    names: Vec<u8>,
    items: Vec<(Range<usize>, Action<H>)>,
    compared: Vec<usize>,
    pub(super) filter_ran: bool,
    pub(super) force_write: bool,
    pub(super) updated_workdir: bool,
    pub(super) updated_skipworktree: bool,
}

impl<H: HashKind> Updates<H> {
    pub(super) fn push(&mut self, path: &[u8], action: Action<H>) {
        let start = self.names.len();
        self.names.extend_from_slice(path);
        self.items.push((start..self.names.len(), action));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty() && !self.force_write
    }

    // Preserve already observed content comparisons: a filter must never be replayed.
    pub(super) fn compared(&mut self, position: usize) {
        self.compared.push(position);
    }

    fn check_racy(&mut self, ctx: &Context<'_>, base: &Snapshot<H>) -> Result<()> {
        let opts = policy(ctx)?;
        let mut cursor = base.index.cursor();
        let mut pending = Vec::new();
        while let Some(entry) = cursor.advance()? {
            if entry.stage != 0
                || entry.flags.assume_valid
                || entry.flags.skip_worktree
                || !entry.stat.is_racy(entry.mode, base.timestamp(), opts.nanoseconds)
            {
                continue;
            }
            let pos = cursor.position();
            if self.compared.binary_search(&pos).is_err() {
                pending.push(pos);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let store = ctx.objects::<H>()?;
        let scan = fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?;
        let mut cleaner =
            fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| store.read(id, buf).map(|_| ()))?;
        let mut data = Vec::new();
        for pos in pending {
            let ordinal = pos.checked_sub(1).ok_or_else(|| Error::corrupt("index position"))?;
            let Some(file) = scan.tracked.get(ordinal).ok_or_else(|| Error::corrupt("scan length"))? else { continue };
            cursor.seek(ordinal)?;
            let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("index position"))?;
            if entry.stat.compare(entry.mode, &file.stat, file.mode, opts, true, false) != fori_index::Comparison::Clean
            {
                continue;
            }
            cleaner.read(entry.path, file, &mut data)?;
            if fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != entry.id {
                self.push(entry.path, Action::Racy);
            }
        }
        Ok(())
    }

    fn encode(&self, ctx: &Context<'_>, base: &Snapshot<H>) -> Result<Vec<u8>> {
        let mut edits = Vec::with_capacity(self.items.len());
        let mut dirty = Vec::new();
        for (range, action) in &self.items {
            let path = self.names.get(range.clone()).ok_or_else(|| Error::invalid("index edit path"))?;
            edits.push(match *action {
                Action::Stage(stage, id, mode, stat, flags) => Edit::Put(Entry { path, mode, id, stage, stat, flags }),
                Action::Remove => Edit::Remove(path),
                Action::Refresh(stat) => Edit::Stat(path, stat),
                Action::Racy => {
                    dirty.push(path);
                    continue;
                }
            });
        }
        edits.sort_unstable_by_key(|e| match e {
            Edit::Put(e) => (e.path, e.stage),
            Edit::Remove(p) | Edit::Stat(p, _) => (*p, 0),
        });
        dirty.sort_unstable();
        let options = WriteOptions {
            skip_hash: ctx.repo.config.boolean("index.skiphash", false)?,
            timestamp: base.timestamp(),
            nanoseconds: ctx.repo.config.boolean("core.usenanosec", false)?,
            racily_dirty: &dirty,
        };
        let mut bytes = Vec::new();
        base.index.write(&edits, &options, &mut bytes)?;
        Ok(bytes)
    }
}

impl<H: HashKind> Snapshot<H> {
    pub(super) fn timestamp(&self) -> Timestamp {
        self.metadata.as_ref().map(|m| StatData::from(m).mtime).unwrap_or_default()
    }
}

fn lock_index(ctx: &Context<'_>) -> Result<Lock> {
    use std::os::unix::fs::PermissionsExt;
    let config = &ctx.repo.config;
    config.boolean("index.skiphash", false)?;
    fori_repo::Hooks::new(&ctx.repo)?;
    if config.boolean("core.sparsecheckout", false)?
        || config.boolean("core.splitindex", false)?
        || config.boolean("core.ignorestat", false)?
        || config.boolean("index.recordendofindexentries", false)?
        || config.raw("core.bigfilethreshold").is_some()
        || config.integer("index.version", 2)? != 2
        || config.boolean("core.untrackedcache", false)?
    {
        return Err(Error::unsupported("index write configuration"));
    }
    let shared = ctx.storage()?.shared_repository;
    let lock = Lock::take_index(&ctx.repo.layout.index_file, fori_core::FileMode::Normal)?;
    if shared != 0 {
        let file = lock.file();
        let mut perms = file.metadata().map_err(|e| Error::io("stat", lock.path(), e))?.permissions();
        let mode = if shared < 0 { shared.unsigned_abs() } else { perms.mode() | shared.unsigned_abs() };
        perms.set_mode(mode);
        file.set_permissions(perms).map_err(|e| Error::io("set permissions", lock.path(), e))?;
    }
    Ok(lock)
}

fn write(ctx: &Context<'_>, lock: &mut Lock, bytes: &[u8]) -> Result<()> {
    lock.write_all(bytes).map_err(|e| Error::io("write index", lock.path(), e))?;
    if ctx.storage()?.fsync_index {
        fori_core::fsync(lock.file()).map_err(|e| Error::io("sync index", lock.path(), e))?;
    }
    Ok(())
}

pub(super) struct LockedIndex<H: HashKind> {
    lock: Lock,
    base: Snapshot<H>,
}

impl<H: HashKind> LockedIndex<H> {
    pub(super) fn take(ctx: &Context<'_>) -> Result<Self> {
        let lock = lock_index(ctx)?;
        let base = Snapshot::read(&ctx.repo.layout.index_file)?;
        Ok(Self { lock, base })
    }

    pub(super) fn optional(ctx: &Context<'_>, base: Snapshot<H>) -> Option<Self> {
        if !ctx.optional_locks {
            return None;
        }
        let lock = lock_index(ctx).ok()?;
        base.unchanged(&ctx.repo.layout.index_file).then_some(Self { lock, base })
    }

    pub(super) fn base(&self) -> &Snapshot<H> {
        &self.base
    }

    pub(super) fn check(self, ctx: &Context<'_>, mut updates: Updates<H>) -> Result<CheckedIndex<H>> {
        updates.check_racy(ctx, &self.base)?;
        let changed = !updates.is_empty();
        let index = if changed { fori_index::Index::parse(updates.encode(ctx, &self.base)?)? } else { self.base.index };
        Ok(CheckedIndex {
            lock: self.lock,
            index,
            changed,
            workdir: updates.updated_workdir,
            skip: updates.updated_skipworktree,
        })
    }
}

pub(super) struct CheckedIndex<H: HashKind> {
    lock: Lock,
    index: fori_index::Index<H>,
    changed: bool,
    workdir: bool,
    skip: bool,
}

impl<H: HashKind> CheckedIndex<H> {
    pub(super) fn tree(&mut self, ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<Id<H>> {
        let (tree, payload) = fori_diff::trees_with_cache(&crate::stage::Store(objects), &self.index)?;
        if self.index.extension(b"TREE") != Some(&payload) {
            let bytes = self.index.with_cache_tree(&payload, ctx.repo.config.boolean("index.skiphash", false)?)?;
            self.index = fori_index::Index::parse(bytes)?;
            self.changed = true;
        }
        Ok(tree)
    }

    pub(super) fn publish(mut self, ctx: &Context<'_>) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        write(ctx, &mut self.lock, self.index.as_bytes())?;
        let result = self.lock.commit();
        ctx.post_index_change(self.workdir, self.skip)?;
        result
    }

    pub(super) fn close(mut self, ctx: &Context<'_>) -> Result<fori_core::ClosedLock> {
        write(ctx, &mut self.lock, self.index.as_bytes())?;
        let held = self.lock.close()?;
        ctx.post_index_change(self.workdir, self.skip)?;
        Ok(held)
    }
}
