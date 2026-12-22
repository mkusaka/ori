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

//! Serialization. Ported from ewah/ewah_io.c.

use super::EwahBitmap;

fn get_be32(s: &[u8]) -> u32 {
    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
}

impl EwahBitmap {
    /// `ewah_serialize_to()`: passes the serialized form to `write_fun` in
    /// pieces, stopping with `None` once it returns false. Returns the number
    /// of bytes written.
    pub fn serialize_to(&self, mut write_fun: impl FnMut(&[u8]) -> bool) -> Option<usize> {
        const WORDS_PER_DUMP: usize = 2048;
        let mut write = |data: &[u8]| write_fun(data).then_some(());

        // 32 bit -- bit size for the map
        write(&(self.bit_size as u32).to_be_bytes())?;

        // 32 bit -- number of compressed 64-bit words
        write(&(self.buffer.len() as u32).to_be_bytes())?;

        // 64 bit x N -- compressed words
        let mut dump = Vec::with_capacity(8 * self.buffer.len().min(WORDS_PER_DUMP));
        for words in self.buffer.chunks(WORDS_PER_DUMP) {
            dump.clear();
            dump.extend(words.iter().flat_map(|word| word.to_be_bytes()));
            write(&dump)?;
        }

        // 32 bit -- position for the RLW
        write(&(self.rlw as u32).to_be_bytes())?;

        Some(3 * 4 + self.buffer.len() * 8)
    }

    /// `ewah_serialize_strbuf()`
    pub fn serialize_strbuf(&self, sb: &mut Vec<u8>) -> usize {
        self.serialize_to(|data| {
            sb.extend_from_slice(data);
            true
        })
        .expect("appending to a buffer does not fail")
    }

    /// `ewah_read_mmap()`: replaces the bitmap with the one at the start of
    /// `map`. Returns the number of bytes used, or `None` after reporting an
    /// error.
    pub fn read_mmap(&mut self, map: &[u8]) -> Option<usize> {
        let mut rest = map;

        let Some((bit_size, tail)) = rest.split_at_checked(4) else {
            error!("corrupt ewah bitmap: eof before bit size");
            return None;
        };
        self.bit_size = get_be32(bit_size) as usize;
        rest = tail;

        let Some((buffer_size, tail)) = rest.split_at_checked(4) else {
            error!("corrupt ewah bitmap: eof before length");
            return None;
        };
        let buffer_size = get_be32(buffer_size) as usize;
        rest = tail;

        let data_len = buffer_size * 8;
        let Some((data, tail)) = rest.split_at_checked(data_len) else {
            error!("corrupt ewah bitmap: eof in data ({} bytes short)", data_len - rest.len());
            return None;
        };
        self.alloc_size = buffer_size;
        self.buffer.clear();
        self.buffer.extend(data.as_chunks::<8>().0.iter().map(|c| u64::from_be_bytes(*c)));
        rest = tail;

        let Some((rlw, tail)) = rest.split_at_checked(4) else {
            error!("corrupt ewah bitmap: eof before rlw");
            return None;
        };
        // The position is only used when appending to the bitmap.
        self.rlw = get_be32(rlw) as usize;

        Some(map.len() - tail.len())
    }
}
