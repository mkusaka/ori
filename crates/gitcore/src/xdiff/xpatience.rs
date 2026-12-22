/*
 *  LibXDiff by Davide Libenzi ( File Differential Library )
 *  Copyright (C) 2003-2016 Davide Libenzi, Johannes E. Schindelin
 *
 *  This library is free software; you can redistribute it and/or
 *  modify it under the terms of the GNU Lesser General Public
 *  License as published by the Free Software Foundation; either
 *  version 2.1 of the License, or (at your option) any later version.
 *
 *  This library is distributed in the hope that it will be useful,
 *  but WITHOUT ANY WARRANTY; without even the implied warranty of
 *  MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 *  Lesser General Public License for more details.
 *
 *  You should have received a copy of the GNU Lesser General Public
 *  License along with this library; if not, see
 *  <http://www.gnu.org/licenses/>.
 *
 *  Davide Libenzi <davidel@xmailserver.org>
 *
 */

//! Patience diff. Ported from xdiff/xpatience.c.
//!
//! The basic idea of patience diff is to find lines that are unique in
//! both files.  These are intuitively the ones that we want to see as
//! common lines.
//!
//! The maximal ordered sequence of such line pairs (where ordered means
//! that the order in the sequence agrees with the order of the lines in
//! both files) naturally defines an initial set of common lines.
//!
//! Now, the algorithm tries to extend the set of common lines by growing
//! the line ranges where the files have identical lines.
//!
//! Between those common lines, the patience diff algorithm is applied
//! recursively, until no unique line pairs can be found; these line ranges
//! are handled by the well-known Myers algorithm.

use super::xutils::xdl_fall_back_diff;
use super::{XDF_DIFF_ALGORITHM_MASK, XdFile, XdfEnv, XdiffError, XpParam};

const NON_UNIQUE: isize = isize::MAX;

/// A NULL entry pointer.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Entry {
    minimal_perfect_hash: usize,
    /// 0 = unused entry, 1 = first line, 2 = second, etc.
    /// line2 is NON_UNIQUE if the line is not unique
    /// in either the first or the second file.
    line1: isize,
    line2: isize,
    /// "next" & "previous" are used for the longest common
    /// sequence;
    /// initially, "next" reflects only the order in file1.
    next: u32,
    previous: u32,
}

/// This is a hash mapping from line hash to line numbers in the first and
/// second file.
struct HashMap {
    nr: usize,
    entries: Vec<Entry>,
    first: u32,
    last: u32,
    /// were common records found?
    has_matches: bool,
}

/// The anchor is compared with the text from the start of the line on, so it
/// may extend past the line's end, as with C's strncmp().
fn is_anchor(xpp: &XpParam<'_>, text: &[u8]) -> bool {
    xpp.anchors.iter().any(|a| text.starts_with(a))
}

impl HashMap {
    /// The argument "pass" is 1 for the first file, 2 for the second.
    fn insert_record(&mut self, line: isize, xdf: &XdFile<'_>, pass: u32) {
        let mph = xdf.mph(line - 1);
        // After xdl_prepare_env() (or more precisely, due to
        // xdl_classify_record()), the "ha" member of the records (AKA lines)
        // is _not_ the hash anymore, but a linearized version of it.  In
        // other words, the "ha" member is guaranteed to start with 0 and
        // the second record's ha can only be 0 or 1, etc.
        //
        // So we multiply ha by 2 in the hope that the hashing was
        // "unique enough".
        let alloc = self.entries.len();
        let mut index = (mph << 1) % alloc;

        while self.entries[index].line1 != 0 {
            let entry = &mut self.entries[index];
            if entry.minimal_perfect_hash != mph {
                index += 1;
                if index >= alloc {
                    index = 0;
                }
                continue;
            }
            if pass == 2 {
                self.has_matches = true;
            }
            entry.line2 = if pass == 1 || entry.line2 != 0 { NON_UNIQUE } else { line };
            return;
        }
        if pass == 2 {
            return;
        }
        self.entries[index].line1 = line;
        self.entries[index].minimal_perfect_hash = mph;
        if self.first == NONE {
            self.first = index as u32;
        }
        if self.last != NONE {
            self.entries[self.last as usize].next = index as u32;
            self.entries[index].previous = self.last;
        }
        self.last = index as u32;
        self.nr += 1;
    }

    /// This function has to be called for each recursion into the inter-hunk
    /// parts, as previously non-unique lines can become unique when being
    /// restricted to a smaller part of the files.
    fn fill(env: &XdfEnv<'_>, line1: isize, count1: isize, line2: isize, count2: isize) -> HashMap {
        let unused = Entry { minimal_perfect_hash: 0, line1: 0, line2: 0, next: NONE, previous: NONE };
        let mut map = HashMap {
            nr: 0,
            // We know exactly how large we want the hash map
            entries: vec![unused; count1 as usize * 2],
            first: NONE,
            last: NONE,
            has_matches: false,
        };
        // First, fill with entries from the first file
        for line in line1..line1 + count1 {
            map.insert_record(line, &env.xdf1, 1);
        }
        // Then search for matches in the second file
        for line in line2..line2 + count2 {
            map.insert_record(line, &env.xdf2, 2);
        }
        map
    }

    /// Find the longest sequence with a smaller last element (meaning a
    /// smaller line2, as we construct the sequence with entries ordered by
    /// line1).
    fn binary_search(&self, sequence: &[u32], line2: isize) -> isize {
        let (mut left, mut right) = (-1, sequence.len() as isize);
        while left + 1 < right {
            let middle = left + (right - left) / 2;
            // by construction, no two entries can be equal
            if self.entries[sequence[middle as usize] as usize].line2 > line2 {
                right = middle;
            } else {
                left = middle;
            }
        }
        // return the index in "sequence", _not_ the sequence length
        left
    }

