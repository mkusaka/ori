//! Git's files backend has no repository-wide writer lock. Like upstream,
//! migration requires exclusive use. Detect changes before switching and keep
//! the old image until the format change is published in config.
use crate::Context;
use fori_core::{Error, HashKind, Result};
use fori_refs::RefName;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Seek, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

type Inventory = BTreeMap<PathBuf, Entry>;

#[derive(PartialEq)]
struct Entry {
    identity: (u64, u64, u32),
    data: Option<Vec<u8>>,
    private: bool,
}

impl Entry {
    fn new(meta: &fs::Metadata, data: Option<Vec<u8>>) -> Self {
        Self { identity: identity(meta), data, private: meta.is_file() && meta.nlink() == 1 }
    }

    fn matches(&self, meta: &fs::Metadata) -> bool {
        // Old loose refs can already share an inode. Removing one can change the other's link count.
        identity(meta) == self.identity && (!self.private || meta.nlink() == 1)
    }
}

fn identity(meta: &fs::Metadata) -> (u64, u64, u32) {
    (meta.dev(), meta.ino(), meta.mode())
}

pub(crate) struct Snapshot<'a> {
    root: &'a Path,
    tables: bool,
    old: Inventory,
}
pub(crate) struct Prepared<'a> {
    before: Snapshot<'a>,
    stage: Stage,
    new: BTreeSet<OsString>,
    lock: super::config::FormatLock,
}
pub(crate) enum Migration<'a> {
    DryRun(PathBuf),
    Install(Box<Prepared<'a>>),
}
impl<'a> Snapshot<'a> {
    pub(crate) fn inspect(root: &'a Path, tables: bool) -> Result<Self> {
        let old = inventory(root, !tables)?;
        Ok(Self { root, tables, old })
    }
    pub(crate) fn stage<H: HashKind>(
        self,
        ctx: &Context<'_>,
        image: fori_refs::Migration,
        dry: bool,
    ) -> Result<Migration<'a>> {
        let Self { root, tables, ref old } = self;
        let mut new = BTreeSet::new();
        for path in image.keys() {
            let key =
                path.components().next().ok_or_else(|| Error::invalid("empty migration path"))?.as_os_str().to_owned();
            if !old.contains_key(Path::new(&key))
                && !old.keys().any(|p| p.starts_with(&key))
                && root.join(&key).try_exists().map_err(|e| Error::io("inspect migration target", root, e))?
            {
                return Err(Error::invalid("existing files in migration target"));
            }
            new.insert(key);
        }
        new.insert("refs".into());
        let version = tables
            || H::LEN != 20
            || ctx
                .repo
                .config
                .entries()
                .any(|(_, k, _)| k.starts_with(b"extensions.") && k != b"extensions.refstorage");
        let lock = if dry { None } else { Some(super::config::format_lock(&root.join("config"), tables, version)?) };
        let mut stage = Stage::new(root)?;
        if !tables {
            for sub in ["refs/heads", "refs/tags"] {
                stage.mkdir(Path::new(sub))?;
            }
        }
        for (path, data) in image {
            stage.write(path, data)?;
        }
        stage.verify(tables)?;
        let Some(lock) = lock else {
            stage.keep = true;
            return Ok(Migration::DryRun(std::mem::take(&mut stage.dir)));
        };
        Ok(Migration::Install(Box::new(Prepared { before: self, stage, new, lock })))
    }
}
impl Prepared<'_> {
    pub(crate) fn install(self) -> Result<()> {
        let Self { before: Snapshot { root, tables, old }, mut stage, new, lock } = self;
        if inventory(root, !tables)? != old {
            return Err(Error::invalid("reference store changed during migration"));
        }
        // Discovery needs HEAD and refs/ even with reftable. Exchange them
        // only while reftable is active: there they are just placeholders.
        let mut installed = Vec::new();
        // Refuse filesystems without atomic exchange before the first change.
        let probe = || {
            stage.check_root()?;
            rename(&stage.dir.join("HEAD"), &stage.dir.join("refs"), true)
        };
        probe()?;
        if let Err(error) = probe() {
            // Only restore the staging layout if the exchange really did not happen.
            if stage.matches("HEAD", "refs") && stage.matches("refs", "HEAD") {
                probe()?;
            }
            return Err(error);
        }
        let config = root.join("config");
        lock.verify(&config)?;
        stage.keep = true;
        let result = (|| {
            for key in &new {
                let shared = old.contains_key(Path::new(key));
                if tables && shared {
                    continue;
                }
                stage.check_root()?;
                if !stage.matches(key, key) || (shared && !same(&root.join(key), &old[Path::new(key)])) {
                    return Err(Error::invalid("replaced migration input"));
                }
                rename(&stage.dir.join(key), &root.join(key), shared)?;
                installed.push((key, shared));
            }
            // On the way to files the old discovery stubs are now in the stage.
            if inventory_with_stubs(root, !tables, &stage.dir)? != old {
                return Err(Error::invalid("reference store changed during migration"));
            }
            stage.check_root()?;
            // Only the inactive discovery stubs should remain after installation.
            let remaining = fori_core::directory_names(&stage.dir)
                .map_err(|e| Error::io("inspect migration stage", &stage.dir, e))?;
            if remaining.len() != 2 || remaining.iter().any(|key| key != "HEAD" && key != "refs") {
                return Err(Error::invalid("unexpected entries in migration stage"));
            }
            if inventory_with_stubs(root, tables, &stage.dir)? != stage.entries {
                return Err(Error::invalid("installed reference store changed during migration"));
            }
            Ok(())
        })();
        let format = lock.finish(&config, result, || {
            let mut restored = true;
            for (key, shared) in installed.into_iter().rev() {
                let undo = stage.check_root().and_then(|()| {
                    if !same(&root.join(key), &stage.entries[Path::new(key)])
                        || (shared && !same(&stage.dir.join(key), &old[Path::new(key)]))
                    {
                        return Err(Error::invalid("replaced migration backup"));
                    }
                    rename(&root.join(key), &stage.dir.join(key), shared)
                });
                if let Err(undo) = undo {
                    eprintln!("error: cannot restore {}: {undo}", key.display());
                    restored = false;
                }
            }
            if !restored || inventory(root, !tables)? != old {
                return Err(Error::invalid("cannot verify reference store after rollback"));
            }
            stage.verify(tables)?;
            stage.keep = false;
            Ok(())
        })?;
        // Never roll back a published switch. Retain the old image if either store changed during publication.
        stage.check_root()?;
        if inventory_with_stubs(root, tables, &stage.dir)? != stage.entries
            || inventory_with_stubs(root, !tables, &stage.dir)? != old
        {
            return Err(Error::invalid("reference store changed after config publication"));
        }
        for key in old.keys().filter(|p| p.components().count() == 1) {
            let shared = new.contains(key.as_os_str());
            if tables || !shared {
                stage.check_root()?;
                if !same(&root.join(key), &old[key]) || (shared && !stage.matches(key, key)) {
                    return Err(Error::invalid("replaced migration entry"));
                }
                format.check(&config)?;
                rename(&root.join(key), &stage.dir.join(key), shared)?;
            }
        }
        if inventory(root, tables)? != stage.entries {
            return Err(Error::invalid("reference store changed during migration cleanup"));
        }
        stage.entries = old;
        stage.verify(!tables)?;
        format.check(&config)?;
        stage.cleanup()?;
        format.unlock()
    }
}
fn inspect(path: &Path) -> io::Result<fs::Metadata> {
    match path.symlink_metadata() {
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => path.symlink_metadata(),
        result => result,
    }
}
fn same(path: &Path, entry: &Entry) -> bool {
    inspect(path).is_ok_and(|meta| entry.matches(&meta))
}
fn rename(src: &Path, dst: &Path, shared: bool) -> Result<()> {
    if shared { renameat_with(CWD, src, CWD, dst, RenameFlags::EXCHANGE) } else { super::claim::move_new(src, dst) }
        .map_err(|e| Error::io("move reference storage", src, e.into()))
}

