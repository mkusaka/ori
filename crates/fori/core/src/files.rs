mod ownership;
#[cfg(test)]
mod private_release;
use crate::{Error, Reason, Result};
use signal_hook::{
    consts::signal::{SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM},
    iterator::Signals,
    low_level,
};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

/// Open a regular file without following a substituted symlink or waiting for a FIFO writer.
pub fn open_regular(path: &Path) -> io::Result<(File, fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(open(path, flags, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a regular file"));
    }
    Ok((file, meta))
}

/// Compare a receipt without copying it to the heap; also require exact EOF.
pub fn matches_bytes(mut source: impl io::Read, expected: &[u8]) -> io::Result<bool> {
    let mut buf = [0; 8192];
    for chunk in expected.chunks(buf.len()) {
        let part = &mut buf[..chunk.len()];
        match source.read_exact(part) {
            Ok(()) if part == chunk => (),
            Ok(()) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(err) => return Err(err),
        }
    }
    match source.read_exact(&mut [0]) {
        Ok(()) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(true),
        Err(err) => Err(err),
    }
}

/// Compare a closed draft with its encoded bytes, without following a replacement or reading past the expected size.
pub fn verify_file(path: &Path, expected: &fs::Metadata, bytes: &[u8]) -> Result<()> {
    pin_verified_file(path, expected, bytes).map(drop)
}

// Linking or renaming can change ctime and the link count, but not these fields.
fn publication_stamp(m: &fs::Metadata) -> (u64, u64, u32, u64, i64, i64) {
    (m.dev(), m.ino(), m.mode(), m.len(), m.mtime(), m.mtime_nsec())
}

/// Keep the verified inode alive across publication so a replacement cannot reuse its number.
/// The read-only descriptor is positioned at the end of the verified bytes.
pub fn pin_verified_file(path: &Path, expected: &fs::Metadata, bytes: &[u8]) -> Result<File> {
    use std::io::Read;

    let inspect = |e| Error::io("verify draft", path, e);
    let changed = || Error::invalid(format!("{} changed during publication", path.display()));
    if !expected.is_file() {
        return Err(changed());
    }
    let (mut file, start) = open_regular(path).map_err(inspect)?;
    if start.len() != bytes.len() as u64 || publication_stamp(&start) != publication_stamp(expected) {
        return Err(changed());
    }
    let mut buf = [0; 16384];
    for chunk in bytes.chunks(buf.len()) {
        file.read_exact(&mut buf[..chunk.len()]).map_err(inspect)?;
        if &buf[..chunk.len()] != chunk {
            return Err(changed());
        }
    }
    // Linking or renaming a draft can change ctime before verification, but not during it.
    let end = path.symlink_metadata().map_err(inspect)?;
    if publication_stamp(&end) != publication_stamp(&start)
        || (end.ctime(), end.ctime_nsec()) != (start.ctime(), start.ctime_nsec())
    {
        return Err(changed());
    }
    Ok(file)
}

/// Separate opening from enumeration so only an absent directory at open
/// can be treated as empty. Discard partial results if visiting fails.
pub struct Directory {
    #[cfg(target_os = "linux")]
    file: File,
    #[cfg(not(target_os = "linux"))]
    entries: fs::ReadDir,
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Mode, OFlags, open};
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
            Ok(Self { file: open(path, flags, Mode::empty())?.into() })
        }
        #[cfg(not(target_os = "linux"))]
        Ok(Self { entries: fs::read_dir(path)? })
    }

    /// Linux names borrow the directory buffer. Other platforms already
    /// own each name, so a collector can keep it without a second copy.
    pub fn visit(self, mut emit: impl FnMut(std::borrow::Cow<'_, std::ffi::OsStr>)) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut buffer = [std::mem::MaybeUninit::uninit(); 8192];
            let mut entries = rustix::fs::RawDir::new(&self.file, &mut buffer);
            while let Some(entry) = entries.next() {
                let entry = entry?;
                let bytes = entry.file_name().to_bytes();
                if !matches!(bytes, b"." | b"..") {
                    emit(std::borrow::Cow::Borrowed(std::ffi::OsStr::from_bytes(bytes)));
                }
            }
            // ReadDir's destructor asserts on closedir EIO instead of returning it.
            crate::close(self.file)
        }
        #[cfg(not(target_os = "linux"))]
        {
            for entry in self.entries {
                emit(std::borrow::Cow::Owned(entry?.file_name()));
            }
            Ok(())
        }
    }
}

/// Finish the directory read before a migration can publish its next step.
pub fn directory_names(path: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    Directory::open(path)?.visit(|name| names.push(name.into_owned()))?;
    Ok(names)
}

