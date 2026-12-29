//! Local repack trusts the object names in a checksummed v2 index, not
//! arbitrary input to index-pack. Keep this evidence separate from a full
//! object verification: in particular it must never satisfy verify_contents.
use super::invalid;
use crate::{
    PackIndex, ReceivedPack,
    index::PackStamp,
    pack::{self, Entry},
    receive::Row,
};
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use std::{
    fs::File,
    io::{BufReader, Read},
    ops::Deref,
};

const BLOCK: usize = 256 << 10;

/// The pack checksum binds the bytes, not their names. Also bind the exact
/// physical index rows emitted by the writer, including rewritten CRCs.
pub struct RepackReceipt<H: HashKind> {
    installed: ReceivedPack<H>,
    rows: Id<H>,
}
impl<H: HashKind> Deref for RepackReceipt<H> {
    type Target = ReceivedPack<H>;
    fn deref(&self) -> &Self::Target {
        &self.installed
    }
}
impl<H: HashKind> RepackReceipt<H> {
    pub(super) fn fingerprint(rows: &[Row<H>]) -> Id<H> {
        let mut hash = H::File::default();
        for row in rows {
            append(&mut hash, row.id, row.offset, row.crc);
        }
        hash.finish()
    }
    pub(super) fn new(installed: ReceivedPack<H>, rows: Id<H>) -> Self {
        Self { installed, rows }
    }
    pub(super) fn into_pack(self) -> ReceivedPack<H> {
        self.installed
    }
}
fn append<H: HashKind>(hash: &mut H::File, id: Id<H>, offset: u64, crc: u32) {
    hash.update(id.as_bytes());
    hash.update(&offset.to_be_bytes());
    hash.update(&crc.to_be_bytes());
}

impl<H: HashKind> PackIndex<H> {
    fn stamp(&self, file: &File) -> Result<PackStamp> {
        file.metadata().map(PackStamp::from).map_err(|e| Error::io("stat", &self.path, e))
    }
    pub(super) fn check_pinned(&self, file: &File) -> Result<()> {
        if let Some((stamp, _)) = self.repack.get() {
            if *stamp != self.stamp(file)? {
                return Err(Error::corrupt("repack source changed"));
            }
            return Ok(());
        }
        self.verify_file(file)
    }