// Never discard an unrelated file, symlink, outstanding lock or stale table.
fn inventory(root: &Path, tables: bool) -> Result<Inventory> {
    inventory_with_stubs(root, tables, root)
}
fn inventory_with_stubs(root: &Path, tables: bool, stubs: &Path) -> Result<Inventory> {
    let mut result = BTreeMap::new();
    let mut dirs = vec![(root, root.to_owned())];
    while let Some((base, dir)) = dirs.pop() {
        for name in fori_core::directory_names(&dir).map_err(|e| Error::io("list reference storage", &dir, e))? {
            let path = dir.join(name);
            let rel = path.strip_prefix(base).map_err(|_| Error::invalid("reference outside repository"))?;
            let bytes = rel.as_os_str().as_bytes();
            if dir == root
                && let Some(key) = bytes.strip_suffix(b".lock")
                && (key == b"packed-refs" || RefName::new(key).is_ok_and(RefName::is_root))
            {
                return Err(fori_core::Reason::Locked(path).into());
            }
            if dir == root
                && !(matches!(bytes, b"HEAD" | b"refs")
                    || if tables {
                        bytes == b"reftable"
                    } else {
                        matches!(bytes, b"packed-refs" | b"logs") || RefName::new(bytes).is_ok_and(RefName::is_root)
                    })
            {
                continue;
            }
            let base = if tables && matches!(bytes, b"HEAD" | b"refs") { stubs } else { base };
            let path = base.join(rel);
            let meta = fs::symlink_metadata(&path).map_err(|e| Error::io("stat reference storage", &path, e))?;
            if meta.is_dir() {
                if !(matches!(bytes, b"refs" | b"logs" | b"reftable")
                    || !tables && (rel.starts_with("logs") || rel.starts_with("refs")))
                {
                    return Err(Error::invalid("unexpected directory in reference store"));
                }
                result.insert(rel.to_owned(), Entry::new(&meta, None));
                dirs.push((base, path));
                continue;
            }
            if !meta.is_file() {
                return Err(Error::invalid("non-regular file in reference store"));
            }
            let (data, opened) = crate::bounded::Budget::new(meta.len() as usize).regular_file(&path)?;
            if identity(&opened) != identity(&meta) || opened.nlink() != meta.nlink() {
                return Err(Error::invalid("reference replaced while reading migration input"));
            }
            if tables {
                match bytes {
                    b"HEAD" if data == b"ref: refs/heads/.invalid\n" => (),
                    b"refs/heads" if data == b"this repository uses the reftable format\n" => (),
                    b"reftable/tables.list" => (),
                    _ if rel.starts_with("reftable") && bytes.ends_with(b".ref") => (),
                    _ => return Err(Error::invalid("unexpected file in reftable store")),
                }
            } else if bytes != b"packed-refs" {
                let key = RefName::new(bytes.strip_prefix(b"logs/").unwrap_or(bytes))?;
                if !key.is_root() && !key.as_bytes().starts_with(b"refs/") {
                    return Err(Error::invalid("unexpected file in reference store"));
                }
            }
            result.insert(rel.to_owned(), Entry::new(&meta, Some(data)));
        }
    }
    if tables {
        let list = result
            .get(Path::new("reftable/tables.list"))
            .and_then(|entry| entry.data.as_deref())
            .ok_or_else(|| Error::corrupt("missing reftable list"))?;
        let members: BTreeSet<_> = list.split(|&b| b == b'\n').collect();
        for path in result.keys().filter(|p| p.extension().is_some_and(|e| e == "ref")) {
            if !path.file_name().is_some_and(|n| members.contains(n.as_bytes())) {
                return Err(Error::invalid("unlisted reftable in migration"));
            }
        }
    }
    Ok(result)
}