#[derive(Debug, Clone, Copy)]
pub enum FileMode {
    Normal,
    Private,
    ReadOnly,
    Custom(u32),
}

impl From<u32> for FileMode {
    fn from(bits: u32) -> Self {
        Self::Custom(bits)
    }
}

impl FileMode {
    fn bits(self) -> u32 {
        match self {
            Self::Normal => 0o666,
            Self::Private => 0o600,
            Self::ReadOnly => 0o444,
            Self::Custom(bits) => bits,
        }
    }
}

// Hold this mutex across creation and publication, never across writes or child calls.
static LIVE: LazyLock<Mutex<HashMap<u64, OwnedFile>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
// Keep ordinary admin moves recoverable without pinning a whole ref transaction.
const PIN_LIMIT: usize = 8;

struct Parent {
    pin: Option<File>,
    id: (u64, u64),
}

pub fn open_parent(path: &Path) -> io::Result<File> {
    open_directory(path, rustix::fs::OFlags::empty())
}

pub fn open_parent_nofollow(path: &Path) -> io::Result<File> {
    open_directory(path, rustix::fs::OFlags::NOFOLLOW)
}

fn open_directory(path: &Path, flags: rustix::fs::OFlags) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    // Creating and removing a name requires search permission, not a directory listing.
    #[cfg(target_os = "macos")]
    let search = OFlags::from_bits_retain(nix::libc::O_SEARCH as _);
    #[cfg(not(target_os = "macos"))]
    let search = OFlags::PATH;
    Ok(open(path, search | flags | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?.into())
}

