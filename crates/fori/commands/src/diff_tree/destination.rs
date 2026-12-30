//! Bind output before reading stdin or running drivers. Publish only complete output.
use super::{Context, Options};
use crate::prune_packed::Stamp;
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, RepoPath, Result, Sha256, TempFile};
use rustix::fs::OFlags;
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    fs::{self, Metadata},
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(crate) struct Destination {
    path: PathBuf,
    requested_dir: PathBuf,
    parent: (u64, u64),
    original: Option<(Metadata, Id<Sha256>)>,
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn directory(path: &Path) -> Result<(u64, u64)> {
    let meta = path.metadata().map_err(|e| Error::io("stat output directory", path, e))?;
    if !meta.is_dir() {
        return Err(Error::invalid("expected output directory"));
    }
    Ok(identity(&meta))
}

// Timestamps alone can miss an in-place edit on a coarse filesystem. Open without
// truncation and check write access, even when the directory allows replacement.
fn fingerprint(path: &Path, meta: &Metadata) -> Result<Id<Sha256>> {
    let stamp = Stamp::from_metadata(meta);
    if !stamp.matches(path) {
        return Err(Error::invalid("output changed during comparison"));
    }
    let fd = rustix::fs::open(
        path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| Error::io("open output", path, e.into()))?;
    let file = fs::File::from(fd);
    if stamp != Stamp::from_metadata(&file.metadata().map_err(crate::output_error)?) {
        return Err(Error::invalid("output changed during comparison"));
    }
    let mut digest = <Sha256 as HashKind>::File::default();
    let mut input = (&file).take(meta.len());
    let mut buf = [0; 16384];
    while input.limit() != 0 {
        let n = input.read(&mut buf).map_err(|e| Error::io("read output", path, e))?;
        if n == 0 {
            return Err(Error::invalid("output shortened during comparison"));
        }
        digest.update(&buf[..n]);
    }
    fori_core::close(file).map_err(|e| Error::io("close output", path, e))?;
    if !stamp.matches(path) {
        return Err(Error::invalid("output changed during comparison"));
    }
    Ok(digest.finish())
}

impl Destination {
    // Required values have already been bound by options::arguments.
    pub(super) fn extract<'a>(
        ctx: Option<&Context<'_>>,
        cwd: &Path,
        args: &'a [OsString],
    ) -> Result<(Cow<'a, [OsString]>, Option<Self>)> {
        let mut outputs = args
            .iter()
            .take_while(|a| *a != "--")
            .enumerate()
            .filter_map(|(i, arg)| arg.as_bytes().strip_prefix(b"--output=").map(|name| (i, name)));
        let Some((index, name)) = outputs.next() else { return Ok((Cow::Borrowed(args), None)) };
        if outputs.next().is_some() {
            return Err(Error::unsupported("multiple diff output files"));
        }
        let mut filtered = args.to_vec();
        filtered.remove(index);
        Ok((Cow::Owned(filtered), Some(Self::prepare(ctx, cwd, name)?)))
    }

    pub(crate) fn prepare(ctx: Option<&Context<'_>>, cwd: &Path, name: &[u8]) -> Result<Self> {
        if name.is_empty() || name.ends_with(b"/") || name.ends_with(b"/.") {
            return Err(Error::invalid("expected output filename"));
        }
        let requested = cwd.join(OsStr::from_bytes(name));
        let leaf = requested.file_name().ok_or_else(|| Error::invalid("missing output filename"))?;
        let requested_dir = requested.parent().ok_or_else(|| Error::invalid("missing output directory"))?;
        let dir = requested_dir.canonicalize().map_err(|e| Error::io("resolve output directory", requested_dir, e))?;
        let path = dir.join(leaf);
        RepoPath::new(path.as_os_str().as_bytes().strip_prefix(b"/").unwrap_or_default())?;
        if let Some(ctx) = ctx {
            let layout = &ctx.repo.layout;
            let (refs, shared) = layout.ref_dirs();
            if path == layout.index_file
                || [layout.git_dir.as_path(), &layout.common_dir, &layout.objects_dir, refs, shared]
                    .iter()
                    .any(|root| path.starts_with(root))
            {
                return Err(Error::invalid("output overlaps repository metadata"));
            }
        }
        let parent = directory(&dir)?;
        let original = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0 => {
                let digest = fingerprint(&path, &meta)?;
                Some((meta, digest))
            }
            Ok(_) => return Err(Error::invalid("expected unshared regular output file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("stat output", &path, e)),
        };
        Ok(Self { path, requested_dir: requested_dir.to_owned(), parent, original })
    }

    pub(super) fn check_input(&self, input: &Path) -> Result<()> {
        let meta = input.symlink_metadata().map_err(|e| Error::io("stat diff input", input, e))?;
        if self.original.as_ref().is_some_and(|(old, _)| identity(old) == identity(&meta)) {
            return Err(Error::invalid("diff output is an input"));
        }
        if meta.is_dir() {
            let root = input.canonicalize().map_err(|e| Error::io("resolve diff input", input, e))?;
            if self.path.starts_with(root) {
                return Err(Error::unsupported("diff output inside a compared directory"));
            }
        }
        Ok(())
    }

    fn checked_dir(&self) -> Result<&Path> {
        let dir = self.path.parent().ok_or_else(|| Error::invalid("missing output directory"))?;
        if directory(dir)? != self.parent || directory(&self.requested_dir)? != self.parent {
            return Err(Error::invalid("output directory changed"));
        }
        Ok(dir)
    }

    fn stage(&self, write: impl FnOnce(&mut TempFile) -> Result<()>) -> Result<()> {
        let dir = self.checked_dir()?;
        let expected = self.original.as_ref().map(|(meta, _)| Stamp::from_metadata(meta));
        if Stamp::get(&self.path)? != expected {
            return Err(Error::invalid("output changed during comparison"));
        }
        let mode = if self.original.is_some() { FileMode::Private } else { FileMode::Normal };
        let mut temp = TempFile::new(dir, mode)?;
        write(&mut temp)?;
        if let Some((meta, _)) = &self.original {
            temp.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod output", &self.path, e))?;
        }
        let written = temp.file().metadata().map_err(crate::output_error)?;
        if let Some((meta, digest)) = &self.original
            && fingerprint(&self.path, meta)? != *digest
        {
            return Err(Error::invalid("output contents changed during comparison"));
        }
        self.checked_dir()?;
        if written.nlink() != 1 || !Stamp::from_metadata(&written).matches(temp.path()) {
            temp.into_closed_path()?;
            return Err(Error::invalid("staged output changed"));
        }
        if let Some(stamp) = expected {
            if !stamp.matches(&self.path) {
                return Err(Error::invalid("output changed before publication"));
            }
            temp.persist(&self.path)
        } else {
            temp.persist_new(&self.path)
        }
    }

    pub(crate) fn publish(&self, bytes: &[u8]) -> Result<()> {
        self.stage(|file| file.write_all(bytes).map_err(|e| Error::io("write output", &self.path, e)))
    }

    pub(super) fn diff(&self, opts: &Options, raw: &[u8], patch: &[u8]) -> Result<()> {
        if opts.line_prefix.is_empty() && patch.is_empty() {
            return self.publish(raw);
        }
        self.stage(|file| {
            opts.write_output(file, raw)?;
            opts.write_output(file, patch)
        })
    }
}
