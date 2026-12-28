//! Harnesses for Kani. The names start with the ID of the property in
//! docs/verification.md; `compat/verify/run.py` runs them.
//!
//! Each of them ends with a cover property that its end is reached: an assumption that nothing meets would make all that follows it true.

use crate::gettext::{Msg, Translated};

mod delta;
mod ewah;
pub(crate) mod hex;
mod integers;
mod loose;
mod pkt_line;
mod tree;

/// What stands for the functions of `usage` that report something, of which the callers use the result only: the real ones format,
/// translate and trace the message. What ends the process fails the proof.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) mod reports {
    use crate::gettext::Msg;
    use crate::usage::Report;
    use std::fmt::Arguments;

    pub fn report_msg(_msg: &Msg<'_>) -> Report {
        Report::without_text()
    }

    pub fn error_fl(_fmt: &str, _args: Arguments<'_>) -> i32 {
        -1
    }
    pub fn error_errno_fl(_e: i32, _fmt: &str, _args: Arguments<'_>) -> i32 {
        -1
    }
    pub fn error_msg(_msg: &Msg<'_>) -> i32 {
        -1
    }
    pub fn error_errno_msg(_e: i32, _msg: &Msg<'_>) -> i32 {
        -1
    }
    pub fn die_fl(_fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("died")
    }
    pub fn die_errno_fl(_e: i32, _fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("died")
    }
    pub fn die_msg(_msg: &Msg<'_>) -> ! {
        panic!("died")
    }
    pub fn die_errno_msg(_e: i32, _msg: &Msg<'_>) -> ! {
        panic!("died")
    }
    pub fn warning_fl(_fmt: &str, _args: Arguments<'_>) {}
    pub fn warning_msg(_msg: &Msg<'_>) {}
    /// Nothing follows the end of the process.
    pub fn ends_msg(_msg: &Msg<'_>) -> ! {
        kani::assume(false);
        unreachable!()
    }
    pub fn bug_fl(_file: &str, _line: u32, _fmt: &str, _args: Arguments<'_>) -> ! {
        panic!("BUG")
    }
}

/// Stands for `gettext::tr_msg()`, which looks the message up in a catalogue.
#[allow(dead_code, reason = "only named by attributes")]
pub(crate) fn tr_msg(_msg: &Msg<'_>) -> Translated {
    Translated(Vec::new())
}

/// A harness for functions that report errors: none of the texts is made, and a report that ends the process fails the proof.
/// Without this Kani would have to compile the catalogues and the trace, which it cannot.
macro_rules! reporting {
    ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {$(
        $(#[$attr])*
        #[kani::proof]
        #[kani::stub(crate::usage::error_fl, crate::proofs::reports::error_fl)]
        #[kani::stub(crate::usage::error_errno_fl, crate::proofs::reports::error_errno_fl)]
        #[kani::stub(crate::usage::error_msg, crate::proofs::reports::error_msg)]
        #[kani::stub(crate::usage::error_errno_msg, crate::proofs::reports::error_errno_msg)]
        #[kani::stub(crate::usage::die_fl, crate::proofs::reports::die_fl)]
        #[kani::stub(crate::usage::die_errno_fl, crate::proofs::reports::die_errno_fl)]
        #[kani::stub(crate::usage::die_msg, crate::proofs::reports::die_msg)]
        #[kani::stub(crate::usage::die_errno_msg, crate::proofs::reports::die_errno_msg)]
        #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
        #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
        fn $name() $body
    )*};
}
pub(crate) use reporting;

/// As `reporting`, for readers that may refuse a file by ending the process with a message.
macro_rules! may_die {
    ($($(#[$attr:meta])* fn $name:ident() $body:block)*) => {$(
        $(#[$attr])*
        #[kani::proof]
        #[kani::stub(crate::usage::error_fl, crate::proofs::reports::error_fl)]
        #[kani::stub(crate::usage::error_msg, crate::proofs::reports::error_msg)]
        #[kani::stub(crate::usage::warning_fl, crate::proofs::reports::warning_fl)]
        #[kani::stub(crate::usage::warning_msg, crate::proofs::reports::warning_msg)]
        #[kani::stub(crate::usage::die_msg, crate::proofs::reports::ends_msg)]
        #[kani::stub(crate::usage::bug_fl, crate::proofs::reports::bug_fl)]
        #[kani::stub(crate::gettext::tr_msg, crate::proofs::tr_msg)]
        fn $name() $body
    )*};
}
pub(crate) use may_die;
