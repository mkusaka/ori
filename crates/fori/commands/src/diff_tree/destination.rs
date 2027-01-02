//! Bind output before reading stdin or running drivers. Publish only complete output.
use super::Context;
use crate::prune_packed::Stamp;
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, RepoPath, Result, Sha256, TempFile};
use fori_repo::Repository;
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
fn fingerprint(path: &Path, meta: &Metadata, mut capture: Option<&mut Vec<u8>>) -> Result<Id<Sha256>> {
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
        if let Some(bytes) = &mut capture {
            bytes.extend_from_slice(&buf[..n]);
        }
    }
    fori_core::close(file).map_err(|e| Error::io("close output", path, e))?;
    if !stamp.matches(path) {
        return Err(Error::invalid("output changed during comparison"));
    }
    Ok(digest.finish())
}

fn protect(repo: Option<&Repository>, path: &Path) -> Result<()> {
    RepoPath::new(path.as_os_str().as_bytes().strip_prefix(b"/").unwrap_or_default())?;
    if let Some(repo) = repo {
        let layout = &repo.layout;
        let (refs, shared) = layout.ref_dirs();
        if path.starts_with(&layout.index_file)
            || [layout.git_dir.as_path(), &layout.common_dir, &layout.objects_dir, refs, shared]
                .iter()
                .any(|root| path.starts_with(root))
        {
            return Err(Error::invalid("output overlaps repository metadata"));
        }
    }
    Ok(())
}

/// Bind the nearest existing ancestor without creating directories during preflight.
pub(crate) struct OutputDirectory {
    requested: PathBuf,
    root: PathBuf,
    parent: (u64, u64),
    tail: PathBuf,
}

impl OutputDirectory {
    pub(crate) fn prepare(ctx: &Context<'_>, path: &Path) -> Result<Self> {
        Self::bind(Some(&ctx.repo), path)
    }

    pub(crate) fn bind(repo: Option<&Repository>, path: &Path) -> Result<Self> {
        let mut requested = path;
        while !requested.try_exists().map_err(|e| Error::io("stat output directory", requested, e))? {
            requested = requested.parent().ok_or_else(|| Error::invalid("missing output ancestor"))?;
        }
        let root = requested.canonicalize().map_err(|e| Error::io("resolve output directory", requested, e))?;
        let parent = directory(&root)?;
        let tail = path.strip_prefix(requested).map_err(|_| Error::invalid("invalid output directory"))?;
        if !tail.as_os_str().is_empty() {
            protect(repo, &root.join(tail))?;
        }
        Ok(Self { requested: requested.to_owned(), root, parent, tail: tail.to_owned() })
    }

    pub(crate) fn initially_missing(&self) -> bool {
        !self.tail.as_os_str().is_empty()
    }

    pub(crate) fn checked_root(&self) -> Result<&Path> {
        if directory(&self.root)? != self.parent || directory(&self.requested)? != self.parent {
            return Err(Error::invalid("output directory changed"));
        }
        Ok(&self.root)
    }

    pub(crate) fn numbered(&self, repo: Option<&Repository>, name: &str) -> Result<PathBuf> {
        let target = self.checked_root()?.join(name);
        protect(repo, &target)?;
        Ok(target)
    }

