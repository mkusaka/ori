//! Local repack trusts the object names in a checksummed v2 index, not
//! arbitrary input to index-pack. Keep this evidence separate from a full
//! object verification: in particular it must never satisfy verify_contents.
use super::invalid;
use crate::{
    PackIndex, ReceivedPack,
    index::{PackStamp, RepackSource},
    pack::{self, Entry},
    receive::Row,
};
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    ops::Deref,
    os::unix::fs::FileExt,
    path::Path,
};

const BLOCK: usize = 256 << 10;

/// The pack checksum binds the bytes, not their names. Also bind the exact
/// physical index rows emitted by the writer, including rewritten CRCs.
pub struct RepackReceipt<H: HashKind> {
    installed: ReceivedPack<H>,
    rows: Id<H>,
    published: Option<PackStamp>,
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
    pub(super) fn new(installed: ReceivedPack<H>, rows: Id<H>, published: Option<PackStamp>) -> Self {
        Self { installed, rows, published }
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

// Digest at buffer-fill granularity, not once for every small object.
// The Take stops immediately before the pack trailer.
struct Hashing<'a, H: HashKind> {
    file: io::Take<&'a File>,
    digest: &'a mut H::File,
}
impl<H: HashKind> Read for Hashing<'_, H> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.digest.update(&buf[..n]);
        Ok(n)
    }
}

fn member<H: HashKind>(input: &mut impl BufRead, start: u64, len: u64, path: &Path) -> Result<(Entry<H>, u32)> {
    let io = |e| Error::io("read", path, e);
    let available = input.fill_buf().map_err(io)?;
    let mut prefix = [0; 64];
    // Borrow complete members directly. For a split member the longest
    // size, base reference and zlib header fit in the first 64 bytes.
    let (bytes, consume) = if len <= available.len() as u64 {
        (available.get(..len as usize).ok_or_else(invalid)?, len as usize)
    } else {
        let n = len.min(prefix.len() as u64) as usize;
        let bytes = prefix.get_mut(..n).ok_or_else(invalid)?;
        input.read_exact(bytes).map_err(io)?;
        (&*bytes, 0)
    };
    let entry = classify::<H>(bytes, start, len)?;
    let mut crc = crc32fast::Hasher::new();
    crc.update(bytes);
    let mut remaining = len - bytes.len() as u64;
    input.consume(consume);
    while remaining != 0 {
        let chunk = input.fill_buf().map_err(io)?;
        let n = remaining.min(chunk.len() as u64) as usize;
        if n == 0 {
            return Err(invalid());
        }
        crc.update(chunk.get(..n).ok_or_else(invalid)?);
        input.consume(n);
        remaining -= n as u64;
    }
    Ok((entry, crc.finalize()))
}

fn classify<H: HashKind>(bytes: &[u8], start: u64, len: u64) -> Result<Entry<H>> {
    let mut raw = bytes;
    let (entry, size) = pack::header::<H>(&mut raw, start)?;
    let compressed = len - (bytes.len() - raw.len()) as u64;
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
    Ok(entry)
}

impl<H: HashKind> PackIndex<H> {
    fn stamp(&self, file: &File) -> Result<PackStamp> {
        file.metadata().map(PackStamp::from).map_err(|e| Error::io("stat", &self.path, e))
    }
    /// The bytes checked at `before` are still there. A writer refreshes a
    /// pack's times when it reuses an object in it, which changes no content.
    pub(crate) fn same_bytes(&self, before: &PackStamp, file: &File) -> Result<bool> {
        let now = self.stamp(file)?;
        if now == *before {
            return Ok(true);
        }
        let planned = self.checksum();
        let planned = planned.as_bytes();
        let mut end = H::Bytes::default();
        let Some(at) = before.size.checked_sub(planned.len() as u64).filter(|_| now.same_file(before)) else {
            return Ok(false);
        };
        file.read_exact_at(end.as_mut(), at).map_err(|e| Error::io("read", &self.path, e))?;
        Ok(end.as_ref() == planned)
    }
    pub(super) fn check_pinned(&self, file: &File) -> Result<()> {
        if let Some(source) = self.repack.get() {
            if !self.same_bytes(&source.stamp, file)? {
                return Err(Error::io(
                    "verify pack",
                    &self.path,
                    io::Error::new(io::ErrorKind::Interrupted, "repack source changed"),
                ));
            }
            return Ok(());
        }
        self.verify_file(file)
    }

    /// Prepare a tentative repack walk, never a retirement proof.
    pub fn prepare_repack_source(&self) -> Result<()> {
        self.inspect_source(false)
    }

    /// The caller must additionally guard both the pack and index identities.
    pub fn repack_source_checked(&self) -> bool {
        self.repack_complete.get().is_some()
            || self
                .verified
                .get()
                .is_some_and(|(stamp, _)| self.repack.get().is_none_or(|source| source.stamp.same_file(stamp)))
    }

    /// Check every source member, even ones that will not be copied. The
    /// caller guards the pack and index identities through the walk and
    /// retirement. Only a checked chain can supply a confirmed kind.
    pub fn verify_repack_source(&self) -> Result<()> {
        self.inspect_source(true)
    }

