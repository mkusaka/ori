use super::*;
use fori_core::FileDigest;
use fori_odb::PackIndex;
use std::fs;

fn check<H: HashKind>(ofs: bool) -> Test {
    let repo = Repo::new::<H>("verify-pages")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut seed = 33u32;
    let mut data = Vec::new();
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    };
    // Two interleaved families that fit, then two 160 KiB parents
    // that must not share the same page-local storage after eviction.
    for repeats in [2, 20] {
        let mut children = Vec::new();
        for _ in 0..2 {
            let mut base = (0..8192).map(|_| random()).collect::<Vec<_>>().repeat(repeats);
            data.push(base.clone());
            *base.first_mut().ok_or("missing byte")? ^= 1;
            children.push(base);
        }
        data.extend(children);
    }
    let streamed = data.len() + 70 * 3 + 1;
    for i in 0..140 {
        if i == 70 {
            // Force a streamed member between ordinary pages, not at EOF.
            data.push((0..1_100_000).map(|_| random()).collect::<Vec<_>>());
        }
        let mut base: Vec<_> = (0..16384).map(|_| random()).collect();
        data.push(base.clone());
        *base.first_mut().ok_or("missing byte")? ^= 1;
        data.push(base.clone());
        *base.last_mut().ok_or("missing byte")? ^= 1;
        if i == 0 {
            // The fourth variant sees only the first two deltas in its window.
            data.push(base.clone());
            *base.get_mut(1024).ok_or("missing middle byte")? ^= 1;
        }
        data.push(base);
    }
    let objects: Vec<_> = data.iter().map(|body| (ObjectKind::Blob, body.as_slice())).collect();
    let ids =
        objects.iter().map(|&(kind, body)| hash_object::<H>(kind, body)).collect::<fori_core::Result<Vec<_>>>()?;
    let opts = PackOptions {
        threads: 1,
        depth: 2,
        window: 2,
        delta_base_offset: ofs,
        preserve_order: true,
        ..Default::default()
    };
    let mut pack = Vec::new();
    let sum = store.pack_new(&objects, &opts, &mut pack)?;
    assert!(pack.len() > 2 << 20);
    properties::validate(&pack, sum, &ids, 2)?;
    repo.git(&["index-pack", "--stdin", "--strict"], &pack);
    let dir = repo.objects().join("pack");
    let path = dir.join(format!("pack-{sum}.pack"));
    let idx = format!(".git/objects/pack/pack-{sum}.idx");
    let listing = repo.git(&["verify-pack", "-v", &idx], b"");
    assert!(std::str::from_utf8(&listing)?.lines().any(|line| line.split_ascii_whitespace().nth(5) == Some("2")));
    for child in [2, 3, 6, 7] {
        let id = ids.get(child).ok_or("missing child")?.to_string();
        let parent = ids.get(child - 2).ok_or("missing parent")?.to_string();
        assert!(std::str::from_utf8(&listing)?.lines().any(|line| line.starts_with(&id) && line.ends_with(&parent)));
    }
    let index = fs::read(path.with_extension("idx"))?;
    let valid = PackIndex::<H>::parse(path.clone(), index.clone())?;
    valid.verify_contents()?;
    assert!(valid.verified_blob(ids.first().ok_or("missing id")?)?);
    let order = valid.reverse()?;
    let crc = 1032 + H::LEN * ids.len();
    let offsets = crc + 4 * ids.len();
    let large = order.get(streamed).ok_or("missing large member")?.0;
    assert!(order.get(streamed + 1).ok_or("missing next member")?.0 - large > 1 << 20);
    for rank in [0, 2, 6, 11, streamed, streamed + 1, ids.len() - 1] {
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
        let at = offset as usize + if rank == streamed { 1 << 20 } else { 0 };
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
