use super::{Plan, Selection};
use crate::{Context, effects::bitmap::Sidecar, prune_packed::Stamp, repack::bitmap};
use fori_core::{Error, FileMode, HashKind, Result, TempFile};
use fori_odb::{ObjectStore, PackStats, ReceiveOptions};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{self, Seek, Write};

pub(super) fn write<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    plan: &Plan,
    prefix: &OsStr,
    mut selection: Selection<H>,
) -> Result<(PackStats<H>, u64)> {
    let storage = ctx.storage()?;
    let mut options = ReceiveOptions {
        index_v1: plan.index_v1,
        index_offset_limit: plan.index_offset_limit,
        adopt_identical: true,
        fsync_method: storage.fsync_method,
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        no_reverse_index: !storage.write_reverse_index,
        ..Default::default()
    };
    if plan.limit != 0 || plan.write_bitmap {
        // The writer deduplicates within a pack, not across output files.
        let mut seen = HashSet::new();
        selection.ids.retain(|id| seen.insert(*id));
    }
    let mut maps = if plan.write_bitmap {
        // No prior pack hash caches to inherit for a standalone output.
        Some(
            bitmap::Bitmaps::for_plan(ctx, store, &selection.ids, &[])?
                .ok_or_else(|| Error::unsupported("incomplete named bitmap closure"))?,
        )
    } else {
        None
    };
    let mut remaining = selection.ids.as_slice();
    let mut total = PackStats::default();
    let mut written = 0;
    let mut encoding = plan.opts.clone();
    loop {
        let mut count = remaining.len();
        if plan.limit != 0 {
            // Stored sizes only predict a boundary. A base from the previous
            // pack may have to be written in full in this one.
            let mut size = 12 + H::LEN as u64;
            for (i, id) in remaining.iter().enumerate() {
                size = size.saturating_add(store.storage(id)?.0);
                if size > plan.limit {
                    count = i.max(1);
                    break;
                }
            }
        }
        loop {
            let (ids, rest) = remaining.split_at(count);
            let mut file = TempFile::new(&ctx.repo.layout.objects_dir, FileMode::ReadOnly)?;
            let mut output = fori_odb::DraftWriter::new(&mut file);
            let (checksum, stats) =
                match store.write_named_pack_stats(ids, &[], &selection.hints.names, &encoding, &mut output) {
                    Ok(written) => written,
                    Err(err) if encoding.reuse_objects && matches!(err.reason(), fori_core::Reason::Corrupt(_)) => {
                        // Discard the entire unpublished attempt. Rebuild from verified
                        // objects, which may have intact copies outside the damaged pack.
                        let _ = writeln!(io::stderr().lock(), "warning: cannot reuse packed data: {err}");
                        drop(output);
                        fori_odb::discard_pack_draft(file)?;
                        encoding.reuse_objects = false;
                        encoding.reuse_deltas = false;
                        continue;
                    }
                    Err(err) => return Err(err),
                };
            output.flush().map_err(|e| Error::io("flush pack", &ctx.repo.layout.objects_dir, e))?;
            drop(output);
            // Never publish an oversized result unless the object cannot be split.
            let size = file.file_mut().stream_position().map_err(|e| Error::io("measure pack", file.path(), e))?;
            if plan.limit != 0 && count > 1 && size > plan.limit {
                fori_odb::discard_pack_draft(file)?;
                count /= 2;
                continue;
            }
            // A size limit alone does not invalidate a single-pack bitmap.
            if !rest.is_empty() && maps.take().is_some() && !plan.quiet_bitmap {
                let _ = writeln!(
                    io::stderr().lock(),
                    "warning: disabling bitmap writing, packs are split due to pack.packSizeLimit"
                );
            }
            let mut name = prefix.to_owned();
            name.push(format!("-{checksum}.pack"));
            let path = ctx.cwd.join(name);
            let sidecar = path.with_extension("bitmap");
            let prior = if maps.is_some() { Stamp::get(&sidecar)? } else { None };
            options.pack_path = Some(path.clone());
            store.receive_spooled_pack(file, &options)?;
            if let Some(cruft) = &selection.cruft {
                let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
                let start = selection.ids.len() - remaining.len();
                cruft.part(start, count)?.publish(&path.with_extension("mtimes"), checksum, sync)?;
            }
            if let Some(maps) = &maps {
                let idx = path.with_extension("idx");
                let bytes = fori_odb::read_pack_index(&idx).map_err(|e| Error::io("read", &idx, e))?;
                let index = fori_odb::PackIndex::<H>::parse(path, bytes)?;
                index.verify_checksum()?;
                if index.checksum() != checksum || index.count() != ids.len() {
                    return Err(Error::invalid("named pack changed before bitmap publication"));
                }
                let data = maps.encode(checksum, index.reverse()?.iter().map(|&(_, row)| row))?;
                let sync = storage.fsync_pack_metadata.then_some(storage.fsync_method);
                Sidecar::stage(&sidecar, prior, &data, sync)?.publish()?;
            }
            ctx.line(checksum.hex().as_bytes())?;
            written += size;
            total.objects += stats.objects;
            total.candidates += stats.candidates;
            total.deltas += stats.deltas;
            total.reused += stats.reused;
            total.reused_deltas += stats.reused_deltas;
            total.range_bytes += stats.range_bytes;
            remaining = rest;
            break;
        }
        if remaining.is_empty() {
            return Ok((total, written));
        }
    }
}