    fn inspect_source(&self, verify: bool) -> Result<()> {
        let _phase = fori_core::trace::region("fori-repack", "source-check");
        if self.count() == 0 || self.crc(0)?.is_none() {
            return self.verify_contents();
        }
        self.verify_checksum()?;
        self.verify_names()?;
        self.verify_reverse_index()?;
        let order = self.reverse()?;
        let (file, meta) = crate::open_pack_file(&self.path).map_err(|e| Error::io("open", &self.path, e))?;
        let before = PackStamp::from(meta);
        let io = |e| Error::io("read", &self.path, e);
        let end = file.metadata().map_err(io)?.len().checked_sub(H::LEN as u64).ok_or_else(invalid)?;
        let mut digest = H::File::default();
        let capacity = if verify { BLOCK } else { 12 };
        let mut input =
            BufReader::with_capacity(capacity, Hashing::<H> { file: (&file).take(end), digest: &mut digest });
        let mut header = [0; 12];
        input.read_exact(&mut header).map_err(io)?;
        if !matches!(header.get(..8), Some(b"PACK\0\0\0\x02" | b"PACK\0\0\0\x03"))
            || header.get(8..) != Some((self.count() as u32).to_be_bytes().as_slice())
            || order.first().is_none_or(|r| r.0 != 12)
        {
            return Err(invalid());
        }
        // For tentative selection coalesce nearby headers and skip large
        // bodies. No digest or CRC proof escapes this abbreviated scan.
        let mut page = vec![0; if verify { 0 } else { 16 << 10 }];
        let mut origin = 0;
        let mut limit = 0;
        // Every row is assigned once. A delta can only consult an earlier row.
        let mut kinds = vec![ObjectKind::Blob; self.count()];
        // Saturation simply disqualifies a complete-run copy.
        let mut depths = vec![0u8; self.count()];
        let (mut max_depth, mut deltas) = (0, 0);
        for (rank, &(start, row)) in order.iter().enumerate() {
            let next = order.get(rank + 1).map_or(end, |r| r.0);
            let len = next.checked_sub(start).filter(|&n| n > 0 && next <= end).ok_or_else(invalid)?;
            let entry = if verify {
                let (entry, crc) = member::<H>(&mut input, start, len, &self.path)?;
                if Some(crc) != self.crc(row)? {
                    return Err(Error::corrupt("bad packed object CRC"));
                }
                entry
            } else {
                let need = len.min(64);
                if start + need > limit {
                    origin = start;
                    let n = (end - start).min(page.len() as u64) as usize;
                    file.read_exact_at(page.get_mut(..n).ok_or_else(invalid)?, start).map_err(io)?;
                    limit = start + n as u64;
                }
                let at = (start - origin) as usize;
                classify::<H>(page.get(at..at + need as usize).ok_or_else(invalid)?, start, len)?
            };
            let kind = match entry {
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
                    let depth = depths.get(parent).ok_or_else(invalid)?.saturating_add(1);
                    *depths.get_mut(row).ok_or_else(invalid)? = depth;
                    max_depth = max_depth.max(depth);
                    deltas += 1;
                    *kinds.get(parent).ok_or_else(invalid)?
                }
            };
            *kinds.get_mut(row).ok_or_else(invalid)? = kind;
        }
        let mut trailer = H::Bytes::default();
        file.read_exact_at(trailer.as_mut(), end).map_err(io)?;
        if verify && digest.finish() != self.checksum()
            || trailer.as_ref() != self.checksum().as_bytes()
            || !self.same_bytes(&before, &file)?
        {
            return Err(invalid());
        }
        let source = self.repack.get_or_init(|| RepackSource { stamp: before, kinds, max_depth, deltas });
        if !self.same_bytes(&source.stamp, &file)? {
            return Err(invalid());
        }
        if verify {
            self.repack_complete.get_or_init(|| ());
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
        let (mut file, meta) = crate::open_pack_file(&self.path).map_err(|e| Error::io("open", &self.path, e))?;
        let before = PackStamp::from(meta);
        // Reuse a digest only for the exact file already checked: the
        // writer's published inode, or a previously verified source image.
        if receipt.published.as_ref() == Some(&before)
            || self.repack_complete.get().is_some() && self.repack.get().is_some_and(|source| source.stamp == before)
            || self.verified.get().is_some_and(|(stamp, _)| *stamp == before)
        {
            return Ok(());
        }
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
        if digest.finish() != receipt.checksum || trailer.as_ref() != receipt.checksum.as_bytes() {
            return Err(Error::corrupt("replacement pack changed"));
        }
        if !self.same_bytes(&before, &file)? {
            return Err(Error::io(
                "verify pack",
                &self.path,
                io::Error::new(io::ErrorKind::Interrupted, "replacement pack changed"),
            ));
        }
        Ok(())
    }
}

#[test]
fn member_boundaries() -> Result<()> {
    use fori_core::Sha256;

    // REF_DELTA for a 127-byte insertion. Split at every possible
    // byte including inside the size varint, base ID and zlib header.
    let mut delta = vec![0, 127, 127];
    delta.extend(0..127);
    let mut compressed = Vec::new();
    super::deflate(&mut super::Deflate::new(1, true, 15), &delta, &mut compressed)?;
    let mut bytes = vec![0xf2, 8];
    bytes.extend([42; Sha256::LEN]);
    bytes.extend(compressed);
    let len = bytes.len() as u64;
    let expected = crc32fast::hash(&bytes);
    let path = Path::new("test.pack");
    bytes.push(99);
    for capacity in 1..=bytes.len() {
        let mut input = BufReader::with_capacity(capacity, bytes.as_slice());
        let (entry, crc) = member::<Sha256>(&mut input, 128, len, path)?;
        assert!(matches!(entry, Entry::Ref(id) if id.as_bytes() == [42; Sha256::LEN]));
        assert_eq!(crc, expected);
        assert_eq!(input.fill_buf().map_err(|_| invalid())?, [99]);
        let mut short = BufReader::with_capacity(capacity, bytes.get(..capacity - 1).ok_or_else(invalid)?);
        assert!(member::<Sha256>(&mut short, 128, len + 1, path).is_err());
    }
    Ok(())
}
