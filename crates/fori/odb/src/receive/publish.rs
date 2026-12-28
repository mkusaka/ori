use super::{Batch, ReceiveOptions, ReceivedPack, invalid, io_error};
use crate::write::shared;
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, Result, TempFile};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

struct Row<H: HashKind> {
    id: Id<H>,
    offset: u64,
    crc: u32,
    order: usize,
}
fn sidecar<H: HashKind>(path: &Path, mut data: Vec<u8>, checksum: Id<H>) -> Result<TempFile> {
    data.extend_from_slice(checksum.as_bytes());
    let mut hash = H::File::default();
    hash.update(&data);
    data.extend_from_slice(hash.finish().as_bytes());
    let mut file = TempFile::new(path.parent().ok_or_else(invalid)?, FileMode::ReadOnly)?;
    file.write_all(&data).map_err(io_error)?;
    Ok(file)
}
fn indexes<H: HashKind>(batch: Batch<H>, v1: bool) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    let mut fanout = [0u32; 256];
    for (order, item) in batch.items.into_iter().enumerate() {
        let (id, _) = item.resolved.ok_or_else(invalid)?;
        let bucket = usize::from(*id.as_bytes().first().ok_or_else(invalid)?);
        let count = fanout.get_mut(bucket).ok_or_else(invalid)?;
        *count = count.checked_add(1).ok_or_else(invalid)?;
        rows.push(Row { id, order, offset: item.offset, crc: item.crc });
    }
    rows.sort_unstable_by_key(|r| r.id);
    if rows.windows(2).any(|w| matches!(w,[a,b] if a.id==b.id)) {
        return Err(Error::corrupt("duplicate pack object"));
    }
    let v1 = v1 && rows.iter().all(|row| row.offset < 0x8000_0000);
    let mut index = if v1 { Vec::new() } else { b"\xfftOc\0\0\0\x02".to_vec() };
    let mut total = 0u32;
    for count in fanout {
        total = total.checked_add(count).ok_or_else(invalid)?;
        index.extend_from_slice(&total.to_be_bytes());
    }
    for row in &rows {
        if v1 {
            index.extend_from_slice(&(row.offset as u32).to_be_bytes());
        }
        index.extend_from_slice(row.id.as_bytes());
    }
    if !v1 {
        for row in &rows {
            index.extend_from_slice(&row.crc.to_be_bytes());
        }
    }
    let mut big = Vec::new();
    let mut order = vec![0u32; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        *order.get_mut(row.order).ok_or_else(invalid)? = u32::try_from(i).map_err(|_| invalid())?;
        if v1 {
            continue;
        }
        let offset = if row.offset < 0x8000_0000 {
            row.offset as u32
        } else {
            let n = u32::try_from(big.len()).map_err(|_| invalid())?;
            big.push(row.offset);
            n | 0x8000_0000
        };
        index.extend_from_slice(&offset.to_be_bytes());
    }
    for offset in big {
        index.extend_from_slice(&offset.to_be_bytes());
    }
    let mut reverse = b"RIDX\0\0\0\x01".to_vec();
    reverse.extend_from_slice(&(if H::LEN == 20 { 1u32 } else { 2 }).to_be_bytes());
    for n in order {
        reverse.extend_from_slice(&n.to_be_bytes());
    }
    Ok((index, reverse))
}

