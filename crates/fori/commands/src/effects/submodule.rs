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
    fn write(path: PathBuf, original: Image, mut lock: Lock, mode: Permissions, bytes: &[u8]) -> Result<Self> {
        let written = lock.write_all(bytes).and_then(|()| lock.file().set_permissions(mode));
        let (lock, draft) = super::seal_draft(lock, bytes, "inspect submodule draft")?;
        written.map_err(|e| Error::io("prepare submodule file", &path, e))?;
        Ok(Self { path, original, lock, prepared: Image::new(&draft, bytes)? })
    }

    fn check(&self) -> Result<()> {
        self.prepared.check(self.lock.path())?;
        self.original.check(&self.path)
    }

    fn publish(self) -> Result<()> {
        self.check()?;
        self.lock.commit()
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
            let lock = Lock::take(file, FileMode::Private)?;
            lock.protect_empty()?;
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
            locks.push(PreparedConfig::write(file.clone(), original, lock, meta.permissions(), &old)?);
        }
        let configs = Self(locks);
        configs.check()?;
        Ok(configs)
    }

    fn check(&self) -> Result<()> {
        self.0.iter().try_for_each(PreparedConfig::check)
    }

    pub(crate) fn publish(self) -> Result<()> {
        for (published, config) in self.0.into_iter().enumerate() {
            config.publish().inspect_err(|_| {
                if published != 0 {
                    eprintln!("error: published {published} submodule configuration file(s); check remaining configs");
                }
            })?;
        }
        Ok(())
    }
}

pub(crate) struct Deinit(Configs);

impl Deinit {
    pub(crate) fn prepare(edits: Vec<(PathBuf, Vec<u8>, Vec<u8>)>) -> Result<Self> {
        let mut locks = Vec::new();
        for (path, before, after) in edits {
            let lock = Lock::take(&path, FileMode::Private)?;
            lock.protect_empty()?;
            let (current, meta) = read(&path, CONFIG_LIMIT)?;
            if current != before {
                return Err(Error::invalid("configuration changed during deinit"));
            }
            let original = Image::new(&meta, &current)?;
            locks.push(PreparedConfig::write(path, original, lock, meta.permissions(), &after)?);
        }
        Ok(Self(Configs(locks)))
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.0.check()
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

pub(crate) struct Manifest(PreparedConfig);

impl Manifest {
    pub(crate) fn prepare(root: &Path, bytes: &[u8], permissions: Permissions, updated: &[u8]) -> Result<Self> {
        let file = root.join(".gitmodules");
        let lock = Lock::take(&file, FileMode::Private)?;
        lock.protect_empty()?;
        let (now, meta) = read(&file, CONFIG_LIMIT)?;
        if now != bytes || meta.permissions() != permissions {
            return Err(Error::invalid(".gitmodules changed during edit"));
        }
        let original = Image::new(&meta, bytes)?;
        PreparedConfig::write(file, original, lock, permissions, updated).map(Self)
    }

    pub(crate) fn publish(self) -> Result<()> {
        self.0.publish()
    }
}
