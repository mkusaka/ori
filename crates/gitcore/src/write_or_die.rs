//! Writing with error checks. Ported from write-or-die.c.

use crate::environment::{FSYNC_COMPONENTS, FSYNC_METHOD, FSYNC_METHOD_BATCH, FSYNC_METHOD_WRITEOUT_ONLY, USE_FSYNC};
use crate::parse::git_env_bool;
use crate::run_command::check_pipe;
use crate::stdio::{Stream, stdout};
use crate::usage::{b, errno};
use crate::wrapper::{FsyncAction, fstat, git_fsync, s_isreg, write_in_full, writev_in_full};
use std::sync::OnceLock;

/// `maybe_flush_or_die(stdout, desc)`: some cases use stdio, but want to flush
/// after the write to get error handling and better interactive behaviour. If
/// stdout is a file, the flush is skipped since it's not needed.
pub fn maybe_flush_stdout_or_die(desc: &str) {
    static FORCE: OnceLock<bool> = OnceLock::new();
    let force = *FORCE.get_or_init(|| match crate::wrapper::getenv("GIT_FLUSH") {
        Some(_) => git_env_bool("GIT_FLUSH", true),
        None => fstat(1).is_none_or(|st| !s_isreg(st.st_mode)),
    });
    let mut out = stdout();
    if !force && !out.error() {
        return;
    }
    if !out.flush() {
        check_pipe(errno());
        die_errno!("write failure on '{}'", desc);
    }
}

/// `maybe_flush_or_die()` for any other stream.
pub fn flush_or_die(f: &mut Stream, desc: &[u8]) {
    if !f.flush() {
        check_pipe(errno());
        die_errno!("write failure on '{}'", b(desc));
    }
}

fn maybe_fsync(fd: i32) -> i32 {
    if USE_FSYNC.get() < 0 {
        USE_FSYNC.set(i32::from(git_env_bool("GIT_TEST_FSYNC", true)));
    }
    if USE_FSYNC.get() == 0 {
        return 0;
    }
    if FSYNC_METHOD.get() == FSYNC_METHOD_WRITEOUT_ONLY && git_fsync(fd, FsyncAction::WriteoutOnly) >= 0 {
        return 0;
    }
    git_fsync(fd, FsyncAction::HardwareFlush)
}

pub fn fsync_or_die(fd: i32, msg: &[u8]) {
    if maybe_fsync(fd) < 0 {
        die_errno!("fsync error on '{}'", b(msg));
    }
}

/// Syncs if `core.fsync` includes the component; negative on error.
pub fn fsync_component(component: u32, fd: i32) -> i32 {
    if FSYNC_COMPONENTS.get() & component != 0 { maybe_fsync(fd) } else { 0 }
}

pub fn fsync_component_or_die(component: u32, fd: i32, msg: &[u8]) {
    if FSYNC_COMPONENTS.get() & component != 0 {
        fsync_or_die(fd, msg);
    }
}

pub fn batch_fsync_enabled(component: u32) -> bool {
    FSYNC_COMPONENTS.get() & component != 0 && FSYNC_METHOD.get() == FSYNC_METHOD_BATCH
}

pub fn write_or_die(fd: i32, buf: &[u8]) {
    if !write_in_full(fd, buf) {
        check_pipe(errno());
        die_errno!("write error");
    }
}

pub fn writev_or_die(fd: i32, iov: &mut [&[u8]]) {
    if !writev_in_full(fd, iov) {
        check_pipe(errno());
        die_errno!("writev error");
    }
}

pub fn fwrite_or_die(f: &mut Stream, buf: &[u8]) {
    f.write(buf);
    if f.error() {
        die_errno!("fwrite error");
    }
}

pub fn fflush_or_die(f: &mut Stream) {
    if !f.flush() {
        die_errno!("fflush error");
    }
}
