//! Git's files backend has no repository-wide writer lock. Like upstream,
//! migration requires exclusive use. Detect changes before switching and keep
//! the old image until the format change is published in config.
use crate::{Context, config};
use fori_core::{ClosedLock, Error, HashKind, Result};
use fori_refs::RefName;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
    path::{Path, PathBuf},
};

pub(crate) struct Snapshot<'a> {
    root: &'a Path,
    tables: bool,
    old: BTreeMap<PathBuf, Option<Vec<u8>>>,
}
pub(crate) struct Prepared<'a> {
    before: Snapshot<'a>,
    stage: Stage,
    new: BTreeSet<OsString>,
    lock: ClosedLock,
}
pub(crate) enum Migration<'a> {
    DryRun(PathBuf),
    Install(Prepared<'a>),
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
        let lock = if dry { None } else { Some(config::edit::format_lock(&root.join("config"), tables, version)?) };
        let mut stage = Stage::new(root)?;
        if !tables {
            for sub in ["refs/heads", "refs/tags"] {
                mkdir(&stage.dir.join(sub))?;
            }
        }
        for (path, data) in image {
            let path = stage.dir.join(path);
            if let Some(parent) = path.parent() {
                mkdir(parent)?;
            }
            let mut file = fs::File::create_new(&path).map_err(|e| Error::io("create migrated reference", &path, e))?;
            file.write_all(&data).map_err(|e| Error::io("write migrated reference", &path, e))?;
            fori_core::close(file).map_err(|e| Error::io("close migrated reference", &path, e))?;
        }
        let Some(lock) = lock else {
            stage.keep = true;
            return Ok(Migration::DryRun(std::mem::take(&mut stage.dir)));
        };
        Ok(Migration::Install(Prepared { before: self, stage, new, lock }))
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
        for _ in 0..2 {
            rename(&stage.dir.join("HEAD"), &stage.dir.join("refs"), true)?;
        }
        stage.keep = true;
        let result = (|| {
            for key in &new {
                let shared = old.contains_key(Path::new(key));
                if tables && shared {
                    continue;
                }
                rename(&stage.dir.join(key), &root.join(key), shared)?;
                installed.push((key, shared));
            }
            // On the way to files the old discovery stubs are now in the stage.
            if inventory_with_stubs(root, !tables, &stage.dir)? != old {
                return Err(Error::invalid("reference store changed during migration"));
            }
            lock.commit()
        })();
        if let Err(err) = result {
            let mut restored = true;
            for (key, shared) in installed.into_iter().rev() {
                if let Err(undo) = rename(&root.join(key), &stage.dir.join(key), shared) {
                    eprintln!("error: cannot restore {}: {undo}", key.display());
                    restored = false;
                }
            }
            if restored {
                match inventory(root, !tables) {
                    Ok(current) if current == old => stage.keep = false,
                    Ok(_) => eprintln!("error: reference store changed during rollback"),
                    Err(check) => eprintln!("error: cannot verify rollback: {check}"),
                }
            }
            return Err(err);
        }
        // Config now selects the complete new store. Never roll it back.
        // Assemble the old image in the stage and check it before deletion.
        for key in old.keys().filter(|p| p.components().count() == 1) {
            let shared = new.contains(key.as_os_str());
            if tables || !shared {
                rename(&root.join(key), &stage.dir.join(key), shared)?;
            }
        }
        if inventory(&stage.dir, !tables)? != old {
            return Err(Error::invalid("reference store changed during migration"));
        }
        stage.cleanup()
    }
}
fn mkdir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| Error::io("create migration directory", path, e))
}
fn rename(src: &Path, dst: &Path, shared: bool) -> Result<()> {
    let flags = if shared { RenameFlags::EXCHANGE } else { RenameFlags::NOREPLACE };
    renameat_with(CWD, src, CWD, dst, flags).map_err(|e| Error::io("move reference storage", src, e.into()))
}

// Never discard an unrelated file, symlink, outstanding lock or stale table.
fn inventory(root: &Path, tables: bool) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    inventory_with_stubs(root, tables, root)
}
fn inventory_with_stubs(root: &Path, tables: bool, stubs: &Path) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let mut result = BTreeMap::new();
    let mut dirs = vec![(root, root.to_owned())];
    while let Some((base, dir)) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| Error::io("list reference storage", &dir, e))? {
            let path = entry.map_err(|e| Error::io("list reference storage", &dir, e))?.path();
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
                result.insert(rel.to_owned(), None);
                dirs.push((base, path));
                continue;
            }
            if !meta.is_file() {
                return Err(Error::invalid("non-regular file in reference store"));
            }
            let data = fs::read(&path).map_err(|e| Error::io("read reference storage", &path, e))?;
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
            result.insert(rel.to_owned(), Some(data));
        }
    }
    if tables {
        let list = result
            .get(Path::new("reftable/tables.list"))
            .and_then(Option::as_deref)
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
    keep: bool,
}
impl Stage {
    fn new(root: &Path) -> Result<Self> {
        for n in 0..128 {
            let dir = root.join(format!("ref_migration.{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self { dir, keep: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create reference migration", dir, e)),
            }
        }
        Err(Error::invalid("no available migration directory"))
    }

    fn cleanup(&mut self) -> Result<()> {
        fs::remove_dir_all(&self.dir).map_err(|e| Error::io("remove migration stage", &self.dir, e))?;
        self.dir.clear();
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep {
            if let Err(err) = self.cleanup() {
                eprintln!("error: {err}");
            }
        } else if !self.dir.as_os_str().is_empty() {
            eprintln!("warning: retained migration stage: {}", self.dir.display());
        }
    }
}
