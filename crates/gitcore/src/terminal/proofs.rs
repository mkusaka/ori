//! Synchronous save and repeated restore with job control disabled.
#![allow(dead_code, reason = "Kani stubs")]
use super::*;

pub(super) mod libc {
    pub use ::libc::*;
    pub static mut EXPECT: i32 = -1;
    pub static mut VALID: bool = false;
    pub static mut CLOSED: bool = false;
    pub static mut RESTORED: bool = false;
    pub static mut TOKEN: tcflag_t = 0;

    pub unsafe fn tcgetattr(fd: i32, out: *mut termios) -> i32 {
        unsafe {
            assert!(fd == EXPECT && fd >= 0 && !VALID);
            if kani::any() {
                return -1;
            }
            let mut settings: termios = std::mem::zeroed();
            TOKEN = kani::any();
            settings.c_lflag = TOKEN;
            out.write(settings);
            VALID = true;
        }
        0
    }

    pub unsafe fn tcsetattr(fd: i32, action: i32, input: *const termios) -> i32 {
        unsafe {
            assert!(VALID && fd == EXPECT && !CLOSED && !RESTORED, "restore after capture only");
            assert!(action == TCSAFLUSH && (*input).c_lflag == TOKEN);
            RESTORED = true;
        }
        if kani::any() { -1 } else { 0 }
    }
}

fn tty(_: &[u8], _: i32, _: u32) -> i32 {
    7
}
fn release(fd: i32) -> i32 {
    unsafe {
        assert!(fd == 7 && !libc::CLOSED);
        libc::CLOSED = true;
    }
    0
}
fn ignored(_: i32, _: Option<&libc::sigaction>) -> libc::sigaction {
    let mut sa: libc::sigaction = unsafe { zeroed() };
    sa.sa_sigaction = libc::SIG_IGN;
    sa
}
fn push(_: sigchain::SigchainFn) {}
fn pop() {}
fn error() -> i32 {
    5
}
fn save(_: i32) {}

crate::proofs::reporting! {
    #[kani::unwind(8)]
    #[kani::stub(open, tty)]
    #[kani::stub(close, release)]
    #[kani::stub(sigchain::push_common, push)]
    #[kani::stub(sigchain::pop_common, pop)]
    #[kani::stub(sigaction, ignored)]
    #[kani::stub(errno, error)]
    #[kani::stub(set_errno, save)]
    fn u15_saved_term() {
        let stdin = kani::any();
        unsafe { libc::EXPECT = if stdin { 0 } else { 7 } };
        let saved = save_term(if stdin { SAVE_TERM_STDIN } else { 0 });
        assert!(saved == unsafe { libc::VALID });
        restore_term();
        restore_term();
        unsafe {
            assert!(libc::RESTORED == saved && libc::CLOSED != stdin);
        }
        assert!(TERM_FD.load(SeqCst) == -1);
        kani::cover!(saved);
        kani::cover!(!saved);
        kani::cover!(stdin);
        kani::cover!(!stdin);
        kani::cover!(true, "the end is reached");
    }
}
