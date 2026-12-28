use super::{Index, decode::bad};
use fori_core::{FileDigest, HashKind, Result};

impl<H: HashKind> Index<H> {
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
        if skip_hash {
            out.extend_from_slice(H::Bytes::default().as_ref());
        } else {
            let mut digest = H::File::default();
            digest.update(out.get(start..).ok_or_else(bad)?);
            out.extend_from_slice(digest.finish().as_bytes());
        }
        Ok(())
    }
}