fn close_writer(file: &mut TempFile) -> Result<()> {
    let reader = fs::File::open(file.path()).map_err(io_error)?;
    let writer = std::mem::replace(file.file_mut(), reader);
    fori_core::close(writer).map_err(|e| Error::io("close", file.path(), e))
}
fn compare(file: &fs::File, path: &Path) -> Result<()> {
    let other = fs::File::open(path).map_err(io_error)?;
    let len = file.metadata().map_err(io_error)?.len();
    let conflict = || Error::invalid(format!("different file already exists: {}", path.display()));
    if other.metadata().map_err(io_error)?.len() != len {
        return Err(conflict());
    }
    let mut a = [0; 32768];
    let mut b = [0; 32768];
    let mut pos = 0;
    while pos < len {
        let n = (len - pos).min(a.len() as u64) as usize;
        file.read_exact_at(&mut a[..n], pos).map_err(io_error)?;
        other.read_exact_at(&mut b[..n], pos).map_err(io_error)?;
        if a[..n] != b[..n] {
            return Err(conflict());
        }
        pos += n as u64;
    }
    Ok(())
}
// Keep the private names and descriptors alive until the last link succeeds. This
// also prevents inode reuse if another writer removes or replaces one of our links.
struct Publication<H: HashKind> {
    pack: PathBuf,
    checksum: Id<H>,
    links: Vec<(TempFile, PathBuf)>,
}
impl<H: HashKind> Publication<H> {
    fn new(pack: PathBuf, checksum: Id<H>) -> Self {
        Self { pack, checksum, links: Vec::with_capacity(4) }
    }
    fn link(&mut self, temp: TempFile, path: PathBuf, keep: bool) -> Result<bool> {
        match fs::hard_link(temp.path(), &path) {
            Ok(()) => {
                self.links.push((temp, path));
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_file() => {
                if !keep {
                    compare(temp.file(), &path)?;
                }
                Ok(false)
            }
            Err(e) => Err(Error::io("link", path, e)),
        }
    }
    fn commit(mut self) {
        self.links.clear();
    }
    fn adopted(&self) -> bool {
        // Even with a custom -o, another Git may have finished the canonical index.
        let Ok(file) = fs::File::open(self.pack.with_extension("idx")) else { return false };
        let Some(pos) = file.metadata().ok().and_then(|m| m.len().checked_sub((2 * H::LEN) as u64)) else {
            return false;
        };
        let mut buf = H::Bytes::default();
        file.read_exact_at(buf.as_mut(), pos).is_ok() && buf.as_ref() == self.checksum.as_bytes()
    }
}
impl<H: HashKind> Drop for Publication<H> {
    fn drop(&mut self) {
        for (file, path) in self.links.iter().rev() {
            if (path == &self.pack || path == &self.pack.with_extension("rev")) && self.adopted() {
                continue;
            }
            if let (Ok(ours), Ok(current)) = (file.file().metadata(), fs::symlink_metadata(path))
                && (ours.dev(), ours.ino()) == (current.dev(), current.ino())
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}
pub(super) fn install<H: HashKind>(
    temp: Option<TempFile>,
    batch: Batch<H>,
    dir: &Path,
    opts: &ReceiveOptions,
    mode: i32,
) -> Result<ReceivedPack<H>> {
    let mut batch = batch;
    let tail = std::mem::take(&mut batch.tail);
    let checksum = batch.checksum;
    let count = u32::try_from(batch.items.len()).map_err(|_| invalid())?;
    let pack = opts.pack_path.clone().unwrap_or_else(|| dir.join(format!("pack-{checksum}.pack")));
    let idx = opts.output.clone().unwrap_or_else(|| pack.with_extension("idx"));
    let rev = idx.with_extension("rev");
    let (index, reverse) = indexes(batch, opts.index_v1)?;
    if idx == pack
        || (!opts.no_reverse_index && (rev == idx || rev == pack))
        || (opts.keep.is_some() && pack.with_extension("keep") == idx)
    {
        return Err(Error::invalid("conflicting pack output paths"));
    }
    let mut files = Vec::new();
    let installing = temp.is_some();
    let exclusive = installing && opts.pack_path.is_some();
    if exclusive && pack.try_exists().map_err(io_error)? {
        return Err(Error::invalid("pack already exists"));
    }
    if let Some(temp) = temp {
        files.push((temp, pack.clone()));
    }
    if !opts.no_reverse_index {
        files.push((sidecar(&rev, reverse, checksum)?, rev));
    }
    files.push((sidecar(&idx, index, checksum)?, idx));
    for (i, (file, _)) in files.iter_mut().enumerate() {
        shared(file.path(), mode)?;
        if if installing && i == 0 { opts.fsync_pack } else { opts.fsync_index } {
            fori_core::fsync(file.file()).map_err(|e| Error::io("sync", file.path(), e))?;
        }
        close_writer(file)?;
    }
    for (file, path) in &files {
        if let Ok(meta) = fs::symlink_metadata(path)
            && !meta.is_file()
        {
            return Err(Error::invalid("pack destination is not a regular file"));
        }
        if installing && path.try_exists().map_err(io_error)? {
            compare(file.file(), path)?;
        }
    }
    let mut publication = Publication::new(pack.clone(), checksum);
    let mut kept = false;
    if let Some(message) = &opts.keep {
        let mut keep = TempFile::new(pack.parent().ok_or_else(invalid)?, FileMode::Private)?;
        if !message.is_empty() {
            keep.write_all(message).map_err(io_error)?;
            keep.write_all(b"\n").map_err(io_error)?;
        }
        shared(keep.path(), mode)?;
        close_writer(&mut keep)?;
        kept = publication.link(keep, pack.with_extension("keep"), true)?;
    }
    for (file, path) in files {
        if !installing && path.try_exists().map_err(io_error)? {
            file.persist(&path)?;
        } else if !publication.link(file, path.clone(), false)? && exclusive && path == pack {
            return Err(Error::invalid("pack already exists"));
        }
    }
    publication.commit();
    Ok(ReceivedPack { checksum, count, kept, tail })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fori_core::Sha1;

    #[test]
    fn peer_adopts_pack_before_custom_index_failure() -> Result<()> {
        let dir = std::env::temp_dir();
        let mut temp = TempFile::new(&dir, FileMode::ReadOnly)?;
        let pack = temp.path().with_extension("pack");
        let idx = pack.with_extension("idx");
        let mut hash = <Sha1 as HashKind>::File::default();
        let header = b"PACK\x00\x00\x00\x02\x00\x00\x00\x00";
        hash.update(header);
        let checksum = hash.finish();
        temp.write_all(header).map_err(io_error)?;
        temp.write_all(checksum.as_bytes()).map_err(io_error)?;
        let mut publishing = Publication::new(pack.clone(), checksum);
        assert!(publishing.link(temp, pack.clone(), false)?);
        // Model the other process publishing the canonical index after our pack link.
        let mut empty = b"\xfftOc\0\0\0\x02".to_vec();
        empty.resize(1032, 0);
        sidecar(&idx, empty, checksum)?.persist_new(&idx)?;
        let other = TempFile::new(&dir, FileMode::ReadOnly)?;
        assert!(publishing.link(other, dir.clone(), false).is_err());
        drop(publishing);
        assert!(pack.is_file() && idx.is_file());
        fs::remove_file(idx).map_err(io_error)?;
        fs::remove_file(pack).map_err(io_error)?;
        Ok(())
    }
}
