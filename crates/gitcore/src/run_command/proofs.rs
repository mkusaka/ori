//! Parent-side descriptor accounting for failed starts.
#![allow(dead_code, reason = "Kani stubs")]
use super::*;

pub(super) mod libc {
    pub use super::child::{_exit, chdir, dup2, execve, signal, sigprocmask};
    pub use ::libc::*;
    pub static mut CREATED: i32 = 0;
    pub static mut CLOSED: i32 = 0;
    pub static mut FAIL_THIRD: bool = false;
    pub static mut ACTIVE: bool = false;

    pub unsafe fn pipe(out: *mut i32) -> i32 {
        unsafe {
            assert!(ACTIVE && CREATED < 6 && CLOSED == 0);
            if CREATED == 4 && FAIL_THIRD {
                return -1;
            }
            out.write(3 + CREATED);
            out.add(1).write(4 + CREATED);
            CREATED += 2;
        }
        0
    }
}

mod child;

fn release(fd: i32) -> i32 {
    unsafe {
        assert!(libc::CLOSED < libc::CREATED && fd == 3 + libc::CLOSED, "close each owned end in order");
        libc::CLOSED += 1;
    }
    if kani::any() { 0 } else { -1 }
}

fn fail(cmd: &mut ChildProcess, pipes: [Option<[i32; 2]>; 3]) -> i32 {
    assert!(pipes == [Some([3, 4]), Some([5, 6]), Some([7, 8])]);
    assert!((cmd.in_, cmd.out, cmd.err) == (4, 5, 7));
    cmd.pid = -1;
    5
}
fn start(_: &mut ChildProcess) {}
fn trace(_: &ChildProcess) {}
fn finish(_: &ChildProcess, _: i32) {}
fn flush() {}
fn never(_: &Repository) {
    panic!("no object store");
}
fn error() -> i32 {
    5
}
fn save(e: i32) {
    assert!(e == 5);
}
fn text(_: i32) -> String {
    String::new()
}

crate::proofs::reporting! {
    #[kani::unwind(40)]
    #[kani::stub(close, release)]
    #[kani::stub(spawn, fail)]
    #[kani::stub(trace2::child_start, start)]
    #[kani::stub(trace2::child_exit, finish)]
    #[kani::stub(trace_run_command, trace)]
    #[kani::stub(stdio::flush_all, flush)]
    #[kani::stub(Repository::close_object_files, never)]
    #[kani::stub(errno, error)]
    #[kani::stub(set_errno, save)]
    #[kani::stub(strerror, text)]
    fn u11_pipe_failure() {
        let third = kani::any();
        unsafe {
            libc::ACTIVE = true;
            libc::FAIL_THIRD = third;
        }
        let mut cmd = ChildProcess { in_: -1, out: -1, err: -1, ..ChildProcess::new() };
        cmd.arg(b"x");
        assert!(start_command(&mut cmd) == -1);
        unsafe {
            assert!(libc::CREATED == if third { 4 } else { 6 });
            assert!(libc::CLOSED == libc::CREATED);
        }
        kani::cover!(third);
        kani::cover!(!third);
        kani::cover!(true, "the end is reached");
    }
}
