use super::{Batch, ReceiveOptions, ReceivedPack, invalid, io_error};
use crate::write::shared;
use fori_core::{Error, FileDigest, FileMode, HashKind, Id, Reason, Result, TempFile};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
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
fn indexes<H: HashKind>(batch: Batch<H>) -> Result<(Vec<u8>, Vec<u8>)> {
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
    let mut index = b"\xfftOc\0\0\0\x02".to_vec();
    let mut total = 0u32;
    for count in fanout {
        total = total.checked_add(count).ok_or_else(invalid)?;
        index.extend_from_slice(&total.to_be_bytes());
    }
    for row in &rows {
        index.extend_from_slice(row.id.as_bytes());
    }
    for row in &rows {
        index.extend_from_slice(&row.crc.to_be_bytes());
    }
    let mut big = Vec::new();
    let mut order = vec![0u32; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        *order.get_mut(row.order).ok_or_else(invalid)? = u32::try_from(i).map_err(|_| invalid())?;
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
fn add(temp: TempFile, path: PathBuf, keep: bool) -> Result<bool> {
    let file = temp.file().try_clone().map_err(io_error)?;
    match temp.persist_new(&path) {
        Ok(()) => Ok(true),
        Err(e)
            if matches!(e.reason(),Reason::Io{source,..} if source.kind()==io::ErrorKind::AlreadyExists)
                && path.is_file() =>
        {
            if !keep {
                compare(&file, &path)?;
            }
            Ok(false)
        }
        Err(e) => Err(e),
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
    let (index, reverse) = indexes(batch)?;
    if idx == pack
        || (!opts.no_reverse_index && (rev == idx || rev == pack))
        || (opts.keep.is_some() && pack.with_extension("keep") == idx)
    {
        return Err(Error::invalid("conflicting pack output paths"));
    }
    let mut files = Vec::new();
    let installing = temp.is_some();
    if let Some(temp) = temp {
        files.push((temp, pack.clone()));
    }
    if !opts.no_reverse_index {
        files.push((sidecar(&rev, reverse, checksum)?, rev));
    }
    files.push((sidecar(&idx, index, checksum)?, idx));
    for (i, (file, _)) in files.iter().enumerate() {
        shared(file.path(), mode)?;
        if if installing && i == 0 { opts.fsync_pack } else { opts.fsync_index } {
            fori_core::fsync(file.file()).map_err(|e| Error::io("sync", file.path(), e))?;
        }
    }
    for (file, path) in &files {
        if path.try_exists().map_err(io_error)? {
            compare(file.file(), path)?;
        }
    }
    let mut kept = false;
    if let Some(message) = &opts.keep {
        let mut keep = TempFile::new(pack.parent().ok_or_else(invalid)?, FileMode::Private)?;
        if !message.is_empty() {
            keep.write_all(message).map_err(io_error)?;
            keep.write_all(b"\n").map_err(io_error)?;
        }
        shared(keep.path(), mode)?;
        kept = add(keep, pack.with_extension("keep"), true)?;
    }
    for (file, path) in files {
        // Another writer may already rely on a link once it is visible.
        add(file, path, false)?;
    }
    Ok(ReceivedPack { checksum, count, kept, tail })
}
