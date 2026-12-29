mod receipt;
use super::*;
use std::fs;

type Fixture<H> = (Repo, Vec<u8>, Vec<Id<H>>);
fn fixture<H: HashKind>(label: &str) -> Result<Fixture<H>, Box<dyn std::error::Error>> {
    let repo = Repo::new::<H>(label)?;
    let mut names = Vec::new();
    let mut data: Vec<u8> = (0..4000u32).flat_map(u32::to_le_bytes).collect();
    for i in 0..10 {
        data.extend_from_slice(&[i; 79]);
        names.extend(repo.git(&["hash-object", "-w", "--stdin"], &data));
    }
    let mut seed = 747u32;
    let large: Vec<_> = (0..780000)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    names.extend(repo.git(&["hash-object", "-w", "--stdin"], &large));
    let pack = repo
        .git(&["pack-objects", "--stdout", "--delta-base-offset", "--threads=1", "--window=20", "--depth=1"], &names);
    let report = repo.git(&["index-pack", "--stdin"], &pack);
    let hash = std::str::from_utf8(&report)?.split_ascii_whitespace().next_back().ok_or("no pack id")?;
    let path = repo.objects().join(format!("pack/pack-{hash}.idx"));
    let verify = repo.git(&["verify-pack", "-v", path.to_str().ok_or("fixture path")?], b"");
    let deltas = std::str::from_utf8(&verify)?.lines().filter(|line| line.split_whitespace().count() == 7).count();
    assert!(deltas >= 6);
    let idx = fori_odb::PackIndex::<H>::parse(path.with_extension("pack"), fs::read(path)?)?;
    let ids = idx.reverse()?.iter().map(|&(_, row)| idx.id(row)).collect::<fori_core::Result<Vec<_>>>()?;
    repo.git(&["prune-packed"], b"");
    Ok((repo, pack, ids))
}
fn check_pack<H: HashKind>(bytes: &[u8], ids: &[Id<H>]) -> Test {
    let repo = Repo::new::<H>(&format!("run-check-{}", ids.len()))?;
    repo.git(&["index-pack", "--stdin", "--strict"], bytes);
    let mut wanted = ids.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    assert_eq!(ObjectStore::<H>::open(repo.objects(), &Default::default())?.all_ids()?, wanted);
    Ok(())
}
fn runs<H: HashKind>() -> Test {
    let (repo, original, mut ids) = fixture::<H>("reuse-runs")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let other = Repo::new::<H>("incremental-alternate")?;
    let opts = fori_odb::StoreOptions { alternates: vec![repo.objects()], ..Default::default() };
    let alternate = ObjectStore::<H>::open(other.objects(), &opts)?;
    let loose = alternate.write(ObjectKind::Blob, b"loose")?;
    let packed = alternate.pack_membership()?;
    assert!(!packed(&loose)?);
    for id in &ids {
        assert!(packed(id)?);
    }
    let mut opts = PackOptions { delta_base_offset: true, compression: 0, ..Default::default() };
    let mut pack = Vec::new();
    ids.reverse();
    ids.extend_from_within(..2);
    let (sum, stats) = store.write_pack_stats(&ids, &[], &opts, &mut pack)?;
    assert_eq!(stats.objects, stats.reused);
    assert_eq!(stats.full_run, Some(sum));
    assert_eq!(stats.deltas, stats.reused_deltas);
    assert!(stats.deltas > 0);
    assert_eq!(original.len(), pack.len());
    assert!(pack == original);
    assert_eq!(sum.as_bytes(), original.last_chunk::<32>().ok_or("short pack")?.get(32 - H::LEN..).ok_or("hash")?);
    check_pack(&pack, &ids)?;
    ids.truncate(ids.len() - 2);
    ids.reverse();
    // A fresh object and converted REF headers still leave one complete
    // reused pack. Re-encoding a delta to meet the depth cap does not.
    let mut extra = ids.clone();
    extra.push(store.write(ObjectKind::Blob, b"extra")?);
    for depth in [50, 0] {
        pack.clear();
        let options = PackOptions { delta_base_offset: false, depth, ..opts.clone() };
        let (actual, converted) = store.write_pack_stats(&extra, &[], &options, &mut pack)?;
        assert_eq!(converted.full_run, (depth != 0).then_some(sum));
        if depth != 0 {
            assert_eq!((converted.reused, converted.reused_deltas), (ids.len(), stats.deltas));
        }
        properties::validate(&pack, actual, &extra, depth)?;
    }
    // Drop an interior sibling. Later OFS distances have to shrink.
    ids.remove(5);
    for ofs in [true, false] {
        opts.delta_base_offset = ofs;
        pack.clear();
        let (_, partial) = store.write_pack_stats(&ids, &[], &opts, &mut pack)?;
        assert_eq!(partial.full_run, None);
        check_pack(&pack, &ids)?;
    }
    eprintln!(
        "{}: byte-identical whole pack ({} bytes); OFS and REF subsets verified",
        H::FORMAT.name(),
        original.len()
    );
    Ok(())
}
fn whole_span<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("whole-span")?;
    let bodies: Vec<_> = (0..130u8).map(|n| vec![n; usize::from(n)]).collect();
    let objects: Vec<_> = bodies.iter().map(|v| (ObjectKind::Blob, v.as_slice())).collect();
    let mut ids = objects.iter().map(|&(k, b)| hash_object::<H>(k, b)).collect::<fori_core::Result<Vec<_>>>()?;
    let opts = PackOptions { window: 0, preserve_order: true, ..Default::default() };
    let mut pack = Vec::new();
    let sum = ObjectStore::<H>::open(repo.objects(), &Default::default())?.pack_new(&objects, &opts, &mut pack)?;
    repo.git(&["index-pack", "--strict", "--stdin"], &pack);
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut out = Vec::new();
    let opts = PackOptions { preserve_order: false, ..opts };
    let (actual, stats) = store.write_pack_stats(&ids, &[], &opts, &mut out)?;
    assert_eq!((actual, stats.reused, stats.deltas), (sum, ids.len(), 0));
    assert_eq!(stats.full_run, Some(sum));
    assert!(out == pack);
    properties::validate(&out, actual, &ids, 0)?;
    // A run need not start at the first row or end at the last.
    let middle = ids.get(7..117).ok_or("short list")?;
    out.clear();
    let (actual, stats) = store.write_pack_stats(middle, &[], &opts, &mut out)?;
    assert_eq!(stats.reused, middle.len());
    assert_eq!(stats.full_run, None);
    properties::validate(&out, actual, middle, 0)?;
    // Even with the right endpoints, duplicates must not slip through.
    let mut duplicate = ids.clone();
    duplicate[80] = duplicate[79];
    out.clear();
    let (actual, stats) = store.write_pack_stats(&duplicate, &[], &opts, &mut out)?;
    assert_eq!(stats.objects, ids.len() - 1);
    properties::validate(&out, actual, &duplicate, 0)?;
    // A missing interior entry must not slip through the copied span.
    let omitted = ids.remove(80);
    out.clear();
    let actual = store.write_pack(&ids, &[], &opts, &mut out)?;
    properties::validate(&out, actual, &ids, 0)?;
    // Reuse from two complete sources isn't a single bitmap run.
    ids.insert(80, omitted);
    let mut second = Vec::new();
    let fresh = (ObjectKind::Blob, b"second pack".as_slice());
    store.pack_new(&[fresh], &opts, &mut second)?;
    repo.git(&["index-pack", "--strict", "--stdin"], &second);
    let both = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut all = ids.clone();
    all.push(hash_object::<H>(fresh.0, fresh.1)?);
    out.clear();
    let (actual, stats) = both.write_pack_stats(&all, &[], &opts, &mut out)?;
    assert_eq!(stats.reused, all.len());
    assert_eq!(stats.full_run, None);
    properties::validate(&out, actual, &all, 0)?;
    // Even the last CRC of a contiguous run must be checked.
    let path = repo.objects().join(format!("pack/pack-{sum}.pack"));
    let last = pack.len() - H::LEN - 1;
    *pack.get_mut(last).ok_or("short pack")? ^= 1;
    fs::remove_file(&path)?;
    fs::write(path, pack)?;
    assert!(store.write_pack(&ids, &[], &opts, std::io::sink()).is_err());
    Ok(())
}

