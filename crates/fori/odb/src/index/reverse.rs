use super::{Index, Table, invalid};
use fori_core::{HashKind, Result};

impl<H: HashKind> Index<H> {
    fn reverse_table(&self) -> Result<Option<&Table>> {
        if let Some(table) = self.rev.get() {
            return Ok(table.as_ref());
        }
        let table = Table::open(&self.path.with_extension("rev"))?;
        if let Some(t) = &table {
            let end = 12 + self.count * 4;
            if t.len() != end + 2 * H::LEN {
                return Err(invalid());
            }
            let header = t.read::<12>(0)?;
            let mut checksum = H::Bytes::default();
            t.copy(end, checksum.as_mut())?;
            if !header.starts_with(b"RIDX\0\0\0\x01")
                || header.get(8..) != Some(if H::LEN == 20 { b"\0\0\0\x01" } else { b"\0\0\0\x02" })
                || checksum.as_ref() != self.checksum.as_bytes()
            {
                return Err(invalid());
            }
        }
        Ok(self.rev.get_or_init(|| table).as_ref())
    }
    /// Bulk clients require the whole physical order. With no .rev file,
    /// sorting a validated offset table is also the single-lookup fallback.
    pub fn reverse(&self) -> Result<&[(u64, usize)]> {
        if let Some(order) = self.reverse.get() {
            return Ok(order);
        }
        self.bulk()?;
        // The resident index already covers one complete row per entry.
        let mut order = Vec::new();
        order.try_reserve_exact(self.count).map_err(|_| invalid())?;
        if let Some(rev) = self.reverse_table()? {
            rev.all()?;
            for i in 0..self.count {
                let row = rev.word(12 + 4 * i)?;
                order.push((self.offset(row)?, row));
            }
        } else {
            for row in 0..self.count {
                order.push((self.offset(row)?, row));
            }
            order.sort_unstable();
        }
        if !order.is_sorted_by(|a, b| a.0 < b.0) {
            return Err(invalid());
        }
        Ok(self.reverse.get_or_init(|| order))
    }
    pub(crate) fn physical(&self, pos: u64) -> Result<(usize, Option<u64>)> {
        if self.reverse.get().is_some() || self.reverse_table()?.is_none_or(|t| t.resident() && self.bytes.resident()) {
            let order = self.reverse()?;
            let rank = order.binary_search_by_key(&pos, |r| r.0).map_err(|_| invalid())?;
            return Ok((order.get(rank).ok_or_else(invalid)?.1, order.get(rank + 1).map(|r| r.0)));
        }
        let table = self.reverse_table()?.ok_or_else(invalid)?;
        let at = |rank: usize| -> Result<(u64, usize)> {
            if rank >= self.count {
                return Err(invalid());
            }
            let page = rank / 256 * 256;
            let row = table.with(12 + 4 * page..12 + 4 * (page + 256).min(self.count), |bytes| {
                let word = bytes.get((rank - page) * 4..).and_then(|s| s.first_chunk()).ok_or_else(invalid)?;
                Ok(u32::from_be_bytes(*word) as usize)
            })?;
            Ok((self.offset(row)?, row))
        };
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (off, row) = at(mid)?;
            match off.cmp(&pos) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    if mid > 0 && at(mid - 1)?.0 >= pos {
                        return Err(invalid());
                    }
                    let next = if mid + 1 < self.count { Some(at(mid + 1)?.0) } else { None };
                    if next.is_some_and(|end| end <= pos) {
                        return Err(invalid());
                    }
                    return Ok((row, next));
                }
            }
        }
        Err(invalid())
    }
}
