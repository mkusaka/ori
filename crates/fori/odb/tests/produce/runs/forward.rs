use super::*;
use fori_core::FileDigest;
use fori_odb::PackIndex;
use zlib_rs::{Deflate, DeflateFlush, Status};

fn compressed(out: &mut Vec<u8>, payload: &[u8]) -> Test {
    let mut z = Deflate::new(1, true, 15);
    let mut scratch = [0; 64];
    assert_eq!(z.compress(payload, &mut scratch, DeflateFlush::Finish).map_err(|_| "deflate")?, Status::StreamEnd);
    out.extend_from_slice(scratch.get(..z.total_out() as usize).ok_or("short fixture")?);
    Ok(())
}

fn forward<H: HashKind>() -> Test {
    // Physical order: two forward REFs, an OFS back to the first,
    // a REF back to the second, and finally their whole base.
    let mut original = b"PACK\0\0\0\x02\0\0\0\x05".to_vec();
    let id = |byte| hash_object::<H>(ObjectKind::Blob, &[byte]);
    let ids = [id(1)?, id(2)?, id(3)?, id(4)?, id(5)?];
    for (byte, parent) in [(1, Some(2)), (2, Some(5)), (3, None), (4, Some(2))] {
        if let Some(parent) = parent {
            original.push(0x74);
            original.extend_from_slice(id(parent)?.as_bytes());
        } else {
            let distance = u8::try_from(original.len() - 12)?;
            assert!(distance < 128);
            original.extend_from_slice(&[0x64, distance]);
        }
        compressed(&mut original, &[1, 1, 1, byte])?;
    }
    original.push(0x31);
    compressed(&mut original, &[5])?;
    let mut hash = H::File::default();
    hash.update(&original);
    let sum = hash.finish();
    original.extend_from_slice(sum.as_bytes());
    let repo = Repo::new::<H>("forward")?;
    repo.git(&["index-pack", "--strict", "--stdin"], &original);
    let dir = repo.objects().canonicalize()?.join("pack");
    let path = dir.join(format!("pack-{sum}.pack"));
    let source = PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?;
    source.prepare_repack_source()?;
    assert!(source.repack_source_checked());
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    for (ofs, depth) in [(true, 3), (false, 3), (true, 1), (false, 0)] {
        let opts = PackOptions { delta_base_offset: ofs, depth, ..Default::default() };
        let mut out = Vec::new();
        let (actual, stats) = store.write_pack_stats(&ids, &[], &opts, &mut out)?;
        assert_eq!(stats.full_run, (depth == 3).then_some(sum));
        if depth == 3 {
            assert_eq!((stats.reused, stats.reused_deltas, stats.candidates), (5, 4, 0));
        }
        properties::validate(&out, actual, &ids, depth)?;
        if !ofs && depth == 3 {
            backward(&out, actual, &ids)?;
        }
    }
    let opts = PackOptions { delta_base_offset: true, ..Default::default() };
    let mut partial = Vec::new();
    let subset = ids.get(..4).ok_or("short fixture")?;
    let no_search = PackOptions { window: 0, ..opts.clone() };
    let (actual, stats) = store.write_pack_stats(subset, &[], &no_search, &mut partial)?;
    assert_eq!(stats.full_run, None);
    assert_eq!((stats.reused_deltas, stats.candidates), (3, 0));
    properties::validate(&partial, actual, subset, 3)?;
    let receipt = store.install_repack_from(&ids, &opts, &Default::default(), &[&source])?;
    let installed = dir.join(format!("pack-{}.pack", receipt.checksum));
    let index = PackIndex::<H>::parse(installed.clone(), fs::read(installed.with_extension("idx"))?)?;
    index.verify_repack_output(&receipt)?;
    properties::validate(&fs::read(installed)?, receipt.checksum, &ids, 3)
}

// All parents now precede their children, but a verbatim complete
// copy would still leave a full ID in place of each requested OFS.
fn backward<H: HashKind>(bytes: &[u8], sum: Id<H>, ids: &[Id<H>]) -> Test {
    let repo = Repo::new::<H>("backward")?;
    repo.git(&["index-pack", "--strict", "--stdin"], bytes);
    let dir = repo.objects().canonicalize()?.join("pack");
    let path = dir.join(format!("pack-{sum}.pack"));
    let source = PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?;
    source.prepare_repack_source()?;
    assert!(!source.repack_source_checked());
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let opts = PackOptions { delta_base_offset: true, ..Default::default() };
    let receipt = store.install_repack_from(ids, &opts, &Default::default(), &[&source])?;
    assert!(source.repack_source_checked());
    let installed = dir.join(format!("pack-{}.pack", receipt.checksum));
    let index = PackIndex::<H>::parse(installed.clone(), fs::read(installed.with_extension("idx"))?)?;
    index.verify_repack_output(&receipt)?;
    let out = fs::read(installed)?;
    for &(offset, _) in index.reverse()?.iter().skip(1) {
        assert_eq!((out.get(usize::try_from(offset)?).ok_or("short output")? >> 4) & 7, 6);
    }
    properties::validate(&out, receipt.checksum, ids, 3)
}

#[test]
fn reuse_forward_refs_and_their_descendants() -> Test {
    forward::<Sha1>()?;
    forward::<Sha256>()
}
