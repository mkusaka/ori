//! Git's version-1 reachability bitmap and EWAH formats.
//!
//! Bitmap bits are deliberately exposed as positions rather than tied to a
//! repository. Pack and MIDX callers provide the object ordering they use.

use crate::Result;
use crate::hash::HashKind;
use crate::oid::ObjectId;

const BITMAP_HEADER_SIZE: usize = 12;
const BITMAP_FULL_DAG: u16 = 0x0001;
const BITMAP_HASH_CACHE: u16 = 0x0004;
const BITMAP_LOOKUP_TABLE: u16 = 0x0010;
const XOR_LIMIT: usize = 160;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EwahBitmap {
    bit_len: usize,
    words: Vec<u64>,
}

impl EwahBitmap {
    pub fn empty(bit_len: usize) -> Self {
        Self {
            bit_len,
            words: vec![0; bit_len.div_ceil(64)],
        }
    }

    pub fn from_positions(
        bit_len: usize,
        positions: impl IntoIterator<Item = usize>,
    ) -> Result<Self> {
        let mut bitmap = Self::empty(bit_len);
        for position in positions {
            if position >= bit_len {
                return Err("bitmap position out of range".into());
            }
            bitmap.words[position / 64] |= 1_u64 << (position % 64);
        }
        Ok(bitmap)
    }

    /// Git sizes each EWAH by its last set bit (entries round up to a whole
    /// word), so on read every bitmap is resized to the object count.
    fn resize_to(&mut self, bit_len: usize) -> Result<()> {
        if self.positions().any(|position| position >= bit_len) {
            return Err("bitmap entry size mismatch".into());
        }
        self.bit_len = bit_len;
        self.words.resize(bit_len.div_ceil(64), 0);
        Ok(())
    }

    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    pub fn contains(&self, position: usize) -> bool {
        position < self.bit_len && self.words[position / 64] & (1_u64 << (position % 64)) != 0
    }

