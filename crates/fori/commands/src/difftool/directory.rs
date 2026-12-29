//! Directory tools may replace right-hand links with ordinary files. Never
//! follow those replacements, and retain both images on a write-back conflict.
use super::*;
use crate::effects::{bootstrap, claim::Claimed};
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, unlinkat};
use std::{
    fs::File,
    io::{self, Read},
    os::{
        fd::OwnedFd,
        unix::fs::{MetadataExt, PermissionsExt, symlink},
    },
};

pub(super) struct Images {
    scratch: Claimed,
    left: PathBuf,
    right: PathBuf,
    copies: Vec<(PathBuf, Vec<u8>, fs::Metadata)>,
}

const READ: OFlags = OFlags::RDONLY.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC).union(OFlags::NONBLOCK);

fn parent(root: &Path, path: &Path) -> io::Result<OwnedFd> {
    let flags = READ | OFlags::DIRECTORY;
    let mut dir = open(root, flags, Mode::empty())?;
    for component in path.parent().into_iter().flat_map(Path::iter) {
        dir = openat(&dir, component, flags, Mode::empty())?;
    }
    Ok(dir)
}

fn regular(dir: &OwnedFd, name: &OsStr) -> io::Result<(Vec<u8>, fs::Metadata)> {
    let mut file = File::from(openat(dir, name, READ, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok((data, meta))
}

#[test]
fn concurrent_edit_survives_write_back() -> Result<()> {
    let image = Images::new()?;
    let path = Path::new("file");
    let file = image.left.join(path);
    bootstrap::write_new(&file, b"original")?;
    let meta = file.metadata().map_err(|e| Error::io("stat", &file, e))?;
    bootstrap::write_new(&image.right.join(path), b"tool")?;
    let edit = image.left.join("replacement");
    bootstrap::write_new(&edit, b"concurrent")?;
    fs::rename(&edit, &file).map_err(|e| Error::io("replace", &file, e))?;
    assert!(image.sync(&image.left, path, b"original", &meta, 0).is_err());
    assert_eq!(fs::read(&file).map_err(|e| Error::io("read", &file, e))?, b"concurrent");
    Ok(())
}

impl Images {
    pub(super) fn new() -> Result<Self> {
        let scratch = Claimed::scratch(None)?;
        let left = scratch.path().join("left");
        let right = scratch.path().join("right");
        bootstrap::directory(&left)?;
        bootstrap::directory(&right)?;
        Ok(Self { scratch, left, right, copies: Vec::new() })
    }

    pub(super) fn add<H: HashKind>(
        &mut self,
        objects: &ObjectStore<H>,
        root: &Path,
        name: &[u8],
        (mode, id): (&[u8], Id<H>),
        right: Option<bool>,
        gitlink: Option<bool>,
    ) -> Result<()> {
        if mode == b"000000" && gitlink.is_none() {
            return Ok(());
        }
        RepoPath::checked(name, true, true)?;
        let path = Path::new(OsStr::from_bytes(name));
        let dest = if right.is_some() { &self.right } else { &self.left }.join(path);
        let leaf = path.file_name().ok_or_else(|| Error::invalid("missing filename"))?;
        let fail = |e| Error::io("prepare directory diff", path, e);
        bootstrap::directory(dest.parent().ok_or_else(|| Error::invalid("missing directory"))?)?;
        if let Some(dirty) = gitlink {
            let suffix = if dirty { "-dirty" } else { "" };
            return bootstrap::write_new(&dest, format!("Subproject commit {id}{suffix}\n").as_bytes());
        }
        let mut data = Vec::new();
        let blob = |data: &mut Vec<u8>| -> Result<()> {
            if objects.read(&id, data)? != ObjectKind::Blob {
                return Err(Error::corrupt("difftool non-blob"));
            }
            Ok(())
        };
        if mode == b"120000" {
            if id.is_null() {
                let dir = parent(root, path).map_err(fail)?;
                data = rustix::fs::readlinkat(&dir, leaf, Vec::new()).map_err(|e| fail(e.into()))?.into_bytes();
            } else {
                blob(&mut data)?;
            }
            if !data.ends_with(b"\n") {
                data.push(b'\n');
            }
            return bootstrap::write_new(&dest, &data);
        }
        if let Some(links) = right {
            match parent(root, path).and_then(|dir| regular(&dir, leaf)) {
                Ok((bytes, meta)) if id.is_null() || fori_core::hash_object::<H>(ObjectKind::Blob, &bytes)? == id => {
                    if links {
                        symlink(root.join(path), &dest).map_err(fail)?;
                    } else {
                        bootstrap::write_new(&dest, &bytes)?;
                    }
                    self.copies.push((path.to_owned(), bytes, meta));
                    if links {
                        return Ok(());
                    }
                }
                Err(e) if id.is_null() => return Err(fail(e)),
                _ => {
                    blob(&mut data)?;
                    bootstrap::write_new(&dest, &data)?;
                }
            }
        } else {
            blob(&mut data)?;
            bootstrap::write_new(&dest, &data)?;
        }
        if mode == b"100755" {
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).map_err(fail)?;
        }
        Ok(())
    }

    pub(super) fn run(self, ctx: &mut Context<'_>, tool: &Tool) -> Result<ExitStatus> {
        let code =
            tool.launch(ctx, None, self.left.as_os_str(), self.right.as_os_str(), OsStr::new("1"), OsStr::new("1"))?;
        for (path, before, meta) in &self.copies {
            if let Err(e) = self.sync(ctx.root()?, path, before, meta, code) {
                eprintln!("warning: cannot update {}: {e}; edits retained in {}", path.display(), self.right.display());
                self.scratch.retain();
                return Ok(if code == 0 { ExitStatus::Failure } else { ExitStatus::Code(code) });
            }
        }
        Ok(tool.reported(code))
    }

    fn sync(&self, root: &Path, path: &Path, before: &[u8], meta: &fs::Metadata, code: u8) -> io::Result<()> {
        let leaf = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let image = parent(&self.right, path)?;
        let after = match regular(&image, leaf) {
            Err(e)
                if matches!(e.raw_os_error(), Some(n) if n == rustix::io::Errno::LOOP.raw_os_error())
                    || e.kind() == io::ErrorKind::NotFound =>
            {
                return Ok(());
            }
            result => result?.0,
        };
        if after == before {
            return Ok(());
        }
        if code != 0 {
            return Err(io::Error::other(format!("diff tool exited with status {code}")));
        }
        let dir = parent(root, path)?;
        let check = |name| -> io::Result<()> {
            let (bytes, now) = regular(&dir, name)?;
            if now.nlink() != 1
                || now.dev() != meta.dev()
                || now.ino() != meta.ino()
                || now.mode() != meta.mode()
                || bytes != before
            {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Ok(())
        };
        check(leaf)?;
        // Claim the old name without clobbering any writer. Recheck the
        // claimed file, and never replace a concurrently recreated leaf.
        let token = RandomState::new().hash_one(path);
        let old = format!(".fori-old-{token:x}");
        let new = format!(".fori-new-{token:x}");
        let mut file = File::from(openat(
            &dir,
            new.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::from_raw_mode((meta.mode() & 0o777) as _),
        )?);
        let mv = |a: &OsStr, b: &OsStr| crate::effects::claim::move_new_at(&dir, a.as_ref(), &dir, b.as_ref());
        let result = (|| -> io::Result<()> {
            file.write_all(&after)?;
            file.sync_all()?;
            fori_core::close(file)?;
            mv(leaf, old.as_ref())?;
            if let Err(e) = check(old.as_ref()).and_then(|()| mv(new.as_ref(), leaf).map_err(Into::into)) {
                if mv(old.as_ref(), leaf).is_err() {
                    eprintln!("original retained beside {} as {old}", path.display());
                }
                return Err(e);
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = unlinkat(&dir, new.as_str(), AtFlags::empty());
            return Err(e);
        }
        unlinkat(&dir, old.as_str(), AtFlags::empty())?;
        Ok(())
    }
}
