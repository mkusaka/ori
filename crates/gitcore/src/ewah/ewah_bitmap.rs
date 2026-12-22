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

//! EWAH-compressed bitmaps. Ported from ewah/ewah_bitmap.c and the word
//! helpers of ewah/ewok_rlw.h.

use super::ewah_rlw::RlwIterator;
use super::{BITS_IN_EWORD, alloc_grow};
use std::cell::RefCell;

const RLW_RUNNING_BITS: u32 = 32;
const RLW_LITERAL_BITS: u32 = 64 - 1 - RLW_RUNNING_BITS;

const RLW_LARGEST_RUNNING_COUNT: u64 = (1 << RLW_RUNNING_BITS) - 1;
const RLW_LARGEST_LITERAL_COUNT: u64 = (1 << RLW_LITERAL_BITS) - 1;

/// A run length word: the run bit, the number of words in the run and the
/// number of literal words that follow.
#[derive(Clone, Copy)]
pub(super) struct Rlw(pub(super) u64);

impl Rlw {
    pub(super) fn run_bit(self) -> bool {
        self.0 & 1 != 0
    }

    pub(super) fn running_len(self) -> u64 {
        (self.0 >> 1) & RLW_LARGEST_RUNNING_COUNT
    }

    pub(super) fn literal_words(self) -> u64 {
        self.0 >> (1 + RLW_RUNNING_BITS)
    }

    fn size(self) -> u64 {
        self.running_len() + self.literal_words()
    }
}

/// `struct ewah_bitmap`
#[derive(Clone, Debug)]
pub struct EwahBitmap {
    pub(super) buffer: Vec<u64>,
    /// The capacity C would have; 0 after reading an empty bitmap.
    pub(super) alloc_size: usize,
    pub(super) bit_size: usize,
    /// Position of the current run length word in `buffer`.
    pub(super) rlw: usize,
}

impl Default for EwahBitmap {
    fn default() -> Self {
        EwahBitmap::new()
    }
}

impl EwahBitmap {
    pub fn new() -> EwahBitmap {
        let mut buffer = Vec::with_capacity(32);
        buffer.push(0);
        EwahBitmap { buffer, alloc_size: 32, bit_size: 0, rlw: 0 }
    }

    pub fn bit_size(&self) -> usize {
        self.bit_size
    }

    /// The length of the compressed form in words.
    pub fn buffer_size(&self) -> usize {
        self.buffer.len()
    }

    fn current(&self) -> Rlw {
        Rlw(self.buffer[self.rlw])
    }

    fn set_run_bit(&mut self, v: bool) {
        let word = &mut self.buffer[self.rlw];
        *word = (*word & !1) | u64::from(v);
    }

    fn set_running_len(&mut self, len: u64) {
        let word = &mut self.buffer[self.rlw];
        *word = (*word & !(RLW_LARGEST_RUNNING_COUNT << 1)) | (len << 1);
    }

    fn set_literal_words(&mut self, count: u64) {
        let word = &mut self.buffer[self.rlw];
        *word = (*word & ((1 << (RLW_RUNNING_BITS + 1)) - 1)) | (count << (RLW_RUNNING_BITS + 1));
    }

    fn push(&mut self, value: u64) {
        self.buffer.push(value);
        self.alloc_size = alloc_grow(self.buffer.len(), self.alloc_size);
    }

    /// Starts a new, empty run length word.
    fn push_rlw(&mut self) {
        self.push(0);
        self.rlw = self.buffer.len() - 1;
    }

    fn add_empty_words_1(&mut self, v: bool, mut number: u64) -> usize {
        let mut added = 0;

        let rlw = self.current();
        if rlw.run_bit() != v && rlw.size() == 0 {
            self.set_run_bit(v);
        } else if rlw.literal_words() != 0 || rlw.run_bit() != v {
            self.push_rlw();
            self.set_run_bit(v);
            added += 1;
        }

        let runlen = self.current().running_len();
        let can_add = number.min(RLW_LARGEST_RUNNING_COUNT - runlen);

        self.set_running_len(runlen + can_add);
        number -= can_add;

        while number > 0 {
            let len = number.min(RLW_LARGEST_RUNNING_COUNT);
            self.push_rlw();
            added += 1;
            self.set_run_bit(v);
            self.set_running_len(len);
            number -= len;
        }

        added
    }

    /// Appends `number` words with all bits equal to `v`. Returns the number
    /// of words the compressed form grew by.
    pub fn add_empty_words(&mut self, v: bool, number: usize) -> usize {
        if number == 0 {
            return 0;
        }

        self.bit_size += number * BITS_IN_EWORD;
        self.add_empty_words_1(v, number as u64)
    }

