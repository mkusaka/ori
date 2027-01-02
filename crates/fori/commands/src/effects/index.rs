pub(crate) mod order;
mod publication;
mod split;
use crate::{
    Context,
    stage::{IndexBase, Snapshot},
};
use fori_core::{Error, HashKind, Id, Lock, Result};
use fori_index::{Edit, Entry, Flags, StatData, StatOptions, Timestamp, WriteOptions};
use fori_work::FileStat;
use std::{io::Write, ops::Range, os::unix::ffi::OsStrExt};

fn max_path_len(ctx: &Context<'_>) -> Result<usize> {
    let limit = ctx.repo.config.integer("index.maxpathlen", i64::from(i32::MAX / 2 - 1024))?;
    if limit < 0 {
        return Err(Error::invalid("bad numeric config value for index.maxpathlen"));
    }
    if limit > i64::from(i32::MAX) {
        return Err(Error::invalid("value for 'index.maxpathlen' exceeds maximum of 2147483647"));
    }
    Ok(limit as usize)
}

pub(crate) fn check_checkout<H: HashKind>(ctx: &Context<'_>, plan: &fori_work::checkout::Plan<'_, H>) -> Result<()> {
    let limit = max_path_len(ctx)?;
    for (path, change) in &plan.edits {
        if path.as_bytes().len() > limit && matches!(change, fori_work::checkout::Change::Replace(Some(_))) {
            return Err(Error::invalid(format!("invalid path '{}'", String::from_utf8_lossy(path.as_bytes()))));
        }
    }
    Ok(())
}

pub(crate) fn policy(ctx: &Context<'_>) -> Result<StatOptions> {
    max_path_len(ctx)?;
    Ok(ctx.repo.policies()?.stat)
}