fn identity(meta: fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

struct OwnedFile {
    path: Arc<Path>,
    parent: Option<Parent>,
    id: (u64, u64),
    editable: bool,
    sealed: Option<Box<fs::Metadata>>,
}

impl OwnedFile {
    fn fresh(stat: &fs::Metadata) -> bool {
        stat.len() == 0 && stat.nlink() == 1
    }

    // A second observation after a failed stat is for guarded cleanup only.
    fn cleanup_failed_creation(path: &Path, parent: Option<Parent>, file: &File) {
        if let Ok(stat) = file.metadata()
            && Self::fresh(&stat)
        {
            Self {
                path: path.into(),
                parent,
                id: (stat.dev(), stat.ino()),
                editable: false,
                sealed: Some(Box::new(stat)),
            }
            .cleanup();
        }
    }

    fn moved(&self) -> bool {
        let Some(parent) = &self.parent else { return false };
        !self.path.parent().is_some_and(|p| fs::metadata(p).is_ok_and(|m| identity(m) == parent.id))
    }

    fn edited_index(&self) -> Result<fs::Metadata> {
        let stat = self.path.symlink_metadata().map_err(|e| Error::io("inspect edited index", &self.path, e))?;
        if !stat.is_file() || stat.nlink() != 1 || self.moved() {
            return Err(Error::invalid("expected a private regular index"));
        }
        Ok(stat)
    }

    fn check_version(&self, version: (u32, u64, u64, i64, i64, i64, i64)) -> io::Result<()> {
        if let Some(s) = &self.sealed
            && version != (s.mode(), s.nlink(), s.len(), s.mtime(), s.mtime_nsec(), s.ctime(), s.ctime_nsec())
        {
            return Err(io::Error::other("file changed after editing; leaving it in place"));
        }
        Ok(())
    }

    fn check_identity(&self) -> io::Result<fs::Metadata> {
        let inspect = || self.path.symlink_metadata();
        let stat =
            ownership::inspect(inspect(), |e| e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()), inspect)?;
        self.check_version((
            stat.mode(),
            stat.nlink(),
            stat.len(),
            stat.mtime(),
            stat.mtime_nsec(),
            stat.ctime(),
            stat.ctime_nsec(),
        ))?;
        if self.editable && (!stat.is_file() || stat.nlink() != 1) {
            return Err(io::Error::other("expected a private regular index"));
        }
        if (stat.dev(), stat.ino()) != self.id {
            return Err(io::Error::other("file was replaced; leaving it in place"));
        }
        Ok(stat)
    }

    fn failed_install(mut self, before: fs::Metadata, error: Error) -> Error {
        // Callers may accept EEXIST after verifying a peer's output, but not a failed draft release.
        self.sealed = Some(Box::new(before));
        match self.unlink() {
            Ok(()) => error,
            Err(cleanup) => Error::io("unlink", &self.path, io::Error::other(format!("{cleanup}; {error}"))),
        }
    }

    fn unlink(&self) -> io::Result<()> {
        let Some(parent) = &self.parent else {
            self.check_identity()?;
            return fs::remove_file(&self.path);
        };
        let reopened;
        let dir = match &parent.pin {
            Some(dir) => dir,
            None => {
                reopened = open_parent(self.path.parent().ok_or_else(|| io::Error::other("missing lock directory"))?)?;
                if identity(reopened.metadata()?) != parent.id {
                    return Err(io::Error::other("lock directory moved; lock retained"));
                }
                &reopened
            }
        };
        let leaf = self.path.file_name().ok_or_else(|| io::Error::other("missing lock name"))?;
        self.check_at(dir, leaf)?;
        Self::remove_at(dir, leaf)
    }

    fn remove_at(dir: &File, leaf: &std::ffi::OsStr) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(dir, leaf, rustix::fs::AtFlags::empty())?)
    }

    fn check_at(&self, dir: &File, leaf: &std::ffi::OsStr) -> io::Result<()> {
        use rustix::fs::{AtFlags, statat};
        let inspect = || statat(dir, leaf, AtFlags::SYMLINK_NOFOLLOW);
        let stat = ownership::inspect(inspect(), |e| *e == rustix::io::Errno::IO, inspect)?;
        // Vetoes and signals can reach cleanup before the editor's result is sealed.
        if self.editable
            && (stat.st_nlink != 1
                || rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::RegularFile)
        {
            return Err(io::Error::other("expected a private regular index; leaving it in place"));
        }
        self.check_version((
            stat.st_mode as _,
            stat.st_nlink as _,
            stat.st_size as _,
            stat.st_mtime as _,
            stat.st_mtime_nsec as _,
            stat.st_ctime as _,
            stat.st_ctime_nsec as _,
        ))?;
        let original = ownership::same(i128::from(stat.st_dev), stat.st_ino, self.id);
        if !ownership::may_unlink(original, self.editable, || self.moved()) {
            return Err(io::Error::other("file was replaced; leaving it in place"));
        }
        Ok(())
    }

    fn release_private(
        &mut self,
        descriptor: &File,
        mut unlink: impl FnMut(&File, &std::ffi::OsStr) -> io::Result<()>,
    ) -> io::Result<()> {
        let stamp = descriptor.metadata()?;
        if self.editable || !stamp.is_file() || (stamp.dev(), stamp.ino()) != self.id {
            return Err(io::Error::other("private draft descriptor changed"));
        }
        // Ordinary temporary files do not reserve a parent descriptor. Pin one
        // only for this release, including a possible second unlinkat.
        let parent = self.path.parent().ok_or_else(|| io::Error::other("missing draft directory"))?;
        let leaf = self.path.file_name().ok_or_else(|| io::Error::other("missing draft name"))?;
        let dir = open_parent(parent)?;
        let id = identity(dir.metadata()?);
        if self.parent.as_ref().is_some_and(|p| p.id != id) {
            return Err(io::Error::other("private draft directory changed"));
        }
        self.sealed = Some(Box::new(stamp));
        self.check_at(&dir, leaf)?;
        let first = unlink(&dir, leaf);
        if first.as_ref().is_err_and(retryable_unlink)
            && fs::metadata(parent).is_ok_and(|m| identity(m) == id)
            && self.check_at(&dir, leaf).is_ok()
        {
            // Cleanup cannot turn the original failure into a successful write.
            let _ = unlink(&dir, leaf);
        }
        first
    }

    fn cleanup(&self) {
        let result = retry_checked_unlink(|| self.unlink());
        if let Err(e) = result
            && (e.kind() != io::ErrorKind::NotFound || self.moved())
        {
            let _ = writeln!(io::stderr(), "warning: unable to remove '{}': {e}", self.path.display());
        }
    }
}

/// Retry transient cleanup once. The closure must recheck ownership before each unlink.
pub fn retry_checked_unlink(mut checked: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let result = checked();
    if result.as_ref().is_err_and(retryable_unlink) { checked() } else { result }
}

fn retryable_unlink(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(nix::libc::EIO | nix::libc::ENOSPC | nix::libc::EDQUOT | nix::libc::EACCES | nix::libc::EINTR)
    )
}

fn live() -> MutexGuard<'static, HashMap<u64, OwnedFile>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn broken_pipe() -> ! {
    terminate(SIGPIPE)
}

fn terminate(sig: i32) -> ! {
    let files = live();
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_unstable_by_key(|(id, _)| **id);
    for (_, file) in ordered.into_iter().rev() {
        file.cleanup();
    }
    let _ = low_level::emulate_default_handler(sig);
    low_level::exit(128i32.saturating_add(sig));
}