    /// Check every source member, even ones that will not be copied. The
    /// caller guards the pack and index identities through the walk and
    /// retirement. Only a CRC-checked chain can supply a type hint.
    pub fn verify_repack_source(&self) -> Result<()> {
        let _phase = fori_core::trace::region("fori-repack", "source-check");
        if self.count() == 0 || self.crc(0)?.is_none() {
            return self.verify_contents();
        }
        self.verify_checksum()?;
        self.verify_names()?;
        self.verify_reverse_index()?;
        let order = self.reverse()?;
        let file = File::open(&self.path).map_err(|e| Error::io("open", &self.path, e))?;
        let before = self.stamp(&file)?;
        let io = |e| Error::io("read", &self.path, e);
        let end = file.metadata().map_err(io)?.len().checked_sub(H::LEN as u64).ok_or_else(invalid)?;
        let mut input = BufReader::with_capacity(BLOCK, &file);
        let mut header = [0; 12];
        input.read_exact(&mut header).map_err(io)?;
        if !matches!(header.get(..8), Some(b"PACK\0\0\0\x02" | b"PACK\0\0\0\x03"))
            || header.get(8..) != Some((self.count() as u32).to_be_bytes().as_slice())
            || order.first().is_none_or(|r| r.0 != 12)
        {
            return Err(invalid());
        }
        let mut digest = H::File::default();
        digest.update(&header);
        // Every row is assigned once. A delta may consult only an earlier
        // row, and nothing escapes until the entire pack checks out.
        let mut kinds = vec![ObjectKind::Blob; self.count()];
        let mut block = vec![0; BLOCK];
        for (rank, &(start, row)) in order.iter().enumerate() {
            let next = order.get(rank + 1).map_or(end, |r| r.0);
            let len = next.checked_sub(start).filter(|&n| n > 0 && next <= end).ok_or_else(invalid)?;
            let mut remaining = len;
            let mut crc = crc32fast::Hasher::new();
            let mut kind = None;
            while remaining != 0 {
                let n = remaining.min(BLOCK as u64) as usize;
                let bytes = block.get_mut(..n).ok_or_else(invalid)?;
                input.read_exact(bytes).map_err(io)?;
                crc.update(bytes);
                digest.update(bytes);
                if remaining == len {
                    let mut raw = &*bytes;
                    let (entry, size) = pack::header::<H>(&mut raw, start)?;
                    let compressed = len - (n - raw.len()) as u64;
                    // A zlib stream has a header, deflate blocks and Adler32.
                    // Even backreferences cannot emit over 1032 bytes per byte.
                    let &[cmf, flags] = raw.first_chunk::<2>().ok_or_else(invalid)?;
                    if compressed < 8
                        || size > compressed.saturating_mul(1032)
                        || cmf & 15 != 8
                        || cmf >> 4 > 7
                        || flags & 32 != 0
                        || !u16::from_be_bytes([cmf, flags]).is_multiple_of(31)
                        || !matches!(entry, Entry::Whole(_)) && size < 2
                    {
                        return Err(invalid());
                    }
                    kind = Some(match entry {
                        Entry::Whole(kind) => kind,
                        delta => {
                            let base = match delta {
                                Entry::Ofs(pos) => pos,
                                Entry::Ref(id) => self.find(&id)?.ok_or_else(invalid)?,
                                Entry::Whole(_) => return Err(invalid()),
                            };
                            // A forward REF may be legitimate, but needs the
                            // full resolver (including its cycle checks).
                            if base >= start {
                                return self.verify_contents();
                            }
                            let pos = order.binary_search_by_key(&base, |r| r.0).map_err(|_| invalid())?;
                            let parent = order.get(pos).ok_or_else(invalid)?.1;
                            *kinds.get(parent).ok_or_else(invalid)?
                        }
                    });
                }
                remaining -= n as u64;
            }
            if Some(crc.finalize()) != self.crc(row)? {
                return Err(Error::corrupt("bad packed object CRC"));
            }
            *kinds.get_mut(row).ok_or_else(invalid)? = kind.ok_or_else(invalid)?;
        }
        let mut trailer = H::Bytes::default();
        input.read_exact(trailer.as_mut()).map_err(io)?;
        if digest.finish() != self.checksum()
            || trailer.as_ref() != self.checksum().as_bytes()
            || before != self.stamp(&file)?
        {
            return Err(invalid());
        }
        let (stamp, _) = self.repack.get_or_init(|| (before, kinds));
        if *stamp != self.stamp(&file)? {
            return Err(invalid());
        }
        Ok(())
    }

    /// Check the actual installed bytes and rows, including adoption of an
    /// existing canonical pack. A copied name alone never proves equality.
    pub fn verify_repack_output(&self, receipt: &RepackReceipt<H>) -> Result<()> {
        if receipt.checksum != self.checksum() || receipt.count as usize != self.count() {
            return Err(invalid());
        }
        if self.count() == 0 || self.crc(0)?.is_none() {
            return self.verify_contents();
        }
        self.verify_checksum()?;
        self.verify_names()?;
        self.verify_reverse_index()?;
        let mut rows = H::File::default();
        for &(offset, row) in self.reverse()? {
            append(&mut rows, self.id(row)?, offset, self.crc(row)?.ok_or_else(invalid)?);
        }
        if rows.finish() != receipt.rows {
            return Err(Error::corrupt("replacement index changed"));
        }
        let mut file = File::open(&self.path).map_err(|e| Error::io("open", &self.path, e))?;
        let before = self.stamp(&file)?;
        let io = |e| Error::io("read", &self.path, e);
        let mut remaining = file.metadata().map_err(io)?.len().checked_sub(H::LEN as u64).ok_or_else(invalid)?;
        let mut digest = H::File::default();
        let mut block = vec![0; BLOCK];
        while remaining > 0 {
            let n = remaining.min(BLOCK as u64) as usize;
            let bytes = block.get_mut(..n).ok_or_else(invalid)?;
            file.read_exact(bytes).map_err(io)?;
            digest.update(bytes);
            remaining -= n as u64;
        }
        let mut trailer = H::Bytes::default();
        file.read_exact(trailer.as_mut()).map_err(io)?;
        if digest.finish() != receipt.checksum
            || trailer.as_ref() != receipt.checksum.as_bytes()
            || before != self.stamp(&file)?
        {
            return Err(Error::corrupt("replacement pack changed"));
        }
        Ok(())
    }
}
