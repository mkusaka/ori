//! Install immutable layers before their chain. Retain the old layout's
//! lock until retirement and any guarded expiration have finished.
use crate::{
    commit_graph::{ChainFiles, changed_graph, layer_path, marked},
    prune_packed::Stamp,
};
use fori_core::{Error, FileMode, FsyncMethod, HashKind, Id, Lock, Result, TempFile};
use fori_history::{Graph, GraphImage};
use fori_odb::ObjectStore;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(crate) fn ensure_directory(dir: &Path, split: bool, shared: i32) -> Result<()> {
    let info = dir.join("info");
    for path in std::iter::once(&info).chain(split.then_some(&info.join("commit-graphs"))) {
        match fs::create_dir(path) {
            Ok(()) if shared != 0 => {
                use rustix::fs::{Mode, OFlags, open};
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let fd = open(path, flags, Mode::empty()).map_err(|e| Error::io("open", path, e.into()))?;
                permissions(&fd.into(), path, shared, true)?;
            }
            Ok(()) => (),
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && path.symlink_metadata().is_ok_and(|m| m.is_dir()) => {}
            Err(e) => return Err(Error::io("create directory", path, e)),
        }
    }
    Ok(())
}

// Change only our unpublished inode, never an existing layer with the same name.
fn permissions(file: &fs::File, path: &Path, shared: i32, directory: bool) -> Result<()> {
    if shared != 0 {
        let mode = file.metadata().map_err(|e| Error::io("stat", path, e))?.permissions();
        file.set_permissions(super::bootstrap::adjusted(mode, shared, directory))
            .map_err(|e| Error::io("chmod", path, e))?;
    }
    Ok(())
}

pub(crate) struct Prepared<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    dir: &'a Path,
    split: bool,
    old_single: Option<Stamp>,
    old_chain: Option<Stamp>,
    files: ChainFiles<H>,
    old_lock: Option<Lock>,
    lock: Lock,
    shared: i32,
}

impl<'a, H: HashKind> Prepared<'a, H> {
    pub(crate) fn take(
        store: &'a ObjectStore<H>,
        dir: &'a Path,
        split: bool,
        old_single: Option<Stamp>,
        old_chain: Option<Stamp>,
        files: ChainFiles<H>,
        shared: i32,
    ) -> Result<Self> {
        let info = dir.join("info");
        let single = info.join("commit-graph");
        let split_dir = info.join("commit-graphs");
        let chain = split_dir.join("commit-graph-chain");
        ensure_directory(dir, split, shared)?;
        let lock = Lock::take(if split { &chain } else { &single }, FileMode::ReadOnly)?;
        let retiring = if split { old_single.map(|_| &single) } else { old_chain.map(|_| &chain) };
        let old_lock = retiring.map(|path| Lock::take(path, FileMode::ReadOnly)).transpose()?;
        if old_single != Stamp::get(&single)?
            || old_chain != Stamp::get(&chain)?
            || (old_single.is_some() && marked(&single))
            || (!split && old_chain.is_some() && marked(&chain))
        {
            return Err(changed_graph());
        }
        for (path, stamp) in &files.borrowed {
            if !stamp.matches(path) {
                return Err(changed_graph());
            }
        }
        for (_, path, stamp) in &files.local {
            if Stamp::get(path)? != Some(*stamp) {
                return Err(changed_graph());
            }
        }
        Ok(Self { store, dir, split, old_single, old_chain, files, old_lock, lock, shared })
    }

