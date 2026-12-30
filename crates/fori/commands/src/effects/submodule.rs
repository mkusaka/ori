//! Submodule commands prepare all related files before the first publication.
use crate::{
    config::{self, Matcher, Outcome, Request},
    submodule::{manifest_contents, sync},
};
use fori_core::{Error, FileMode, Lock, Result};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{File, Metadata, Permissions},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use super::gitlink::{Image, read};

const CONFIG_LIMIT: u64 = 16 * 1024 * 1024;

struct PreparedConfig {
    path: PathBuf,
    original: Image,
    lock: fori_core::ClosedLock,
    prepared: Image,
}

impl PreparedConfig {
    fn close(path: &Path, original: Image, lock: Lock, bytes: &[u8]) -> Result<Self> {
        let meta = lock.file().metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
        let prepared = Image::new(&meta, bytes)?;
        Ok(Self { path: path.to_owned(), original, lock: lock.close()?, prepared })
    }
}

pub(crate) struct Configs(Vec<PreparedConfig>);

// These locks guard a migration, not a replacement file. Check cleanup before reporting success.
pub(super) fn unlock(lock: Lock) -> Result<()> {
    lock.close()?.unlock()
}

impl Configs {
    pub(crate) fn sync(changes: &BTreeMap<PathBuf, sync::Edits>) -> Result<Self> {
        let mut locks = Vec::new();
        for (file, edits) in changes {
            let mut lock = Lock::take(file, FileMode::Private)?;
            let (mut old, meta) = read(file, CONFIG_LIMIT)?;
            let original = Image::new(&meta, &old)?;
            let mut new = Vec::new();
            for (key, value) in edits {
                new.clear();
                let req = Request::Pair { key, value: Some(value), matcher: Matcher::Any, all: false, append: false };
                if config::edit::rewrite(&old, req, &mut new)? != Outcome::Changed {
                    return Err(Error::invalid("multiple submodule configuration values"));
                }
                std::mem::swap(&mut old, &mut new);
            }
            lock.write_all(&old).map_err(|e| Error::io("write", file, e))?;
            lock.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod", file, e))?;
            locks.push(PreparedConfig::close(file, original, lock, &old)?);
        }
        Ok(Self(locks))
    }

    pub(crate) fn publish(self) -> Result<()> {
        for PreparedConfig { path, original, lock, prepared } in self.0 {
            prepared.check(lock.path())?;
            original.check(&path)?;
            lock.commit()?;
        }
        Ok(())
    }
}

pub(crate) struct Deinit(Configs);

impl Deinit {
    pub(crate) fn prepare(edits: Vec<(PathBuf, Vec<u8>, Vec<u8>)>) -> Result<Self> {
        let mut locks = Vec::new();
        for (path, before, after) in edits {
            let mut lock = Lock::take(&path, FileMode::Private)?;
            lock.protect_empty()?;
            let (current, meta) = read(&path, CONFIG_LIMIT)?;
            if current != before {
                return Err(Error::invalid("configuration changed during deinit"));
            }
            let written = lock.write_all(&after).and_then(|()| lock.file().set_permissions(meta.permissions()));
            let (lock, draft) = super::seal_draft(lock, &after, "inspect deinit config")?;
            written.map_err(|e| Error::io("prepare deinit config", &path, e))?;
            locks.push(PreparedConfig {
                path,
                original: Image::new(&meta, &current)?,
                lock,
                prepared: Image::new(&draft, &after)?,
            });
        }
        Ok(Self(Configs(locks)))
    }

    pub(crate) fn check(&self) -> Result<()> {
        let Self(Configs(configs)) = self;
        for config in configs {
            config.prepared.check(config.lock.path())?;
            config.original.check(&config.path)?;
        }
        Ok(())
    }

    pub(crate) fn create(&self, path: PathBuf) -> Result<()> {
        std::fs::create_dir(&path).map_err(|e| Error::io("create", path, e))
    }

    pub(crate) fn check_entry(dir: &File, name: &std::ffi::OsStr, before: &Metadata) -> Result<()> {
        let now = crate::submodule::deinit::regular(dir, name.as_bytes())
            .map_err(|_| Error::invalid("submodule changed during deinit"))?
            .metadata()
            .map_err(|e| Error::io("inspect", name, e))?;
        if before.dev() != now.dev()
            || before.ino() != now.ino()
            || before.ctime() != now.ctime()
            || before.ctime_nsec() != now.ctime_nsec()
            || before.len() != now.len()
        {
            return Err(Error::invalid("submodule changed during deinit"));
        }
        Ok(())
    }

