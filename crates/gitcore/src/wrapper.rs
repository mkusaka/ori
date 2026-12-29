//! Thin wrappers around system calls. Ported from wrapper.c.

#[cfg(kani)]
mod environment_proofs;
#[cfg(kani)]
pub(crate) mod proofs;
#[cfg(kani)]
use self::proofs::libc;
use crate::parse::git_env_ulong;
use crate::stdio::Stream;
use crate::trace2;
use crate::usage::{Report, b, errno, set_errno};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::CString;
use std::io::IoSlice;
use std::sync::OnceLock;

pub const MAX_IO_SIZE: usize = 8 * 1024 * 1024;

/// Converts a path to a C string, cutting at an embedded NUL as C would.
pub fn cstr(path: &[u8]) -> CString {
    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    CString::new(&path[..end]).expect("NUL bytes were removed")
}

pub fn getenv(name: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    std::env::var_os(std::ffi::OsStr::from_bytes(name.as_ref())).map(OsStringExt::into_vec)
}

/// `setenv()`. Only call while the process is single-threaded.
pub fn setenv(name: &str, value: &[u8]) {
    let (n, v) = (cstr(name.as_bytes()), cstr(value));
    // SAFETY: valid C strings; Git changes its environment before threading.
    if unsafe { libc::setenv(n.as_ptr(), v.as_ptr(), 1) } != 0 {
        die_errno!("could not setenv '{}'", name);
    }
}

/// `unsetenv()`. Only call while the process is single-threaded.
pub fn unsetenv(name: &str) {
    let n = cstr(name.as_bytes());
    // SAFETY: as for `setenv`.
    unsafe { libc::unsetenv(n.as_ptr()) };
}

/// `open()`, returning -1 and setting errno on failure. OPEN_RETURNS_EINTR,
/// which the build sets on macOS only, makes it go on after a signal.
pub fn open(path: &[u8], flags: i32, mode: u32) -> i32 {
    loop {
        let fd = open_once(path, flags, mode);
        if fd >= 0 || cfg!(not(target_os = "macos")) || errno() != libc::EINTR {
            return fd;
        }
    }
}

/// The `open()` of the system, as `fopen()` calls it.
pub fn open_once(path: &[u8], flags: i32, mode: u32) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string; mode is passed with its promoted type.
    unsafe { libc::open(p.as_ptr(), flags, mode as libc::c_uint) }
}

pub fn close(fd: i32) -> i32 {
    // SAFETY: closing a descriptor number has no memory effects.
    unsafe { libc::close(fd) }
}

/// A descriptor that is closed at the end of its scope, unless negative.
pub struct Fd(pub i32);

impl Drop for Fd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            close(self.0);
        }
    }
}

pub fn xopen(path: &[u8], flags: i32, mode: u32) -> i32 {
    loop {
        let fd = open(path, flags, mode);
        if fd >= 0 {
            return fd;
        }
        if errno() == libc::EINTR {
            continue;
        }
        const EXCL: i32 = libc::O_CREAT | libc::O_EXCL;
        if flags & EXCL == EXCL {
            die_errno!("unable to create '{}'", b(path));
        } else if flags & libc::O_RDWR == libc::O_RDWR {
            die_errno!("could not open '{}' for reading and writing", b(path));
        } else if flags & libc::O_WRONLY == libc::O_WRONLY {
            die_errno!("could not open '{}' for writing", b(path));
        }
        die_errno!("could not open '{}' for reading", b(path));
    }
}

fn handle_nonblock(fd: i32, events: i16) -> bool {
    if errno() != libc::EAGAIN {
        return false;
    }
    let mut p = libc::pollfd { fd, events, revents: 0 };
    // SAFETY: one valid pollfd; errors surface in the retried operation.
    unsafe { libc::poll(&mut p, 1, -1) };
    true
}

