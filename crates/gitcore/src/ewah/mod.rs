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

//! EWAH-compressed and plain bitmaps. Ported from ewah/; the public names
//! are those of ewah/ewok.h.

mod bitmap;
mod ewah_bitmap;
mod ewah_io;
mod ewah_rlw;

pub use bitmap::Bitmap;
pub use ewah_bitmap::{EwahBitmap, EwahIterator, EwahOrIterator, ewah_pool_free, ewah_pool_new, ewah_xor};

/// `BITS_IN_EWORD`
pub const BITS_IN_EWORD: usize = 64;

/// `ewah_bit_ctz64()`, which must not be called with 0 in C.
pub fn ewah_bit_ctz64(x: u64) -> u32 {
    x.trailing_zeros()
}

/// The capacity `ALLOC_GROW()` ends up with.
fn alloc_grow(nr: usize, alloc: usize) -> usize {
    if nr <= alloc { alloc } else { ((alloc + 16) * 3 / 2).max(nr) }
}

#[cfg(test)]
mod tests;
