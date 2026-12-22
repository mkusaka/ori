/*
 * Copyright (C) 2010, Google Inc.
 * and other copyright owners as documented in JGit's IP log.
 *
 * This program and the accompanying materials are made available
 * under the terms of the Eclipse Distribution License v1.0 which
 * accompanies this distribution, is reproduced below, and is
 * available at http://www.eclipse.org/org/documents/edl-v10.php
 *
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or
 * without modification, are permitted provided that the following
 * conditions are met:
 *
 * - Redistributions of source code must retain the above copyright
 *   notice, this list of conditions and the following disclaimer.
 *
 * - Redistributions in binary form must reproduce the above
 *   copyright notice, this list of conditions and the following
 *   disclaimer in the documentation and/or other materials provided
 *   with the distribution.
 *
 * - Neither the name of the Eclipse Foundation, Inc. nor the
 *   names of its contributors may be used to endorse or promote
 *   products derived from this software without specific prior
 *   written permission.
 *
 * THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND
 * CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES,
 * INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
 * OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
 * ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR
 * CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
 * SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT
 * NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
 * LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
 * CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT,
 * STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
 * ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF
 * ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
 */

//! Histogram diff. Ported from xdiff/xhistogram.c.

use super::xutils::{xdl_fall_back_diff, xdl_hashbits, xdl_hashlong};
use super::{XDF_DIFF_ALGORITHM_MASK, XdfEnv, XdiffError, XpParam};

const MAX_PTR: u32 = u32::MAX;
const MAX_CHAIN_LENGTH: u32 = 64;

/// End of a record chain.
const NONE: u32 = u32::MAX;

/// An occurrence; `next` indexes [`HistIndex::rcha`].
struct Record {
    ptr: u32,
    cnt: u32,
    next: u32,
}

struct HistIndex<'e, 'a> {
    /// Heads of the record chains, by hash.
    records: Vec<u32>,
    /// Map of line to record.
    line_map: Vec<u32>,
    rcha: Vec<Record>,
    /// Map of line to its next occurrence, 0 at the end.
    next_ptrs: Vec<u32>,
    table_bits: u32,
    ptr_shift: u32,
    cnt: u32,
    has_common: bool,
    env: &'e XdfEnv<'a>,
}

#[derive(Default)]
struct Region {
    begin1: u32,
    end1: u32,
    begin2: u32,
    end2: u32,
}

impl HistIndex<'_, '_> {
    fn mph1(&self, line: u32) -> usize {
        self.env.xdf1.recs[line as usize - 1].minimal_perfect_hash
    }

    fn mph2(&self, line: u32) -> usize {
        self.env.xdf2.recs[line as usize - 1].minimal_perfect_hash
    }

    fn next_ptr(&self, ptr: u32) -> u32 {
        self.next_ptrs[(ptr - self.ptr_shift) as usize]
    }

    /// `CNT()`
    fn line_cnt(&self, ptr: u32) -> u32 {
        self.rcha[self.line_map[(ptr - self.ptr_shift) as usize] as usize].cnt
    }

    fn scan_a(&mut self, line1: u32, count1: u32) -> Result<(), XdiffError> {
        'scan: for ptr in (line1..line1 + count1).rev() {
            let mph = self.mph1(ptr);
            let tbl_idx = xdl_hashlong(mph as u64, self.table_bits);
            let slot = (ptr - self.ptr_shift) as usize;
            let mut rec_idx = self.records[tbl_idx];

            let mut chain_len = 0;
            while rec_idx != NONE {
                let rec_ptr = self.rcha[rec_idx as usize].ptr;
                if self.mph1(rec_ptr) == mph {
                    // ptr is identical to another element. Insert
                    // it onto the front of the existing element
                    // chain.
                    self.next_ptrs[slot] = rec_ptr;
                    let rec = &mut self.rcha[rec_idx as usize];
                    rec.ptr = ptr;
                    // C caps the count at UINT_MAX, which has no effect.
                    rec.cnt = rec.cnt.wrapping_add(1);
                    self.line_map[slot] = rec_idx;
                    continue 'scan;
                }
                rec_idx = self.rcha[rec_idx as usize].next;
                chain_len += 1;
            }

            if chain_len == MAX_CHAIN_LENGTH {
                return Err(XdiffError);
            }

            // This is the first time we have ever seen this particular
            // element in the sequence. Construct a new chain for it.
            let new = self.rcha.len() as u32;
            self.rcha.push(Record { ptr, cnt: 1, next: self.records[tbl_idx] });
            self.records[tbl_idx] = new;
            self.line_map[slot] = new;
        }
        Ok(())
    }

    fn try_lcs(&mut self, lcs: &mut Region, b_ptr: u32, line1: u32, count1: u32, line2: u32, count2: u32) -> u32 {
        let mut b_next = b_ptr + 1;
        let (line_end1, line_end2) = (line1 + count1 - 1, line2 + count2 - 1);
        let b_mph = self.mph2(b_ptr);
        let mut rec_idx = self.records[xdl_hashlong(b_mph as u64, self.table_bits)];

        while rec_idx != NONE {
            let Record { ptr: rec_ptr, cnt: rec_cnt, next } = self.rcha[rec_idx as usize];
            rec_idx = next;
            if rec_cnt > self.cnt {
                if !self.has_common {
                    self.has_common = self.mph1(rec_ptr) == b_mph;
                }
                continue;
            }

            let mut a = rec_ptr;
            if self.mph1(a) != b_mph {
                continue;
            }

            self.has_common = true;
            'occurrence: loop {
                let mut np = self.next_ptr(a);
                let (mut a_start, mut b_start) = (a, b_ptr);
                let (mut a_end, mut b_end) = (a, b_ptr);
                let mut rc = rec_cnt;

                while line1 < a_start && line2 < b_start && self.mph1(a_start - 1) == self.mph2(b_start - 1) {
                    a_start -= 1;
                    b_start -= 1;
                    if 1 < rc {
                        rc = rc.min(self.line_cnt(a_start));
                    }
                }
                while a_end < line_end1 && b_end < line_end2 && self.mph1(a_end + 1) == self.mph2(b_end + 1) {
                    a_end += 1;
                    b_end += 1;
                    if 1 < rc {
                        rc = rc.min(self.line_cnt(a_end));
                    }
                }

                if b_next <= b_end {
                    b_next = b_end + 1;
                }
                if lcs.end1 - lcs.begin1 < a_end - a_start || rc < self.cnt {
                    *lcs = Region { begin1: a_start, end1: a_end, begin2: b_start, end2: b_end };
                    self.cnt = rc;
                }

                if np == 0 {
                    break;
                }
                while np <= a_end {
                    np = self.next_ptr(np);
                    if np == 0 {
                        break 'occurrence;
                    }
                }
                a = np;
            }
        }
        b_next
    }
}