pub fn xread(fd: i32, buf: &mut [u8]) -> isize {
    let len = buf.len().min(MAX_IO_SIZE);
    loop {
        // SAFETY: `len` is within `buf`.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), len) };
        if n < 0 && (errno() == libc::EINTR || handle_nonblock(fd, libc::POLLIN)) {
            continue;
        }
        return n;
    }
}

pub fn xwrite(fd: i32, buf: &[u8]) -> isize {
    let len = buf.len().min(MAX_IO_SIZE);
    loop {
        // SAFETY: `len` is within `buf`.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), len) };
        if n < 0 && (errno() == libc::EINTR || handle_nonblock(fd, libc::POLLOUT)) {
            continue;
        }
        return n;
    }
}

pub fn xpread(fd: i32, buf: &mut [u8], offset: i64) -> isize {
    let len = buf.len().min(MAX_IO_SIZE);
    loop {
        // SAFETY: `len` is within `buf`.
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr().cast(), len, offset) };
        if n < 0 && matches!(errno(), libc::EAGAIN | libc::EINTR) {
            continue;
        }
        return n;
    }
}

/// Reads until `buf` is full or EOF; -1 on error.
pub fn read_in_full(fd: i32, buf: &mut [u8]) -> isize {
    let mut done = 0;
    while done < buf.len() {
        match xread(fd, &mut buf[done..]) {
            0 => break,
            n if n < 0 => return -1,
            n => done += n as usize,
        }
    }
    done as isize
}

/// Like [`read_in_full`], but a file that ends early is an error as well (EIO).
pub fn read_in_full_or_error(fd: i32, buf: &mut [u8]) -> bool {
    match read_in_full(fd, buf) {
        n if n < 0 => false,
        n if n as usize != buf.len() => {
            set_errno(libc::EIO);
            false
        }
        _ => true,
    }
}

pub fn pread_in_full(fd: i32, buf: &mut [u8], offset: i64) -> isize {
    let mut done = 0;
    while done < buf.len() {
        match xpread(fd, &mut buf[done..], offset + done as i64) {
            0 => break,
            n if n < 0 => return -1,
            n => done += n as usize,
        }
    }
    done as isize
}

/// Writes everything; false (with errno set) on error.
#[must_use]
pub fn write_in_full(fd: i32, mut buf: &[u8]) -> bool {
    while !buf.is_empty() {
        match xwrite(fd, buf) {
            0 => {
                set_errno(libc::ENOSPC);
                return false;
            }
            n if n < 0 => return false,
            n => buf = &buf[n as usize..],
        }
    }
    true
}

/// `writev()` with the first `iov` of a call within the limit of the system.
fn xwritev(fd: i32, iov: &[&[u8]]) -> isize {
    let mut allowed = MAX_IO_SIZE;
    let fits = |buf: &&&[u8]| {
        let fits = buf.len() <= allowed;
        allowed -= buf.len().min(allowed);
        fits
    };
    let vec: Vec<_> = iov.iter().take_while(fits).map(|buf| IoSlice::new(buf)).collect();
    // xwrite() deals with a first buffer that is too large.
    if let ([], Some(first)) = (&vec[..], iov.first()) {
        return xwrite(fd, first);
    }
    loop {
        // SAFETY: an IoSlice is an iovec on Unix, and the buffers outlive the call.
        let n = unsafe { libc::writev(fd, vec.as_ptr().cast(), vec.len() as i32) };
        if n < 0 && (errno() == libc::EINTR || handle_nonblock(fd, libc::POLLOUT)) {
            continue;
        }
        return n;
    }
}

/// Like [`write_in_full`], with one call for several buffers.
#[must_use]
pub fn writev_in_full(fd: i32, iov: &mut [&[u8]]) -> bool {
    let mut iov = iov;
    while !iov.is_empty() {
        let mut n = match xwritev(fd, iov) {
            0 => {
                set_errno(libc::ENOSPC);
                return false;
            }
            n if n < 0 => return false,
            n => n as usize,
        };
        while let Some(first) = iov.first_mut() {
            if n < first.len() {
                *first = &first[n..];
                break;
            }
            n -= first.len();
            iov = &mut iov[1..];
        }
    }
    true
}