struct Stage {
    dir: PathBuf,
    root: (u64, u64, u32),
    entries: Inventory,
    keep: bool,
}
impl Stage {
    fn new(root: &Path) -> Result<Self> {
        for n in 0..128 {
            let dir = root.join(format!("ref_migration.{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    let meta = inspect(&dir).map_err(|e| Error::io("inspect migration stage", &dir, e))?;
                    return Ok(Self { dir, root: identity(&meta), entries: Inventory::new(), keep: false });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create reference migration", dir, e)),
            }
        }
        Err(Error::invalid("no available migration directory"))
    }

    fn check_root(&self) -> Result<()> {
        let meta = inspect(&self.dir).map_err(|e| Error::io("inspect migration stage", &self.dir, e))?;
        if !meta.is_dir() || identity(&meta) != self.root {
            return Err(Error::invalid("migration stage replaced"));
        }
        Ok(())
    }

    fn verify(&self, tables: bool) -> Result<()> {
        self.check_root()?;
        // Unlike the repository root, the private stage must contain only store entries.
        let names =
            fori_core::directory_names(&self.dir).map_err(|e| Error::io("inspect migration stage", &self.dir, e))?;
        if names.iter().any(|key| !self.entries.contains_key(Path::new(key)))
            || inventory(&self.dir, tables)? != self.entries
        {
            return Err(Error::invalid("migration stage changed"));
        }
        Ok(())
    }

    fn matches(&self, path: impl AsRef<Path>, key: impl AsRef<Path>) -> bool {
        self.entries.get(key.as_ref()).is_some_and(|entry| same(&self.dir.join(path), entry))
    }

    fn mkdir(&mut self, rel: &Path) -> Result<()> {
        let mut parent = PathBuf::new();
        for part in rel {
            parent.push(part);
            let path = self.dir.join(&parent);
            if let Some(entry) = self.entries.get(&parent) {
                if !same(&path, entry) {
                    return Err(Error::invalid("replaced migration directory"));
                }
                continue;
            }
            let io = |e| Error::io("create migration directory", &path, e);
            fs::create_dir(&path).map_err(io)?;
            let meta = inspect(&path).map_err(io)?;
            if !meta.is_dir() {
                return Err(Error::invalid("replaced migration directory"));
            }
            self.entries.insert(parent.clone(), Entry::new(&meta, None));
        }
        Ok(())
    }

    fn check_parents(&self, rel: &Path) -> Result<()> {
        self.check_root()?;
        for parent in rel.ancestors().skip(1).take_while(|p| !p.as_os_str().is_empty()) {
            if !self.matches(parent, parent) {
                return Err(Error::invalid("migration stage parent changed"));
            }
        }
        Ok(())
    }

    fn write(&mut self, rel: PathBuf, mut data: Vec<u8>) -> Result<()> {
        self.check_root()?;
        if let Some(parent) = rel.parent() {
            self.mkdir(parent)?;
        }
        let path = self.dir.join(&rel);
        let io = |e| Error::io("create migrated reference", &path, e);
        let mut file = fs::File::create_new(&path).map_err(io)?;
        let result = (|| {
            self.check_parents(&rel)?;
            // A second observation after a failed stat may authorize cleanup, never a write.
            let (meta, error) = match file.metadata() {
                Ok(meta) => (meta, None),
                Err(err) => (file.metadata().map_err(io)?, Some(err)),
            };
            let named = inspect(&path).map_err(io)?;
            if meta.len() != 0
                || meta.nlink() != 1
                || named.len() != 0
                || named.nlink() != 1
                || identity(&meta) != identity(&named)
            {
                return Err(Error::invalid("new migration draft changed"));
            }
            if let Some(err) = error {
                self.entries.insert(rel, Entry::new(&meta, Some(Vec::new())));
                return Err(io(err));
            }
            let write = file.write_all(&data).map_err(|e| Error::io("write migrated reference", &path, e));
            if write.is_err() {
                // Cleanup owns at most the prefix advanced by this descriptor.
                let Ok(written) = file.stream_position() else { return write };
                data.truncate(written as usize);
            }
            self.entries.insert(rel, Entry::new(&meta, Some(data)));
            write
        })();
        let closed = fori_core::close(file).map_err(|e| Error::io("close migrated reference", &path, e));
        if let Err(err) = result {
            if let Err(close) = closed {
                eprintln!("warning: {close}");
            }
            return Err(err);
        }
        closed
    }

    fn cleanup(&mut self) -> Result<()> {
        // Reverse path order removes children first. Never recurse into an unrecorded entry.
        for (rel, entry) in self.entries.iter().rev() {
            self.check_parents(rel)?;
            let path = self.dir.join(rel);
            let io = |e| Error::io("remove migration stage", &path, e);
            if let Some(expected) = &entry.data {
                let (data, meta) = crate::bounded::Budget::new(expected.len()).regular_file(&path)?;
                if data != *expected || !entry.matches(&meta) || !same(&path, entry) {
                    return Err(Error::invalid("migration stage file changed"));
                }
                fs::remove_file(&path).map_err(io)?;
            } else if same(&path, entry) {
                fs::remove_dir(&path).map_err(io)?;
            } else {
                return Err(Error::invalid("migration stage directory changed"));
            }
        }
        self.check_root()?;
        fs::remove_dir(&self.dir).map_err(|e| Error::io("remove migration stage", &self.dir, e))?;
        self.dir.clear();
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep
            && let Err(err) = self.cleanup()
        {
            eprintln!("error: {err}");
        }
        if !self.dir.as_os_str().is_empty() {
            eprintln!("warning: retained migration stage: {}", self.dir.display());
        }
    }
}
