//! What every program does first and last. Ported from common-init.c,
//! common-main.c and common-exit.c.

use crate::parse::git_env_bool;
use crate::procinfo::{ProcessInfoReason, collect_process_info};
use crate::repository::the_repository;
use crate::setup::{TMP_ORIGINAL_CWD, sanitize_stdfds};
use crate::wrapper::{getcwd, getenv};
use crate::{exec_cmd, replace_object, stdio, trace2};

/// Many parts of Git have subprograms communicate via pipe, expect the
/// upstream of a pipe to die with SIGPIPE when the downstream of a
/// pipe does not need to read all that is written.  Some third-party
/// programs that ignore or block SIGPIPE for their own reason forget
/// to restore SIGPIPE handling to the default before spawning Git and
/// break this carefully orchestrated machinery. The Rust runtime ignores it, too.
///
/// Restore the way SIGPIPE is handled to default, which is what we
/// expect.
fn restore_sigpipe_to_default() {
    // SAFETY: the signal set is initialized before it is used, and the default
    // action needs no handler.
    unsafe {
        let mut unblock = std::mem::zeroed();
        libc::sigemptyset(&mut unblock);
        libc::sigaddset(&mut unblock, libc::SIGPIPE);
        libc::sigprocmask(libc::SIG_UNBLOCK, &unblock, std::ptr::null_mut());
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn setup_environment() {
    if getenv("GIT_NO_REPLACE_OBJECTS").is_some() {
        replace_object::disable_replace_refs();
    }
    // The namespace of replace references is read where it is needed.
    if git_env_bool("GIT_NO_LAZY_FETCH", false) {
        the_repository().fetch_if_missing.set(false);
    }
}

pub fn init_git(argv: &[Vec<u8>]) {
    trace2::initialize_clock();

    // Always open file descriptors 0/1/2 to avoid clobbering files
    // in die().  It also avoids messing up when the pipes are dup'ed
    // onto stdin/stdout/stderr in the child processes we spawn.
    sanitize_stdfds();
    restore_sigpipe_to_default();

    exec_cmd::git_resolve_executable_dir(argv.first().map_or(b"", |a| a));

    // SAFETY: no other threads exist yet; the empty name is NUL-terminated.
    unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) };
    crate::gettext::git_setup_gettext();

    the_repository().initialize();
    setup_environment();

    trace2::initialize();
    trace2::cmd_start(argv);
    collect_process_info(ProcessInfoReason::Startup);

    if let Some(cwd) = getcwd() {
        TMP_ORIGINAL_CWD.set(Some(cwd));
    }
}

/// The `main()` of all programs.
pub fn run(cmd_main: fn(Vec<Vec<u8>>) -> i32) -> ! {
    use std::os::unix::ffi::OsStringExt;
    crate::usage::abort_on_panic();
    let argv: Vec<Vec<u8>> = std::env::args_os().map(OsStringExt::into_vec).collect();
    init_git(&argv);
    stdio::exit(cmd_main(argv))
}