#[test]
fn copy_checked_whole_span() -> Test {
    whole_span::<Sha1>()?;
    whole_span::<Sha256>()
}

#[test]
fn copy_complete_and_gapped_runs() -> Test {
    runs::<Sha1>()?;
    runs::<Sha256>()
}
fn repack<H: HashKind>(ofs: bool) -> Test {
    use fori_odb::ReceiveOptions;
    let (repo, _, mut ids) = fixture::<H>("repack-rows")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    ids.remove(5);
    for suffix in *b"ab" {
        let mut bytes = vec![42; 4096];
        bytes.push(suffix);
        ids.push(store.write(ObjectKind::Blob, &bytes)?);
    }
    let opts = PackOptions { delta_base_offset: ofs, ..Default::default() };
    let receive = ReceiveOptions { keep: Some(b"internal repack".to_vec()), ..Default::default() };
    let dir = repo.objects().join("pack");
    let before = fs::read_dir(&dir)?.count();
    assert!(store.install_repack(&ids, &PackOptions { thin: true, ..opts.clone() }, &receive).is_err());
    assert!(store.install_repack(&ids, &opts, &ReceiveOptions { explicit_keep: true, ..Default::default() }).is_err());
    ids.push(*ids.first().ok_or("empty fixture")?);
    assert!(store.install_repack(&ids, &opts, &receive).is_err());
    ids.pop();
    assert_eq!(fs::read_dir(&dir)?.count(), before);
    let installed = store.install_repack(&ids, &opts, &receive)?;
    assert_eq!(installed.count as usize, ids.len());
    let sum = installed.checksum;
    let name = dir.join(format!("pack-{sum}.idx"));
    // Check the producer's actual index, then independently rebuild it
    // from just the pack in a repository with none of the original bases.
    repo.git(&["verify-pack", "-v", name.to_str().ok_or("path")?], b"");
    repo.git(&["fsck", "--full", "--strict", "--no-dangling"], b"");
    properties::validate(&fs::read(name.with_extension("pack"))?, sum, &ids, opts.depth)
}