/// `fopen(path, "r")`.
pub fn fopen_read(path: &[u8]) -> Option<Stream> {
    let fd = open_once(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return None;
    }
    // FREAD_READS_DIRECTORIES: reject directories at open time.
    if fstat(fd).is_some_and(|st| s_isdir(st.st_mode)) {
        close(fd);
        set_errno(libc::EISDIR);
        return None;
    }
    Some(Stream::from_fd(fd))
}

fn retry_fopen(fopen: impl Fn() -> Option<Stream>) -> Option<Stream> {
    loop {
        let fp = fopen();
        if fp.is_some() || errno() != libc::EINTR {
            return fp;
        }
    }
}

pub fn xfopen_read(path: &[u8]) -> Stream {
    retry_fopen(|| fopen_read(path)).unwrap_or_else(|| die_errno!("could not open '{}' for reading", b(path)))
}

pub(crate) fn fopen_write(path: &[u8], extra: i32) -> Option<Stream> {
    let fd = open_once(path, libc::O_WRONLY | libc::O_CREAT | extra, 0o666);
    (fd >= 0).then(|| Stream::from_fd(fd))
}

pub fn xfopen_write(path: &[u8], append: bool) -> Stream {
    retry_fopen(|| fopen_write(path, if append { libc::O_APPEND } else { libc::O_TRUNC }))
        .unwrap_or_else(|| die_errno!("could not open '{}' for writing", b(path)))
}

/// `fopen_for_writing()`: retries after unlinking a file we may not modify.
pub fn fopen_for_writing(path: &[u8]) -> Option<Stream> {
    let s = fopen_write(path, libc::O_TRUNC);
    if s.is_none() && errno() == libc::EPERM {
        if unlink(path) == 0 {
            return fopen_write(path, libc::O_TRUNC);
        }
        set_errno(libc::EPERM);
    }
    s
}

/// Warns unless the file is merely missing; true if it was missing.
pub fn warn_on_fopen_errors(path: &[u8]) -> bool {
    if is_missing_file_error(errno()) {
        return true;
    }
    warning_errno!("unable to access '{}'", b(path));
    false
}

pub fn fopen_or_warn(path: &[u8]) -> Option<Stream> {
    let s = fopen_read(path);
    if s.is_none() {
        warn_on_fopen_errors(path);
    }
    s
}

/// `fopen_or_warn()` for writing.
pub fn fopen_write_or_warn(path: &[u8], append: bool) -> Option<Stream> {
    let s = fopen_write(path, if append { libc::O_APPEND } else { libc::O_TRUNC });
    if s.is_none() {
        warn_on_fopen_errors(path);
    }
    s
}

pub fn is_missing_file_error(e: i32) -> bool {
    e == libc::ENOENT || e == libc::ENOTDIR
}

/// Fills `buf` from the system CSPRNG; false on failure.
pub fn csprng_bytes(buf: &mut [u8]) -> bool {
    // getentropy() accepts at most 256 bytes per call.
    buf.chunks_mut(256).all(|c| {
        // SAFETY: the chunk is valid for writes of its own length.
        unsafe { libc::getentropy(c.as_mut_ptr().cast(), c.len()) == 0 }
    })
}

pub fn git_rand() -> u32 {
    let mut v = [0; 4];
    if !csprng_bytes(&mut v) {
        die!("unable to get random bytes");
    }
    u32::from_ne_bytes(v)
}