    pub(crate) fn publish(
        self,
        base: Option<&Graph<H>>,
        layer: &GraphImage<H>,
        sync: Option<FsyncMethod>,
        expire: Option<u64>,
        mut stale: Vec<(PathBuf, Stamp)>,
    ) -> Result<()> {
        let Self { store, dir, split, old_single, old_chain, files, mut lock, old_lock, shared } = self;
        let single = dir.join("info/commit-graph");
        let split_dir = dir.join("info/commit-graphs");
        let chain = split_dir.join("commit-graph-chain");
        let target = if split { &chain } else { &single };
        if split {
            if old_single.is_some()
                && let Some(graph) = base
            {
                let id = graph.layer_ids().next().ok_or_else(changed_graph)?;
                let data = fs::read(&single).map_err(|e| Error::io("read graph", &single, e))?;
                if old_single != Stamp::get(&single)? {
                    return Err(changed_graph());
                }
                install_layer(&split_dir, id, &data, sync, shared)?;
            }
            install_layer(&split_dir, layer.checksum, &layer.bytes, sync, shared)?;
            if let Some(base) = base {
                for id in base.layer_ids() {
                    writeln!(lock, "{id}").map_err(|e| Error::io("write graph chain", target, e))?;
                }
            }
            writeln!(lock, "{}", layer.checksum).map_err(|e| Error::io("write graph chain", target, e))?;
        } else {
            lock.write_all(&layer.bytes).map_err(|e| Error::io("write graph", target, e))?;
        }
        permissions(lock.file(), target, shared, false)?;
        if let Some(method) = sync {
            fori_core::fsync_with(lock.file(), method).map_err(|e| Error::io("sync graph", target, e))?;
        }
        let retiring = if split { old_single.map(|s| (&single, s)) } else { old_chain.map(|s| (&chain, s)) };
        let installed = retiring
            .map(|_| lock.file().metadata().map_err(|e| Error::io("stat graph lock", target, e)))
            .transpose()?;
        lock.commit()?;
        if let Some(((path, stamp), installed)) = retiring.zip(installed) {
            let replacement = Lock::take(target, FileMode::ReadOnly)?;
            let current = Stamp::get(target)?.ok_or_else(changed_graph)?;
            if current.device != installed.dev()
                || current.inode != installed.ino()
                || current.len != installed.len()
                || marked(path)
                || Stamp::get(path)? != Some(stamp)
            {
                return Err(changed_graph());
            }
            fs::remove_file(path).map_err(|e| Error::io("retire old graph layout", path, e))?;
            replacement.close()?;
        }
        // Losing this lock only postpones collection. A delayed close error
        // on a lock we did acquire must not turn into success via File::drop.
        if !files.local.is_empty() || !stale.is_empty() {
            collect(target, &split_dir, &chain, !split && old_chain.is_none(), || {
                let expected = base.into_iter().flat_map(Graph::layer_ids).chain([layer.checksum]);
                let published = if split && !files.borrowed.is_empty() {
                    ChainFiles::<H>::default().load(store, dir, &chain).is_ok_and(|g| g.layer_ids().eq(expected))
                } else {
                    Graph::<H>::open(dir).is_some_and(|g| g.layer_ids().eq(expected) && g.verify_checksums())
                };
                if published {
                    for (id, path, stamp) in files.local {
                        if (split && id == layer.checksum)
                            || base.is_some_and(|g| g.layer_ids().any(|base| base == id))
                            || !stamp.matches(&path)
                            || marked(&path)
                        {
                            continue;
                        }
                        // Grace starts when a layer leaves the chain.
                        let now = std::time::SystemTime::now();
                        if expire.is_some_and(|time| {
                            now.duration_since(std::time::UNIX_EPOCH).is_ok_and(|t| t.as_secs() > time)
                        }) {
                            if let Ok(file) = fs::File::open(&path)
                                && file.metadata().is_ok_and(|m| Stamp::from_metadata(&m) == stamp)
                            {
                                let _ = file.set_modified(now);
                            }
                        } else if stamp.expired() {
                            stale.push((path, stamp));
                        }
                    }
                    // A whole-to-split transition can adopt an orphan as its base.
                    let live = base
                        .into_iter()
                        .flat_map(Graph::layer_ids)
                        .chain([layer.checksum])
                        .map(|id| layer_path(&split_dir, id))
                        .collect::<std::collections::HashSet<_>>();
                    for (path, stamp) in stale {
                        if (!split || !live.contains(&path)) && !marked(&path) && stamp.matches(&path) {
                            let _ = fs::remove_file(&path);
                        }
                    }
                }
            })?;
        }
        if let Some(guard) = old_lock {
            guard.close()?;
        }
        Ok(())
    }
}

fn collect(target: &Path, dir: &Path, chain: &Path, whole: bool, sweep: impl FnOnce()) -> Result<()> {
    let Ok(guard) = Lock::take(target, FileMode::ReadOnly) else { return Ok(()) };
    if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        if !whole {
            sweep();
        } else if let Ok(chain_guard) = Lock::take(chain, FileMode::ReadOnly) {
            // Don't let a split writer adopt an orphan during a whole-graph sweep.
            if Stamp::get(chain)?.is_none() {
                sweep();
            }
            chain_guard.close()?;
        }
    }
    guard.close()?;
    Ok(())
}

fn install_layer<H: HashKind>(
    dir: &Path,
    id: Id<H>,
    data: &[u8],
    sync: Option<FsyncMethod>,
    shared: i32,
) -> Result<()> {
    let path = layer_path(dir, id);
    if let Some(prior) = Stamp::get(&path)? {
        let io = |e| Error::io("read graph", &path, e);
        let (mut file, info) = fori_core::open_regular(&path).map_err(io)?;
        let mut existing = Vec::new();
        file.read_to_end(&mut existing).map_err(io)?;
        if existing != data {
            return Err(Error::corrupt("existing graph differs"));
        }
        if let Some(method) = sync {
            fori_core::fsync_with(&file, method).map_err(|e| Error::io("sync graph", &path, e))?;
        }
        if Stamp::from_metadata(&info) != prior || !prior.matches(&path) {
            return Err(changed_graph());
        }
        return Ok(());
    }
    let mut temp = TempFile::new(dir, FileMode::ReadOnly)?;
    temp.write_all(data).map_err(|e| Error::io("write graph", &path, e))?;
    permissions(temp.file(), &path, shared, false)?;
    if let Some(method) = sync {
        fori_core::fsync_with(temp.file(), method).map_err(|e| Error::io("sync graph", &path, e))?;
    }
    temp.persist_new(&path)
}