    pub(crate) fn create(&mut self) -> Result<()> {
        self.checked_root()?;
        if !self.initially_missing() {
            return Ok(());
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        let mut dir = fs::File::from(
            rustix::fs::open(&self.root, flags, rustix::fs::Mode::empty())
                .map_err(|e| Error::io("open output directory", &self.root, e.into()))?,
        );
        if identity(&dir.metadata().map_err(crate::output_error)?) != self.parent {
            return Err(Error::invalid("output directory changed"));
        }
        for part in self.tail.components() {
            let name = part.as_os_str();
            rustix::fs::mkdirat(&dir, name, rustix::fs::Mode::from_raw_mode(0o777))
                .map_err(|e| Error::io("create output directory", name, e.into()))?;
            dir = fs::File::from(
                rustix::fs::openat(&dir, name, flags, rustix::fs::Mode::empty())
                    .map_err(|e| Error::io("open output directory", name, e.into()))?,
            );
        }
        self.parent = identity(&dir.metadata().map_err(crate::output_error)?);
        if directory(&self.requested.join(&self.tail))? != self.parent {
            return Err(Error::invalid("output directory changed"));
        }
        Ok(())
    }

    pub(crate) fn check(&self, dest: &Destination) -> Result<()> {
        if dest.parent != self.parent || self.initially_missing() && dest.original.is_some() {
            return Err(Error::invalid("patch output changed"));
        }
        dest.check().map(drop)
    }
}

pub(super) struct Outputs {
    earlier: Option<Destination>,
    last: Destination,
}

impl Outputs {
    // Required values have already been bound by options::arguments.
    pub(super) fn extract<'a>(
        ctx: Option<&Context<'_>>,
        cwd: &Path,
        args: &'a [OsString],
    ) -> Result<(Cow<'a, [OsString]>, Option<Self>)> {
        let mut outputs = args
            .iter()
            .take_while(|a| !super::options::ends_options(a))
            .enumerate()
            .filter_map(|(i, arg)| arg.as_bytes().strip_prefix(b"--output=").map(|name| (i, name)));
        let Some((index, mut name)) = outputs.next() else { return Ok((Cow::Borrowed(args), None)) };
        let mut earlier = None;
        let mut indexes = vec![index];
        for (i, other) in outputs {
            if other != name {
                // shortcut: Stage at most two distinct outputs; use a bounded publication plan before accepting more.
                if earlier.is_some_and(|previous| previous != other) {
                    return Err(Error::unsupported("more than two distinct diff output files"));
                }
                earlier = Some(name);
                name = other;
            }
            indexes.push(i);
        }
        let mut filtered = args.to_vec();
        for i in indexes.into_iter().rev() {
            filtered.remove(i);
        }
        let last = Destination::prepare(ctx, cwd, name)?;
        let earlier =
            earlier.map(|name| Destination::prepare(ctx, cwd, name)).transpose()?.filter(|out| out.path != last.path);
        if earlier.as_ref().is_some_and(|out| {
            let a = out.path.file_name().unwrap_or_default().as_bytes();
            let b = last.path.file_name().unwrap_or_default().as_bytes();
            out.parent == last.parent && (!a.is_ascii() || !b.is_ascii() || a.eq_ignore_ascii_case(b))
        }) {
            return Err(Error::unsupported("possible aliases among diff output files"));
        }
        Ok((Cow::Owned(filtered), Some(Self { earlier, last })))
    }

    pub(super) fn check_input(&self, path: &Path) -> Result<()> {
        if let Some(earlier) = &self.earlier {
            earlier.check_input(path)?;
        }
        self.last.check_input(path)
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> Result<()> {
        if let Some(earlier) = &self.earlier {
            earlier.publish_pair(b"", &self.last, bytes)
        } else {
            self.last.publish(bytes)
        }
    }

    pub(super) fn publish_with(&self, write: impl FnOnce(&mut TempFile) -> Result<()>) -> Result<()> {
        let Some(earlier) = &self.earlier else { return self.last.publish_with(write) };
        earlier.publish_pair_with(b"", &self.last, write)
    }
}

impl Destination {
    pub(crate) fn prepare(ctx: Option<&Context<'_>>, cwd: &Path, name: &[u8]) -> Result<Self> {
        Self::for_repo(ctx.map(|ctx| &ctx.repo), cwd, name)
    }

    pub(crate) fn for_repo(repo: Option<&Repository>, cwd: &Path, name: &[u8]) -> Result<Self> {
        Self::bind(repo, cwd, name, None)
    }

    pub(crate) fn for_edit(
        repo: Option<&Repository>,
        cwd: &Path,
        name: &[u8],
        meta: &Metadata,
        bytes: &mut Vec<u8>,
    ) -> Result<Self> {
        Self::bind(repo, cwd, name, Some((Stamp::from_metadata(meta), bytes)))
    }