fn mkdstemps(pattern: &mut Vec<u8>, suffix_len: usize, mut create: impl FnMut(&[u8]) -> i32) -> i32 {
    const LETTERS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const NUM_X: usize = 6;
    const TMP_MAX: usize = 16384;
    let Some(start) = pattern.len().checked_sub(NUM_X + suffix_len).filter(|&s| &pattern[s..s + NUM_X] == b"XXXXXX")
    else {
        set_errno(libc::EINVAL);
        return -1;
    };
    for _ in 0..TMP_MAX {
        let mut raw = [0; 8];
        if !csprng_bytes(&mut raw) {
            return error_errno!("unable to get random bytes for temporary file");
        }
        let mut v = u64::from_ne_bytes(raw);
        for c in &mut pattern[start..start + NUM_X] {
            *c = LETTERS[(v % 62) as usize];
            v /= 62;
        }
        let fd = create(pattern);
        if fd >= 0 {
            return fd;
        }
        if errno() != libc::EEXIST {
            break;
        }
    }
    pattern.clear();
    -1
}

thread_local! {
    static MAY_FAIL: Cell<bool> = const { Cell::new(false) };
}

/// Runs `reserve`, which can cope with a lack of memory.
pub fn may_run_out_of_memory<T>(reserve: impl FnOnce() -> T) -> T {
    let old = MAY_FAIL.replace(true);
    let ret = reserve();
    MAY_FAIL.set(old);
    ret
}

/// Rust aborts the process if there is no memory. As upstream, report it and
/// clean up instead. Nothing may unwind here, so that this ends the process
/// also in a thread of `start_async()`.
struct Xmalloc;

fn check_memory(ret: *mut u8, what: &str, size: usize) -> *mut u8 {
    if ret.is_null() && !MAY_FAIL.replace(true) {
        let mut msg = xstrfmt!("Out of memory, {} failed", what);
        if what == "malloc" {
            addf!(msg, " (tried to allocate {} bytes)", size);
        }
        crate::usage::die_message_builtin(&msg);
        crate::stdio::exit(128);
    }
    ret
}

// SAFETY: passes everything on to the allocator of the system.
unsafe impl GlobalAlloc for Xmalloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as promised by the caller; also below.
        check_memory(unsafe { System.alloc(layout) }, "malloc", layout.size())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: see above.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: see above.
        check_memory(unsafe { System.alloc_zeroed(layout) }, "calloc", layout.size())
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: see above.
        check_memory(unsafe { System.realloc(ptr, layout, size) }, "realloc", size)
    }
}

#[global_allocator]
static XMALLOC: Xmalloc = Xmalloc;

fn memory_limit_check(size: usize) -> Result<(), Report> {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    let limit = *LIMIT.get_or_init(|| match git_env_ulong("GIT_ALLOC_LIMIT", 0) {
        0 => usize::MAX,
        limit => limit as usize,
    });
    if size > limit {
        return Err(report!(raw "attempting to allocate {} over limit {}", size, limit));
    }
    Ok(())
}

fn do_xmallocz(size: usize) -> Result<Vec<u8>, Report> {
    let size = size.checked_add(1).ok_or_else(|| report!(raw "Data too large to fit into virtual memory space."))?;
    memory_limit_check(size)?;
    let mut buf = Vec::new();
    may_run_out_of_memory(|| buf.try_reserve_exact(size))
        .map_err(|_| report!(raw "Out of memory, malloc failed (tried to allocate {} bytes)", size))?;
    Ok(buf)
}

/// An empty buffer with room for the data of an object and one more byte. To be
/// used where the size comes from outside; the limit is GIT_ALLOC_LIMIT.
pub fn xmallocz(size: usize) -> Vec<u8> {
    do_xmallocz(size).unwrap_or_else(|err| err.die())
}

pub fn xmallocz_gently(size: usize) -> Option<Vec<u8>> {
    do_xmallocz(size).map_err(|err| err.error()).ok()
}

/// Like [`git_mkstemps_mode`], but dies on failure.
pub fn xmkstemp_mode(template: &mut Vec<u8>, mode: u32) -> i32 {
    let orig = template.clone();
    let fd = git_mkstemps_mode(template, 0, mode);
    if fd < 0 {
        let saved_errno = errno();
        let nonrelative = crate::abspath::absolute_path(if template.is_empty() { &orig } else { template });
        set_errno(saved_errno);
        die_errno!("Unable to create temporary file '{}'", b(&nonrelative));
    }
    fd
}