    fn add_literal(&mut self, new_data: u64) -> usize {
        let current_num = self.current().literal_words();

        if current_num >= RLW_LARGEST_LITERAL_COUNT {
            self.push_rlw();

            self.set_literal_words(1);
            self.push(new_data);
            return 2;
        }

        self.set_literal_words(current_num + 1);
        self.push(new_data);
        1
    }

    /// Appends literal words, inverted if `negate` is set.
    pub fn add_dirty_words(&mut self, mut words: &[u64], negate: bool) {
        loop {
            let literals = self.current().literal_words();
            let can_add = (words.len() as u64).min(RLW_LARGEST_LITERAL_COUNT - literals) as usize;

            self.set_literal_words(literals + can_add as u64);

            let (head, tail) = words.split_at(can_add);
            if negate {
                self.buffer.extend(head.iter().map(|word| !word));
            } else {
                self.buffer.extend_from_slice(head);
            }
            self.alloc_size = alloc_grow(self.buffer.len(), self.alloc_size);

            self.bit_size += can_add * BITS_IN_EWORD;

            if tail.is_empty() {
                break;
            }

            self.push_rlw();
            words = tail;
        }
    }

    fn add_empty_word(&mut self, v: bool) -> usize {
        let no_literal = self.current().literal_words() == 0;
        let run_len = self.current().running_len();

        if no_literal && run_len == 0 {
            self.set_run_bit(v);
        }

        if no_literal && self.current().run_bit() == v && run_len < RLW_LARGEST_RUNNING_COUNT {
            self.set_running_len(run_len + 1);
            0
        } else {
            self.push_rlw();
            self.set_run_bit(v);
            self.set_running_len(1);
            1
        }
    }

    /// Appends one word. Returns the number of words the compressed form grew
    /// by.
    pub fn add(&mut self, word: u64) -> usize {
        self.bit_size += BITS_IN_EWORD;

        match word {
            0 => self.add_empty_word(false),
            u64::MAX => self.add_empty_word(true),
            _ => self.add_literal(word),
        }
    }

    /// Set a given bit on the bitmap.
    ///
    /// The bit at position `i` will be set to true. Because of the
    /// way that the bitmap is compressed, a set bit cannot be unset
    /// later on.
    ///
    /// Furthermore, since the bitmap uses streaming compression, bits
    /// can only set incrementally: `i` must not be below `bit_size`.
    pub fn set(&mut self, i: usize) {
        assert!(i >= self.bit_size);
        let dist = (i + 1).div_ceil(BITS_IN_EWORD) - self.bit_size.div_ceil(BITS_IN_EWORD);
        let bit = 1 << (i % BITS_IN_EWORD);

        self.bit_size = i + 1;

        if dist > 0 {
            if dist > 1 {
                self.add_empty_words_1(false, dist as u64 - 1);
            }

            self.add_literal(bit);
            return;
        }

        if self.current().literal_words() == 0 {
            self.set_running_len(self.current().running_len() - 1);
            self.add_literal(bit);
            return;
        }

        let last = self.buffer.len() - 1;
        self.buffer[last] |= bit;

        // check if we just completed a stream of 1s
        if self.buffer[last] == u64::MAX {
            self.buffer.pop();
            self.set_literal_words(self.current().literal_words() - 1);
            self.add_empty_word(true);
        }
    }

    /// Call the given callback with the position of every single bit
    /// that has been set on the bitmap.
    ///
    /// This is an efficient operation that does not fully decompress
    /// the bitmap.
    pub fn each_bit(&self, mut callback: impl FnMut(usize)) {
        let mut pos = 0;
        let mut pointer = 0;

        while pointer < self.buffer.len() {
            let word = Rlw(self.buffer[pointer]);
            let len = word.running_len() as usize * BITS_IN_EWORD;

            if word.run_bit() {
                (pos..pos + len).for_each(&mut callback);
            }
            pos += len;

            pointer += 1;

            for _ in 0..word.literal_words() {
                let mut literal = self.buffer[pointer];
                while literal != 0 {
                    callback(pos + literal.trailing_zeros() as usize);
                    literal &= literal - 1;
                }
                pos += BITS_IN_EWORD;
                pointer += 1;
            }
        }
    }

    /// The number of bits in the buffer of a bitmap that may be damaged, or
    /// `None` if words are missing at its end, so that it cannot be iterated.
    pub fn checked_len(&self) -> Option<usize> {
        let (mut words, mut pointer) = (0, 0);
        while let Some(&word) = self.buffer.get(pointer) {
            let word = Rlw(word);
            let literal_words = word.literal_words() as usize;
            words += word.running_len() as usize + literal_words;
            pointer += 1 + literal_words;
        }
        if pointer == self.buffer.len() { words.checked_mul(BITS_IN_EWORD) } else { None }
    }

    /// Clear all the bits in the bitmap. Does not free or resize
    /// memory.
    fn clear(&mut self) {
        self.buffer.clear();
        self.buffer.push(0);
        self.bit_size = 0;
        self.rlw = 0;
    }