/// Returns whether the range should be left to the classic diff.
fn find_lcs(
    env: &XdfEnv<'_>,
    lcs: &mut Region,
    line1: u32,
    count1: u32,
    line2: u32,
    count2: u32,
) -> Result<bool, XdiffError> {
    let table_bits = xdl_hashbits(count1);
    let mut index = HistIndex {
        records: vec![NONE; 1 << table_bits],
        line_map: vec![0; count1 as usize],
        rcha: Vec::with_capacity(count1 as usize / 4 + 1),
        next_ptrs: vec![0; count1 as usize],
        table_bits,
        ptr_shift: line1,
        cnt: 0,
        has_common: false,
        env,
    };

    index.scan_a(line1, count1)?;

    index.cnt = MAX_CHAIN_LENGTH + 1;

    let mut b_ptr = line2;
    while b_ptr < line2 + count2 {
        b_ptr = index.try_lcs(lcs, b_ptr, line1, count1, line2, count2);
    }

    Ok(index.has_common && MAX_CHAIN_LENGTH < index.cnt)
}

fn histogram_diff(
    xpp: &XpParam<'_>,
    env: &mut XdfEnv<'_>,
    mut line1: isize,
    mut count1: isize,
    mut line2: isize,
    mut count2: isize,
) -> Result<(), XdiffError> {
    loop {
        if count1 <= 0 && count2 <= 0 {
            return Ok(());
        }

        if (line1 + count1 - 1) as u32 >= MAX_PTR {
            return Err(XdiffError);
        }

        if count1 == 0 || count2 == 0 {
            env.xdf1.set_range_changed(line1 - 1, count1);
            env.xdf2.set_range_changed(line2 - 1, count2);
            return Ok(());
        }

        let mut lcs = Region::default();
        if find_lcs(env, &mut lcs, line1 as u32, count1 as u32, line2 as u32, count2 as u32)? {
            let xpparam = XpParam { flags: xpp.flags & !XDF_DIFF_ALGORITHM_MASK, ..Default::default() };
            return xdl_fall_back_diff(&mut env.xdf1, &mut env.xdf2, &xpparam, line1, count1, line2, count2);
        }
        if lcs.begin1 == 0 && lcs.begin2 == 0 {
            env.xdf1.set_range_changed(line1 - 1, count1);
            env.xdf2.set_range_changed(line2 - 1, count2);
            return Ok(());
        }
        histogram_diff(xpp, env, line1, lcs.begin1 as isize - line1, line2, lcs.begin2 as isize - line2)?;
        count1 = line1 + count1 - 1 - lcs.end1 as isize;
        line1 = lcs.end1 as isize + 1;
        count2 = line2 + count2 - 1 - lcs.end2 as isize;
        line2 = lcs.end2 as isize + 1;
    }
}

pub(super) fn xdl_do_histogram_diff(xpp: &XpParam<'_>, env: &mut XdfEnv<'_>) -> Result<(), XdiffError> {
    let (start1, start2) = (env.xdf1.dstart, env.xdf2.dstart);
    let (count1, count2) = (env.xdf1.dend - start1 + 1, env.xdf2.dend - start2 + 1);
    histogram_diff(xpp, env, start1 + 1, count1, start2 + 1, count2)
}
