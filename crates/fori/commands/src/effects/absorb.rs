//! Every embedded repository is guarded before the first relocation.
use crate::{output_error, rev_parse, submodule::sync};
use fori_core::{ClosedLock, ClosedTemp, Error, FileMode, Lock, Result, TempFile};
use std::{
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
};

pub(crate) struct Prepared {
    source: PathBuf,
    target: PathBuf,
    config: Vec<u8>,
    replacement: Vec<u8>,
    display: Vec<u8>,
    gitfile: ClosedTemp,
    guard: ClosedLock,
    original: fs::Metadata,
    pointer: Vec<u8>,
    link: fs::Metadata,
}

impl Prepared {
    pub(crate) fn prepare(
        source: PathBuf,
        target: PathBuf,
        config: Vec<u8>,
        replacement: Vec<u8>,
        display: Vec<u8>,
    ) -> Result<Self> {
        let file = source.join("config");
        let mut lock = Lock::take(&file, FileMode::Private)?;
        let original = file.symlink_metadata().map_err(|e| Error::io("inspect", &file, e))?;
        let (bytes, mode) = sync::read(&file)?;
        if bytes != config {
            return Err(Error::invalid("submodule config changed before migration"));
        }
        lock.write_all(&replacement).map_err(|e| Error::io("write", &file, e))?;
        lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", &file, e))?;
        let guard = lock.close()?;
        let dir = source.parent().ok_or_else(|| Error::invalid("missing submodule parent"))?;
        let mut gitfile = TempFile::new(dir, FileMode::Normal)?;
        let relative = rev_parse::relative(dir, &target);
        let parts = [b"gitdir: ".as_slice(), &relative, b"\n"];
        for part in parts {
            gitfile.write_all(part).map_err(|e| Error::io("write", &source, e))?;
        }
        let pointer = parts.concat();
        let link = gitfile.file().metadata().map_err(|e| Error::io("inspect", gitfile.path(), e))?;
        Ok(Self {
            source,
            target,
            config,
            replacement,
            display,
            gitfile: gitfile.close()?,
            guard,
            original,
            pointer,
            link,
        })
    }

    pub(crate) fn publish(self) -> Result<()> {
        let Self { gitfile, mut guard, .. } = self;
        let parent = self.target.parent().ok_or_else(|| Error::invalid("missing modules parent"))?;
        fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
        let mut stderr = io::stderr().lock();
        for part in [
            b"Migrating git directory of '".as_slice(),
            &self.display,
            b"' from\n'",
            self.source.as_os_str().as_bytes(),
            b"' to\n'",
            self.target.as_os_str().as_bytes(),
            b"'\n",
        ] {
            stderr.write_all(part).map_err(output_error)?;
        }
        // Guard cleanup can warn while holding the file registry lock.
        drop(stderr);
        use super::registration::{pin, unchanged};
        let source = pin(&self.source)?;
        let matches = |path: &std::path::Path, expected: &fs::Metadata| {
            path.symlink_metadata().is_ok_and(|now| {
                (now.dev(), now.ino(), now.mode()) == (expected.dev(), expected.ino(), expected.mode())
            })
        };
        let pointer = (self.pointer, self.link.permissions());
        let verify = |dir: &std::path::Path, lock: &ClosedLock| -> Result<()> {
            let (draft, permissions) = sync::read(lock.path())?;
            let file = dir.join("config");
            let (original, mode) = sync::read(&file)?;
            if draft != self.replacement
                || original != self.config
                || mode != permissions
                || !matches(&file, &self.original)
                || !unchanged(dir, &source)
            {
                return Err(Error::invalid("submodule config changed during migration"));
            }
            Ok(())
        };
        verify(&self.source, &guard)?;
        guard.move_parent(&self.target)?;
        let restore = |lock: &mut ClosedLock| -> Result<()> {
            if !unchanged(&self.target, &source) {
                return Err(Error::invalid("relocated submodule changed"));
            }
            if matches(&self.source, &self.link) {
                if sync::read(&self.source)? != pointer || !matches(&self.source, &self.link) {
                    return Err(Error::invalid("submodule gitfile changed"));
                }
                fs::remove_file(&self.source).map_err(|e| Error::io("remove gitfile", &self.source, e))?;
            }
            lock.move_parent(&self.source)
        };
        let publish = || -> Result<()> {
            verify(&self.target, &guard)?;
            gitfile.persist_new(&self.source)?;
            #[cfg(test)]
            pause();
            if !matches(&self.source, &self.link) || sync::read(&self.source)? != pointer {
                return Err(Error::invalid("submodule gitfile changed"));
            }
            verify(&self.target, &guard)
        };
        if let Err(error) = publish() {
            if let Err(rollback) = restore(&mut guard) {
                eprintln!("warning: cannot restore submodule from '{}': {rollback}", self.target.display());
            }
            return Err(error);
        }
        guard.commit_or_restore(restore)
    }
}

