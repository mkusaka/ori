//! I01 of docs/verification.md, for Verus; run by run.py. The functions are those of gitcore, compiled from their source file.

#![feature(proc_macro_hygiene)]

use vstd::arithmetic::div_mod::{lemma_fundamental_div_mod, lemma_mod_bound};
use vstd::prelude::*;

#[path = "../../crates/gitcore/src/packfile/window.rs"]
mod window;

use window::Window;

verus! {

// T6
global size_of usize == 8;

/// The window has a hash at `offset`.
pub open spec fn covered<W: Window>(win: W, offset: int, hash_size: int) -> bool {
    win.start() <= offset && offset + hash_size <= win.start() + win.bytes().len()
}

/// `data` is what the window has from `offset` on.
pub open spec fn shows<W: Window>(win: W, offset: int, data: Seq<u8>) -> bool {
    data == win.bytes().skip(offset - win.start())
}

pub proof fn aligned(offset: int, align: int)
    requires
        0 <= offset,
        0 < align,
    ensures
        0 <= (offset / align) * align <= offset < (offset / align) * align + align,
{
    lemma_fundamental_div_mod(offset, align);
    lemma_mod_bound(offset, align);
    assert(align * (offset / align) == (offset / align) * align) by (nonlinear_arith);
    assert(offset / align >= 0) by (nonlinear_arith)
        requires
            0 <= offset,
            0 < align,
    ;
    assert((offset / align) * align >= 0) by (nonlinear_arith)
        requires
            offset / align >= 0,
            0 < align,
    ;
}

} // verus!
