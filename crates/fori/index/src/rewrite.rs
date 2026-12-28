use super::{Index, decode::bad};
use fori_core::{Error, HashKind, Result};

impl<H: HashKind> Index<H> {
    /// Install the completed TREE without changing entry bytes or FSMN positions.
    pub fn with_cache_tree(&self, payload: &[u8], skip_hash: bool) -> Result<Vec<u8>> {
        if self.extension(b"link").is_some() {
            return Err(Error::unsupported("cache-tree requires shared index"));
        }
        self.decode_cache(payload)?;
        let len = u32::try_from(payload.len()).map_err(|_| bad())?;
        let mut out = Vec::with_capacity(self.bytes.len());
        out.extend_from_slice(self.bytes.get(..self.end).ok_or_else(bad)?);
        let mut pending = true;
        for ext in &self.extensions {
            if matches!(&ext.tag, b"TREE" | b"EOIE") {
                continue;
            }
            if pending && ext.tag != *b"IEOT" {
                out.extend_from_slice(b"TREE");
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(payload);
                pending = false;
            }
            let start = ext.payload.start.checked_sub(8).ok_or_else(bad)?;
            out.extend_from_slice(self.bytes.get(start..ext.payload.end).ok_or_else(bad)?);
        }
        if pending {
            out.extend_from_slice(b"TREE");
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(payload);
        }
        super::encode::finish::<H>(&mut out, 0, skip_hash)?;
        Ok(out)
    }
    /// Copy the original records, dropping unknown optional extensions. EOIE
    /// covers extension headers, so discard it if any were omitted.
    pub fn rewrite(&self, skip_hash: bool, out: &mut Vec<u8>) -> Result<()> {
        let start = out.len();
        out.extend_from_slice(self.bytes.get(..self.end).ok_or_else(bad)?);
        let known = self
            .extensions
            .iter()
            .try_fold(self.end, |n, e| n.checked_add(8)?.checked_add(e.payload.len()))
            .ok_or_else(bad)?;
        for ext in &self.extensions {
            if ext.tag == *b"EOIE" && known != self.bytes.len() - H::LEN {
                continue;
            }
            let from = ext.payload.start.checked_sub(8).ok_or_else(bad)?;
            out.extend_from_slice(self.bytes.get(from..ext.payload.end).ok_or_else(bad)?);
        }
        super::encode::finish::<H>(out, start, skip_hash)
    }
}
