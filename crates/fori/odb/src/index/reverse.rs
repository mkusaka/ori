use super::{Index, Table, invalid};
use fori_core::{Error, HashKind, Result};

impl<H: HashKind> Index<H> {
    fn reverse_table(&self) -> Result<Option<&Table>> {
        if let Some(table) = self.rev.get() {
            return Ok(table.as_ref());
        }
        let table = Table::open(&self.path.with_extension("rev"))?;
        if let Some(t) = &table {
            let end = 12 + self.count * 4;
            let minimum = 12 + 2 * H::LEN;
            let reason = if t.len() < minimum {
                Some("is too small".to_owned())
            } else if t.len() != end + 2 * H::LEN {
                Some("is corrupt".to_owned())
            } else {
                let header = t.read::<12>(0)?;
                let ([signature, version, hash], []) = header.as_chunks::<4>() else { return Err(invalid()) };
                let version = u32::from_be_bytes(*version);
                let hash = u32::from_be_bytes(*hash);
                let expected = if H::LEN == 20 { 1 } else { 2 };
                if signature != b"RIDX" {
                    Some("has unknown signature".to_owned())
                } else if version != 1 {
                    Some(format!("has unsupported version {version}"))
                } else if hash != expected {
                    Some(format!("has unsupported hash id {hash}"))
                } else {
                    None
                }
            };
            if let Some(reason) = reason {
                let path = self.path.with_extension("rev");
                let cwd = std::env::current_dir().ok();
                let file = cwd.as_ref().and_then(|p| path.strip_prefix(p).ok()).unwrap_or(&path);
                return Err(Error::corrupt(format!("reverse-index file {} {reason}", file.display())));
            }
            let mut checksum = H::Bytes::default();
            t.copy(end, checksum.as_mut())?;
            if checksum.as_ref() != self.checksum.as_bytes() {
                return Err(invalid());
            }
        }
        Ok(self.rev.get_or_init(|| table).as_ref())
    }
    /// Bulk clients require the whole physical order. With no .rev file,
    /// sorting a validated offset table is also the single-lookup fallback.
    pub fn reverse(&self) -> Result<&[(u64, usize)]> {
        self.order(false)
    }
    pub(crate) fn order(&self, ignore_rev: bool) -> Result<&[(u64, usize)]> {
        // Never let a previous display fallback satisfy a strict lookup,
        // even when the same catalog is subsequently used for verification.
        let cache = if ignore_rev { &self.display_order } else { &self.reverse };
        if let Some(order) = cache.get() {
            return Ok(order);
        }
        self.bulk()?;
        // The resident index already covers one complete row per entry.
        let mut order = Vec::new();
        order.try_reserve_exact(self.count).map_err(|_| invalid())?;
        if !ignore_rev && let Some(rev) = self.reverse_table()? {
            rev.all()?;
            for i in 0..self.count {
                let row = rev.word(12 + 4 * i)?;
                if row >= self.count {
                    return Err(Error::corrupt(format!("invalid rev-index position {row} at {i}")));
                }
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
        Ok(cache.get_or_init(|| order))
    }
    /// Display lookups can derive physical order after a damaged sidecar.
    /// Keep this separate from strict lookups, as for fsck diagnostics.
    pub(crate) fn storage_position(
        &self,
        pos: u64,
        in_memory: bool,
        report: Option<fn(&str)>,
    ) -> Result<(usize, Option<u64>)> {
        if in_memory {
            return Self::position(self.order(true)?, pos);
        }
        if report.is_some()
            && let Some(order) = self.display_order.get()
        {
            return Self::position(order, pos);
        }
        match self.physical(pos) {
            Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_)) => {
                let Some(report) = report else { return Err(e) };
                if !self.path.with_extension("rev").is_file() {
                    return Err(e);
                }
                if let fori_core::Reason::Corrupt(message) = e.reason()
                    && message.starts_with("reverse-index file ")
                {
                    report(message);
                }
                Self::position(self.order(true)?, pos)
            }
            result => result,
        }
    }
    fn position(order: &[(u64, usize)], pos: u64) -> Result<(usize, Option<u64>)> {
        let rank = order.binary_search_by_key(&pos, |r| r.0).map_err(|_| invalid())?;
        Ok((order.get(rank).ok_or_else(invalid)?.1, order.get(rank + 1).map(|r| r.0)))
    }
    pub(crate) fn physical(&self, pos: u64) -> Result<(usize, Option<u64>)> {
        if self.reverse.get().is_some() || self.reverse_table()?.is_none_or(|t| t.resident() && self.bytes.resident()) {
            return Self::position(self.reverse()?, pos);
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