pub(crate) fn mode(file: &FileStat, prior: Option<u32>, opts: StatOptions) -> Result<u32> {
    match file.mode & 0o170000 {
        0o120000 => Ok(0o120000),
        0o100000 if prior == Some(0o120000) && !opts.symlinks => Ok(0o120000),
        0o100000 if !opts.file_mode => Ok(if prior == Some(0o100755) { 0o100755 } else { 0o100644 }),
        0o100000 => Ok(if file.mode & 0o100 != 0 { 0o100755 } else { 0o100644 }),
        _ => Err(Error::unsupported("non-regular worktree entry")),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action<H: HashKind> {
    Remove,
    Stage(u8, Id<H>, u32, StatData, Flags),
    Refresh(StatData),
    Racy,
}

#[derive(Default)]
pub(crate) struct Updates<H: HashKind> {
    image: Option<std::rc::Rc<()>>,
    names: Vec<u8>,
    items: Vec<(Range<usize>, Action<H>)>,
    compared: Vec<fori_index::Slot>,
    pub(crate) filter_inputs: std::collections::BTreeMap<fori_index::Slot, (FileStat, Id<H>)>,
    pub(crate) filter_ran: bool,
    pub(crate) force_write: bool,
    pub(crate) discard_undo: bool,
    pub(crate) consume_undo: bool,
    pub(crate) version: Option<u32>,
    pub(crate) discard_tree: bool,
    /// No stat data from the original image survives any edit or untouched path.
    pub(crate) replace_stats: bool,
    pub(crate) replace_all: bool,
    pub(crate) cache: fori_work::CacheUpdate,
    pub(crate) monitor: Option<fori_index::changes::MonitorUpdate>,
    pub(crate) updated_workdir: bool,
    pub(crate) updated_skipworktree: bool,
}

impl<H: HashKind> Updates<H> {
    pub(crate) fn for_image(base: &Snapshot<H>) -> Self {
        Self { image: Some(base.identity()), ..Self::default() }
    }
    pub(crate) fn push(&mut self, path: &[u8], action: Action<H>) {
        let start = self.names.len();
        self.names.extend_from_slice(path);
        self.items.push((start..self.names.len(), action));
    }

    /// Drop a queued conflict row that an entry below its path replaces.
    pub(crate) fn retract(&mut self, path: &[u8], stage: u8) {
        self.items.retain(|(name, action)| {
            !matches!(action, Action::Stage(queued, ..) if *queued == stage)
                || self.names.get(name.clone()) != Some(path)
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
            && !self.force_write
            && !self.discard_undo
            && !self.discard_tree
            && matches!(self.cache, fori_work::CacheUpdate::Keep | fori_work::CacheUpdate::IfWriting(_))
    }

    // Preserve already observed content comparisons: a filter must never be replayed.
    pub(crate) fn compared(&mut self, slot: fori_index::Slot) {
        self.compared.push(slot);
    }

    pub(crate) fn has_compared(&self, slot: fori_index::Slot) -> bool {
        self.compared.binary_search(&slot).is_ok()
    }

    pub(crate) fn replace_path_edits(&mut self, edits: std::collections::BTreeMap<Vec<u8>, Action<H>>) {
        self.items.retain(|(name, action)| {
            matches!(action, Action::Racy) || self.names.get(name.clone()).is_none_or(|path| !edits.contains_key(path))
        });
        for (path, action) in edits {
            self.push(&path, action);
        }
    }

    pub(crate) fn refreshed_paths(&self) -> std::collections::HashMap<&[u8], StatData> {
        self.items
            .iter()
            .filter_map(|(range, action)| match action {
                Action::Refresh(stat) => Some((&self.names[range.clone()], *stat)),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn merge_refresh(&mut self, refresh: Self, base: &Snapshot<H>) -> Result<()> {
        if !refresh.image.as_ref().is_some_and(|image| std::rc::Rc::ptr_eq(image, &base.identity())) {
            return Err(Error::invalid("different index image for refresh"));
        }
        let paths: std::collections::HashSet<_> = self.items.iter().map(|(r, _)| &self.names[r.clone()]).collect();
        for (slot, value) in refresh.filter_inputs {
            if !paths.contains(base.index.entry(slot)?.path) {
                self.filter_inputs.entry(slot).or_insert(value);
            }
        }
        let prepend: Vec<_> =
            refresh.items.into_iter().filter(|(r, _)| !paths.contains(&refresh.names[r.clone()])).collect();
        for (range, action) in prepend {
            self.push(&refresh.names[range], action);
        }
        self.compared.extend(refresh.compared);
        self.compared.sort_unstable();
        self.compared.dedup();
        self.filter_ran |= refresh.filter_ran;
        self.force_write |= refresh.force_write;
        Ok(())
    }

    fn check_racy(
        &mut self,
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        filters: Option<fori_work::SmudgeFilters>,
        observing: bool,
    ) -> Result<()> {
        if self.replace_stats || base.index.racy().is_empty() || ctx.repo.layout.worktree.is_none() {
            return Ok(());
        }
        let opts = policy(ctx)?;
        let mut pending = Vec::new();
        for &slot in base.index.racy() {
            let entry = base.index.entry(slot)?;
            if entry.stage != 0
                || entry.flags.assume_valid
                || entry.flags.skip_worktree
                || !entry.stat.is_racy(entry.mode, base.timestamp(), opts.nanoseconds)
            {
                continue;
            }
            let compared = self.has_compared(slot);
            if self.filter_ran && compared {
                // A later filter can rewrite an earlier path without changing stat data.
                if !self.filter_inputs.contains_key(&slot)
                    && !self.items.iter().any(|(r, _)| self.names.get(r.clone()) == Some(entry.path))
                {
                    self.push(entry.path, Action::Racy);
                }
            } else if !compared {
                pending.push(slot);
            }
        }
        if pending.is_empty() && self.filter_inputs.is_empty() {
            return Ok(());
        }
        // Path checkout already changed the worktree. Check survivors with
        // the new index fallback, not a rule file the checkout just removed.
        let removed_rules = filters.is_some()
            && self.items.iter().any(|(name, action)| {
                matches!(action, Action::Remove)
                    && self.names[name.clone()].rsplit(|&b| b == b'/').next() == Some(b".gitattributes")
            });
        if !self.filter_ran && !removed_rules {
            // Paths just written no longer match their old entries, and one such
            // file would send all the others through the serial comparison.
            let edited: std::collections::HashSet<_> =
                self.items.iter().filter_map(|(r, _)| self.names.get(r.clone())).collect();
            let (written, untouched): (Vec<_>, Vec<_>) =
                pending.iter().partition(|&&slot| base.index.path(slot).is_ok_and(|path| edited.contains(path)));
            if let Some(matches) =
                fori_work::compare_racy(&ctx.repo, &base.index, opts, &untouched, |slot| (*slot, None), observing)
            {
                for (slot, matched) in untouched.into_iter().zip(matches) {
                    if !matched {
                        self.push(base.index.entry(slot)?.path, Action::Racy);
                    }
                }
                if written.is_empty() && self.filter_inputs.is_empty() {
                    return Ok(());
                }
                pending = written;
            }
        }
        let store = ctx.objects::<H>()?;
        let projected = removed_rules.then(|| self.project(ctx, base)).transpose()?;
        let mut cleaner =
            fori_work::Cleaner::with_blobs(&ctx.repo, projected.as_ref().unwrap_or(&base.index), |id, buf| {
                store.read(id, buf).map(|_| ())
            })?;
        let mut written = std::collections::BTreeMap::new();
        if let Some(filters) = filters {
            cleaner.resume_filters(filters);
            for (range, action) in &self.items {
                let output = match action {
                    Action::Refresh(stat) => (*stat, None),
                    Action::Stage(0, id, _, stat, _) => (*stat, Some(*id)),
                    _ => continue,
                };
                written.insert(&self.names[range.clone()], output);
            }
        }
        let mut dirty = Vec::new();
        let mut data = Vec::new();
        let mut reopen = false;
        for slot in pending {
            // The slot already proves this is a tracked leaf. Don't look it
            // up again or reopen its ancestors for every racy sibling.
            let entry = base.index.entry(slot)?;
            let file = if reopen { cleaner.stat(entry.path)? } else { cleaner.stat_cached(entry.path)? };
            let Some(file) = file else { continue };
            if entry.stat.compare(entry.mode, &file.stat, file.mode, opts, true, false) != fori_index::Comparison::Clean
            {
                continue;
            }
            // Path checkout just installed this blob. A coarse stat match with
            // the old entry must not run a clean filter on the checkout output.
            if file.mode & 0o170000 == 0o100000
                && let Some(&(stat, id)) = written.get(entry.path)
                && stat == file.stat
                && cleaner.read_raw_stat(entry.path, &mut data)? == Some(file)
                && fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? == id.unwrap_or(entry.id)
            {
                continue;
            }
            let read = if observing {
                match cleaner.read_observed(entry.path, &file, &mut data)? {
                    fori_work::ObservedRead::Content(read) => read,
                    _ => {
                        dirty.push(entry.path);
                        continue;
                    }
                }
            } else {
                cleaner.read(entry.path, &file, &mut data)?
            };
            reopen |= read.filter_ran;
            if observing && read.stat != file || fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != entry.id
            {
                dirty.push(entry.path);
            }
        }
        for path in dirty {
            self.push(path, Action::Racy);
        }
        // Check after all conversions, without invoking a filter a second time.
        for (slot, (stat, raw)) in std::mem::take(&mut self.filter_inputs) {
            let path = base.index.entry(slot)?.path;
            if cleaner.stat(path)? != Some(stat)
                || (if observing {
                    cleaner.read_raw_observed(path, &mut data)?
                } else {
                    cleaner.read_raw_stat(path, &mut data)?
                }) != Some(stat)
                || fori_core::hash_object(fori_core::ObjectKind::Blob, &data)? != raw
            {
                self.push(path, Action::Racy);
            }
        }
        Ok(())
    }

    /// A full reset can change staged content. Derive TREE from the final
    /// logical splice, not the previous image. Verify even the collapsed
    /// encoding before taking a lock: missing trees must leave no footprints.
    pub(crate) fn sparse_reset(
        mut self,
        ctx: &Context<'_>,
        base: Snapshot<H>,
        outside: impl Fn(&[u8]) -> bool,
        edit: impl FnOnce() -> Result<Vec<(Vec<u8>, StatData)>>,
    ) -> Result<()> {
        self.discard_tree = true;
        self.force_write = true;
        let store = ctx.objects::<H>()?;
        let tree = self.splice(ctx, &base, |plan| {
            let tree = crate::stage::prepare_trees(&store, plan)?;
            let mut bytes = Vec::new();
            plan.write(Some(&tree.payload), &mut bytes)?;
            fori_index::Index::<H>::parse(bytes)?.collapse_sparse(&outside)?;
            Ok(tree)
        })?;
        // Locked racy checks only affect stat data. The staged tree and
        // membership of collapsed directories cannot change under us.
        let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, self)?;
        checked.publish_paths_with_tree(ctx, Some(&tree.payload), Some(outside), || {
            tree.objects.commit()?;
            edit()
        })
    }

    /// A read-only view for checking the partial commit display before staging.
    pub(crate) fn project(&self, ctx: &Context<'_>, base: &Snapshot<H>) -> Result<fori_index::Image<H>> {
        let mut bytes = Vec::new();
        self.splice(ctx, base, |plan| plan.write(None, &mut bytes))?;
        fori_index::Image::open(bytes, base.timestamp(), false)
    }

    pub(crate) fn check_paths(&self, ctx: &Context<'_>) -> Result<()> {
        let limit = max_path_len(ctx)?;
        if let Some((range, _)) =
            self.items.iter().find(|(range, action)| range.len() > limit && matches!(action, Action::Stage(..)))
        {
            let path = self.names.get(range.clone()).ok_or_else(|| Error::invalid("index edit path"))?;
            return Err(Error::invalid(format!("invalid path '{}'", String::from_utf8_lossy(path))));
        }
        Ok(())
    }

    fn splice<T>(
        &self,
        ctx: &Context<'_>,
        base: &Snapshot<H>,
        consume: impl FnOnce(&fori_index::Splice<'_, H>) -> Result<T>,
    ) -> Result<T> {
        self.check_paths(ctx)?;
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
        if !self.replace_all {
            edits.sort_unstable_by_key(|e| match e {
                Edit::Put(e) => (e.path, e.stage),
                Edit::Remove(p) | Edit::Stat(p, _) => (*p, 0),
            });
        }
        dirty.sort_unstable();
        let options = WriteOptions {
            allow_null: std::env::var_os("GIT_ALLOW_NULL_SHA1")
                .map(|v| fori_repo::config_boolean(Some(v.as_bytes())))
                .transpose()?
                .unwrap_or(false),
            skip_hash: skip_hash(&ctx.repo.config)?,
            timestamp: base.timestamp(),
            nanoseconds: ctx.repo.config.boolean("core.usenanosec", false)?,
            racily_dirty: &dirty,
        };
        let plan = if self.replace_all {
            let mut old = base.index.cursor();
            while let Some(entry) = old.advance()? {
                // Discarded names still need the old deletion path check.
                if fori_core::RepoPath::new(entry.path).is_err() {
                    return Err(Error::unsupported("read-tree removing nonportable index path"));
                }
            }
            base.index.replace_entries(&edits, &options)?
        } else {
            base.index.splice(&edits, &options)?
        };
        let plan = if let Some(version) = self.version {
            plan.with_version(version)?
        } else if base.metadata.is_none() {
            plan.with_version(initial_version(&ctx.repo.config)?)?
        } else {
            plan
        };
        let plan = if let Some(update) = &self.monitor { plan.with_monitor(update)? } else { plan };
        let plan = if self.discard_undo {
            plan.discard_undo()
        } else if self.consume_undo {
            plan.consume_undo()
        } else {
            plan
        };
        let plan = if self.discard_tree { plan.discard_tree() } else { plan };
        use fori_work::CacheUpdate;
        let initial_cache;
        let plan = match &self.cache {
            CacheUpdate::Keep
                if ctx.repo.layout.worktree.is_some()
                    && base.index.extension(b"UNTR").is_none()
                    && ctx.repo.untracked_policy()?.setting == fori_repo::UntrackedPolicy::Write =>
            {
                initial_cache = empty_cache::<H>(ctx)?;
                plan.with_untracked(Some(&initial_cache))?
            }
            CacheUpdate::Keep => plan,
            CacheUpdate::Remove => plan.with_untracked(None)?,
            CacheUpdate::Replace(payload) | CacheUpdate::IfWriting(payload) => plan.with_untracked(Some(payload))?,
        };
        let plan = if let Some((eoie, blocks)) = acceleration(&ctx.repo.config, plan.len())? {
            plan.with_acceleration(eoie, blocks)
        } else {
            plan
        };
        consume(&plan)
    }
}

impl<H: HashKind> Snapshot<H> {
    pub(crate) fn timestamp(&self) -> Timestamp {
        self.metadata.as_ref().map(|m| StatData::from(m).mtime).unwrap_or_default()
    }
}

// Git read-cache.c:record_eoie, record_ieot and do_write_index.
fn acceleration(c: &fori_repo::Config, entries: usize) -> Result<Option<(bool, usize)>> {
    let threads = match c.raw("index.threads") {
        None if c.raw("index.recordendofindexentries").is_none() && c.raw("index.recordoffsettable").is_none() => {
            return Ok(None);
        }
        None => 1,
        Some(Some(v)) if !v.is_empty() && v.iter().all(u8::is_ascii_digit) => {
            usize::try_from(c.integer("index.threads", 1)?).map_err(|_| Error::invalid("invalid index.threads"))?
        }
        Some(_) => usize::from(!c.boolean("index.threads", true)?),
    };
    let eoie = c.boolean("index.recordendofindexentries", threads != 1)?;
    let blocks = if !c.boolean("index.recordoffsettable", threads != 1)? {
        0
    } else if threads == 0 {
        (entries / 10000).min(std::thread::available_parallelism().map_or(0, |n| n.get().saturating_sub(1)))
    } else {
        threads.min(entries)
    };
    Ok(Some((eoie, blocks)))
}

pub(crate) fn empty_cache<H: HashKind>(ctx: &Context<'_>) -> Result<Vec<u8>> {
    use fori_index::{UntrackedBuilder, UntrackedHeader};
    use std::os::unix::ffi::OsStrExt;
    let system = if cfg!(target_os = "macos") {
        b"Darwin".as_slice()
    } else if cfg!(target_os = "linux") {
        b"Linux"
    } else {
        return Err(Error::unsupported("untracked cache platform"));
    };
    let ident = [b"Location ".as_slice(), ctx.root()?.as_os_str().as_bytes(), b", system ", system, b"\0"].concat();
    let header = UntrackedHeader {
        ident: &ident,
        exclude_per_dir: b".gitignore",
        dir_flags: if ctx.repo.untracked_policy()?.all { 0 } else { 6 },
        info_exclude: (Default::default(), Id::<H>::null()),
        excludes_file: (Default::default(), Id::null()),
    };
    UntrackedBuilder::new(header)?.finish()
}

pub(crate) fn skip_hash(config: &fori_repo::Config) -> Result<bool> {
    config.boolean("index.skiphash", config.boolean("feature.manyfiles", false)?)
}

// As in read-cache.c, only a new file takes its format from the
// environment or configuration. Existing files retain their encoding.
fn initial_version(config: &fori_repo::Config) -> Result<u32> {
    let (version, source) = if let Some(value) = std::env::var_os("GIT_INDEX_VERSION") {
        (value.to_str().and_then(|s| s.parse::<u32>().ok()), "GIT_INDEX_VERSION")
    } else {
        let default = if config.boolean("feature.manyfiles", false)? { 4 } else { 3 };
        (u32::try_from(config.integer("index.version", default)?).ok(), "index.version")
    };
    if let Some(version @ 2..=4) = version {
        return Ok(version);
    }
    use std::io::Write;
    // Git read-cache.c: INDEX_FORMAT_DEFAULT; encoding downgrades to
    // version 2 when no entry needs extended flags.
    let _ = writeln!(std::io::stderr(), "warning: {source} set, but the value is invalid.\nUsing version 3");
    Ok(3)
}

// Racy entries outside the command's pathspec may need a content check
// when the index is written. Missing parents are deletions, not read races.
pub(crate) fn preflight_racy<H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
    base: &Snapshot<H>,
    cleaner: &mut fori_work::Cleaner<'_, H, F>,
) -> Result<()> {
    preflight_racy_with(base, cleaner, false)
}

pub(crate) fn preflight_observed<H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
    base: &Snapshot<H>,
    cleaner: &mut fori_work::Cleaner<'_, H, F>,
) -> Result<()> {
    preflight_racy_with(base, cleaner, true)
}

fn preflight_racy_with<H: HashKind, F: FnMut(&Id<H>, &mut Vec<u8>) -> Result<()>>(
    base: &Snapshot<H>,
    cleaner: &mut fori_work::Cleaner<'_, H, F>,
    observing: bool,
) -> Result<()> {
    // The caller may have run filters. None runs here, so siblings share their parent.
    let mut reopen = true;
    for &slot in base.index.racy() {
        let e = base.index.entry(slot)?;
        if e.stage != 0 || e.flags.skip_worktree || e.flags.assume_valid || e.mode & 0o170000 != 0o100000 {
            continue;
        }
        let file = if std::mem::take(&mut reopen) { cleaner.stat(e.path)? } else { cleaner.stat_cached(e.path)? };
        if file.is_some_and(|f| f.mode & 0o170000 == 0o100000) {
            if observing {
                cleaner.preflight_input(e.path)?;
            } else {
                cleaner.preflight(e.path)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn check_write_config(ctx: &Context<'_>) -> Result<()> {
    let config = &ctx.repo.config;
    skip_hash(config)?;
    acceleration(config, 0)?;
    fori_repo::Hooks::new(&ctx.repo)?;
    config.integer("index.version", 2)?;
    split::preflight(ctx)?;
    if config.boolean("core.ignorestat", false)? {
        return Err(Error::unsupported("index write configuration"));
    }
    Ok(())
}

fn lock_index(ctx: &Context<'_>) -> Result<Lock> {
    use std::os::unix::fs::PermissionsExt;
    check_write_config(ctx)?;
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
    let _phase = fori_core::trace::region("index", "write");
    lock.write_all(bytes).map_err(|e| Error::io("write index", lock.path(), e))?;
    let storage = ctx.storage()?;
    if storage.fsync_index {
        fori_core::fsync_with(lock.file(), storage.fsync_method)
            .map_err(|e| Error::io("sync index", lock.path(), e))?;
    }
    Ok(())
}

pub(crate) struct LockedIndex<H: HashKind> {
    lock: Lock,
    original: IndexBase,
    base: Snapshot<H>,
}

/// Checkout plans borrow path names from the snapshot through execution.
/// Keep the reservation tied to that image until the last borrow ends.
pub(crate) struct Reservation {
    lock: Lock,
    original: IndexBase,
    image: std::rc::Rc<()>,
}

impl Reservation {
    pub(crate) fn check_deinit(&self, path: &std::path::Path) -> Result<()> {
        self.lock.protect_empty()?;
        self.original.check(path)
    }

    pub(crate) fn release_submodule(self) -> Result<()> {
        super::submodule::unlock(self.lock)
    }

    pub(crate) fn bind<H: HashKind>(self, base: Snapshot<H>) -> Result<LockedIndex<H>> {
        if !std::rc::Rc::ptr_eq(&self.image, &base.identity()) {
            return Err(Error::invalid("different index image after preflight"));
        }
        Ok(LockedIndex { lock: self.lock, original: self.original, base })
    }
}

pub(crate) const STALE_PLAN: &str = "index changed during preflight";

impl<H: HashKind> LockedIndex<H> {
    pub(crate) fn take(ctx: &Context<'_>) -> Result<Self> {
        let lock = lock_index(ctx)?;
        let base = Snapshot::read(&ctx.repo.layout.index_file)?;
        let original = base.pin(&ctx.repo.layout.index_file).ok_or_else(|| Error::invalid(STALE_PLAN))?;
        Ok(Self { lock, original, base })
    }

    pub(crate) fn reserve(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<Reservation> {
        let lock = lock_index(ctx)?;
        let original = base.pin(&ctx.repo.layout.index_file).ok_or_else(|| Error::invalid(STALE_PLAN))?;
        Ok(Reservation { lock, original, image: base.identity() })
    }

    pub(crate) fn after_preflight(ctx: &Context<'_>, base: Snapshot<H>) -> Result<Self> {
        Self::reserve(ctx, &base)?.bind(base)
    }

    pub(crate) fn optional(ctx: &Context<'_>, base: Snapshot<H>) -> Option<Self> {
        if !ctx.optional_locks {
            return None;
        }
        let lock = lock_index(ctx).ok()?;
        let original = base.pin(&ctx.repo.layout.index_file)?;
        Some(Self { lock, original, base })
    }

    pub(crate) fn base(&self) -> &Snapshot<H> {
        &self.base
    }

    pub(crate) fn check(self, ctx: &Context<'_>, updates: Updates<H>) -> Result<CheckedIndex<H>> {
        self.check_with_filters(ctx, updates, None)
    }

    pub(crate) fn check_observed(self, ctx: &Context<'_>, updates: Updates<H>) -> Result<CheckedIndex<H>> {
        self.check_mode(ctx, updates, None, true)
    }

    pub(crate) fn check_with_filters(
        self,
        ctx: &Context<'_>,
        updates: Updates<H>,
        filters: Option<fori_work::SmudgeFilters>,
    ) -> Result<CheckedIndex<H>> {
        self.check_mode(ctx, updates, filters, false)
    }

    fn check_mode(
        self,
        ctx: &Context<'_>,
        mut updates: Updates<H>,
        filters: Option<fori_work::SmudgeFilters>,
        observing: bool,
    ) -> Result<CheckedIndex<H>> {
        match &updates.image {
            Some(image) if std::rc::Rc::ptr_eq(image, &self.base.identity()) => (),
            None if updates.is_empty() && updates.compared.is_empty() => (),
            _ => return Err(Error::invalid("index plan does not belong to locked image")),
        }
        if updates.compared.iter().any(|slot| !self.base.index.owns(*slot)) {
            return Err(Error::invalid("foreign comparison slot"));
        }
        updates.check_racy(ctx, &self.base, filters, observing)?;
        Ok(CheckedIndex { lock: self.lock, original: self.original, base: self.base, updates, encoded: None })
    }
}

pub(crate) struct CheckedIndex<H: HashKind> {
    lock: Lock,
    original: IndexBase,
    base: Snapshot<H>,
    updates: Updates<H>,
    encoded: Option<Vec<u8>>,
}

impl<H: HashKind> CheckedIndex<H> {
    pub(crate) fn tree(&mut self, ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<Id<H>> {
        self.tree_with(ctx, objects, |_, _| {})
    }

    pub(crate) fn tree_with(
        &mut self,
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        remember: impl FnMut(Id<H>, &[u8]),
    ) -> Result<Id<H>> {
        let previous = self.encoded.take();
        let (tree, encoded) = self.updates.splice(ctx, &self.base, |plan| {
            let (tree, payload) = crate::stage::build_trees_with(objects, plan, remember)?;
            let encoded = if !self.updates.is_empty() || self.base.index.extension(b"TREE") != Some(payload.as_slice())
            {
                let mut bytes = previous.unwrap_or_else(fori_index::buffers::take_bytes);
                bytes.clear();
                plan.write(Some(&payload), &mut bytes)?;
                Some(bytes)
            } else {
                None
            };
            Ok((tree, encoded))
        })?;
        self.encoded = encoded;
        Ok(tree)
    }

    /// Expanding an invalid sparse cache tree writes the pre-edit trees as
    /// well. Delay those writes until the removal has passed preflight.
    pub(crate) fn store_expanded_tree(&self, objects: &fori_odb::ObjectStore<H>) -> Result<()> {
        crate::stage::index_tree(objects, &self.base.index).map(|_| ())
    }

    /// Sparse edits need the new subtree IDs, not the proof for the original
    /// image. Rebuild before publishing or unlinking any worktree paths.
    pub(crate) fn recollapse(&mut self, ctx: &Context<'_>, rules: &crate::sparse_checkout::Rules) -> Result<()> {
        self.tree(ctx, &ctx.objects::<H>()?)?;
        let bytes = self.encoded.take().ok_or_else(|| Error::corrupt("missing sparse candidate"))?;
        self.encoded = Some(fori_index::Index::<H>::parse(bytes)?.collapse_sparse(|dir| !rules.includes(dir))?);
        Ok(())
    }

    /// The real index retains other staged changes. Revert them only in
    /// the private image used by commit hooks, never publishing that image.
    pub(crate) fn partial(
        self,
        ctx: &Context<'_>,
        objects: &fori_odb::ObjectStore<H>,
        undo: Updates<H>,
        has_head: bool,
    ) -> Result<(Id<H>, Held, Private)> {
        self.private_index(ctx, undo, has_head, |plan, bytes| {
            let (tree, payload) = crate::stage::build_trees(objects, plan)?;
            plan.write(Some(&payload), bytes)?;
            Ok(tree)
        })
    }

    pub(crate) fn preview_partial(self, ctx: &Context<'_>, undo: Updates<H>, has_head: bool) -> Result<()> {
        // Git prepares the false index without materializing its tree until
        // commit creation. A dry run never reaches that step.
        let ((), held, temporary) = self.private_index(ctx, undo, has_head, |plan, bytes| {
            plan.write(None, bytes)?;
            Ok(())
        })?;
        // Release both even if the first fails, in Git's rollback_index_files order.
        held.discard().and(temporary.discard())
    }

    fn private_index<T>(
        self,
        ctx: &Context<'_>,
        mut undo: Updates<H>,
        has_head: bool,
        encode: impl FnOnce(&fori_index::Splice<'_, H>, &mut Vec<u8>) -> Result<T>,
    ) -> Result<(T, Held, Private)> {
        if !undo.image.as_ref().is_some_and(|id| std::rc::Rc::ptr_eq(id, &self.base.identity())) {
            return Err(Error::invalid("partial plan for different index"));
        }
        for (range, action) in &self.updates.items {
            if matches!(action, Action::Stage(..) | Action::Remove) {
                let path = self.updates.names.get(range.clone()).ok_or_else(|| Error::corrupt("partial edit path"))?;
                undo.push(path, *action);
            }
        }
        let mut bytes = Vec::new();
        let tree = undo.splice(ctx, &self.base, |plan| encode(plan, &mut bytes))?;
        // Prepare both images first, then follow builtin/commit.c: the real
        // index write notifies before the private lock even exists.
        let held = self.close(ctx)?;
        let path = ctx.repo.layout.git_dir.join(format!("next-index-{}", std::process::id()));
        let mut lock = Lock::take(&path, fori_core::FileMode::Normal)?;
        write(ctx, &mut lock, &bytes)?;
        let temporary = lock.close()?;
        // create_base_index calls unpack_trees only for an existing HEAD.
        ctx.post_index_change(has_head, false)?;
        Ok((tree, held, Private(temporary)))
    }

    pub(crate) fn prime(&mut self, ctx: &Context<'_>, payload: &[u8]) -> Result<()> {
        if !self.updates.is_empty() || self.base.index.extension(b"TREE") != Some(payload) {
            self.encode(ctx, Some(payload))?;
        }
        Ok(())
    }

    fn encode(&mut self, ctx: &Context<'_>, tree: Option<&[u8]>) -> Result<()> {
        let mut bytes = self.encoded.take().unwrap_or_else(fori_index::buffers::take_bytes);
        bytes.clear();
        self.updates.splice(ctx, &self.base, |plan| plan.write(tree, &mut bytes))?;
        self.encoded = Some(bytes);
        Ok(())
    }

    pub(crate) fn publish(self, ctx: &Context<'_>) -> Result<()> {
        self.finish(ctx, false, true, || Ok(()))
    }

    /// The checkout hook ran before the private worktree was moved into place.
    pub(crate) fn publish_clone_stats(self, ctx: &Context<'_>, verify: impl FnOnce() -> Result<()>) -> Result<()> {
        self.finish(ctx, false, false, verify)
    }

    /// Prepare the complete replacement before editing paths. Unlike commit's
    /// temporary index, notify the hook only after publishing the real one.
    pub(crate) fn publish_after(self, ctx: &Context<'_>, edit: impl FnOnce() -> Result<()>) -> Result<()> {
        self.finish(ctx, false, true, edit)
    }

    /// Apply worktree edits even when there are no index changes to publish.
    pub(crate) fn publish_worktree(self, ctx: &Context<'_>, edit: impl FnOnce() -> Result<()>) -> Result<()> {
        if self.encoded.is_some() || !self.updates.is_empty() {
            return self.publish_after(ctx, edit);
        }
        let held = self.lock.close()?;
        self.original.check(held.index_target(&ctx.repo.layout.index_file)?)?;
        let result = edit();
        let checked = self.original.check(held.index_target(&ctx.repo.layout.index_file)?);
        let released = held.unlock();
        result.and(checked).and(released)
    }
    /// Renaming changes ctime. Validate the full splice before moving, then
    /// encode the same edits with only the verified destination stat changed.
    pub(crate) fn publish_move(
        mut self,
        ctx: &Context<'_>,
        dest: &[u8],
        rename: impl FnOnce() -> Result<Option<StatData>>,
    ) -> Result<()> {
        self.encode(ctx, None)?;
        let Some((_, Action::Stage(_, _, _, stat, _))) =
            self.updates.items.iter_mut().find(|(range, _)| self.updates.names.get(range.clone()) == Some(dest))
        else {
            return Err(Error::corrupt("missing move destination"));
        };
        if let Some(actual) = rename()? {
            *stat = actual;
            self.encode(ctx, None)?;
        }
        self.publish(ctx)
    }

    /// Validate every index edit before applying a multi-path worktree change.
    /// The callback reports only stage-zero paths verified after replacement.
    pub(crate) fn publish_paths(
        self,
        ctx: &Context<'_>,
        edit: impl FnOnce() -> Result<Vec<(Vec<u8>, StatData)>>,
    ) -> Result<()> {
        self.publish_paths_with_tree(ctx, None, None::<fn(&[u8]) -> bool>, edit)
    }

    /// Only skip bits and stat data may change when retaining the locked cache-tree.
    pub(crate) fn publish_sparse(
        self,
        ctx: &Context<'_>,
        rebuilt: Option<crate::sparse_checkout::SparseTree<'_, H>>,
        edit: impl FnOnce() -> Result<Vec<(Vec<u8>, StatData)>>,
    ) -> Result<()> {
        let mut cursor = self.base.index.cursor();
        for (range, action) in &self.updates.items {
            let path = self.updates.names.get(range.clone()).ok_or_else(|| Error::corrupt("index edit path"))?;
            let same = match *action {
                Action::Racy | Action::Refresh(_) => true,
                Action::Stage(0, id, mode, _, flags) => cursor
                    .get(path, 0)?
                    .is_some_and(|e| (e.id, e.mode, e.flags.intent_to_add) == (id, mode, flags.intent_to_add)),
                _ => false,
            };
            if !same {
                return Err(Error::invalid("sparse checkout changed staged content"));
            }
        }
        let (tree, pending) = match rebuilt {
            Some(proof) => {
                let trees = proof.for_image(&self.base)?;
                (Some(trees.payload), Some(trees.objects))
            }
            None => (self.base.index.extension(b"TREE").map(<[u8]>::to_vec), None),
        };
        self.publish_paths_with_tree(ctx, tree.as_deref(), None::<fn(&[u8]) -> bool>, || {
            if let Some(objects) = pending {
                objects.commit()?;
            }
            edit()
        })
    }

    pub(crate) fn publish_paths_with_tree(
        self,
        ctx: &Context<'_>,
        tree: Option<&[u8]>,
        outside: Option<impl Fn(&[u8]) -> bool>,
        edit: impl FnOnce() -> Result<Vec<(Vec<u8>, StatData)>>,
    ) -> Result<()> {
        let (ready, ()) = self.edit_paths(ctx, tree, outside, |_| Ok((edit()?, ())))?;
        ready.publish(ctx)
    }

    pub(crate) fn publish_add<F: FnOnce() -> Result<()>>(
        self,
        ctx: &Context<'_>,
        edit: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<(Vec<(Vec<u8>, StatData)>, F)>,
    ) -> Result<()> {
        self.lock.protect_empty()?;
        let (ready, verify) = self.edit_paths(ctx, None, None::<fn(&[u8]) -> bool>, |index| {
            let check = || {
                index.lock.protect_empty()?;
                index.original.check(&ctx.repo.layout.index_file)
            };
            check()?;
            let stats = edit(&check)?;
            check()?;
            Ok(stats)
        })?;
        ready.lock.resume_empty()?;
        ready.publish_after(ctx, verify)
    }

    fn edit_paths<T>(
        mut self,
        ctx: &Context<'_>,
        tree: Option<&[u8]>,
        outside: Option<impl Fn(&[u8]) -> bool>,
        edit: impl FnOnce(&Self) -> Result<(Vec<(Vec<u8>, StatData)>, T)>,
    ) -> Result<(Self, T)> {
        // Check the final representation before touching paths. The second
        // encoding differs only in stat fields of materialized files.
        let encode = |this: &mut Self| -> Result<()> {
            this.encode(ctx, tree)?;
            if let Some(predicate) = &outside {
                let bytes = this.encoded.take().ok_or_else(|| Error::corrupt("missing index encoding"))?;
                this.encoded = Some(fori_index::Index::<H>::parse(bytes)?.collapse_sparse(predicate)?);
            }
            Ok(())
        };
        encode(&mut self)?;
        let (mut stats, result) = edit(&self)?;
        if !stats.is_empty() {
            stats.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let mut found = 0;
            for (range, action) in &mut self.updates.items {
                let Action::Stage(0, _, _, stat, _) = action else { continue };
                let path = self.updates.names.get(range.clone()).ok_or_else(|| Error::corrupt("index edit path"))?;
                if let Ok(n) = stats.binary_search_by(|(name, _)| name.as_slice().cmp(path))
                    && let Some((_, actual)) = stats.get(n)
                {
                    *stat = *actual;
                    found += 1;
                }
            }
            if found != stats.len() {
                return Err(Error::corrupt("missing path for index stat update"));
            }
            encode(&mut self)?;
        }
        Ok((self, result))
    }

    pub(crate) fn refresh(self, ctx: &Context<'_>) -> Result<()> {
        self.finish(ctx, true, true, || Ok(()))
    }
    fn finish(
        mut self,
        ctx: &Context<'_>,
        optional: bool,
        notify: bool,
        edit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if self.encoded.is_none() {
            if self.updates.is_empty() {
                return self.lock.close()?.unlock();
            }
            self.encode(ctx, None)?;
        }
        let retired = order::write_encoded(
            self.encoded.take(),
            || Error::corrupt("index encoding"),
            |encoded| split::write(ctx, &mut self.lock, &self.base.index, self.base.split_request, encoded),
        )?;
        let (held, _) = self.lock.close_sealed()?;
        self.original.check(held.index_target(&ctx.repo.layout.index_file)?)?;
        publication::finish(
            edit(),
            || install(ctx, held, &self.original),
            retired,
            split::Retired::after_commit,
            || {
                if notify {
                    ctx.post_index_change(self.updates.updated_workdir, self.updates.updated_skipworktree)?;
                }
                Ok(())
            },
            optional,
        )
    }

    pub(crate) fn close(mut self, ctx: &Context<'_>) -> Result<Held> {
        if self.encoded.is_none() && !self.updates.is_empty() {
            self.encode(ctx, None)?;
        }
        let retired =
            split::write(ctx, &mut self.lock, &self.base.index, self.base.split_request, self.encoded.take())?;
        let held = self.lock.close()?;
        self.original.check(held.index_target(&ctx.repo.layout.index_file)?)?;
        ctx.post_index_change(self.updates.updated_workdir, self.updates.updated_skipworktree)?;
        Ok(Held(held, retired, self.original))
    }
}

/// Partial commits expose a second index to hooks. It must never be published.
pub(crate) struct Private(fori_core::ClosedLock);

impl Private {
    pub(crate) fn editable_path(&self) -> &std::path::Path {
        self.0.editable_path()
    }
    pub(crate) fn seal_edit(&self) -> Result<()> {
        self.0.seal_edit()
    }
    pub(crate) fn discard(self) -> Result<()> {
        self.0.unlock()
    }
}

/// Hooks can replace the file at this path. Only a completed move may publish it.
pub(crate) struct Held(fori_core::ClosedLock, Option<split::Retired>, IndexBase);

fn install(ctx: &Context<'_>, held: fori_core::ClosedLock, original: &IndexBase) -> Result<()> {
    let checked = held.index_target(&ctx.repo.layout.index_file).and_then(|target| original.check(target));
    order::install(checked, original.absent(), |absent| if absent { held.commit_new() } else { held.commit() })
}

impl Held {
    pub(super) fn check(&self, ctx: &Context<'_>) -> Result<()> {
        self.0.seal_if_edited()?;
        self.2.check(self.0.index_target(&ctx.repo.layout.index_file)?)
    }
    pub(crate) fn discard(self) -> Result<()> {
        self.0.unlock()
    }
    pub(crate) fn path(&self) -> &std::path::Path {
        self.0.editable_path()
    }
    pub(super) fn publish(self, ctx: &Context<'_>) -> Result<()> {
        // The hook already ran when this index was closed.
        publication::finish(
            Ok(()),
            || install(ctx, self.0, &self.2),
            self.1,
            split::Retired::after_commit,
            || Ok(()),
            false,
        )
    }
}