    pub fn positions(&self) -> impl Iterator<Item = usize> + '_ {
        self.words
            .iter()
            .enumerate()
            .flat_map(move |(word_index, word)| {
                let mut bits = *word;
                std::iter::from_fn(move || {
                    if bits == 0 {
                        return None;
                    }
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let position = word_index * 64 + bit;
                    (position < self.bit_len).then_some(position)
                })
            })
    }

    pub fn xor(&self, other: &Self) -> Result<Self> {
        if self.bit_len != other.bit_len {
            return Err("cannot XOR bitmaps with different sizes".into());
        }
        Ok(Self {
            bit_len: self.bit_len,
            words: self
                .words
                .iter()
                .zip(&other.words)
                .map(|(left, right)| left ^ right)
                .collect(),
        })
    }

    pub fn write_ewah(&self, output: &mut Vec<u8>) -> Result<()> {
        let bit_len = u32::try_from(self.bit_len).map_err(|_| "bitmap is too large")?;
        output.extend_from_slice(&bit_len.to_be_bytes());
        let mut compressed = Vec::new();
        let mut current_rlw = 0_usize;
        let mut position = 0_usize;
        while position < self.words.len() {
            current_rlw = compressed.len();
            compressed.push(0);

            let repeated = match self.words[position] {
                0 => Some(false),
                u64::MAX => Some(true),
                _ => None,
            };
            let mut run_length = 0_usize;
            if let Some(value) = repeated {
                while position < self.words.len()
                    && self.words[position] == if value { u64::MAX } else { 0 }
                {
                    run_length += 1;
                    position += 1;
                }
            }

            let literal_start = position;
            while position < self.words.len()
                && self.words[position] != 0
                && self.words[position] != u64::MAX
            {
                position += 1;
            }
            let literal_count = position - literal_start;
            if run_length > u32::MAX as usize || literal_count > 0x7fff_ffff {
                return Err("EWAH run exceeds format limit".into());
            }
            let run_bit = u64::from(repeated == Some(true));
            compressed[current_rlw] =
                run_bit | ((run_length as u64) << 1) | ((literal_count as u64) << 33);
            compressed.extend_from_slice(&self.words[literal_start..position]);
        }

        let word_count = u32::try_from(compressed.len()).map_err(|_| "EWAH bitmap is too large")?;
        let current_rlw = u32::try_from(current_rlw).map_err(|_| "EWAH bitmap is too large")?;
        output.extend_from_slice(&word_count.to_be_bytes());
        for word in &compressed {
            output.extend_from_slice(&word.to_be_bytes());
        }
        output.extend_from_slice(&current_rlw.to_be_bytes());
        Ok(())
    }

    fn read_ewah(bytes: &[u8], cursor: &mut usize) -> Result<Self> {
        let bit_len = read_u32(bytes, cursor)? as usize;
        let compressed_count = read_u32(bytes, cursor)? as usize;
        let compressed_bytes = compressed_count
            .checked_mul(8)
            .ok_or("EWAH bitmap size overflow")?;
        let data_end = cursor
            .checked_add(compressed_bytes)
            .ok_or("EWAH bitmap size overflow")?;
        let data = bytes
            .get(*cursor..data_end)
            .ok_or("truncated EWAH bitmap")?;
        *cursor = data_end;
        let current_rlw = read_u32(bytes, cursor)? as usize;
        if compressed_count == 0 {
            if current_rlw != 0 || bit_len != 0 {
                return Err("corrupt EWAH bitmap".into());
            }
            return Ok(Self::empty(0));
        }
        if current_rlw >= compressed_count {
            return Err("corrupt EWAH bitmap".into());
        }

        let word_capacity = bit_len.div_ceil(64);
        let mut words = Vec::with_capacity(word_capacity);
        let mut index = 0_usize;
        let mut saw_current_rlw = false;
        while index < compressed_count {
            if index == current_rlw {
                saw_current_rlw = true;
            }
            let header = u64::from_be_bytes(
                data[index * 8..index * 8 + 8]
                    .try_into()
                    .map_err(|_| "truncated EWAH bitmap")?,
            );
            index += 1;
            let repeated_bit = header & 1 != 0;
            let run_length = ((header >> 1) & 0xffff_ffff) as usize;
            let literal_count = (header >> 33) as usize;
            let produced = words
                .len()
                .checked_add(run_length)
                .and_then(|count| count.checked_add(literal_count))
                .ok_or("EWAH bitmap size overflow")?;
            if produced > word_capacity || index + literal_count > compressed_count {
                return Err("corrupt EWAH bitmap".into());
            }
            words.extend(std::iter::repeat_n(
                if repeated_bit { u64::MAX } else { 0 },
                run_length,
            ));
            for _ in 0..literal_count {
                let start = index * 8;
                words.push(u64::from_be_bytes(
                    data[start..start + 8]
                        .try_into()
                        .map_err(|_| "truncated EWAH bitmap")?,
                ));
                index += 1;
            }
        }
        if !saw_current_rlw || words.len() != word_capacity {
            return Err("corrupt EWAH bitmap".into());
        }
        if let Some(last) = words.last_mut()
            && !bit_len.is_multiple_of(64)
        {
            *last &= (1_u64 << (bit_len % 64)) - 1;
        }
        Ok(Self { bit_len, words })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapRecord {
    pub position: u32,
    pub xor_offset: u8,
    pub flags: u8,
    /// This is the XOR delta when `xor_offset` is nonzero, otherwise the bitmap.
    pub bitmap: EwahBitmap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapLookup {
    pub commit_position: u32,
    pub offset: u64,
    pub xor_row: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapIndex {
    pub hash: HashKind,
    pub checksum: ObjectId,
    pub object_count: usize,
    pub flags: u16,
    pub type_bitmaps: [EwahBitmap; 4],
    pub records: Vec<BitmapRecord>,
    pub lookup_table: Vec<BitmapLookup>,
    pub name_hashes: Vec<u32>,
}

impl BitmapIndex {
    pub fn write(
        hash: HashKind,
        checksum: ObjectId,
        object_count: usize,
        type_bitmaps: &[EwahBitmap; 4],
        records: &[BitmapRecord],
        name_hashes: Option<&[u32]>,
        write_lookup: bool,
    ) -> Result<Vec<u8>> {
        if checksum.kind() != hash
            || type_bitmaps
                .iter()
                .any(|bitmap| bitmap.bit_len() != object_count)
            || records.iter().enumerate().any(|(row, record)| {
                record.bitmap.bit_len() != object_count
                    || record.position as usize >= object_count
                    || usize::from(record.xor_offset) > row
                    || usize::from(record.xor_offset) > XOR_LIMIT
                    || record.flags & !1 != 0
            })
            || records
                .windows(2)
                .any(|pair| pair[0].position >= pair[1].position)
            || name_hashes.is_some_and(|hashes| hashes.len() != object_count)
        {
            return Err("invalid bitmap index data".into());
        }
        let mut flags = BITMAP_FULL_DAG;
        if name_hashes.is_some() {
            flags |= BITMAP_HASH_CACHE;
        }
        if write_lookup {
            flags |= BITMAP_LOOKUP_TABLE;
        }
        let entry_count = u32::try_from(records.len()).map_err(|_| "too many bitmap entries")?;
        let mut output = Vec::new();
        output.extend_from_slice(b"BITM");
        output.extend_from_slice(&1_u16.to_be_bytes());
        output.extend_from_slice(&flags.to_be_bytes());
        output.extend_from_slice(&entry_count.to_be_bytes());
        output.extend_from_slice(checksum.as_bytes());
        for bitmap in type_bitmaps {
            bitmap.write_ewah(&mut output)?;
        }
        let mut lookup = Vec::with_capacity(records.len());
        for (row, record) in records.iter().enumerate() {
            let offset = u64::try_from(output.len()).map_err(|_| "bitmap offset overflow")?;
            lookup.push(BitmapLookup {
                commit_position: record.position,
                offset,
                xor_row: if record.xor_offset == 0 {
                    u32::MAX
                } else {
                    u32::try_from(row - usize::from(record.xor_offset))
                        .map_err(|_| "bitmap XOR row overflow")?
                },
            });
            output.extend_from_slice(&record.position.to_be_bytes());
            output.push(record.xor_offset);
            output.push(record.flags);
            record.bitmap.write_ewah(&mut output)?;
        }
        if write_lookup {
            for row in &lookup {
                output.extend_from_slice(&row.commit_position.to_be_bytes());
                output.extend_from_slice(&row.offset.to_be_bytes());
                output.extend_from_slice(&row.xor_row.to_be_bytes());
            }
        }
        if let Some(name_hashes) = name_hashes {
            for value in name_hashes {
                output.extend_from_slice(&value.to_be_bytes());
            }
        }
        let trailer = hash.digest(&output);
        output.extend_from_slice(&trailer);
        Ok(output)
    }

    pub fn parse(bytes: &[u8], hash: HashKind) -> Result<Self> {
        if bytes.len() < BITMAP_HEADER_SIZE + hash.size() {
            return Err("truncated bitmap index".into());
        }
        let trailer_start = bytes.len() - hash.size();
        if hash.digest(&bytes[..trailer_start]) != bytes[trailer_start..] {
            return Err("bitmap index checksum mismatch".into());
        }
        if &bytes[..4] != b"BITM" {
            return Err("invalid bitmap index signature".into());
        }
        if u16::from_be_bytes(bytes[4..6].try_into().unwrap()) != 1 {
            return Err("unsupported bitmap index version".into());
        }
        let flags = u16::from_be_bytes(bytes[6..8].try_into().unwrap());
        if flags & BITMAP_FULL_DAG == 0
            || flags & !(BITMAP_FULL_DAG | BITMAP_HASH_CACHE | BITMAP_LOOKUP_TABLE) != 0
        {
            return Err("unsupported bitmap index flags".into());
        }
        let entry_count = read_u32(bytes, &mut 8)? as usize;
        let checksum = ObjectId::from_bytes(hash, &bytes[12..12 + hash.size()])?;
        let mut cursor = 12 + hash.size();
        let mut type_bitmaps = [
            EwahBitmap::read_ewah(bytes, &mut cursor)?,
            EwahBitmap::read_ewah(bytes, &mut cursor)?,
            EwahBitmap::read_ewah(bytes, &mut cursor)?,
            EwahBitmap::read_ewah(bytes, &mut cursor)?,
        ];
        // Every object has a type, so the longest type bitmap spans them all.
        let object_count = type_bitmaps
            .iter()
            .map(EwahBitmap::bit_len)
            .max()
            .unwrap_or(0);
        for bitmap in &mut type_bitmaps {
            bitmap.resize_to(object_count)?;
        }
        let mut records = Vec::with_capacity(entry_count);
        let mut lookup = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let offset = cursor as u64;
            let position = read_u32(bytes, &mut cursor)?;
            let metadata = bytes
                .get(cursor..cursor + 2)
                .ok_or("truncated bitmap entry")?;
            let xor_offset = metadata[0];
            let entry_flags = metadata[1];
            cursor += 2;
            if xor_offset as usize > XOR_LIMIT
                || xor_offset as usize > records.len()
                || entry_flags & !1 != 0
            {
                return Err("invalid bitmap entry metadata".into());
            }
            if position as usize >= object_count {
                return Err("invalid bitmap commit position".into());
            }
            let mut bitmap = EwahBitmap::read_ewah(bytes, &mut cursor)?;
            bitmap.resize_to(object_count)?;
            let row = records.len();
            lookup.push(BitmapLookup {
                commit_position: position,
                offset,
                xor_row: if xor_offset == 0 {
                    u32::MAX
                } else {
                    (row - usize::from(xor_offset)) as u32
                },
            });
            records.push(BitmapRecord {
                position,
                xor_offset,
                flags: entry_flags,
                bitmap,
            });
        }
        if flags & BITMAP_LOOKUP_TABLE != 0 {
            let end = cursor
                .checked_add(
                    entry_count
                        .checked_mul(16)
                        .ok_or("bitmap lookup size overflow")?,
                )
                .ok_or("bitmap lookup size overflow")?;
            let table = bytes
                .get(cursor..end)
                .ok_or("truncated bitmap lookup table")?;
            // The table is sorted by commit position, not entry order, and
            // `xor_row` indexes the table itself.
            let mut table_rows = Vec::with_capacity(entry_count);
            for chunk in table.as_chunks::<16>().0 {
                let commit_position = u32::from_be_bytes(chunk[..4].try_into().unwrap());
                let offset = u64::from_be_bytes(chunk[4..12].try_into().unwrap());
                let xor_row = u32::from_be_bytes(chunk[12..16].try_into().unwrap());
                if !lookup
                    .iter()
                    .any(|entry| entry.commit_position == commit_position && entry.offset == offset)
                    || (xor_row != u32::MAX && xor_row as usize >= entry_count)
                {
                    return Err("corrupt bitmap lookup table".into());
                }
                table_rows.push(BitmapLookup {
                    commit_position,
                    offset,
                    xor_row,
                });
            }
            lookup = table_rows;
            cursor = end;
        }
        let mut name_hashes = Vec::new();
        if flags & BITMAP_HASH_CACHE != 0 {
            let expected = object_count
                .checked_mul(4)
                .ok_or("bitmap hash cache overflow")?;
            let end = cursor
                .checked_add(expected)
                .ok_or("bitmap hash cache overflow")?;
            let cache = bytes
                .get(cursor..end)
                .ok_or("truncated bitmap hash cache")?;
            name_hashes.reserve(object_count);
            for chunk in cache.as_chunks::<4>().0 {
                name_hashes.push(u32::from_be_bytes(*chunk));
            }
            cursor = end;
        }
        if cursor != trailer_start {
            return Err("unexpected data in bitmap index".into());
        }
        Ok(Self {
            hash,
            checksum,
            object_count,
            flags,
            type_bitmaps,
            records,
            lookup_table: lookup,
            name_hashes,
        })
    }

    pub fn bitmap_for_position(&self, position: u32) -> Result<Option<EwahBitmap>> {
        let Some(mut row) = self
            .records
            .iter()
            .position(|record| record.position == position)
        else {
            return Ok(None);
        };
        let mut chain = Vec::new();
        loop {
            let record = &self.records[row];
            chain.push(record.bitmap.clone());
            if record.xor_offset == 0 {
                break;
            }
            row = row
                .checked_sub(usize::from(record.xor_offset))
                .ok_or("invalid bitmap XOR chain")?;
            if chain.len() > XOR_LIMIT + 1 {
                return Err("bitmap XOR chain too deep".into());
            }
        }
        let mut result = chain.pop().ok_or("empty bitmap XOR chain")?;
        while let Some(delta) = chain.pop() {
            result = result.xor(&delta)?;
        }
        Ok(Some(result))
    }
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32> {
    let end = cursor.checked_add(4).ok_or("bitmap offset overflow")?;
    let raw: [u8; 4] = bytes
        .get(*cursor..end)
        .ok_or("truncated bitmap index")?
        .try_into()
        .map_err(|_| "truncated bitmap index")?;
    *cursor = end;
    Ok(u32::from_be_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewah_round_trips_zero_runs_literal_words_and_one_runs() {
        let set = [0, 3, 63, 64, 65, 191, 255, 256, 257, 1023];
        let bitmap = EwahBitmap::from_positions(1025, set).unwrap();
        let mut encoded = Vec::new();
        bitmap.write_ewah(&mut encoded).unwrap();
        let decoded = EwahBitmap::read_ewah(&encoded, &mut 0).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn ewah_round_trips_a_full_bitmap_using_a_run() {
        let bitmap = EwahBitmap::from_positions(4096, 0..4096).unwrap();
        let mut encoded = Vec::new();
        bitmap.write_ewah(&mut encoded).unwrap();
        assert!(encoded.len() < 32);
        assert_eq!(EwahBitmap::read_ewah(&encoded, &mut 0).unwrap(), bitmap);
    }

    #[test]
    fn bitmap_index_round_trips_hash_cache_lookup_and_xor_rows() {
        let checksum =
            ObjectId::from_hex(HashKind::Sha1, "0123456789012345678901234567890123456789").unwrap();
        let types = std::array::from_fn(|kind| {
            EwahBitmap::from_positions(128, (0..128).filter(|position| position % 4 == kind))
                .unwrap()
        });
        let base = EwahBitmap::from_positions(128, [1, 2, 65]).unwrap();
        let next = EwahBitmap::from_positions(128, [1, 2, 65, 66]).unwrap();
        let records = [
            BitmapRecord {
                position: 1,
                xor_offset: 0,
                flags: 0,
                bitmap: base.clone(),
            },
            BitmapRecord {
                position: 9,
                xor_offset: 1,
                flags: 1,
                bitmap: base.xor(&next).unwrap(),
            },
        ];
        let data = BitmapIndex::write(
            HashKind::Sha1,
            checksum,
            128,
            &types,
            &records,
            Some(&vec![0; 128]),
            true,
        )
        .unwrap();
        let parsed = BitmapIndex::parse(&data, HashKind::Sha1).unwrap();
        assert_eq!(parsed.checksum, checksum);
        assert_eq!(parsed.lookup_table.len(), 2);
        assert_eq!(parsed.name_hashes.len(), 128);
        assert_eq!(parsed.bitmap_for_position(9).unwrap(), Some(next));
    }

    #[test]
    fn rejects_corrupt_trailer() {
        let checksum =
            ObjectId::from_hex(HashKind::Sha1, "0123456789012345678901234567890123456789").unwrap();
        let empty = EwahBitmap::empty(0);
        let data = BitmapIndex::write(
            HashKind::Sha1,
            checksum,
            0,
            &[empty.clone(), empty.clone(), empty.clone(), empty.clone()],
            &[],
            None,
            false,
        )
        .unwrap();
        let mut corrupt = data;
        corrupt[4] ^= 1;
        assert!(BitmapIndex::parse(&corrupt, HashKind::Sha1).is_err());
    }
}
