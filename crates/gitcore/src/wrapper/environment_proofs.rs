//! U09 argument lifetimes at the two sites classified under U12 in the
//! unsafe inventory. These checks do not discharge U12's caller condition.
use super::{libc, setenv, unsetenv};

crate::proofs::reporting! {
    #[kani::unwind(8)]
    #[kani::stub(crate::usage::errno, libc::error)]
    fn u09_environment() {
        let bytes: [u8; 2] = kani::any();
        unsafe {
            libc::USED = true;
            libc::NAME = [b'A', b'B', 0];
            libc::VALUE = [bytes[0], bytes[1], 0, 0, 0];
        }
        setenv("AB", &bytes);
        unsetenv("AB");
        assert!(unsafe { libc::STAGE } == 2);
        kani::cover!(bytes[0] == 0);
        kani::cover!(bytes[1] == 0);
        kani::cover!(true, "the end is reached");
    }
}

// Observe the fatal report after the foreign call, before process exit.
fn failed_set(e: i32, _: &crate::gettext::Msg<'_>) -> ! {
    assert!(e == libc::ENOMEM && unsafe { libc::STAGE == 1 });
    kani::cover!(true, "the end is reached");
    kani::assume(false);
    unreachable!()
}

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(crate::usage::errno, libc::error)]
#[kani::stub(crate::usage::die_errno_msg, failed_set)]
fn u09_set_failure() {
    unsafe {
        libc::USED = true;
        libc::NAME = [b'A', 0, 0];
        libc::ERROR = libc::ENOMEM;
        libc::FAIL_SET = true;
    }
    setenv("A", b"");
    panic!("setenv failure must be reported");
}