/// Creates a unique file from a `...XXXXXX<suffix>` template. On failure the
/// template is cleared and -1 returned.
pub fn git_mkstemps_mode(pattern: &mut Vec<u8>, suffix_len: usize, mode: u32) -> i32 {
    mkdstemps(pattern, suffix_len, |p| open(p, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, mode))
}

pub fn git_mkdtemp(pattern: &mut Vec<u8>) -> bool {
    mkdstemps(pattern, 0, |p| mkdir(p, 0o700)) == 0
}

pub fn mkdir(path: &[u8], mode: u32) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    unsafe { libc::mkdir(p.as_ptr(), mode as libc::mode_t) }
}

pub fn unlink(path: &[u8]) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    unsafe { libc::unlink(p.as_ptr()) }
}

/// `lstat_cache_aware_rmdir()`, which upstream uses for every `rmdir()`: a
/// symbolic link may replace the directory.
pub fn rmdir(path: &[u8]) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    let ret = unsafe { libc::rmdir(p.as_ptr()) };
    if ret == 0 {
        crate::symlinks::invalidate_lstat_cache();
    }
    ret
}

pub fn rename(from: &[u8], to: &[u8]) -> i32 {
    let (f, t) = (cstr(from), cstr(to));
    // SAFETY: valid C strings.
    unsafe { libc::rename(f.as_ptr(), t.as_ptr()) }
}

pub fn link(from: &[u8], to: &[u8]) -> i32 {
    let (f, t) = (cstr(from), cstr(to));
    // SAFETY: valid C strings.
    unsafe { libc::link(f.as_ptr(), t.as_ptr()) }
}

pub fn symlink(target: &[u8], path: &[u8]) -> i32 {
    let (t, p) = (cstr(target), cstr(path));
    // SAFETY: valid C strings.
    unsafe { libc::symlink(t.as_ptr(), p.as_ptr()) }
}

pub fn chmod(path: &[u8], mode: u32) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    unsafe { libc::chmod(p.as_ptr(), mode as libc::mode_t) }
}

pub fn chdir(path: &[u8]) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    unsafe { libc::chdir(p.as_ptr()) }
}

pub fn access(path: &[u8], mode: i32) -> i32 {
    let p = cstr(path);
    // SAFETY: valid C string.
    unsafe { libc::access(p.as_ptr(), mode) }
}

pub type Stat = libc::stat;

fn stat_with(f: impl FnOnce(*mut Stat) -> i32) -> Option<Stat> {
    let mut st = std::mem::MaybeUninit::uninit();
    // SAFETY: a zero return means the kernel initialized the structure.
    (f(st.as_mut_ptr()) == 0).then(|| unsafe { st.assume_init() })
}

pub fn stat(path: &[u8]) -> Option<Stat> {
    let p = cstr(path);
    // SAFETY: valid C string and output pointer.
    stat_with(|st| unsafe { libc::stat(p.as_ptr(), st) })
}

pub fn utime(path: &[u8], atime: i64, mtime: i64) -> bool {
    let times = libc::utimbuf { actime: atime, modtime: mtime };
    // SAFETY: valid C string and times.
    unsafe { libc::utime(cstr(path).as_ptr(), &times) == 0 }
}

pub fn lstat(path: &[u8]) -> Option<Stat> {
    let p = cstr(path);
    // SAFETY: valid C string and output pointer.
    stat_with(|st| unsafe { libc::lstat(p.as_ptr(), st) })
}

pub fn fstat(fd: i32) -> Option<Stat> {
    // SAFETY: valid output pointer.
    stat_with(|st| unsafe { libc::fstat(fd, st) })
}

fn fmt_of(mode: libc::mode_t) -> libc::mode_t {
    mode & libc::S_IFMT
}

pub fn s_isdir(mode: libc::mode_t) -> bool {
    fmt_of(mode) == libc::S_IFDIR
}

pub fn s_isreg(mode: libc::mode_t) -> bool {
    fmt_of(mode) == libc::S_IFREG
}

