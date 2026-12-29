use crate::{Error, Reason, Result};
use signal_hook::{
    consts::signal::{SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM},
    iterator::Signals,
    low_level,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Finish the directory read before a migration can publish its next step.
/// On Linux, ReadDir's destructor asserts on closedir EIO instead of returning it.
#[cfg(target_os = "linux")]
pub fn directory_names(path: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    use rustix::fs::{Mode, OFlags, RawDir, open};
    use std::os::unix::ffi::OsStrExt;

    let file = File::from(open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?);
    let mut buffer = [std::mem::MaybeUninit::uninit(); 8192];
    let mut entries = RawDir::new(&file, &mut buffer);
    let mut names = Vec::new();
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let bytes = entry.file_name().to_bytes();
        if !matches!(bytes, b"." | b"..") {
            names.push(std::ffi::OsStr::from_bytes(bytes).to_owned());
        }
    }
    crate::close(file)?;
    Ok(names)
}

#[cfg(not(target_os = "linux"))]
pub fn directory_names(path: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    fs::read_dir(path)?.map(|entry| entry.map(|e| e.file_name())).collect()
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
static LIVE: Mutex<Vec<OwnedFile>> = Mutex::new(Vec::new());

struct OwnedFile {
    path: Arc<Path>,
    dev: u64,
    ino: u64,
    editable: bool,
}

impl OwnedFile {
    fn unlink(&self) -> io::Result<()> {
        let stat = self.path.symlink_metadata()?;
        if !self.editable && (stat.dev(), stat.ino()) != (self.dev, self.ino) {
            return Err(io::Error::other("file was replaced; leaving it in place"));
        }
        fs::remove_file(&self.path)
    }

    fn cleanup(&self) {
        if let Err(e) = self.unlink()
            && e.kind() != io::ErrorKind::NotFound
        {
            let _ = writeln!(io::stderr(), "warning: unable to remove '{}': {e}", self.path.display());
        }
    }
}

fn live() -> MutexGuard<'static, Vec<OwnedFile>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn broken_pipe() -> ! {
    terminate(SIGPIPE)
}

fn terminate(sig: i32) -> ! {
    let files = live();
    for file in files.iter().rev() {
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
pub struct Guard(Arc<Path>);

impl Guard {
    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn keep(self) {
        check_interrupt();
        live().retain(|file| !Arc::ptr_eq(&file.path, &self.0));
    }

    fn publish(&self, to: &Path, new: bool) -> Result<()> {
        check_interrupt();
        let mut files = live();
        let slot = files
            .iter()
            .position(|f| Arc::ptr_eq(&f.path, &self.0))
            .ok_or_else(|| Error::invalid("unregistered temporary file"))?;
        if new {
            fs::hard_link(&self.0, to).map_err(|e| Error::io("link", to, e))?;
            // The caller reports this failure; Drop must not retry against a different file.
            files.swap_remove(slot).unlink().map_err(|e| Error::io("unlink", &self.0, e))?;
        } else {
            fs::rename(&self.0, to).map_err(|e| Error::io("rename to", to, e))?;
            files.swap_remove(slot);
        }
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut files = live();
        if let Some(i) = files.iter().position(|f| Arc::ptr_eq(&f.path, &self.0)) {
            files.swap_remove(i).cleanup();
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
            let path = dir.join(format!("tmp_fori_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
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
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(mode.bits())
            .open(&path)
            .map_err(|e| Error::io("create", &path, e))?;
        let stat = file.metadata().map_err(|e| Error::io("stat newly created file", &path, e))?;
        let guard = Guard(path.into());
        files.push(OwnedFile { path: guard.0.clone(), dev: stat.dev(), ino: stat.ino(), editable: false });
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

    pub fn persist(self, to: &Path) -> Result<()> {
        self.close()?.publish(to, false)
    }

    pub fn persist_new(self, to: &Path) -> Result<()> {
        self.close()?.publish(to, true)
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
        let mut target = path.to_owned();
        for _ in 0..=5 {
            match fs::read_link(&target) {
                Ok(link) => target = target.with_file_name(link),
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput) => {
                    return Self::take(&target, mode);
                }
                Err(e) => return Err(Error::io("resolve index", &target, e)),
            }
        }
        Err(Error::invalid("too many symlinks in index path"))
    }

    pub fn take(path: &Path, mode: impl Into<FileMode>) -> Result<Self> {
        let target = std::path::absolute(path).map_err(|e| Error::io("resolve", path, e))?;
        let mut name = target.as_os_str().to_owned();
        name.push(".lock");
        let temp = TempFile::create(name.into(), mode.into()).map_err(|e| match e.reason() {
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

    pub fn commit(self) -> Result<()> {
        self.close()?.commit()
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

    /// The path to hand to a hook that may atomically replace this private index.
    /// The replacement is then ours to publish or remove.
    pub fn editable_path(&self) -> &Path {
        if let Some(file) = live().iter_mut().find(|f| Arc::ptr_eq(&f.path, &self.guard.0)) {
            file.editable = true;
        }
        self.path()
    }

    /// The containing registration was removed with its lock. The same path
    /// may already belong to a different registration.
    pub fn parent_removed(self) {
        live().retain(|file| !Arc::ptr_eq(&file.path, &self.guard.0));
    }

    pub fn commit(self) -> Result<()> {
        self.guard.publish(&self.target, false)
    }

    /// On rename failure the lock must still exclude writers during rollback.
    pub fn commit_or_rollback(self, rollback: impl FnOnce() -> Result<()>) -> Result<()> {
        self.guard.publish(&self.target, false).inspect_err(|_| {
            if let Err(error) = rollback() {
                eprintln!("warning: rollback failed: {error}");
            }
        })
    }
}
