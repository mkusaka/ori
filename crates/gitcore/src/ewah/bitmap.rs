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

//! Uncompressed bitmaps. Ported from ewah/bitmap.c.

use super::{BITS_IN_EWORD, EwahBitmap, alloc_grow};

/// `struct bitmap`: uncompressed, old-school bitmap that can be efficiently
/// compressed into an [`EwahBitmap`]. The number of words is `word_alloc`;
/// words are zero until used.
#[derive(Clone, Debug, Default)]
pub struct Bitmap {
    pub words: Vec<u64>,
}

fn mask(pos: usize) -> u64 {
    1 << (pos % BITS_IN_EWORD)
}

impl Bitmap {
    /// `bitmap_word_alloc()`
    pub fn with_words(word_alloc: usize) -> Bitmap {
        Bitmap { words: vec![0; word_alloc] }
    }

    pub fn new() -> Bitmap {
        Bitmap::with_words(32)
    }

    fn grow(&mut self, word_alloc: usize) {
        self.words.resize(alloc_grow(word_alloc, self.words.len()), 0);
    }

    pub fn set(&mut self, pos: usize) {
        let block = pos / BITS_IN_EWORD;
        self.grow(block + 1);
        self.words[block] |= mask(pos);
    }

    pub fn unset(&mut self, pos: usize) {
        if let Some(word) = self.words.get_mut(pos / BITS_IN_EWORD) {
            *word &= !mask(pos);
        }
    }

    pub fn get(&self, pos: usize) -> bool {
        self.words.get(pos / BITS_IN_EWORD).is_some_and(|word| word & mask(pos) != 0)
    }

    pub fn to_ewah(&self) -> EwahBitmap {
        let mut ewah = EwahBitmap::new();
        let mut running_empty_words = 0;
        let mut last_word = 0;

        for &word in &self.words {
            if word == 0 {
                running_empty_words += 1;
                continue;
            }

            if last_word != 0 {
                ewah.add(last_word);
            }

            if running_empty_words > 0 {
                ewah.add_empty_words(false, running_empty_words);
                running_empty_words = 0;
            }

            last_word = word;
        }

        ewah.add(last_word);
        ewah
    }

    pub fn from_ewah(ewah: &EwahBitmap) -> Bitmap {
        Bitmap { words: ewah.iter().collect() }
    }

    pub fn and_not(&mut self, other: &Bitmap) {
        for (word, o) in self.words.iter_mut().zip(&other.words) {
            *word &= !o;
        }
    }

    pub fn or(&mut self, other: &Bitmap) {
        self.grow(other.words.len());
        for (word, o) in self.words.iter_mut().zip(&other.words) {
            *word |= o;
        }
    }

    pub fn or_ewah(&mut self, other: &EwahBitmap) {
        let other_final = other.bit_size() / BITS_IN_EWORD + 1;
        if self.words.len() < other_final {
            self.words.resize(other_final, 0);
        }
        for (i, word) in other.iter().enumerate() {
            self.words[i] |= word;
        }
    }

    pub fn popcount(&self) -> usize {
        self.words.iter().map(|word| word.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    pub fn equals(&self, other: &Bitmap) -> bool {
        let (small, big) = if self.words.len() < other.words.len() { (self, other) } else { (other, self) };
        let (head, tail) = big.words.split_at(small.words.len());
        small.words == head && tail.iter().all(|&word| word == 0)
    }

    pub fn equals_ewah(&self, other: &EwahBitmap) -> bool {
        let mut words = self.words.iter();
        other.iter().all(|word| word == words.next().copied().unwrap_or(0)) && words.all(|&word| word == 0)
    }

    /// `bitmap_is_subset()`. Despite the comment in ewok.h, C returns 0 if
    /// `self` is a subset of `other` and 1 otherwise, and its callers rely on
    /// that; this name states what the result means.
    pub fn is_not_subset(&self, other: &Bitmap) -> bool {
        self.words.iter().enumerate().any(|(i, word)| word & !other.words.get(i).copied().unwrap_or(0) != 0)
    }
}

impl EwahBitmap {
    /// `ewah_bitmap_is_subset()`: whether all bits in `self` are in `other`.
    pub fn is_subset(&self, other: &Bitmap) -> bool {
        let mut words = other.words.iter();
        self.iter().all(|word| word & !words.next().copied().unwrap_or(0) == 0)
    }

    /// `ewah_bitmap_popcount()`
    pub fn popcount(&self) -> usize {
        self.iter().map(|word| word.count_ones() as usize).sum()
    }
}
