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

pub(crate) struct Configs(Vec<Lock>);

// These locks guard a migration, not a replacement file. Check cleanup before reporting success.
pub(super) fn unlock(lock: Lock) -> Result<()> {
    let held = lock.file().metadata().map_err(|e| Error::io("stat", lock.path(), e))?;
    let guard = lock.close()?;
    if !guard.path().symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == (held.dev(), held.ino())) {
        guard.parent_removed();
        return Err(Error::invalid("submodule lock changed"));
    }
    std::fs::remove_file(guard.path()).map_err(|e| Error::io("unlock", guard.path(), e))?;
    guard.parent_removed();
    Ok(())
}

impl Configs {
    pub(crate) fn sync(changes: &BTreeMap<PathBuf, sync::Edits>) -> Result<Self> {
        let mut locks = Vec::new();
        for (file, edits) in changes {
            let mut lock = Lock::take(file, FileMode::Private)?;
            let (mut old, mode) = sync::read(file)?;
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
            lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", file, e))?;
            locks.push(lock);
        }
        Ok(Self(locks))
    }

    pub(crate) fn publish(self) -> Result<()> {
        for lock in self.0 {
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
            let (current, mode) = sync::read(&path)?;
            if current != before {
                return Err(Error::invalid("configuration changed during deinit"));
            }
            lock.write_all(&after).map_err(|e| Error::io("write", &path, e))?;
            lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", &path, e))?;
            locks.push(lock);
        }
        Ok(Self(Configs(locks)))
    }

    pub(crate) fn create(&self, path: PathBuf) -> Result<()> {
        std::fs::create_dir(&path).map_err(|e| Error::io("create", path, e))
    }

    pub(crate) fn clear(&self, path: &Path, admin: &Path, dir: File, files: Vec<(OsString, Metadata)>) -> Result<()> {
        use crate::submodule::deinit::regular;
        use rustix::fs::{self, AtFlags};
        for (name, before) in files {
            let now = regular(&dir, name.as_bytes())
                .map_err(|_| Error::invalid("submodule changed during deinit"))?
                .metadata()
                .map_err(|e| Error::io("inspect", &name, e))?;
            if !super::registration::unchanged(path, &dir)
                || fori_repo::Repository::resolve_child_git_dir(path)?.as_deref() != Some(admin)
                || before.dev() != now.dev()
                || before.ino() != now.ino()
                || before.ctime() != now.ctime()
                || before.ctime_nsec() != now.ctime_nsec()
                || before.len() != now.len()
            {
                return Err(Error::invalid("submodule changed during deinit"));
            }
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
