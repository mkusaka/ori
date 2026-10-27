use crate::Result;
use crate::object::MAX_OBJECT_SIZE;

const COPY_CHUNK_MAX: usize = 0x00ff_ffff;
const MIN_MATCH: usize = 8;

fn read_varint(input: &[u8], position: &mut usize) -> Result<usize> {
    let mut value = 0usize;
    let mut shift = 0_u32;
    loop {
        let byte = *input.get(*position).ok_or("truncated delta size")?;
        *position += 1;
        let part = usize::from(byte & 0x7f);
        if shift >= usize::BITS || part > (usize::MAX >> shift) {
            return Err("delta size overflow".into());
        }
        value = value
            .checked_add(part << shift)
            .ok_or("delta size overflow")?;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift = shift.checked_add(7).ok_or("delta size overflow")?;
        if shift >= usize::BITS + 7 {
            return Err("delta size overflow".into());
        }
    }
}

fn write_varint(mut value: usize, output: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Apply a Git delta instruction stream, with bounds checks on every read and copy.
pub fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>> {
    let mut position = 0;
    let source_size = read_varint(delta, &mut position)?;
    let target_size = read_varint(delta, &mut position)?;
    if source_size != base.len() {
        return Err("pack delta base size mismatch".into());
    }
    if target_size > MAX_OBJECT_SIZE {
        return Err("pack delta result exceeds safety limit".into());
    }

    let mut output = Vec::with_capacity(target_size);
    while position < delta.len() {
        let opcode = delta[position];
        position += 1;
        if opcode == 0 {
            return Err("invalid zero opcode in pack delta".into());
        }
        if opcode & 0x80 == 0 {
            let length = usize::from(opcode);
            let end = position
                .checked_add(length)
                .ok_or("delta insert overflow")?;
            let inserted = delta.get(position..end).ok_or("truncated delta insert")?;
            append_bounded(&mut output, inserted, target_size)?;
            position = end;
            continue;
        }

        let mut offset = 0usize;
        let mut length = 0usize;
        for byte_index in 0..4 {
            if opcode & (1 << byte_index) != 0 {
                let byte = *delta.get(position).ok_or("truncated delta copy offset")?;
                position += 1;
                offset |= usize::from(byte) << (8 * byte_index);
            }
        }
        for byte_index in 0..3 {
            if opcode & (1 << (byte_index + 4)) != 0 {
                let byte = *delta.get(position).ok_or("truncated delta copy size")?;
                position += 1;
                length |= usize::from(byte) << (8 * byte_index);
            }
        }
        if length == 0 {
            length = 0x1_0000;
        }
        let end = offset.checked_add(length).ok_or("delta copy overflow")?;
        let copied = base.get(offset..end).ok_or("delta copies outside source")?;
        append_bounded(&mut output, copied, target_size)?;
    }
    if output.len() != target_size {
        return Err("incorrect pack delta result size".into());
    }
    Ok(output)
}

fn append_bounded(output: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Result<()> {
    let new_len = output
        .len()
        .checked_add(bytes.len())
        .ok_or("delta output size overflow")?;
    if new_len > limit {
        return Err("pack delta exceeds declared result size".into());
    }
    output.extend_from_slice(bytes);
    Ok(())
}

/// Create a valid Git delta using greedy matching of eight-byte base windows.
pub fn encode_delta(base: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    DeltaIndex::new(base)?.encode(target)
}

/// Match positions of one delta base, built once and reused for every target
/// tried against that base.
pub struct DeltaIndex<'a> {
    base: &'a [u8],
    positions: std::collections::HashMap<[u8; MIN_MATCH], Vec<usize>>,
}

impl<'a> DeltaIndex<'a> {
    pub fn new(base: &'a [u8]) -> Result<Self> {
        if base.len() > MAX_OBJECT_SIZE {
            return Err("delta input exceeds safety limit".into());
        }
        let mut positions: std::collections::HashMap<[u8; MIN_MATCH], Vec<usize>> =
            std::collections::HashMap::new();
        if base.len() >= MIN_MATCH {
            for start in 0..=base.len() - MIN_MATCH {
                let key: [u8; MIN_MATCH] = base[start..start + MIN_MATCH].try_into().unwrap();
                let candidates = positions.entry(key).or_default();
                // Bound pathological repeated-byte inputs while retaining nearby matches.
                if candidates.len() < 64 {
                    candidates.push(start);
                }
            }
        }
        Ok(Self { base, positions })
    }

    pub fn encode(&self, target: &[u8]) -> Result<Vec<u8>> {
        if target.len() > MAX_OBJECT_SIZE {
            return Err("delta input exceeds safety limit".into());
        }
        let base = self.base;
        let positions = &self.positions;
        let mut output = Vec::new();
        write_varint(base.len(), &mut output);
        write_varint(target.len(), &mut output);

        let mut target_pos = 0;
        let mut literal_start = 0;
        while target_pos + MIN_MATCH <= target.len() {
            let key: [u8; MIN_MATCH] = target[target_pos..target_pos + MIN_MATCH]
                .try_into()
                .unwrap();
            let mut best = None;
            if let Some(candidates) = positions.get(&key) {
                for &base_pos in candidates {
                    let max_length = base.len() - base_pos;
                    let mut length = MIN_MATCH;
                    while length < max_length
                        && target_pos + length < target.len()
                        && base[base_pos + length] == target[target_pos + length]
                    {
                        length += 1;
                    }
                    if best.is_none_or(|(_, best_length)| length > best_length) {
                        best = Some((base_pos, length));
                        if target_pos + length == target.len() {
                            break;
                        }
                    }
                }
            }

            if let Some((base_pos, length)) = best.filter(|(_, length)| *length >= MIN_MATCH) {
                write_insert_chunks(&target[literal_start..target_pos], &mut output);
                let mut copied = 0;
                while copied < length {
                    let chunk = (length - copied).min(COPY_CHUNK_MAX);
                    write_copy(base_pos + copied, chunk, &mut output)?;
                    copied += chunk;
                }
                target_pos += length;
                literal_start = target_pos;
            } else {
                target_pos += 1;
            }
        }
        write_insert_chunks(&target[literal_start..], &mut output);
        Ok(output)
    }
}

fn write_insert_chunks(bytes: &[u8], output: &mut Vec<u8>) {
    for chunk in bytes.chunks(127) {
        output.push(chunk.len() as u8);
        output.extend_from_slice(chunk);
    }
}

fn write_copy(mut offset: usize, mut length: usize, output: &mut Vec<u8>) -> Result<()> {
    while length > 0 {
        let chunk = length.min(COPY_CHUNK_MAX);
        if offset > u32::MAX as usize {
            return Err("delta copy offset exceeds format limit".into());
        }
        let mut opcode = 0x80_u8;
        let mut encoded = Vec::with_capacity(7);
        for byte_index in 0..4 {
            let byte = ((offset >> (8 * byte_index)) & 0xff) as u8;
            if byte != 0 {
                opcode |= 1 << byte_index;
                encoded.push(byte);
            }
        }
        if chunk != 0x1_0000 {
            for byte_index in 0..3 {
                let byte = ((chunk >> (8 * byte_index)) & 0xff) as u8;
                if byte != 0 {
                    opcode |= 1 << (byte_index + 4);
                    encoded.push(byte);
                }
            }
        }
        output.push(opcode);
        output.extend_from_slice(&encoded);
        offset = offset
            .checked_add(chunk)
            .ok_or("delta copy offset overflow")?;
        length -= chunk;
    }
    Ok(())
}
