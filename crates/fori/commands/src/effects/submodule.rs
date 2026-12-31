//! Submodule commands prepare all related files before the first publication.
use crate::{
    config::{self, Matcher, Outcome, Request},
    submodule::sync,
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
    original: Option<Image>,
    lock: fori_core::ClosedLock,
    prepared: Image,
}

impl PreparedConfig {
    fn write(path: PathBuf, original: Option<Image>, mut lock: Lock, mode: Permissions, bytes: &[u8]) -> Result<Self> {
        lock.protect_empty()?;
        let written = lock.write_all(bytes).and_then(|()| lock.file().set_permissions(mode));
        let (lock, draft) = super::seal_draft(lock, bytes, "inspect submodule draft")?;
        written.map_err(|e| Error::io("prepare submodule file", &path, e))?;
        Ok(Self { path, original, lock, prepared: Image::new(&draft, bytes)? })
    }

    fn check(&self) -> Result<()> {
        self.prepared.check(self.lock.path())?;
        if let Some(original) = &self.original {
            return original.check(&self.path);
        }
        match self.path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io("inspect", &self.path, e)),
            Ok(_) => Err(Error::invalid(".gitmodules appeared during registration")),
        }
    }

    fn publish(self) -> Result<()> {
        self.check()?;
        if self.original.is_some() { self.lock.commit() } else { self.lock.commit_new() }
    }

    fn pin<'a>(&self, bytes: &'a [u8]) -> Result<impl Fn() -> Result<()> + use<'a>> {
        let draft = self.lock.path();
        let meta = draft.symlink_metadata().map_err(|e| Error::io("inspect", draft, e))?;
        let pin = fori_core::pin_verified_file(draft, &meta, bytes)?;
        let path = self.path.clone();
        Ok(move || {
            let _keep_alive = &pin;
            fori_core::verify_file(&path, &meta, bytes)
        })
    }
}

pub(crate) struct Configs(Vec<PreparedConfig>);

// These locks guard a migration, not a replacement file. Check cleanup before reporting success.
pub(super) fn unlock(lock: Lock) -> Result<()> {
    lock.close()?.unlock()
}

impl Configs {
    pub(crate) fn sync(changes: &BTreeMap<PathBuf, sync::Edits>) -> Result<Self> {
        Self::prepare(changes, None)
    }

    pub(crate) fn init(changes: &BTreeMap<PathBuf, sync::Edits>, timeout: fori_refs::LockTimeout) -> Result<Self> {
        Self::prepare(changes, Some(timeout))
    }

    fn prepare(changes: &BTreeMap<PathBuf, sync::Edits>, timeout: Option<fori_refs::LockTimeout>) -> Result<Self> {
        let mut locks = Vec::new();
        for (file, edits) in changes {
            let lock = match timeout {
                Some(wait) => wait.take_with_mode(file, FileMode::Private)?,
                None => Lock::take(file, FileMode::Private)?,
            };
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
            locks.push(PreparedConfig::write(file.clone(), Some(original), lock, meta.permissions(), &old)?);
        }
        let configs = Self(locks);
        configs.check()?;
        Ok(configs)
    }

    fn check(&self) -> Result<()> {
        self.0.iter().try_for_each(PreparedConfig::check)
    }

    pub(crate) fn publish_init(self, registered: impl FnOnce() -> Result<()>) -> Result<()> {
        let [config]: [_; 1] = self.0.try_into().map_err(|_| Error::invalid("expected one init config"))?;
        let (bytes, _) = read(config.lock.path(), CONFIG_LIMIT)?;
        config.check()?;
        let verify = config.pin(&bytes)?;
        config.publish()?;
        registered()?;
        verify()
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
            locks.push(PreparedConfig::write(path, Some(original), lock, meta.permissions(), &after)?);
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
    config: PreparedConfig,
    file: PreparedConfig,
}

impl Registration {
    pub(crate) fn prepare(
        root: &Path,
        config: &Path,
        saved: (Vec<u8>, Permissions),
        original: Option<(Vec<u8>, Permissions)>,
        local: &[u8],
        manifest: &[u8],
    ) -> Result<Self> {
        let file = root.join(".gitmodules");
        let config_lock = Lock::take(config, FileMode::Private)?;
        config_lock.protect_empty()?;
        let mode = if original.is_some() { FileMode::Private } else { FileMode::Normal };
        let file_lock = Lock::take(&file, mode)?;
        file_lock.protect_empty()?;
        let prepare = |path: PathBuf, lock: Lock, before: Option<(Vec<u8>, Permissions)>, bytes: &[u8]| {
            let (image, mode) = if let Some((expected, permissions)) = before {
                let (current, meta) = read(&path, CONFIG_LIMIT)?;
                if current != expected || meta.permissions() != permissions {
                    return Err(Error::invalid("submodule changed during registration"));
                }
                (Some(Image::new(&meta, &current)?), permissions)
            } else {
                let meta = lock.file().metadata().map_err(|e| Error::io("inspect", lock.path(), e))?;
                (None, meta.permissions())
            };
            PreparedConfig::write(path, image, lock, mode, bytes)
        };
        let config = prepare(config.to_owned(), config_lock, Some(saved), local)?;
        let file = prepare(file, file_lock, original, manifest)?;
        Ok(Self { config, file })
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.config.check()?;
        self.file.check()
    }

    pub(crate) fn publish<'a>(
        self,
        local: &'a [u8],
        manifest: &'a [u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<impl Fn() -> Result<()> + use<'a>> {
        let config = self.config.pin(local)?;
        let file = self.file.pin(manifest)?;
        self.file.check()?;
        check()?;
        self.config.publish()?;
        let finish = || {
            config()?;
            check()?;
            self.file.publish()?;
            let verify = move || {
                config()?;
                file()
            };
            verify()?;
            check()?;
            Ok(verify)
        };
        finish().inspect_err(|_| eprintln!("error: published submodule config; check .gitmodules and the index"))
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
    let (bytes, mode) = crate::submodule::manifest_contents(root)?.ok_or("missing manifest")?;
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
        PreparedConfig::write(file, Some(original), lock, permissions, updated).map(Self)
    }

    pub(crate) fn publish(self) -> Result<()> {
        self.0.publish()
    }
}
