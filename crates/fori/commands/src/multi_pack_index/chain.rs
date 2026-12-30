use super::{Bitmaps, Context, Error, HashKind, HashSet, ObjectStore, Pack, PackIndex, Result};
use fori_core::Id;
use std::os::unix::ffi::OsStrExt;

pub(super) struct Layer<H: HashKind> {
    pub sum: Id<H>,
    pub bytes: Vec<u8>,
    pub bitmap: Option<Vec<u8>>,
    pub order: Vec<usize>,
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
    let (bitmap, order) = match sidecar {
        Some(([], rows)) => {
            let maps = Bitmaps::for_midx(ctx, store, &ids, packs, options.snapshot)?
                .ok_or_else(|| Error::invalid("could not write multi-pack bitmap"))?;
            (Some(maps.encode(sum, rows.iter().copied())?), rows)
        }
        Some((order, rows)) => (Some(Bitmaps::layer(ctx, store, sum, order, &ids, &rows, options.snapshot)?), rows),
        None => (None, Vec::new()),
    };
    Ok(Some(Layer { sum, bytes, bitmap, order }))
}
