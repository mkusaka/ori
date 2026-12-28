//! Deltas: E30.

use crate::patch_delta::patch_delta;
use crate::proofs::reporting;

const DELTA_ROOM: usize = 9;
const SOURCE_ROOM: usize = 4;

/// Stands for `wrapper::xmallocz()`, which dies if there is not enough memory: the size has no limit here.
#[allow(dead_code, reason = "only named by attributes")]
fn xmallocz(_size: usize) -> Vec<u8> {
    Vec::with_capacity(16)
}

reporting! {
    /// Two sizes of one byte each, and then any instructions. Longer sizes die or are those of `get_delta_hdr_size()`.
    #[kani::unwind(11)]
    #[kani::stub(crate::wrapper::xmallocz, xmallocz)]
    fn e30_patch_delta_is_total() {
        let src: [u8; SOURCE_ROOM] = kani::any();
        let delta: [u8; DELTA_ROOM] = kani::any();
        let src_len: usize = kani::any_where(|&len| len <= SOURCE_ROOM);
        let end: usize = kani::any_where(|&end| end <= DELTA_ROOM);
        kani::assume(delta[0] < 0x80 && delta[1] < 0x80);
        let got = patch_delta(&src[..src_len], &delta[..end]);
        if let Some(out) = &got {
            assert!(usize::from(delta[0]) == src_len, "size of the source");
            assert!(usize::from(delta[1]) == out.len(), "announced size");
        }
        kani::cover!(got.as_ref().is_some_and(|out| out.len() > 5), "copies and new data");
        kani::cover!(got.is_none(), "refused");
        kani::cover!(true, "the end is reached");
    }
}