static INTERRUPT: OnceLock<Arc<AtomicUsize>> = OnceLock::new();

/// The signal handler sets this before waking the cleanup thread. In
/// particular a child may have signalled us and exited before that thread
/// was scheduled. Never hold LIVE when calling this function.
pub fn check_interrupt() {
    if let Some(flag) = INTERRUPT.get()
        && let Ok(sig) = i32::try_from(flag.load(Ordering::SeqCst))
        && sig != 0
    {
        terminate(sig);
    }
}

fn listen() -> Result<()> {
    static STARTED: OnceLock<io::Result<()>> = OnceLock::new();
    STARTED
        .get_or_init(|| {
            let watched = [SIGINT, SIGTERM, SIGHUP, SIGQUIT, SIGPIPE];
            let flag = INTERRUPT.get_or_init(|| Arc::new(AtomicUsize::new(0)));
            for sig in watched {
                signal_hook::flag::register_usize(sig, Arc::clone(flag), sig as usize)?;
            }
            let mut signals = Signals::new(watched)?;
            check_interrupt();
            std::thread::Builder::new().name("fori-cleanup".into()).spawn(move || {
                if let Some(sig) = signals.forever().next() {
                    terminate(sig);
                }
            })?;
            Ok(())
        })
        .as_ref()
        .map(|_| ())
        .map_err(|e| Error::io("start signal listener", "", io::Error::other(e.to_string())))
}

// Publication can accept a hook's replacement index; cleanup must not unlink a replacement.
#[derive(Debug)]
pub struct Guard(Arc<Path>, u64);

enum Publish {
    Replace,
    Link,
    PrivateLink,
    Exclusive,
}

impl Guard {
    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn keep(self) {
        check_interrupt();
        live().remove(&self.1);
    }

    /// Install a previously closed draft without replacing an existing destination.
    pub fn persist_new(self, to: &Path) -> Result<()> {
        self.publish(to, Publish::Link)
    }

    fn publish(&self, to: &Path, how: Publish) -> Result<()> {
        check_interrupt();
        let mut files = live();
        let std::collections::hash_map::Entry::Occupied(slot) = files.entry(self.1) else {
            return Err(Error::invalid("unregistered temporary file"));
        };
        if slot.get().moved() {
            return Err(Error::invalid(format!("lock directory moved: {}", self.path().display())));
        }
        // Sealed locks need one-step installation. A private temp instead checks
        // the newly linked generation before removing its staging name.
        let how = if matches!(how, Publish::Link) && slot.get().sealed.is_some() { Publish::Exclusive } else { how };
        if matches!(how, Publish::Exclusive) && slot.get().editable {
            return Err(Error::invalid("cannot exclusively publish an editable lock"));
        }
        let before = if matches!(how, Publish::Replace) && slot.get().editable {
            match slot.get().edited_index() {
                Ok(stat) => stat,
                Err(error) => {
                    slot.remove();
                    return Err(error);
                }
            }
        } else {
            slot.get().check_identity().map_err(|e| Error::io("check draft", &self.0, e))?
        };
        let install = match how {
            Publish::Replace => {
                // Rollback needs the registered lock if replacement fails.
                fs::rename(&self.0, to).map_err(|e| Error::io("rename to", to, e))?;
                slot.remove();
                return Ok(());
            }
            Publish::Exclusive => {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                renameat_with(CWD, self.path(), CWD, to, RenameFlags::NOREPLACE)
                    .map_err(|e| Error::io("rename to", to, e.into()))
            }
            Publish::Link | Publish::PrivateLink => fs::hard_link(&self.0, to).map_err(|e| Error::io("link", to, e)),
        };
        // Drop must not retry a failed release against a different file.
        let mut draft = slot.remove();
        if let Err(error) = install {
            return Err(draft.failed_install(before, error));
        }
        if matches!(how, Publish::PrivateLink) {
            let linked = to.symlink_metadata().map_err(|e| Error::io("inspect linked draft", to, e))?;
            if linked.nlink() != 2 || publication_stamp(&linked) != publication_stamp(&before) {
                return Err(Error::invalid(format!("{} changed during link publication", to.display())));
            }
            *draft.sealed.as_deref_mut().ok_or_else(|| Error::invalid("missing private draft seal"))? = linked;
        }
        if matches!(how, Publish::Link | Publish::PrivateLink) {
            draft.editable = false; // Our own link now shares the original inode, not a hook replacement.
            draft.unlink().map_err(|e| Error::io("unlink", &self.0, e))?;
        }
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut files = live();
        if let Some(file) = files.remove(&self.1) {
            file.cleanup();
        }
    }
}

