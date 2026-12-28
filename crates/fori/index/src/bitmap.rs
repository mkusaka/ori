//! Bounded EWAH decoding for index bitmaps. Never allocate from a run length.
use super::decode::{bad, take, word};
use fori_core::{Error, Result};

fn long(data: &mut &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(take(data, 8)?.try_into().map_err(|_| bad())?))
}

pub(super) fn bitmap(data: &mut &[u8], limit: usize) -> Result<Vec<u64>> {
    let bits = word(data)? as usize;
    let words = word(data)? as usize;
    if bits > limit || words == 0 {
        return Err(bad());
    }
    let mut encoded = take(data, words.checked_mul(8).ok_or_else(bad)?)?;
    let last = word(data)? as usize;
    let mut result = Vec::new();
    let mut marker = 0;
    while !encoded.is_empty() {
        marker = words - encoded.len() / 8;
        let control = long(&mut encoded)?;
        let run = ((control >> 1) & 0xffff_ffff) as usize;
        let literals = (control >> 33) as usize;
        let end = result.len().checked_add(run).ok_or_else(bad)?;
        if end.checked_add(literals).ok_or_else(bad)? > bits.div_ceil(64) {
            return Err(bad());
        }
        result.resize(end, if control & 1 == 0 { 0 } else { u64::MAX });
        for _ in 0..literals {
            result.push(long(&mut encoded)?);
        }
    }
    if marker != last || result.len() != bits.div_ceil(64) {
        return Err(bad());
    }
    Ok(result)
}
pub(super) fn set(words: &[u64], pos: usize) -> bool {
    words.get(pos / 64).is_some_and(|word| word & (1u64 << (pos % 64)) != 0)
}

pub(super) struct Monitor {
    pub(super) version: u32,
    pub(super) token: Vec<u8>,
    dirty: Vec<u64>,
}
impl Monitor {
    pub(super) fn parse(mut data: &[u8], count: usize) -> Result<Self> {
        let version = word(&mut data)?;
        let token = match version {
            1 => long(&mut data)?.to_string().into_bytes(),
            2 => {
                let n = memchr::memchr(0, data).ok_or_else(bad)?;
                let token = take(&mut data, n)?.to_vec();
                take(&mut data, 1)?;
                token
            }
            _ => return Err(Error::unsupported("fsmonitor version")),
        };
        if word(&mut data)? as usize != data.len() {
            return Err(bad());
        }
        let dirty = bitmap(&mut data, count)?;
        if !data.is_empty() {
            return Err(bad());
        }
        Ok(Self { version, token, dirty })
    }
    pub(super) fn valid(&self, pos: usize) -> bool {
        !set(&self.dirty, pos)
    }
    // Copy a run at a new bit offset. Work is proportional to bitmap words,
    // not to index entries, even for a large clean prefix.
    pub(super) fn copy(&self, words: &mut Vec<u64>, mut src: usize, mut dst: usize, mut len: usize) {
        while len > 0 {
            let Some(&word) = self.dirty.get(src / 64) else { break };
            let n = len.min(64 - src % 64).min(64 - dst % 64);
            let bits = (word >> (src % 64)) & (u64::MAX >> (64 - n));
            if bits != 0 {
                words.resize(dst / 64 + 1, 0);
                if let Some(last) = words.last_mut() {
                    *last |= bits << (dst % 64);
                }
            }
            src += n;
            dst += n;
            len -= n;
        }
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, dirty: &[u64]) -> Result<()> {
        let n = u32::try_from(dirty.len()).map_err(|_| bad())?;
        let bits = if let Some(last) = dirty.last() {
            n.checked_mul(64).and_then(|v| v.checked_sub(last.leading_zeros())).ok_or_else(bad)?
        } else {
            0
        };
        let size = n.checked_mul(8).and_then(|v| v.checked_add(20)).ok_or_else(bad)?;
        let payload = u32::try_from(self.token.len())
            .ok()
            .and_then(|v| v.checked_add(9))
            .and_then(|v| v.checked_add(size))
            .ok_or_else(bad)?;
        out.extend_from_slice(b"FSMN");
        out.extend_from_slice(&payload.to_be_bytes());
        out.extend_from_slice(&2u32.to_be_bytes());
        out.extend_from_slice(&self.token);
        out.push(0);
        for v in [size, bits, n + 1] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        // One marker and literal words; no compression is needed for correctness.
        out.extend_from_slice(&(u64::from(n) << 33).to_be_bytes());
        for word in dirty {
            out.extend_from_slice(&word.to_be_bytes());
        }
        out.extend_from_slice(&0u32.to_be_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_dirty_words_across_run_edges() -> Result<()> {
        let m = Monitor { version: 2, token: b"abc".to_vec(), dirty: vec![1 << 63, 1, 0, 1 << 3] };
        let mut dirty = Vec::new();
        m.copy(&mut dirty, 2, 0, 64);
        m.copy(&mut dirty, 67, 64, 147);
        assert_eq!(dirty, [(1 << 61) | (1 << 62), 0, 0, 1]);
        let mut data = Vec::new();
        m.write(&mut data, &dirty)?;
        let mut v1 = 1u32.to_be_bytes().to_vec();
        v1.extend_from_slice(&1234u64.to_be_bytes());
        v1.extend_from_slice(data.get(16..).ok_or_else(bad)?);
        let decoded = Monitor::parse(&v1, 211)?;
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.token, b"1234");
        assert_eq!(decoded.dirty, dirty);
        Ok(())
    }
}