    fn bind(repo: Option<&Repository>, cwd: &Path, name: &[u8], edit: Option<(Stamp, &mut Vec<u8>)>) -> Result<Self> {
        if name.is_empty() || name.ends_with(b"/") || name.ends_with(b"/.") {
            return Err(Error::invalid("expected output filename"));
        }
        let requested = cwd.join(OsStr::from_bytes(name));
        let leaf = requested.file_name().ok_or_else(|| Error::invalid("missing output filename"))?;
        let requested_dir = requested.parent().ok_or_else(|| Error::invalid("missing output directory"))?;
        let dir = requested_dir.canonicalize().map_err(|e| Error::io("resolve output directory", requested_dir, e))?;
        let path = dir.join(leaf);
        // Commit hooks edit the existing message, never an arbitrary metadata file.
        let message = edit.is_some()
            && repo.is_some_and(|r| dir == r.layout.git_dir)
            && matches!(leaf.as_bytes(), b"COMMIT_EDITMSG" | b"MERGE_MSG" | b"TAG_EDITMSG" | b"NOTES_EDITMSG");
        if !message {
            protect(repo, &path)?;
        }
        let parent = directory(&dir)?;
        let original = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0 => {
                if let Some((expected, _)) = &edit
                    && *expected != Stamp::from_metadata(&meta)
                {
                    return Err(Error::invalid("input changed before editing"));
                }
                if let (Some(_), Some(repo)) = (&edit, repo) {
                    match repo.layout.index_file.metadata() {
                        Ok(index) if identity(&index) == identity(&meta) => {
                            return Err(Error::invalid("cannot edit the index"));
                        }
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                            return Err(Error::io("stat index", &repo.layout.index_file, e));
                        }
                        _ => (),
                    }
                }
                let digest = fingerprint(&path, &meta, edit.map(|(_, data)| data))?;
                Some((meta, digest))
            }
            Ok(_) => return Err(Error::invalid("expected unshared regular output file")),
            Err(e) if edit.is_none() && e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io("stat output", &path, e)),
        };
        Ok(Self { path, requested_dir: requested_dir.to_owned(), parent, original })
    }

    pub(crate) fn distinct(&self, other: &Self) -> Result<()> {
        if self.path == other.path
            || matches!((&self.original, &other.original),
            (Some((a, _)), Some((b, _))) if identity(a) == identity(b))
        {
            return Err(Error::invalid("output files must be distinct"));
        }
        Ok(())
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

    fn check(&self) -> Result<&Path> {
        let dir = self.checked_dir()?;
        let expected = self.original.as_ref().map(|(meta, _)| Stamp::from_metadata(meta));
        if Stamp::get(&self.path)? != expected {
            return Err(Error::invalid("output changed during comparison"));
        }
        Ok(dir)
    }

    fn stage(&self, write: impl FnOnce(&mut TempFile) -> Result<()>) -> Result<(TempFile, Stamp)> {
        let dir = self.check()?;
        let mode = if self.original.is_some() { FileMode::Private } else { FileMode::Normal };
        let mut temp = TempFile::new(dir, mode)?;
        write(&mut temp)?;
        if let Some((meta, _)) = &self.original {
            temp.file().set_permissions(meta.permissions()).map_err(|e| Error::io("chmod output", &self.path, e))?;
        }
        let written = temp.file().metadata().map_err(crate::output_error)?;
        self.verify()?;
        if written.nlink() != 1 {
            temp.into_closed_path()?;
            return Err(Error::invalid("shared staged output"));
        }
        Ok((temp, Stamp::from_metadata(&written)))
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.check()?;
        if let Some((meta, digest)) = &self.original
            && fingerprint(&self.path, meta, None)? != *digest
        {
            return Err(Error::invalid("output contents changed during comparison"));
        }
        Ok(())
    }

    fn install(&self, (temp, written): (TempFile, Stamp)) -> Result<()> {
        if !written.matches(temp.path()) {
            temp.into_closed_path()?;
            return Err(Error::invalid("staged output changed"));
        }
        self.check()?;
        if self.original.is_some() { temp.persist(&self.path) } else { temp.persist_new(&self.path) }
    }

    fn draft(&self, bytes: &[u8]) -> Result<(TempFile, Stamp)> {
        self.stage(|file| file.write_all(bytes).map_err(|e| Error::io("write output", &self.path, e)))
    }

    pub(crate) fn publish(&self, bytes: &[u8]) -> Result<()> {
        self.install(self.draft(bytes)?)
    }

    pub(crate) fn publish_pair(&self, bytes: &[u8], other: &Self, second: &[u8]) -> Result<()> {
        self.publish_pair_with(bytes, other, |file| {
            file.write_all(second).map_err(|e| Error::io("write output", &other.path, e))
        })
    }

    fn publish_pair_with(
        &self,
        bytes: &[u8],
        other: &Self,
        write: impl FnOnce(&mut TempFile) -> Result<()>,
    ) -> Result<()> {
        // A known conflict or failed write on either side must not expose the first file.
        other.check()?;
        let first = self.draft(bytes)?;
        let last = other.stage(write)?;
        other.check()?;
        self.install(first)?;
        other.install(last)
    }

    pub(crate) fn publish_with(&self, write: impl FnOnce(&mut TempFile) -> Result<()>) -> Result<()> {
        self.install(self.stage(write)?)
    }
}