#[derive(Debug)]
pub struct TempFile {
    guard: Guard,
    file: File,
}

impl TempFile {
    pub fn new(dir: &Path, mode: impl Into<FileMode>) -> Result<Self> {
        Self::with_suffix(dir, mode, "")
    }

    /// Reserve a unique name with a file type recognizable by an external editor.
    pub fn with_suffix(dir: &Path, mode: impl Into<FileMode>, suffix: &str) -> Result<Self> {
        if suffix.contains('/') {
            return Err(Error::invalid("temporary file suffix contains a path separator"));
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mode = mode.into();
        let absolute;
        let dir = if dir.is_absolute() {
            dir
        } else {
            absolute = std::path::absolute(dir).map_err(|e| Error::io("resolve", dir, e))?;
            &absolute
        };
        for _ in 0..128 {
            let path =
                dir.join(format!("tmp_fori_{}_{}{suffix}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match Self::create(path, mode) {
                Err(e) if matches!(e.reason(), Reason::Io{source,..} if source.kind()==io::ErrorKind::AlreadyExists) => {
                    continue;
                }
                result => return result,
            }
        }
        Err(Error::invalid("cannot find an unused temporary file name"))
    }

    /// Reserve an exact staging name exclusively. An existing file, including
    /// another writer's abandoned staging file, is never opened or removed.
    pub fn create(path: PathBuf, mode: FileMode) -> Result<Self> {
        let path = if path.is_absolute() {
            path
        } else {
            std::path::absolute(&path).map_err(|e| Error::io("resolve", &path, e))?
        };
        listen()?;
        let mut files = live();
        let (file, parent) = if path.extension().is_some_and(|ext| ext == "lock") {
            use rustix::fs::{Mode, OFlags, openat};
            let dir = path.parent().ok_or_else(|| Error::invalid("missing lock directory"))?;
            let leaf = path.file_name().ok_or_else(|| Error::invalid("missing lock name"))?;
            let parent = open_parent(dir).map_err(|e| Error::io("open lock directory", dir, e))?;
            let id = identity(parent.metadata().map_err(|e| Error::io("inspect lock directory", dir, e))?);
            let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            let file = openat(&parent, leaf, flags, Mode::from_raw_mode((mode.bits() & 0o7777) as _))
                .map_err(|e| Error::io("create", &path, e.into()))?;
            (File::from(file), Some(Parent { pin: (files.len() < PIN_LIMIT).then_some(parent), id }))
        } else {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(mode.bits())
                .open(&path)
                .map_err(|e| Error::io("create", &path, e))?;
            (file, None)
        };
        // O_EXCL reserves the name, not the contents. Do not write through a
        // peer's hard link or adopt its edit for signal or error cleanup.
        let id = match file.metadata() {
            Ok(stat) if OwnedFile::fresh(&stat) => identity(stat),
            Ok(_) => {
                drop(files);
                crate::close(file).map_err(|e| Error::io("close disputed draft", &path, e))?;
                return Err(Error::invalid(format!("new draft changed; leaving '{}' in place", path.display())));
            }
            Err(e) => {
                OwnedFile::cleanup_failed_creation(&path, parent, &file);
                drop(files);
                if let Err(close) = crate::close(file) {
                    let _ = writeln!(io::stderr(), "warning: cannot close '{}': {close}", path.display());
                }
                return Err(Error::io("stat newly created file", &path, e));
            }
        };
        // A relocated lock and a new registration can have the same original pathname.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let guard = Guard(path.into(), NEXT.fetch_add(1, Ordering::Relaxed));
        files.insert(guard.1, OwnedFile { path: guard.0.clone(), parent, id, editable: false, sealed: None });
        Ok(Self { guard, file })
    }

    pub fn path(&self) -> &Path {
        &self.guard.0
    }

    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Check delayed errors before a child reads the file, retaining cleanup on drop.
    pub fn close(mut self) -> Result<Guard> {
        self.file.flush().map_err(|e| Error::io("flush", self.path(), e))?;
        crate::close(self.file).map_err(|e| Error::io("close", &self.guard.0, e))?;
        Ok(self.guard)
    }

    /// Transfer cleanup to the owner of a private directory without renaming the file.
    pub fn into_closed_path(self) -> Result<PathBuf> {
        let guard = self.close()?;
        let path = guard.0.to_path_buf();
        guard.keep();
        Ok(path)
    }

    /// Check delayed errors before publishing data derived from this file.
    pub fn discard(self) -> Result<()> {
        self.close().map(drop)
    }

    /// Retire only this private staging name after the writer's checked close.
    /// Keep the descriptor live across a bounded cleanup retry and report the first error.
    pub fn release_private(self) -> Result<()> {
        self.release_with(OwnedFile::remove_at)
    }

    fn release_with(self, unlink: impl FnMut(&File, &std::ffi::OsStr) -> io::Result<()>) -> Result<()> {
        check_interrupt();
        let Self { guard, file } = self;
        let released = live().remove(&guard.1).ok_or_else(|| Error::invalid("unregistered private draft")).and_then(
            |mut owner| {
                owner.release_private(&file, unlink).map_err(|e| Error::io("release private draft", guard.path(), e))
            },
        );
        let closed = crate::close(file).map_err(|e| Error::io("close", guard.path(), e));
        released.and(closed)
    }

    fn seal_and_close(
        self,
        message: &'static str,
        accept: impl FnOnce(&fs::Metadata) -> bool,
    ) -> Result<(Guard, fs::Metadata)> {
        let stamp = {
            let mut files = live();
            let stamp = match self.file.metadata() {
                Ok(stamp) => stamp,
                Err(cause) => {
                    // Still check the writer's close. Cleanup compares the
                    // identity recorded at creation before removing the name.
                    drop(files);
                    let error = Error::io("inspect draft", self.path(), cause);
                    if let Err(close) = self.close() {
                        let _ = writeln!(io::stderr(), "warning: {close}");
                    }
                    return Err(error);
                }
            };
            if stamp.nlink() != 1 || !accept(&stamp) {
                // Disarm signal and drop cleanup before even a failing close can release the writer.
                files.remove(&self.guard.1);
                drop(files);
                self.close()?;
                return Err(Error::invalid(message));
            }
            let file = files.get_mut(&self.guard.1).ok_or_else(|| Error::invalid("unregistered draft"))?;
            file.sealed = Some(Box::new(stamp.clone()));
            stamp
        };
        Ok((self.close()?, stamp))
    }

    pub fn persist(self, to: &Path) -> Result<()> {
        self.seal_and_close("expected a private draft", |_| true)?.0.publish(to, Publish::Replace)
    }

    pub fn persist_new(self, to: &Path) -> Result<()> {
        self.seal_and_close("expected a private draft", |_| true)?.0.publish(to, Publish::PrivateLink)
    }

    /// Like `persist_new`, in one step that never leaves a second name behind.
    pub fn rename_new(self, to: &Path) -> Result<()> {
        self.seal_and_close("expected a private draft", |_| true)?.0.publish(to, Publish::Exclusive)
    }
}

impl Write for TempFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Debug)]
pub struct Lock {
    target: PathBuf,
    temp: TempFile,
}

