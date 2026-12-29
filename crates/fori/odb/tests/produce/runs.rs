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
    let mut opts = PackOptions { delta_base_offset: true, compression: 0, ..Default::default() };
    let mut pack = Vec::new();
    ids.reverse();
    ids.extend_from_within(..2);
    let (sum, stats) = store.write_pack_stats(&ids, &[], &opts, &mut pack)?;
    assert_eq!(stats.objects, stats.reused);
    assert_eq!(stats.deltas, stats.reused_deltas);
    assert!(stats.deltas > 0);
    assert_eq!(original.len(), pack.len());
    assert!(pack == original);
    assert_eq!(sum.as_bytes(), original.last_chunk::<32>().ok_or("short pack")?.get(32 - H::LEN..).ok_or("hash")?);
    check_pack(&pack, &ids)?;
    ids.truncate(ids.len() - 2);
    ids.reverse();
    // Drop an interior sibling. Later OFS distances have to shrink.
    ids.remove(5);
    for ofs in [true, false] {
        opts.delta_base_offset = ofs;
        pack.clear();
        store.write_pack(&ids, &[], &opts, &mut pack)?;
        check_pack(&pack, &ids)?;
    }
    eprintln!(
        "{}: byte-identical whole pack ({} bytes); OFS and REF subsets verified",
        H::FORMAT.name(),
        original.len()
    );
    Ok(())
}
#[test]
fn copy_complete_and_gapped_runs() -> Test {
    runs::<Sha1>()?;
    runs::<Sha256>()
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
