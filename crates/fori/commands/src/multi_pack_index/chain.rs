use super::{Bitmaps, Context, Error, HashKind, HashSet, ObjectStore, Pack, PackIndex, Result};
use fori_core::Id;
use std::os::unix::ffi::OsStrExt;

pub(super) struct Layer<H: HashKind> {
    pub sum: Id<H>,
    pub bytes: Vec<u8>,
    pub bitmap: Option<Vec<u8>>,
}

pub(super) fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    packs: &[Pack<H>],
    base: &HashSet<Id<H>>,
    indexed: &HashSet<std::path::PathBuf>,
    bitmap_order: Option<&[Id<H>]>,
    options: super::WriteOptions<'_>,
) -> Result<Option<Layer<H>>> {
    let version = u8::try_from(ctx.repo.config.integer("midx.version", 1)?)
        .map_err(|_| Error::invalid("unknown MIDX version"))?;
    let fresh = packs.iter().filter(|p| !indexed.contains(&p.path));
    let mut ids = Vec::new();
    'packs: for pack in fresh.clone() {
        for row in 0..pack.catalog.count() {
            let id = pack.catalog.id(row)?;
            if !base.contains(&id) {
                ids.push(id);
                if bitmap_order.is_none() {
                    break 'packs;
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let indexes = fresh.clone().map(|p| &p.catalog);
    let (bytes, sidecar) = if let Some(order) = bitmap_order {
        if order.len() != base.len() || crate::fsck::has_promisor(ctx)? {
            return Err(Error::unsupported("incomplete MIDX bitmap base"));
        }
        ids.sort_unstable();
        ids.dedup();
        let preferred = options
            .preferred
            .or_else(|| {
                fresh
                    .filter(|p| p.catalog.count() != 0)
                    .min_by_key(|p| p.seconds())
                    .and_then(|p| p.path.file_stem())
                    .map(OsStrExt::as_bytes)
            })
            .ok_or_else(|| Error::invalid("missing preferred pack"))?;
        let (bytes, rows) = PackIndex::encode_bitmapped_multi_pack_layer(indexes, version, preferred, base)?;
        (bytes, Some((order, rows)))
    } else {
        (PackIndex::encode_multi_pack_layer(indexes, version, options.preferred, |id| base.contains(&id))?, None)
    };
    let sum = bytes
        .get(bytes.len().saturating_sub(H::LEN)..)
        .and_then(Id::<H>::from_bytes)
        .ok_or_else(|| Error::invalid("missing layer checksum"))?;
    let bitmap = match sidecar {
        Some(([], rows)) => {
            let maps = Bitmaps::for_midx(ctx, store, &ids, packs, options.snapshot)?
                .ok_or_else(|| Error::invalid("could not write multi-pack bitmap"))?;
            Some(maps.encode(sum, rows.into_iter())?)
        }
        Some((order, rows)) => Some(if let Some(path) = options.snapshot {
            Bitmaps::snapshot_layer(ctx, store, sum, order, &ids, &rows, path)?
        } else {
            extend(ctx, store, sum, order, &ids, &rows)?
        }),
        None => None,
    };
    Ok(Some(Layer { sum, bytes, bitmap }))
}

fn extend<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    sum: Id<H>,
    base: &[Id<H>],
    ids: &[Id<H>],
    rows: &[usize],
) -> Result<Vec<u8>> {
    let invalid = || Error::invalid("incomplete incremental bitmap closure");
    let mut positions = std::collections::HashMap::new();
    for (pos, &id) in base.iter().enumerate() {
        positions.insert(id, pos);
    }
    let mut kinds = Vec::new();
    let mut reader = store.reader();
    let mut selected = None;
    let head = crate::revision::resolve_in(ctx, b"HEAD", store).ok().map(|rev| rev.id);
    for &row in rows {
        let id = *ids.get(row).ok_or_else(invalid)?;
        positions.insert(id, base.len() + kinds.len());
        let kind = reader.header(&id)?.0;
        if kind == fori_core::ObjectKind::Commit && (selected.is_none() || Some(id) == head) {
            selected = Some(u32::try_from(base.len() + row).map_err(|_| invalid())?);
        }
        kinds.push(kind);
    }
    // Check closure even for unsampled entries, stopping at the verified base.
    let mut seen = base.iter().copied().collect();
    if crate::prune::mark(store, ids.to_vec(), &mut seen)?.len() != ids.len() {
        return Err(invalid());
    }
    // Keep one full tip per layer; earlier layers retain their own samples.
    let lookup = ctx.repo.config.boolean("pack.writebitmaplookuptable", false)?;
    fori_odb::encode_bitmap_layer(sum, base.len(), &kinds, selected.as_slice(), lookup, None, |batch, masks| {
        for &row in batch {
            let id = *ids.get(row as usize - base.len()).ok_or_else(invalid)?;
            for member in crate::prune::mark(store, vec![id], &mut HashSet::new())? {
                let pos = *positions.get(&member).ok_or_else(invalid)?;
                *masks.get_mut(pos).ok_or_else(invalid)? = 1;
            }
        }
        Ok(())
    })
}