impl Lock {
    /// Git follows the final symlink for indexes but not for loose refs.
    pub fn take_index(path: &Path, mode: impl Into<FileMode>) -> Result<Self> {
        Self::take(&Self::index_target(path)?, mode)
    }

    /// Check only for a present lock. The writer must still acquire its own.
    pub fn index_lock_conflict(path: &Path) -> Option<Error> {
        let lock = Self::lock_path(&Self::index_target(path).ok()?);
        lock.symlink_metadata().ok()?;
        Some(Reason::Locked(lock).into())
    }

    fn index_target(path: &Path) -> Result<PathBuf> {
        let mut target = path.to_owned();
        for _ in 0..=5 {
            match fs::read_link(&target) {
                Ok(link) => target = target.with_file_name(link),
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => {
                    return std::path::absolute(&target).map_err(|e| Error::io("resolve", &target, e));
                }
                Err(e) => return Err(Error::io("resolve index", &target, e)),
            }
        }
        Err(Error::invalid("too many symlinks in index path"))
    }

    fn lock_path(target: &Path) -> PathBuf {
        let mut name = target.as_os_str().to_owned();
        name.push(".lock");
        name.into()
    }

    pub fn take(path: &Path, mode: impl Into<FileMode>) -> Result<Self> {
        let target = std::path::absolute(path).map_err(|e| Error::io("resolve", path, e))?;
        let temp = TempFile::create(Self::lock_path(&target), mode.into()).map_err(|e| match e.reason() {
            Reason::Io { path, source, .. } if source.kind() == io::ErrorKind::AlreadyExists => {
                Reason::Locked(path.clone()).into()
            }
            _ => e,
        })?;
        Ok(Self { target, temp })
    }

    pub fn path(&self) -> &Path {
        self.temp.path()
    }

    pub fn file_mut(&mut self) -> &mut File {
        self.temp.file_mut()
    }

    pub fn file(&self) -> &File {
        self.temp.file()
    }

    pub fn close(self) -> Result<ClosedLock> {
        Ok(ClosedLock { target: self.target, guard: self.temp.close()? })
    }

