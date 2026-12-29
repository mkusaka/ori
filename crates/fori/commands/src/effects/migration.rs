//! Git's files backend has no repository-wide writer lock. Like upstream,
//! migration requires exclusive use. Detect changes before switching and keep
//! the old image until the format change is durable in config.
use crate::{Context, config};
use fori_core::{ClosedLock, Error, HashKind, Result};
use fori_refs::RefName;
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
        let backup = stage.dir.join("old");
        mkdir(&backup)?;
        let mut moved = Vec::new();
        let mut installed = Vec::new();
        stage.keep = true;
        let result = (|| {
            for key in old.keys().filter(|p| p.components().count() == 1) {
                rename(&root.join(key), &backup.join(key))?;
                moved.push(key);
            }
            if inventory(&backup, !tables)? != old {
                return Err(Error::invalid("reference store changed during migration"));
            }
            for key in &new {
                rename(&stage.dir.join(key), &root.join(key))?;
                installed.push(key);
            }
            lock.commit()
        })();
        if let Err(err) = result {
            for key in installed.into_iter().rev() {
                rename(&root.join(key), &stage.dir.join(key))?;
            }
            for key in moved.into_iter().rev() {
                rename(&backup.join(key), &root.join(key))?;
            }
            return Err(err);
        }
        stage.keep = false;
        Ok(())
    }
}
fn mkdir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| Error::io("create migration directory", path, e))
}
fn rename(src: &Path, dst: &Path) -> Result<()> {
    fs::rename(src, dst).map_err(|e| Error::io("move reference storage", src, e))
}

// Never discard an unrelated file, symlink, outstanding lock or stale table.
fn inventory(root: &Path, tables: bool) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let mut result = BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| Error::io("list reference storage", &dir, e))? {
            let path = entry.map_err(|e| Error::io("list reference storage", &dir, e))?.path();
            let rel = path.strip_prefix(root).map_err(|_| Error::invalid("reference outside repository"))?;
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
            let meta = fs::symlink_metadata(&path).map_err(|e| Error::io("stat reference storage", &path, e))?;
            if meta.is_dir() {
                if !(matches!(bytes, b"refs" | b"logs" | b"reftable")
                    || !tables && (rel.starts_with("logs") || rel.starts_with("refs")))
                {
                    return Err(Error::invalid("unexpected directory in reference store"));
                }
                result.insert(rel.to_owned(), None);
                dirs.push(path);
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
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}
