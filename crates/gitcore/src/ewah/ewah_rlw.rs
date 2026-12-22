/*
 * Copyright 2013, GitHub, Inc
 * Copyright 2009-2013, Daniel Lemire, Cliff Moon,
 *	David McIntosh, Robert Becho, Google Inc. and Veronika Zenz
 *
 * This program is free software; you can redistribute it and/or
 * modify it under the terms of the GNU General Public License
 * as published by the Free Software Foundation; either version 2
 * of the License, or (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program; if not, see <http://www.gnu.org/licenses/>.
 */

//! Iteration over run length words. Ported from ewah/ewah_rlw.c.

use super::EwahBitmap;
use super::ewah_bitmap::Rlw;

/// `struct rlw_iterator`. C counts words in an `int`; `usize` avoids the
/// overflow for runs of more than 2^31 words.
pub(super) struct RlwIterator<'a> {
    buffer: &'a [u64],
    pointer: usize,
    literal_word_start: usize,
    pub(super) literal_words: usize,
    pub(super) running_len: usize,
    pub(super) running_bit: bool,
}

impl<'a> RlwIterator<'a> {
    pub(super) fn new(from_ewah: &'a EwahBitmap) -> Self {
        let mut it = RlwIterator {
            buffer: &from_ewah.buffer,
            pointer: 0,
            literal_word_start: 0,
            literal_words: 0,
            running_len: 0,
            running_bit: false,
        };
        it.next_word();
        it
    }

    fn next_word(&mut self) -> bool {
        let Some(&word) = self.buffer.get(self.pointer) else {
            return false;
        };
        let rlw = Rlw(word);

        self.literal_words = rlw.literal_words() as usize;
        self.running_len = rlw.running_len() as usize;
        self.running_bit = rlw.run_bit();
        self.literal_word_start = self.pointer + 1;
        self.pointer += self.literal_words + 1;
        true
    }

    pub(super) fn word_size(&self) -> usize {
        self.running_len + self.literal_words
    }

    /// The literal words that are left in the current group.
    pub(super) fn literals(&self) -> &'a [u64] {
        &self.buffer[self.literal_word_start..self.literal_word_start + self.literal_words]
    }

    pub(super) fn discard_first_words(&mut self, mut x: usize) {
        while x > 0 {
            if self.running_len > x {
                self.running_len -= x;
                return;
            }

            x -= self.running_len;
            self.running_len = 0;

            let discard = x.min(self.literal_words);

            self.literal_word_start += discard;
            self.literal_words -= discard;
            x -= discard;

            if (x > 0 || self.word_size() == 0) && !self.next_word() {
                break;
            }
        }
    }

    /// Moves up to `max` words to `out` and returns their number.
    pub(super) fn discharge(&mut self, out: &mut EwahBitmap, max: usize, negate: bool) -> usize {
        let mut index = 0;

        while index < max && self.word_size() > 0 {
            let pl = self.running_len.min(max - index);

            out.add_empty_words(self.running_bit ^ negate, pl);
            index += pl;

            let pd = self.literal_words.min(max - index);

            out.add_dirty_words(&self.literals()[..pd], negate);

            self.discard_first_words(pd + pl);
            index += pd;
        }

        index
    }
}