    /// Protect an empty reservation during a blocking read. Repeated checks must
    /// match the first generation. After writing, verify the bytes and close_sealed.
    pub fn protect_empty(&self) -> Result<()> {
        let mut files = live();
        let id = self.temp.guard.1;
        // A failed stat proves nothing about another writer: stay armed, and
        // let cleanup compare the identity before it removes the name.
        let inspect = |e| Error::io("check empty reservation", self.path(), e);
        let stamp = self.file().metadata().map_err(inspect)?;
        if !OwnedFile::fresh(&stamp) {
            // Another writer's edit. Disarm before releasing LIVE.
            files.remove(&id);
            return Err(Error::invalid(format!("expected an empty private lock at '{}'", self.path().display())));
        }
        let owner = files.get_mut(&id).ok_or_else(|| Error::invalid("unregistered lock"))?;
        owner.sealed.get_or_insert_with(|| Box::new(stamp));
        owner.check_identity().map_err(inspect)?;
        Ok(())
    }

    /// Return a protected reservation to ordinary writer cleanup immediately before writing.
    pub fn resume_empty(&self) -> Result<()> {
        let mut files = live();
        // After a failed stat the name stays armed: cleanup compares the
        // protected generation before it removes anything.
        let owner = files.get_mut(&self.temp.guard.1).ok_or_else(|| Error::invalid("unregistered lock"))?;
        let inspect = |e| Error::io("resume empty reservation", self.path(), e);
        let meta = self.file().metadata().map_err(inspect)?;
        let disputed = owner.sealed.is_none() || !OwnedFile::fresh(&meta) || identity(meta) != owner.id;
        // A directory that cannot be checked is refused, but is no dispute.
        if disputed || owner.moved() {
            if disputed {
                files.remove(&self.temp.guard.1);
            }
            return Err(Error::invalid("expected a protected empty reservation"));
        }
        owner.check_identity().map_err(inspect)?;
        owner.sealed = None;
        Ok(())
    }

    /// Close a disputed draft without publishing it or removing it on error or signal.
    pub fn close_disputed(self) -> Result<()> {
        live().remove(&self.temp.guard.1);
        self.close().map(drop)
    }

    /// Protect a completed draft across a hook, including cleanup on early return.
    /// Take the generation from the writer, never from a possibly replaced pathname.
    pub fn close_sealed(self) -> Result<(ClosedLock, fs::Metadata)> {
        self.seal_and_close(false, |_| true)
    }

    /// An empty reservation must not adopt another writer's edits as its own draft.
    pub fn close_empty_sealed(self) -> Result<(ClosedLock, fs::Metadata)> {
        self.seal_and_close(true, |_| true)
    }

    /// Reject a changed writer generation before drop or signal cleanup can adopt it.
    /// The predicate runs under the cleanup mutex and must not block or take locks.
    pub fn close_sealed_if(self, accept: impl FnOnce(&fs::Metadata) -> bool) -> Result<(ClosedLock, fs::Metadata)> {
        self.seal_and_close(false, accept)
    }

    fn seal_and_close(
        self,
        empty: bool,
        accept: impl FnOnce(&fs::Metadata) -> bool,
    ) -> Result<(ClosedLock, fs::Metadata)> {
        let message = if empty { "expected an empty private lock" } else { "expected a private lock" };
        let (guard, stamp) = self.temp.seal_and_close(message, |m| (!empty || m.len() == 0) && accept(m))?;
        Ok((ClosedLock { target: self.target, guard }, stamp))
    }

    pub fn commit(self) -> Result<()> {
        // Only an explicit reseal may replace a protected reservation's generation.
        if live().get(&self.temp.guard.1).is_some_and(|file| file.sealed.is_some()) {
            return self.close()?.commit();
        }
        self.close_sealed()?.0.commit()
    }
}

impl Write for Lock {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.temp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.temp.flush()
    }
}

#[derive(Debug)]
pub struct ClosedLock {
    target: PathBuf,
    guard: Guard,
}

impl ClosedLock {
    pub fn path(&self) -> &Path {
        &self.guard.0
    }

    /// Check the writer's draft and resolve a symlinked index back to the name we locked.
    pub fn index_target(&self, path: &Path) -> Result<&Path> {
        let files = live();
        let draft = files.get(&self.guard.1).ok_or_else(|| Error::invalid("unregistered lock"))?;
        if draft.moved() || draft.editable {
            return Err(Error::invalid("unstable index lock"));
        }
        draft.check_identity().map_err(|e| Error::io("check index lock", self.path(), e))?;
        drop(files);
        if Lock::index_target(path)? != self.target {
            return Err(Error::invalid("index destination changed while locked"));
        }
        Ok(&self.target)
    }