pub fn s_islnk(mode: libc::mode_t) -> bool {
    fmt_of(mode) == libc::S_IFLNK
}

fn warn_if_unremovable(op: &str, path: &[u8], rc: i32) -> i32 {
    let e = errno();
    if rc == 0 || e == libc::ENOENT {
        return 0;
    }
    warning_errno!("unable to {} '{}'", op, b(path));
    set_errno(e);
    rc
}

pub fn unlink_or_warn(path: &[u8]) -> i32 {
    warn_if_unremovable("unlink", path, unlink(path))
}

pub fn rmdir_or_warn(path: &[u8]) -> i32 {
    warn_if_unremovable("rmdir", path, rmdir(path))
}

fn access_error_is_ok(e: i32, eacces_ok: bool) -> bool {
    is_missing_file_error(e) || (eacces_ok && e == libc::EACCES)
}

pub fn access_or_warn(path: &[u8], mode: i32, eacces_ok: bool) -> i32 {
    let ret = access(path, mode);
    if ret != 0 && !access_error_is_ok(errno(), eacces_ok) {
        warning_errno!("unable to access '{}'", b(path));
    }
    ret
}

pub fn access_or_die(path: &[u8], mode: i32, eacces_ok: bool) -> i32 {
    let ret = access(path, mode);
    if ret != 0 && !access_error_is_ok(errno(), eacces_ok) {
        die_errno!("unable to access '{}'", b(path));
    }
    ret
}

pub fn getcwd() -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStringExt;
    match std::env::current_dir() {
        Ok(p) => Some(p.into_os_string().into_vec()),
        Err(e) => {
            set_errno(e.raw_os_error().unwrap_or(libc::EIO));
            None
        }
    }
}

/// `xgethostname()`; on failure `errno` is set.
pub fn gethostname() -> Option<Vec<u8>> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its size.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    // The name may have been truncated without a terminator.
    let end = buf[..255].iter().position(|&c| c == 0).unwrap_or(255);
    Some(buf[..end].to_vec())
}

pub fn xgetcwd() -> Vec<u8> {
    getcwd().unwrap_or_else(|| die_errno!("unable to get current working directory"))
}

