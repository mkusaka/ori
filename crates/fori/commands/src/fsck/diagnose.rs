use super::{Context, Error, HashKind, Path, PathBuf, Result, verify_pack};
use fori_core::FileDigest;
use std::io::{Read, Write, stderr};

pub(super) fn location(ctx: &Context<'_>, path: &Path) -> PathBuf {
    let layout = &ctx.repo.layout;
    if (layout.worktree.is_none() || ctx.cwd == layout.git_dir)
        && let Ok(relative) = path.strip_prefix(&layout.git_dir)
    {
        Path::new(".").join(relative)
    } else {
        layout.worktree.as_ref().and_then(|base| path.strip_prefix(base).ok()).unwrap_or(path).to_owned()
    }
}

// A malformed entry can stop the verifier before it reaches the trailer.
// Diagnose the physical file, never a good duplicate in another pack.
pub(super) fn pack<H: HashKind>(
    ctx: &Context<'_>,
    path: &Path,
    store: &super::ObjectStore<H>,
    inventory: &mut super::Inventory<H>,
) -> Result<()> {
    let index = verify_pack::index::<H>(path)?;
    index.verify_checksum()?;
    let mut offsets = index.reverse()?.iter().peekable();
    let io = |e| Error::io("read damaged pack", path, e);
    let (mut file, meta) = fori_odb::open_pack_file(path).map_err(io)?;
    let size = meta.len();
    let end = size.checked_sub(H::LEN as u64).ok_or_else(|| Error::corrupt("short pack"))?;
    let display = location(ctx, path);
    let mut hash = H::File::default();
    let mut buf = [0; 32768];
    let mut start = 0;
    while start < end {
        let len = (end - start).min(buf.len() as u64) as usize;
        let chunk = buf.get_mut(..len).ok_or_else(|| Error::corrupt("short pack"))?;
        file.read_exact(chunk).map_err(io)?;
        hash.update(chunk);
        let next = start + len as u64;
        while let Some(&(offset, _)) = offsets.next_if(|(offset, _)| *offset < next) {
            let Some(pos) = offset.checked_sub(start) else { continue };
            if let Some(byte) = chunk.get(pos as usize) {
                let kind = (byte >> 4) & 7;
                if matches!(kind, 0 | 5) {
                    let _ = writeln!(
                        stderr().lock(),
                        "error: unknown object type {kind} at offset {offset} in {}",
                        display.display()
                    );
                }
            }
        }
        start = next;
    }
    let mut trailer = H::Bytes::default();
    file.read_exact(trailer.as_mut()).map_err(io)?;
    let damaged = hash.finish().as_bytes() != trailer.as_ref();
    if damaged {
        let _ = writeln!(stderr().lock(), "error: {} pack checksum mismatch", display.display());
    }
    if index.checksum().as_bytes() != trailer.as_ref() {
        let _ = writeln!(stderr().lock(), "error: {} pack checksum does not match its index", display.display());
    } else if damaged {
        store.fsck_whole_entries(&index, (file, meta), |id, kind| match kind {
            Ok(kind) => inventory.found(id, Some(kind)),
            Err(err) => {
                let damage = if err.is_hash_path_mismatch() { super::Damage::Hash } else { super::Damage::Decode };
                super::lookup(&mut inventory.nodes, id).damaged = Some(damage);
            }
        })?;
    }
    Ok(())
}