    /// `ewah_iterator_init()`
    pub fn iter(&self) -> EwahIterator<'_> {
        let mut it =
            EwahIterator { buffer: &self.buffer, pointer: 0, compressed: 0, literals: 0, rl: 0, lw: 0, b: false };
        if !it.buffer.is_empty() {
            it.read_new_rlw();
        }
        it
    }

    pub fn checksum(&self) -> u32 {
        self.buffer
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .fold(self.bit_size as u32, |crc, c| (crc << 5).wrapping_sub(crc).wrapping_add(u32::from(c)))
    }
}

/// `struct ewah_iterator`: yields every single word in the bitmap in
/// uncompressed form.
pub struct EwahIterator<'a> {
    buffer: &'a [u64],
    pointer: usize,
    compressed: u64,
    literals: u64,
    rl: u64,
    lw: u64,
    b: bool,
}

impl EwahIterator<'_> {
    fn read_new_rlw(&mut self) {
        self.literals = 0;
        self.compressed = 0;

        loop {
            let word = Rlw(self.buffer[self.pointer]);

            self.rl = word.running_len();
            self.lw = word.literal_words();
            self.b = word.run_bit();

            if self.rl != 0 || self.lw != 0 {
                return;
            }

            self.pointer += 1;
            if self.pointer == self.buffer.len() {
                return;
            }
        }
    }
}

impl Iterator for EwahIterator<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        if self.pointer >= self.buffer.len() {
            return None;
        }

        let next = if self.compressed < self.rl {
            self.compressed += 1;
            if self.b { u64::MAX } else { 0 }
        } else {
            assert!(self.literals < self.lw);

            self.literals += 1;
            self.pointer += 1;

            assert!(self.pointer < self.buffer.len());

            self.buffer[self.pointer]
        };

        if self.compressed == self.rl && self.literals == self.lw {
            self.pointer += 1;
            if self.pointer < self.buffer.len() {
                self.read_new_rlw();
            }
        }

        Some(next)
    }
}

/// `struct ewah_or_iterator`: yields the union of several bitmaps.
pub struct EwahOrIterator<'a> {
    its: Vec<EwahIterator<'a>>,
}

impl<'a> EwahOrIterator<'a> {
    pub fn new(parents: impl IntoIterator<Item = &'a EwahBitmap>) -> Self {
        EwahOrIterator { its: parents.into_iter().map(EwahBitmap::iter).collect() }
    }
}

impl Iterator for EwahOrIterator<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        self.its.iter_mut().filter_map(Iterator::next).reduce(|out, word| out | word)
    }
}

/// Appends the symmetric difference of two bitmaps to `out`, which is
/// normally empty.
pub fn ewah_xor(ewah_i: &EwahBitmap, ewah_j: &EwahBitmap, out: &mut EwahBitmap) {
    let mut rlw_i = RlwIterator::new(ewah_i);
    let mut rlw_j = RlwIterator::new(ewah_j);

    while rlw_i.word_size() > 0 && rlw_j.word_size() > 0 {
        while rlw_i.running_len > 0 || rlw_j.running_len > 0 {
            let (prey, predator) =
                if rlw_i.running_len < rlw_j.running_len { (&mut rlw_i, &mut rlw_j) } else { (&mut rlw_j, &mut rlw_i) };

            let negate_words = predator.running_bit;
            let index = prey.discharge(out, predator.running_len, negate_words);

            out.add_empty_words(negate_words, predator.running_len - index);

            predator.discard_first_words(predator.running_len);
        }

        let literals = rlw_i.literal_words.min(rlw_j.literal_words);

        if literals > 0 {
            for (a, b) in rlw_i.literals()[..literals].iter().zip(rlw_j.literals()) {
                out.add(a ^ b);
            }

            rlw_i.discard_first_words(literals);
            rlw_j.discard_first_words(literals);
        }
    }

    if rlw_i.word_size() > 0 {
        rlw_i.discharge(out, usize::MAX, false);
    } else {
        rlw_j.discharge(out, usize::MAX, false);
    }

    out.bit_size = ewah_i.bit_size.max(ewah_j.bit_size);
}

const BITMAP_POOL_MAX: usize = 16;

thread_local! {
    static BITMAP_POOL: RefCell<Vec<EwahBitmap>> = const { RefCell::new(Vec::new()) };
}

pub fn ewah_pool_new() -> EwahBitmap {
    BITMAP_POOL.with_borrow_mut(Vec::pop).unwrap_or_default()
}

pub fn ewah_pool_free(mut bitmap: EwahBitmap) {
    BITMAP_POOL.with_borrow_mut(|pool| {
        if pool.len() < BITMAP_POOL_MAX && bitmap.alloc_size != 0 {
            bitmap.clear();
            pool.push(bitmap);
        }
    });
}