pub fn write_file_buf(path: &[u8], data: &[u8]) {
    let fd = xopen(path, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if !write_in_full(fd, data) {
        die_errno!("could not write to '{}'", b(path));
    }
    if close(fd) != 0 {
        die_errno!("could not close '{}'", b(path));
    }
}

pub fn sleep_millisec(ms: i32) {
    // SAFETY: no descriptors are passed.
    unsafe { libc::poll(std::ptr::null_mut(), 0, ms) };
}

pub fn is_missing_file(path: &[u8]) -> bool {
    if stat(path).is_none() {
        if errno() == libc::ENOENT {
            return true;
        }
        die_errno!("could not stat {}", b(path));
    }
    false
}

pub fn is_empty_or_missing_file(path: &[u8]) -> bool {
    match stat(path) {
        Some(st) => st.st_size == 0,
        None if errno() == libc::ENOENT => true,
        None => die_errno!("could not stat {}", b(path)),
    }
}

pub fn open_nofollow(path: &[u8], flags: i32) -> i32 {
    open(path, flags | libc::O_NOFOLLOW, 0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsyncAction {
    WriteoutOnly,
    HardwareFlush,
}

fn fsync_loop(fd: i32) -> i32 {
    loop {
        // SAFETY: fsync has no memory effects.
        let r = unsafe { libc::fsync(fd) };
        if r >= 0 || errno() != libc::EINTR {
            return r;
        }
    }
}

pub fn git_fsync(fd: i32, action: FsyncAction) -> i32 {
    trace2::counter_add(
        match action {
            FsyncAction::WriteoutOnly => trace2::CounterId::FsyncWriteoutOnly,
            FsyncAction::HardwareFlush => trace2::CounterId::FsyncHardwareFlush,
        },
        1,
    );
    #[cfg(target_os = "macos")]
    match action {
        // On macOS fsync() writes back but does not flush the device cache.
        FsyncAction::WriteoutOnly => fsync_loop(fd),
        // SAFETY: F_FULLFSYNC takes no pointer argument.
        FsyncAction::HardwareFlush => unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) },
    }
    #[cfg(target_os = "linux")]
    match action {
        // SAFETY: sync_file_range has no memory effects.
        FsyncAction::WriteoutOnly => unsafe {
            libc::sync_file_range(
                fd,
                0,
                0,
                libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER,
            )
        },
        FsyncAction::HardwareFlush => fsync_loop(fd),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::time::Duration;

    /// As [`write_in_full`]: also what a call leaves out because a pipe is full,
    /// or because it is more than MAX_IO_SIZE.
    #[test]
    fn writev_writes_everything() {
        let buf = |len: usize, seed: usize| (0..len).map(|i| (i * 7 + seed) as u8).collect::<Vec<_>>();
        for lens in [vec![], vec![5, 70_000, 1], vec![3, MAX_IO_SIZE, 2], vec![MAX_IO_SIZE + 9, 4, 0, 5]] {
            let bufs: Vec<_> = lens.iter().enumerate().map(|(i, &len)| buf(len, i)).collect();
            let (mut r, w) = std::io::pipe().unwrap();
            let read = std::thread::spawn(move || {
                let mut out = Vec::new();
                std::io::Read::read_to_end(&mut r, &mut out).unwrap();
                out
            });
            let fd = std::os::fd::AsRawFd::as_raw_fd(&w);
            assert!(writev_in_full(fd, &mut bufs.iter().map(|b| &b[..]).collect::<Vec<_>>()));
            drop(w);
            assert!(read.join().unwrap() == bufs.concat());
        }
        assert!(!writev_in_full(-1, &mut [b"x", b"y"]));
        assert_eq!(errno(), libc::EBADF);
    }

    /// The result of `f`, which opens a FIFO for reading, and errno, when
    /// signals arrive before somebody else opens it for writing.
    fn interrupted(name: &str, f: impl FnOnce(&[u8]) -> bool + Send) -> (bool, i32) {
        extern "C" fn nothing(_: i32) {}
        let path = std::env::temp_dir().join(format!("ori-fifo-{name}-{}", std::process::id()));
        let fifo = path.as_os_str().as_bytes();
        // SAFETY: the handler does nothing, and all pointers are valid.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as extern "C" fn(i32) as usize;
            assert_eq!(libc::sigaction(libc::SIGUSR2, &action, std::ptr::null_mut()), 0);
            assert_eq!(libc::mkfifo(cstr(fifo).as_ptr(), 0o600), 0);
        }
        let thread = AtomicU64::new(0);
        let result = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                // SAFETY: takes no pointers.
                thread.store(unsafe { libc::pthread_self() } as u64, SeqCst);
                let ok = f(fifo);
                (ok, errno())
            });
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(100));
                if !reader.is_finished() {
                    // SAFETY: the thread has not been joined.
                    unsafe { libc::pthread_kill(thread.load(SeqCst) as libc::pthread_t, libc::SIGUSR2) };
                }
            }
            let writer = open(fifo, libc::O_RDWR | libc::O_NONBLOCK, 0);
            let result = reader.join().unwrap();
            close(writer);
            result
        });
        unlink(fifo);
        result
    }

    /// OPEN_RETURNS_EINTR, which only macOS sets, replaces open() but not the
    /// open() within fopen().
    #[test]
    fn signals_during_open() {
        let (ok, e) = interrupted("open", |path| open(path, libc::O_RDONLY, 0) >= 0);
        assert!(if cfg!(target_os = "macos") { ok } else { !ok && e == libc::EINTR }, "{ok} {e}");
        let (ok, e) = interrupted("fopen", |path| fopen_read(path).is_some());
        assert!(!ok && e == libc::EINTR, "{ok} {e}");
    }
}
