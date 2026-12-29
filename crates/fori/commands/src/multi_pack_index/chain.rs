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
    indexed: &HashSet<Id<H>>,
    bitmap: bool,
) -> Result<Option<Layer<H>>> {
    let version = u8::try_from(ctx.repo.config.integer("midx.version", 1)?)
        .map_err(|_| Error::invalid("unknown MIDX version"))?;
    let fresh = packs.iter().filter(|p| !indexed.contains(&p.catalog.checksum()));
    let mut ids = Vec::new();
    'packs: for pack in fresh.clone() {
        for row in 0..pack.catalog.count() {
            let id = pack.catalog.id(row)?;
            if !base.contains(&id) {
                ids.push(id);
                if !bitmap {
                    break 'packs;
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let indexes = fresh.map(|p| &p.catalog);
    let (bytes, sidecar) = if bitmap {
        if !base.is_empty() || crate::fsck::has_promisor(ctx)? {
            return Err(Error::unsupported("bitmap over base MIDX layers"));
        }
        ids.sort_unstable();
        ids.dedup();
        let maps = Bitmaps::for_midx(ctx, store, &ids, packs)?
            .ok_or_else(|| Error::invalid("could not write multi-pack bitmap"))?;
        let preferred = packs
            .iter()
            .filter(|p| p.catalog.count() != 0)
            .min_by_key(|p| p.seconds())
            .and_then(|p| p.path.file_stem())
            .ok_or_else(|| Error::invalid("missing preferred pack"))?;
        let (bytes, order) = PackIndex::encode_bitmapped_multi_pack_index(indexes, version, preferred.as_bytes())?;
        (bytes, Some((maps, order)))
    } else {
        (PackIndex::encode_multi_pack_layer(indexes, version, None, |id| base.contains(&id))?, None)
    };
    let sum = bytes
        .get(bytes.len().saturating_sub(H::LEN)..)
        .and_then(Id::<H>::from_bytes)
        .ok_or_else(|| Error::invalid("missing layer checksum"))?;
    let bitmap = sidecar.map(|(maps, order)| maps.encode(sum, order.into_iter())).transpose()?;
    Ok(Some(Layer { sum, bytes, bitmap }))
}
