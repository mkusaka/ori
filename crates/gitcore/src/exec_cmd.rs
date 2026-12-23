//! Location of the installed programs. Ported from exec-cmd.c, always built
//! with upstream's `RUNTIME_PREFIX` behaviour.

use crate::abspath::{absolute_path, is_absolute_path};
use crate::path::{normalize_path, strip_path_suffix};
use crate::run_command::sane_execvp;
use crate::usage::{b, errno, strerror};
use crate::wrapper::{getenv, setenv};
use std::sync::{Mutex, OnceLock};

const EXEC_PATH_ENVIRONMENT: &str = "GIT_EXEC_PATH";
const GIT_EXEC_PATH: &[u8] = b"libexec/git-core";
const BINDIR: &[u8] = b"bin";
const FALLBACK_RUNTIME_PREFIX: &str = match option_env!("ORI_PREFIX") {
    Some(p) => p,
    None => "/usr/local",
};
/// `_PATH_DEFPATH`: upstream takes it from <paths.h> on Linux, but not on macOS.
const DEFPATH: &[u8] = if cfg!(target_env = "musl") {
    b"/usr/local/bin:/bin:/usr/bin"
} else if cfg!(target_os = "linux") {
    b"/usr/bin:/bin"
} else {
    b"/usr/local/bin:/usr/bin:/bin"
};

static EXECUTABLE_DIRNAME: OnceLock<Vec<u8>> = OnceLock::new();
static EXEC_PATH_VALUE: Mutex<Option<Vec<u8>>> = Mutex::new(None);

fn system_prefix() -> &'static [u8] {
    static PREFIX: OnceLock<Vec<u8>> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let dir = EXECUTABLE_DIRNAME.get().map_or(&b""[..], |d| d);
        for suffix in [GIT_EXEC_PATH, BINDIR, b"git"] {
            if let Some(p) = strip_path_suffix(dir, suffix) {
                return p.to_vec();
            }
        }
        trace_printf!(
            "RUNTIME_PREFIX requested, but prefix computation failed.  Using static fallback '{}'.\n",
            FALLBACK_RUNTIME_PREFIX
        );
        FALLBACK_RUNTIME_PREFIX.as_bytes().to_vec()
    })
}

#[cfg(target_os = "macos")]
fn exec_path_from_os() -> Option<Vec<u8>> {
    unsafe extern "C" {
        fn _NSGetExecutablePath(buf: *mut libc::c_char, size: *mut u32) -> i32;
    }
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` is valid for `size` bytes and is NUL-terminated on success.
    if unsafe { _NSGetExecutablePath(buf.as_mut_ptr().cast(), &mut size) } != 0 {
        return None;
    }
    buf.truncate(buf.iter().position(|&c| c == 0)?);
    trace_printf!("trace: resolved executable path from Darwin stack: {}\n", b(&buf));
    Some(buf)
}

#[cfg(not(target_os = "macos"))]
fn exec_path_from_os() -> Option<Vec<u8>> {
    let buf = crate::abspath::realpath_gently(b"/proc/self/exe")?;
    trace_printf!("trace: resolved executable path from procfs: {}\n", b(&buf));
    Some(buf)
}

pub fn git_resolve_executable_dir(argv0: &[u8]) {
    let from_argv0 = || {
        argv0.contains(&b'/').then(|| {
            trace_printf!("trace: resolved executable path from argv0: {}\n", b(argv0));
            absolute_path(argv0)
        })
    };
    let Some(path) = exec_path_from_os().or_else(from_argv0) else {
        trace_printf!("trace: could not determine executable path from: {}\n", b(argv0));
        return;
    };
    let Some(mut path) = normalize_path(&path) else {
        trace_printf!("trace: could not normalize path: {}\n", b(&path));
        return;
    };
    if let Some(slash) = path.iter().rposition(|&c| c == b'/') {
        path.truncate(slash);
    }
    trace_printf!("trace: resolved executable dir: {}\n", b(&path));
    let _ = EXECUTABLE_DIRNAME.set(path);
}

/// Resolves an installation-relative path.
pub fn system_path(path: &[u8]) -> Vec<u8> {
    if is_absolute_path(path) {
        return path.to_vec();
    }
    [system_prefix(), b"/", path].concat()
}

pub fn git_set_exec_path(exec_path: &[u8]) {
    *EXEC_PATH_VALUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(exec_path.to_vec());
    setenv(EXEC_PATH_ENVIRONMENT, exec_path);
}

/// The highest-priority location of Git programs.
pub fn git_exec_path() -> Vec<u8> {
    EXEC_PATH_VALUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| {
            getenv(EXEC_PATH_ENVIRONMENT).filter(|v| !v.is_empty()).unwrap_or_else(|| system_path(GIT_EXEC_PATH))
        })
        .clone()
}

/// Puts the exec path in front of `PATH`.
pub fn setup_path() {
    let exec_path = git_exec_path();
    git_set_exec_path(&exec_path);
    let mut new_path = Vec::new();
    if !exec_path.is_empty() {
        new_path = absolute_path(&exec_path);
        new_path.push(b':');
    }
    new_path.extend_from_slice(&getenv("PATH").unwrap_or_else(|| DEFPATH.to_vec()));
    setenv("PATH", &new_path);
}

pub fn prepare_git_cmd<S: AsRef<[u8]>>(argv: &[S]) -> Vec<Vec<u8>> {
    let mut out = vec![b"git".to_vec()];
    out.extend(argv.iter().map(|a| a.as_ref().to_vec()));
    out
}

/// Only returns, with -1, if the exec failed.
pub fn execv_git_cmd<S: AsRef<[u8]>>(argv: &[S]) -> i32 {
    let nargv = prepare_git_cmd(argv);
    trace_argv_printf!(&nargv, "trace: exec:");
    sane_execvp(b"git", &nargv);
    trace_printf!("trace: exec failed: {}\n", strerror(errno()));
    -1
}