#[test]
fn promisor_repack_never_adopts_an_ordinary_pack() -> Test {
    use fori_odb::ReceiveOptions;
    let repo = Repo::new::<Sha1>("promisor-collision")?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let ids = [store.write(ObjectKind::Blob, b"shared")?];
    let dir = repo.objects().join("pack");
    let opts = PackOptions::default();
    let ordinary = store.install_repack(&ids, &opts, &ReceiveOptions::default())?;
    let original = dir.join(format!("pack-{}.pack", ordinary.checksum));
    let bytes = fs::read(&original)?;
    let marked = ReceiveOptions { promisor: Some(Vec::new()), keep: Some(b"repacking".to_vec()), ..Default::default() };
    let new = store.install_repack(&ids, &opts, &marked)?;
    let path = dir.join(format!("pack-{}.pack", new.checksum));
    assert_ne!(path, original);
    assert!(new.protected_promisor(&path));
    assert_eq!(fs::read(&original)?, bytes);
    assert!(!original.with_extension("promisor").exists());
    repo.git(&["verify-pack", path.to_str().ok_or("pack path")?], b"");
    assert!(store.install_repack(&ids, &opts, &marked).is_err());
    assert!(new.protected_promisor(&path));
    drop(new);
    assert!(!path.with_extension("keep").exists() && path.with_extension("promisor").exists());

    let ids = [store.write(ObjectKind::Blob, b"promised first")?];
    let first = store.install_repack(&ids, &opts, &marked)?;
    let path = dir.join(format!("pack-{}.pack", first.checksum));
    let normal = store.install_repack(&ids, &opts, &ReceiveOptions::default())?;
    assert_ne!(first.checksum, normal.checksum);
    assert!(first.protected_promisor(&path));
    assert!(!dir.join(format!("pack-{}.promisor", normal.checksum)).exists());
    Ok(())
}

#[test]
fn matching_crc_does_not_authorize_a_false_repack_id() -> Test {
    use fori_core::FileDigest;
    let (repo, _, _) = fixture::<Sha1>("repack-false-name")?;
    let dir = repo.objects().join("pack");
    let idx = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "idx"))
        .ok_or("missing index")?;
    let mut bytes = fs::read(&idx)?;
    let first = bytes.get_mut(1032..1032 + Sha1::LEN).ok_or("short index")?;
    *first.last_mut().ok_or("no ID")? ^= 1;
    let forged = Id::<Sha1>::from_bytes(first).ok_or("invalid ID")?;
    let end = bytes.len() - Sha1::LEN;
    let (body, tail) = bytes.split_at_mut(end);
    let mut hash = <Sha1 as HashKind>::File::default();
    hash.update(body);
    tail.copy_from_slice(hash.finish().as_bytes());
    fs::remove_file(&idx)?;
    fs::write(idx, bytes)?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let before = fs::read_dir(&dir)?.count();
    assert!(store.install_repack(&[forged], &Default::default(), &Default::default()).is_err());
    assert_eq!(fs::read_dir(&dir)?.count(), before);
    Ok(())
}

#[test]
fn installed_rows_cover_rewritten_headers_and_new_entries() -> Test {
    for ofs in [false, true] {
        repack::<Sha1>(ofs)?;
        repack::<Sha256>(ofs)?;
    }
    Ok(())
}

#[test]
fn missing_base_and_corrupt_crc() -> Test {
    let (repo, _, ids) = fixture::<Sha1>("reuse-corrupt")?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let subset = ids.get(3..).ok_or("missing subset")?;
    let mut out = Vec::new();
    store.write_pack(subset, &[], &Default::default(), &mut out)?;
    check_pack(&out, subset)?;
    let path = fs::read_dir(repo.objects().join("pack"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "pack"))
        .ok_or("missing pack")?;
    let mut data = fs::read(&path)?;
    *data.get_mut(44).ok_or("short pack")? ^= 1;
    fs::remove_file(&path)?;
    fs::write(path, data)?;
    assert!(store.write_pack(&ids, &[], &Default::default(), std::io::sink()).is_err());
    Ok(())
}