    /// The idea is to start with the list of common unique lines sorted by
    /// the order in file1.  For each of these pairs, the longest (partial)
    /// sequence whose last element's line2 is smaller is determined.
    ///
    /// For efficiency, the sequences are kept in a list containing exactly one
    /// item per sequence length: the sequence with the smallest last
    /// element (in terms of line2).
    fn find_longest_common_sequence(&mut self, xpp: &XpParam<'_>, xdf2: &XdFile<'_>) -> u32 {
        let mut sequence = vec![NONE; self.nr];
        let mut longest = 0;

        // If not -1, this entry in sequence must never be overridden.
        // Therefore, overriding entries before this has no effect, so
        // do not do that either.
        let mut anchor_i = -1;

        let mut cur = self.first;
        while cur != NONE {
            let idx = cur;
            let Entry { line2, next, .. } = self.entries[idx as usize];
            cur = next;
            if line2 == 0 || line2 == NON_UNIQUE {
                continue;
            }
            let mut i = if longest == 0 || line2 > self.entries[sequence[longest - 1] as usize].line2 {
                longest as isize - 1
            } else {
                self.binary_search(&sequence[..longest], line2)
            };
            self.entries[idx as usize].previous = if i < 0 { NONE } else { sequence[i as usize] };
            i += 1;
            if i <= anchor_i {
                continue;
            }
            sequence[i as usize] = idx;
            if is_anchor(xpp, &xdf2.buf[xdf2.recs[line2 as usize - 1].start..]) {
                anchor_i = i;
                longest = anchor_i as usize + 1;
            } else if i as usize == longest {
                longest += 1;
            }
        }

        // No common unique lines were found
        if longest == 0 {
            return NONE;
        }

        // Iterate starting at the last element, adjusting the "next" members
        let mut entry = sequence[longest - 1];
        self.entries[entry as usize].next = NONE;
        loop {
            let previous = self.entries[entry as usize].previous;
            if previous == NONE {
                return entry;
            }
            self.entries[previous as usize].next = entry;
            entry = previous;
        }
    }
}

fn lines_match(env: &XdfEnv<'_>, line1: isize, line2: isize) -> bool {
    env.xdf1.mph(line1 - 1) == env.xdf2.mph(line2 - 1)
}

fn walk_common_sequence(
    map: &HashMap,
    xpp: &XpParam<'_>,
    env: &mut XdfEnv<'_>,
    first: u32,
    mut line1: isize,
    count1: isize,
    mut line2: isize,
    count2: isize,
) -> Result<(), XdiffError> {
    let (end1, end2) = (line1 + count1, line2 + count2);
    let entry = |i: u32| if i == NONE { None } else { Some(&map.entries[i as usize]) };
    let mut first = entry(first);

    loop {
        // Try to grow the line ranges of common lines
        let (mut next1, mut next2) = (end1, end2);
        if let Some(first) = first {
            next1 = first.line1;
            next2 = first.line2;
            while next1 > line1 && next2 > line2 && lines_match(env, next1 - 1, next2 - 1) {
                next1 -= 1;
                next2 -= 1;
            }
        }
        while line1 < next1 && line2 < next2 && lines_match(env, line1, line2) {
            line1 += 1;
            line2 += 1;
        }

        // Recurse
        if next1 > line1 || next2 > line2 {
            patience_diff(xpp, env, line1, next1 - line1, line2, next2 - line2)?;
        }

        let Some(mut cur) = first else {
            return Ok(());
        };
        while let Some(next) = entry(cur.next) {
            if next.line1 != cur.line1 + 1 || next.line2 != cur.line2 + 1 {
                break;
            }
            cur = next;
        }

        line1 = cur.line1 + 1;
        line2 = cur.line2 + 1;

        first = entry(cur.next);
    }
}

/// Recursively find the longest common sequence of unique lines,
/// and if none was found, ask xdl_do_diff() to do the job.
///
/// This function assumes that env was prepared with xdl_prepare_env().
fn patience_diff(
    xpp: &XpParam<'_>,
    env: &mut XdfEnv<'_>,
    line1: isize,
    count1: isize,
    line2: isize,
    count2: isize,
) -> Result<(), XdiffError> {
    // trivial case: one side is empty
    if count1 == 0 || count2 == 0 {
        env.xdf1.set_range_changed(line1 - 1, count1);
        env.xdf2.set_range_changed(line2 - 1, count2);
        return Ok(());
    }

    let mut map = HashMap::fill(env, line1, count1, line2, count2);

    // are there any matching lines at all?
    if !map.has_matches {
        env.xdf1.set_range_changed(line1 - 1, count1);
        env.xdf2.set_range_changed(line2 - 1, count2);
        return Ok(());
    }

    let first = map.find_longest_common_sequence(xpp, &env.xdf2);
    if first != NONE {
        walk_common_sequence(&map, xpp, env, first, line1, count1, line2, count2)
    } else {
        let xpp = XpParam { flags: xpp.flags & !XDF_DIFF_ALGORITHM_MASK, ..Default::default() };
        xdl_fall_back_diff(&mut env.xdf1, &mut env.xdf2, &xpp, line1, count1, line2, count2)
    }
}

pub(super) fn xdl_do_patience_diff(xpp: &XpParam<'_>, env: &mut XdfEnv<'_>) -> Result<(), XdiffError> {
    let (nrec1, nrec2) = (env.xdf1.nrec(), env.xdf2.nrec());
    patience_diff(xpp, env, 1, nrec1, 1, nrec2)
}
