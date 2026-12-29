//! Trace through the actual diverging child, ending at the _exit boundary.
use super::super::*;
use ::libc::{c_char, c_void, nfds_t, pollfd, sighandler_t, sigset_t};

static mut CASE: u8 = 255;
static mut ERROR: i32 = 0;
static mut CLOSES: u8 = 0;
static mut EXECS: u8 = 0;
static mut WRITES: u8 = 0;
static mut POLLED: bool = false;
static mut AGAIN: bool = false;
static mut ARGS: *const *const c_char = std::ptr::null();
static mut ENV: *const *const c_char = std::ptr::null();

fn error() -> i32 {
    unsafe { ERROR }
}
fn cloexec(fd: i32) {
    assert!(fd == 6);
}
fn shut(fd: i32) -> i32 {
    unsafe {
        assert!(fd == [5, 3, 4][CLOSES as usize]);
        CLOSES += 1;
        if CASE == 1 && fd == 3 {
            ERROR = libc::EIO;
            return -1;
        }
    }
    0
}
/// Any other harness that gets here fails, as with a foreign function.
fn traced() {
    assert!(unsafe { CASE } < 4, "system call that the harness does not replace");
}
pub unsafe fn dup2(fd: i32, to: i32) -> i32 {
    traced();
    assert!(fd == 3 && to == 0);
    unsafe {
        if CASE == 0 {
            ERROR = libc::EBADF;
            return -1;
        }
    }
    to
}
pub unsafe fn chdir(_: *const c_char) -> i32 {
    unreachable!()
}
pub unsafe fn signal(_: i32, handler: sighandler_t) -> sighandler_t {
    traced();
    assert!(handler == libc::SIG_DFL);
    libc::SIG_DFL
}
pub unsafe fn sigprocmask(how: i32, _: *const sigset_t, _: *mut sigset_t) -> i32 {
    traced();
    assert!(how == libc::SIG_SETMASK);
    0
}
pub unsafe fn execve(file: *const c_char, args: *const *const c_char, env: *const *const c_char) -> i32 {
    unsafe {
        assert!(EXECS < 2 && CLOSES == 3 && env == ENV && (*env).is_null());
        let offset = 1 - EXECS as usize;
        assert!(args == ARGS.add(offset) && file == *args && !file.is_null());
        assert!((*ARGS.add(2)).is_null());
        if EXECS == 1 {
            assert!(CASE == 2, "fallback only after ENOEXEC");
            ERROR = libc::EACCES;
        } else {
            ERROR = if CASE == 2 { libc::ENOEXEC } else { libc::ENOENT };
        }
        EXECS += 1;
    }
    -1
}

unsafe fn write(fd: i32, buf: *const c_void, len: usize) -> isize {
    unsafe {
        assert!(fd == 6 && len == 8);
        let (kind, err) = match CASE {
            0 => (ChildErr::Dup2, libc::EBADF),
            1 => (ChildErr::Close, libc::EIO),
            2 => (ChildErr::Errno, libc::EACCES),
            3 => (ChildErr::Silent, libc::ENOENT),
            _ => unreachable!(),
        };
        let words = buf.cast::<[u8; 4]>();
        assert!(
            i32::from_ne_bytes(*words) == kind as i32 && i32::from_ne_bytes(*words.add(1)) == err,
            "child error bytes"
        );
        WRITES += 1;
        if AGAIN && WRITES == 1 {
            ERROR = libc::EAGAIN;
            return -1;
        }
        8
    }
}
unsafe fn poll(p: *mut pollfd, n: nfds_t, timeout: i32) -> i32 {
    unsafe {
        assert!(AGAIN && !POLLED && WRITES == 1 && n == 1 && timeout == -1);
        assert!((*p).fd == 6 && (*p).events == libc::POLLOUT);
        POLLED = true;
    }
    1
}

pub unsafe fn _exit(status: i32) -> ! {
    unsafe {
        assert!(status == 1 && POLLED == AGAIN && WRITES == if AGAIN { 2 } else { 1 });
        assert!(EXECS == [0, 0, 2, 1][CASE as usize], "fallback only after ENOEXEC");
        assert!(CLOSES == [1, 2, 3, 3][CASE as usize]);
        kani::cover!(CASE == 0);
        kani::cover!(CASE == 1);
        kani::cover!(CASE == 2);
        kani::cover!(CASE == 3);
        kani::cover!(POLLED);
        kani::cover!(!POLLED);
    }
    kani::cover!(true, "the end is reached");
    // _exit does not return. All obligations, including covers, precede it.
    kani::assume(false);
    unreachable!()
}

#[kani::proof]
#[kani::unwind(66)]
#[kani::stub(errno, error)]
#[kani::stub(close, shut)]
#[kani::stub(set_cloexec, cloexec)]
#[kani::stub(crate::wrapper::proofs::libc::write, write)]
#[kani::stub(crate::wrapper::proofs::libc::poll, poll)]
fn u13_child() {
    let cmd = ChildProcess { silent_exec_failure: true, ..ChildProcess::new() };
    let setup = ChildSetup {
        argv: CArray {
            _strings: vec![],
            ptrs: vec![b"sh\0".as_ptr().cast(), b"x\0".as_ptr().cast(), std::ptr::null()],
        },
        env: CArray { _strings: vec![], ptrs: vec![std::ptr::null()] },
        dir: None,
        null_fd: -1,
        fdin: Some([3, 4]),
        fdout: None,
        fderr: None,
        notify: [5, 6],
        max_fd: 7,
        old_mask: unsafe { std::mem::zeroed() },
    };
    unsafe {
        CASE = kani::any_where(|&v| v < 4);
        AGAIN = kani::any();
        ARGS = setup.argv.ptrs.as_ptr();
        ENV = setup.env.ptrs.as_ptr();
    }
    run_child(&cmd, &setup);
}
