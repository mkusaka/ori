//! U05: serialized disposition changes. No signal is delivered by the stub.
use super::*;

pub(super) mod libc {
    pub use ::libc::*;
    pub static mut CURRENT: sighandler_t = SIG_DFL;
    pub static mut EXPECT: sighandler_t = SIG_ERR;
    pub static mut FAIL: bool = false;
    pub static mut CALLS: usize = 0;
    pub static mut RAISED: bool = false;

    pub unsafe fn signal(sig: i32, handler: sighandler_t) -> sighandler_t {
        unsafe {
            assert!(sig == SIGTERM && handler == EXPECT, "restore exact disposition");
            CALLS += 1;
            if FAIL {
                return SIG_ERR;
            }
            let old = CURRENT;
            CURRENT = handler;
            old
        }
    }
    pub unsafe fn raise(sig: i32) -> i32 {
        unsafe {
            assert!(sig == SIGTERM && !RAISED && CALLS == 3, "restore before raise");
            RAISED = true;
        }
        0
    }
}

crate::proofs::reporting! {
    fn u05_dispositions() {
        let sig = libc::SIGTERM;
        let depth = &SIGNALS[sig as usize].n;
        assert!(pop(sig) == 0 && depth.load(SeqCst) == 0);
        let bad_push = kani::any();
        let bad_pop = kani::any();
        unsafe {
            libc::EXPECT = libc::SIG_IGN;
            libc::FAIL = bad_push;
        }
        let result = push_raw(sig, libc::SIG_IGN);
        if bad_push {
            assert!(result == -1 && depth.load(SeqCst) == 0);
            assert!(unsafe { libc::CALLS == 1 && libc::CURRENT == libc::SIG_DFL });
        } else {
            assert!(result == 0 && depth.load(SeqCst) == 1);
            unsafe { libc::EXPECT = libc::SIG_DFL };
            assert!(push_raw(sig, libc::SIG_DFL) == 0 && depth.load(SeqCst) == 2);
            unsafe {
                libc::EXPECT = libc::SIG_IGN;
                libc::FAIL = bad_pop;
            }
            pop_and_raise(sig);
            assert!(unsafe { libc::RAISED });
            if bad_pop {
                assert!(depth.load(SeqCst) == 2 && unsafe { libc::CURRENT == libc::SIG_DFL });
                unsafe { libc::FAIL = false };
                assert!(pop(sig) == 0);
            }
            assert!(depth.load(SeqCst) == 1 && unsafe { libc::CURRENT == libc::SIG_IGN });
            unsafe { libc::EXPECT = libc::SIG_DFL };
            assert!(pop(sig) == 0 && depth.load(SeqCst) == 0);
            assert!(unsafe { libc::CURRENT == libc::SIG_DFL });
            kani::cover!(bad_pop);
            kani::cover!(!bad_pop);
        }
        kani::cover!(bad_push);
        kani::cover!(true, "the end is reached");
    }
}

// The BUG report is the terminal event, not an arbitrary panic.
fn full_report(_: &str, _: u32, _: &str, _: std::fmt::Arguments<'_>) -> ! {
    assert!(SIGNALS[libc::SIGTERM as usize].n.load(SeqCst) == MAX_DEPTH);
    assert!(unsafe { libc::CALLS == 0 });
    kani::cover!(true, "the end is reached");
    kani::assume(false);
    unreachable!()
}

#[kani::proof]
#[kani::stub(crate::usage::bug_fl, full_report)]
fn u05_full_stack() {
    SIGNALS[libc::SIGTERM as usize].n.store(MAX_DEPTH, SeqCst);
    unsafe { libc::EXPECT = libc::SIG_IGN };
    push_ignore(libc::SIGTERM);
    panic!("full stack must report BUG");
}
