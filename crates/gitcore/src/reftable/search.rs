// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! The binary search. Ported from basics.c. compat/verify/reftable.rs proves what the attributes for Verus say, which other compilers do
//! not see.

use super::error::Result;
#[cfg(verus_only)]
use {
    crate::{ascending, false_before, true_from},
    vstd::prelude::*,
};

/// Finds the smallest index `i` in `[0, sz)` at which `f(i)` is true, assuming
/// that `f` is ascending. Returns `sz` if `f(i)` is false for all indices. An
/// error from `f` aborts the search.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires ascending(sz, f),
    ensures match ret {
        Ok(i) => {
            &&& i <= sz && false_before(f, i as int) && true_from(f, i as int, sz as int)
            // These two were asked for.
            &&& i > 0 ==> f.ensures(((i - 1) as usize,), Ok(false))
            &&& i < sz ==> f.ensures((i,), Ok(true))
        },
        Err(e) => exists|i: usize| i < sz && #[trigger] f.ensures((i,), Err(e)),
    },
))]
pub fn binsearch<F: Fn(usize) -> Result<bool>>(sz: usize, f: F) -> Result<usize> {
    let mut lo = 0;
    let mut hi = sz;

    if sz == 0 {
        return Ok(0);
    }

    // Invariants:
    //
    //  (hi == sz) || f(hi) == true
    //  (lo == 0 && f(0) == true) || f(lo) == false
    #[cfg_attr(verus_only, verus_spec(
        invariant
            lo < hi <= sz,
            ascending(sz, f),
            lo > 0 ==> false_before(f, lo + 1),
            true_from(f, hi as int, sz as int),
            lo > 0 ==> f.ensures((lo,), Ok(false)),
            hi < sz ==> f.ensures((hi,), Ok(true)),
        decreases hi - lo,
    ))]
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if f(mid)? {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    if lo != 0 {
        return Ok(hi);
    }

    Ok(if f(0)? { 0 } else { 1 })
}
