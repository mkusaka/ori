use super::*;
use fori_core::FileDigest;
use fori_odb::PackIndex;
use std::fs;

fn check<H: HashKind>(ofs: bool) -> Test {
    let repo = Repo::new::<H>("verify-pages")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut seed = 33u32;
    let mut data = Vec::new();
    for _ in 0..140 {
        let mut base: Vec<_> = (0..16384)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        data.push(base.clone());
        *base.first_mut().ok_or("missing byte")? ^= 1;
        data.push(base);
    }
    let objects: Vec<_> = data.iter().map(|body| (ObjectKind::Blob, body.as_slice())).collect();
    let ids =
        objects.iter().map(|&(kind, body)| hash_object::<H>(kind, body)).collect::<fori_core::Result<Vec<_>>>()?;
    let opts = PackOptions { threads: 1, depth: 1, window: 1, delta_base_offset: ofs, ..Default::default() };
    let mut pack = Vec::new();
    let sum = store.pack_new(&objects, &opts, &mut pack)?;
    assert!(pack.len() > 2 << 20);
    properties::validate(&pack, sum, &ids, 1)?;
    repo.git(&["index-pack", "--stdin", "--strict"], &pack);
    let dir = repo.objects().join("pack");
    let path = dir.join(format!("pack-{sum}.pack"));
    let index = fs::read(path.with_extension("idx"))?;
    let valid = PackIndex::<H>::parse(path.clone(), index.clone())?;
    valid.verify_contents()?;
    assert!(valid.verified_blob(ids.first().ok_or("missing id")?)?);
    let order = valid.reverse()?;
    let crc = 1032 + H::LEN * ids.len();
    let offsets = crc + 4 * ids.len();
    for rank in [0, 1, 137, ids.len() - 1] {
        let &(offset, row) = order.get(rank).ok_or("missing row")?;
        for byte in [offsets + 4 * row + 3, crc + 4 * row, 1032 + H::LEN * row + H::LEN - 1] {
            let mut forged = index.clone();
            *forged.get_mut(byte).ok_or("short index")? ^= 1;
            let (body, tail) = forged.split_at_mut(index.len() - H::LEN);
            let mut hash = H::File::default();
            hash.update(body);
            tail.copy_from_slice(hash.finish().as_bytes());
            let bad = PackIndex::<H>::parse(path.clone(), forged)?;
            bad.verify_checksum()?;
            assert!(bad.verify_contents().is_err());
        }
        let at = offset as usize;
        *pack.get_mut(at).ok_or("short pack")? ^= 1;
        fs::remove_file(&path)?;
        fs::write(&path, &pack)?;
        assert!(valid.verify_contents().is_err());
        *pack.get_mut(at).ok_or("short pack")? ^= 1;
        fs::write(&path, &pack)?;
    }
    valid.verify_contents()?;
    Ok(())
}

#[test]
fn bounded_parallel_verification() -> Test {
    check::<Sha1>(true)?;
    check::<Sha256>(false)
}