    pub(crate) fn clear(&self, path: &Path, admin: &Path, dir: File, files: Vec<(OsString, Metadata)>) -> Result<()> {
        use rustix::fs::{self, AtFlags};
        for (name, before) in files {
            // The gitfile is last. Do not disconnect a newly populated checkout.
            if name == ".git" {
                crate::submodule::deinit::check_count(path, &dir, 1)?;
            }
            if !super::registration::unchanged(path, &dir)
                || fori_repo::Repository::resolve_child_git_dir(path)?.as_deref() != Some(admin)
            {
                return Err(Error::invalid("submodule changed during deinit"));
            }
            Self::check_entry(&dir, &name, &before)?;
            fs::unlinkat(&dir, &name, AtFlags::empty()).map_err(|e| Error::invalid(format!(
                "cannot remove '{}': {e}; check remaining files before running 'git submodule deinit --force -- <path>'", path.join(&name).display()
            )))?;
        }
        Ok(())
    }

    pub(crate) fn publish(self) -> Result<()> {
        self.0.publish()
    }
}

pub(crate) struct Registration {
    config_lock: Lock,
    file_lock: Lock,
}

impl Registration {
    pub(crate) fn prepare(
        root: &Path,
        config: &Path,
        saved: (Vec<u8>, Permissions),
        original: Option<(Vec<u8>, Permissions)>,
        local: &[u8],
        manifest: &[u8],
        head_changed: impl FnOnce() -> Result<bool>,
    ) -> Result<Self> {
        let file = root.join(".gitmodules");
        let mut config_lock = Lock::take(config, FileMode::Normal)?;
        let mut file_lock = Lock::take(&file, FileMode::Normal)?;
        if manifest_contents(root)? != original || sync::read(config)? != saved || head_changed()? {
            return Err(Error::invalid("submodule changed during registration"));
        }
        config_lock.file().set_permissions(saved.1).map_err(|e| Error::io("chmod", config, e))?;
        if let Some((_, permissions)) = original {
            file_lock.file().set_permissions(permissions).map_err(|e| Error::io("chmod", &file, e))?;
        }
        config_lock.write_all(local).map_err(|e| Error::io("write", config, e))?;
        file_lock.write_all(manifest).map_err(|e| Error::io("write", &file, e))?;
        Ok(Self { config_lock, file_lock })
    }

    pub(crate) fn publish(self) -> Result<()> {
        self.config_lock.commit()?;
        self.file_lock.commit()
    }
}

#[test]
fn busy_child_config_aborts_manifest_and_parent() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    let dir = super::claim::Claimed::scratch(None)?;
    let root = dir.path();
    let file = root.join(".gitmodules");
    let parent = root.join("config");
    let child = root.join("nested");
    for path in [&file, &parent, &child] {
        fs::write(path, b"[remote]\nurl = old\n")?;
    }
    let peer = Lock::take(&child, FileMode::Private)?;
    let edits = [parent.clone(), child]
        .into_iter()
        .map(|path| (path, vec![(b"remote.url".to_vec(), b"new".to_vec())]))
        .collect();
    let (bytes, mode) = manifest_contents(root)?.ok_or("missing manifest")?;
    let publish = || -> Result<()> {
        let manifest = Manifest::prepare(root, &bytes, mode, b"changed")?;
        let configs = Configs::sync(&edits)?;
        manifest.publish()?;
        configs.publish()
    };
    assert!(matches!(publish(), Err(e) if matches!(e.reason(), fori_core::Reason::Locked(_))));
    assert_eq!(fs::read(&file)?, bytes);
    assert_eq!(fs::read(&parent)?, bytes);
    assert!(!file.with_extension("lock").exists());
    assert!(!parent.with_extension("lock").exists());
    assert!(peer.path().exists());
    Ok(())
}

pub(crate) struct Manifest(fori_core::ClosedLock);

impl Manifest {
    pub(crate) fn prepare(root: &Path, bytes: &[u8], permissions: Permissions, updated: &[u8]) -> Result<Self> {
        let file = root.join(".gitmodules");
        let mut lock = Lock::take(&file, FileMode::Normal)?;
        if manifest_contents(root)?.is_none_or(|(now, mode)| now != bytes || mode != permissions) {
            return Err(Error::invalid(".gitmodules changed during edit"));
        }
        lock.file().set_permissions(permissions).map_err(|e| Error::io("chmod", &file, e))?;
        lock.write_all(updated).map_err(|e| Error::io("write", &file, e))?;
        Ok(Self(lock.close()?))
    }

    pub(crate) fn publish(self) -> Result<()> {
        let Self(lock) = self;
        lock.commit()
    }
}
