// Copyright 2020 Google LLC
//
// Use of this source code is governed by a BSD-style
// license that can be found in the LICENSE file or at
// https://developers.google.com/open-source/licenses/bsd

//! Which tables of a stack are to be compacted. Ported from stack.c. compat/verify/reftable.rs proves what the attributes for Verus say,
//! which other compilers do not see.

use super::constants::DEFAULT_GEOMETRIC_FACTOR;
#[cfg(verus_only)]
use {
    crate::{compacted, factor_or_default, fits, geometric, geometric_from, larger_than_rest, total},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::segment_laws; }

/// A half-open range of tables.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub start: usize,
    pub end: usize,
    pub bytes: u64,
}

impl Segment {
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }
}

/// The tables to be compacted into one, so that each table is at least `factor` times as large as the next one.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires fits(sizes@, factor_or_default(factor)),
    ensures
        ret.end <= sizes.len(),
        if ret.start < ret.end {
            ret.bytes == total(sizes@, ret.start as int, ret.end as int)
                && geometric(compacted(sizes@, ret.start as int, ret.end as int), factor_or_default(factor))
        } else {
            geometric_from(sizes@, 0, factor_or_default(factor))
        },
))]
pub fn suggest_compaction_segment(sizes: &[u64], factor: u8) -> Segment {
    let mut seg = Segment { start: 0, end: 0, bytes: 0 };
    let factor = u64::from(if factor == 0 { DEFAULT_GEOMETRIC_FACTOR } else { factor });

    // If there are no tables or only a single one then we don't have to compact
    // anything. The sequence is geometric by definition already.
    if sizes.len() <= 1 {
        return seg;
    }

    // Find the ending table of the compaction segment needed to restore the
    // geometric sequence. Note that the segment end is exclusive.
    //
    // To do so, we iterate backwards starting from the most recent table until a
    // valid segment end is found. If the preceding table is smaller than the
    // current table multiplied by the geometric factor (2), the compaction
    // segment end has been identified.
    //
    // Tables after the ending point are not added to the byte count because they
    // are already valid members of the geometric sequence. Due to the properties
    // of a geometric sequence, it is not possible for the sum of these tables to
    // exceed the value of the ending point table.
    //
    // Example table size sequence requiring no compaction:
    //     64, 32, 16, 8, 4, 2, 1
    //
    // Example table size sequence where compaction segment end is set to the
    // last table. Since the segment end is exclusive, the last table is excluded
    // during subsequent compaction and the table with size 3 is the final table
    // included:
    //     64, 32, 16, 8, 4, 3, 1
    let mut i = sizes.len() - 1;
    let mut bytes = 0u64;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i < sizes.len(),
            fits(sizes@, factor as int),
            geometric_from(sizes@, i as int, factor as int),
        invariant_except_break
            seg.end == 0 && seg.start == 0,
        ensures
            if seg.end == 0 {
                i == 0
            } else {
                i > 0 && seg.end == i + 1 && bytes == sizes[i as int] && sizes[i - 1] < bytes * factor
            },
        decreases i,
    ))]
    while i > 0 {
        if sizes[i - 1] < sizes[i].wrapping_mul(factor) {
            seg.end = i + 1;
            bytes = sizes[i];
            break;
        }
        i -= 1;
    }

    // Find the starting table of the compaction segment by iterating through the
    // remaining tables and keeping track of the accumulated size of all tables
    // seen from the segment end table. The previous table is compared to the
    // accumulated size because the tables from the segment end are merged
    // backwards recursively.
    //
    // Note that we keep iterating even after we have found the first starting
    // point. This is because there may be tables in the stack preceding that
    // first starting point which violate the geometric sequence.
    //
    // Example compaction segment start set to table with size 32:
    //     128, 32, 16, 8, 4, 3, 1
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i < sizes.len(),
            seg.end <= sizes.len(),
            fits(sizes@, factor as int),
            seg.end == 0 ==> i == 0 && seg.start == 0 && geometric_from(sizes@, 0, factor as int),
            seg.end > 0 ==> {
                &&& i < seg.end
                &&& geometric_from(sizes@, seg.end - 1, factor as int)
                &&& bytes == total(sizes@, i as int, seg.end as int)
                &&& i == seg.end - 1 ==> i > 0 && sizes[i - 1] < bytes * factor
                &&& i < seg.end - 1 ==> i <= seg.start < seg.end - 1
                    && seg.bytes == total(sizes@, seg.start as int, seg.end as int)
                    && larger_than_rest(sizes@, i as int, seg.start as int, seg.end as int, factor as int)
            },
        decreases i,
    ))]
    while i > 0 {
        let curr = bytes;
        bytes = bytes.wrapping_add(sizes[i - 1]);

        if sizes[i - 1] < curr.wrapping_mul(factor) {
            seg.start = i - 1;
            seg.bytes = bytes;
        }
        i -= 1;
    }

    seg
}