    /// The path to hand to a hook that may atomically replace this private index.
    /// The replacement is then ours to publish or remove.
    pub fn editable_path(&self) -> &Path {
        if let Some(file) = live().get_mut(&self.guard.1)
            && file.sealed.is_none()
        {
            file.editable = true;
        }
        self.path()
    }

    /// After message hooks, only the editor's final generation may be removed.
    pub fn seal_edit(&self) -> Result<()> {
        self.seal(true)
    }

    /// A partial commit can expose a separate, private index instead of this one.
    pub fn seal_if_edited(&self) -> Result<()> {
        self.seal(false)
    }

    fn seal(&self, required: bool) -> Result<()> {
        let mut files = live();
        let file = files.get_mut(&self.guard.1).ok_or_else(|| Error::invalid("unregistered lock"))?;
        if !file.editable {
            return if required { Err(Error::invalid("lock is not editable")) } else { Ok(()) };
        }
        let stat = match file.edited_index() {
            Ok(stat) => stat,
            Err(error) => {
                // No later cleanup may reclaim a rejected edit by its original inode.
                files.remove(&self.guard.1);
                return Err(error);
            }
        };
        file.editable = false;
        file.id = (stat.dev(), stat.ino());
        file.sealed = Some(Box::new(stat));
        Ok(())
    }

    /// Check both close and cleanup when a lock guards a migration.
    pub fn unlock(self) -> Result<()> {
        let mut files = live();
        let file = files.remove(&self.guard.1).ok_or_else(|| Error::invalid("unregistered lock"))?;
        if let Err(err) = file.unlink() {
            // Retry transient errors only with another identity check.
            let _ = file.unlink();
            return Err(Error::io("unlock", self.path(), err));
        }
        Ok(())
    }

    /// Move the directory without releasing its reservation or leaving signal cleanup at the old path.
    pub fn move_parent(&mut self, destination: &Path) -> Result<()> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        let parent = self.target.parent().ok_or_else(|| Error::invalid("missing lock parent"))?;
        let destination = std::path::absolute(destination).map_err(|e| Error::io("resolve", destination, e))?;
        let target = destination.join(self.target.file_name().ok_or_else(|| Error::invalid("missing target"))?);
        let lock = destination.join(self.path().file_name().ok_or_else(|| Error::invalid("missing lock"))?);
        check_interrupt();
        let mut files = live();
        let file = files.get_mut(&self.guard.1).ok_or_else(|| Error::invalid("unregistered lock"))?;
        if file.moved() {
            return Err(Error::invalid("lock directory moved"));
        }
        if file.editable {
            return Err(Error::invalid("cannot relocate editable lock"));
        }
        file.check_identity().map_err(|e| Error::io("verify lock", self.path(), e))?;
        renameat_with(CWD, parent, CWD, &destination, RenameFlags::NOREPLACE)
            .map_err(|e| Error::io("relocate", parent, e.into()))?;
        file.path = lock.into();
        self.guard.0 = Arc::clone(&file.path);
        self.target = target;
        Ok(())
    }

    /// The containing registration was removed with its lock. The same path
    /// may already belong to a different registration.
    pub fn parent_removed(self) {
        live().remove(&self.guard.1);
    }

    pub fn commit(self) -> Result<()> {
        self.guard.publish(&self.target, Publish::Replace)
    }

    /// Install and release the reservation in one rename, without replacing a peer.
    pub fn commit_new(self) -> Result<()> {
        self.guard.publish(&self.target, Publish::Exclusive)
    }

    /// Install the locked draft only if the destination is still absent.
    pub fn persist_new(self) -> Result<()> {
        self.guard.persist_new(&self.target)
    }

    /// On rename failure the lock must still exclude writers during rollback.
    pub fn commit_or_rollback(self, rollback: impl FnOnce() -> Result<()>) -> Result<()> {
        self.commit_or_restore(|_| rollback())
    }

    /// A failed publication may need to move the locked parent back as well.
    pub fn commit_or_restore(mut self, rollback: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.guard.publish(&self.target, Publish::Replace).inspect_err(|_| {
            // Release the registry before rollback takes other locks.
            let owned = live().get(&self.guard.1).is_some_and(|f| !f.moved() && f.check_identity().is_ok());
            if !owned {
                eprintln!("warning: cannot verify lock '{}'; skipping rollback", self.path().display());
                return;
            }
            if let Err(error) = rollback(&mut self) {
                eprintln!("warning: rollback failed: {error}");
            }
        })
    }
}
