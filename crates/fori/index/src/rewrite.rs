use super::{Index, decode::bad};
use fori_core::{HashKind, Result};

impl<H: HashKind> Index<H> {
    /// Install the completed TREE without changing entry bytes or FSMN positions.
    pub(super) fn replace_cache(&self, payload: &[u8], skip_hash: bool, out: &mut Vec<u8>) -> Result<()> {
        Self::decode_cache(payload, self.len())?;
        let len = u32::try_from(payload.len()).map_err(|_| bad())?;
        let image_start = out.len();
        out.extend_from_slice(self.bytes.get(..self.end).ok_or_else(bad)?);
        let end = out.len();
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
        if self.extension(b"EOIE").is_some() {
            Self::eoie(out, image_start, end)?;
        }
        super::encode::finish::<H>(out, image_start, skip_hash)
    }
    /// Copy the original records and rebuild EOIE over known headers.
    pub fn rewrite(&self, skip_hash: bool, out: &mut Vec<u8>) -> Result<()> {
        let start = out.len();
        out.extend_from_slice(self.bytes.get(..self.end).ok_or_else(bad)?);
        let end = out.len();
        for ext in &self.extensions {
            if ext.tag == *b"EOIE" {
                continue;
            }
            let from = ext.payload.start.checked_sub(8).ok_or_else(bad)?;
            out.extend_from_slice(self.bytes.get(from..ext.payload.end).ok_or_else(bad)?);
        }
        if self.extension(b"EOIE").is_some() {
            Self::eoie(out, start, end)?;
        }
        super::encode::finish::<H>(out, start, skip_hash)
    }
}