#[cfg(test)]
thread_local!(static PEER: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = Default::default());
#[cfg(test)]
fn pause() {
    if let Some(peer) = PEER.take() {
        peer();
    }
}

#[test]
fn failed_gitfile_publication_restores_embedded_directory() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = super::claim::Claimed::scratch(None)?;
    let source = root.path().join(".git");
    let target = root.path().join("modules/child");
    fs::create_dir(&source)?;
    fs::write(source.join("config"), b"# original\n")?;
    let prepare = || {
        Prepared::prepare(
            source.clone(),
            target.clone(),
            b"# original\n".to_vec(),
            b"# moved\n".to_vec(),
            b"child".to_vec(),
        )
    };
    let pending = prepare()?;
    let reserved = source.join("config.lock");
    assert_eq!(fs::read(&reserved)?, b"# moved\n");
    let peer = root.path().join("peer");
    fs::write(&peer, b"# moved\n")?;
    let ino = peer.metadata()?.ino();
    fs::rename(&peer, &reserved)?;
    assert!(pending.publish().is_err());
    assert_eq!(reserved.metadata()?.ino(), ino);
    assert!(!target.exists());
    fs::remove_file(&reserved)?;
    let pending = prepare()?;
    fs::write(&peer, b"# original\n")?;
    let ino = peer.metadata()?.ino();
    fs::rename(&peer, source.join("config"))?;
    assert!(pending.publish().is_err());
    assert_eq!(source.join("config").metadata()?.ino(), ino);
    assert!(!target.exists() && !reserved.exists());
    let pending = prepare()?;
    fs::remove_file(pending.gitfile.path())?;
    assert!(pending.publish().is_err());
    assert_eq!(fs::read(source.join("config"))?, b"# original\n");
    assert!(!target.exists());
    // The directory replaced after the move is not moved back.
    let pending = prepare()?;
    let (moved, peer_dir) = (root.path().join("moved"), target.clone());
    PEER.set(Some(Box::new(move || {
        fs::rename(&peer_dir, &moved).and_then(|()| fs::create_dir(&peer_dir)).expect("replace the moved directory");
    })));
    assert!(pending.publish().is_err());
    assert!(target.is_dir() && source.is_file());
    fs::remove_file(&source)?;
    fs::remove_dir(&target)?;
    fs::rename(root.path().join("moved"), &source)?;
    let _ = fs::remove_file(source.join("config.lock"));
    // A gitfile rewritten in place after its publication is not removed by the restore.
    let pending = prepare()?;
    let gitfile = source.clone();
    PEER.set(Some(Box::new(move || fs::write(gitfile, b"peer").expect("rewrite the gitfile"))));
    assert!(pending.publish().is_err());
    assert_eq!(fs::read(&source)?, b"peer");
    fs::remove_file(&source)?;
    fs::rename(&target, &source)?;
    let _ = fs::remove_file(source.join("config.lock"));
    prepare()?.publish()?;
    assert!(source.is_file() && target.is_dir());
    assert_eq!(fs::read(target.join("config"))?, b"# moved\n");
    assert!(!target.join("config.lock").exists());
    Ok(())
}
