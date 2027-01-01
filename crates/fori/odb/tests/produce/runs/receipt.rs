use super::*;
use fori_core::FileDigest;
use fori_odb::PackIndex;

fn resign<H: HashKind>(index: &mut [u8]) -> Test {
    let end = index.len().checked_sub(H::LEN).ok_or("short index")?;
    let (body, tail) = index.split_at_mut(end);
    let mut hash = H::File::default();
    hash.update(body);
    tail.copy_from_slice(hash.finish().as_bytes());
    Ok(())
}

fn receipt<H: HashKind>(ofs: bool) -> Test {
    let (repo, original, mut ids) = fixture::<H>("repack-receipt")?;
    // Match the store's canonical path so the supplied prior is selected
    // even when the OS temporary directory is reached through a symlink.
    let dir = repo.objects().canonicalize()?.join("pack");
    let path = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "idx"))
        .ok_or("missing index")?;
    let bytes = fs::read(&path)?;
    let source = PackIndex::<H>::parse(path.with_extension("pack"), bytes.clone())?;
    source.verify_repack_source()?;
    for id in &ids {
        assert!(source.repack_blob(id)?);
        assert!(!source.verified_blob(id)?);
    }
    // The source check must also reject a wrong CRC for an omitted entry,
    // even if the index itself has a matching checksum.
    let omitted = ids.remove(5);
    let row = (0..source.count()).find(|&i| source.id(i).ok() == Some(omitted)).ok_or("missing row")?;
    let mut wrong = bytes.clone();
    *wrong.get_mut(1032 + source.count() * H::LEN + 4 * row).ok_or("short CRC")? ^= 1;
    resign::<H>(&mut wrong)?;
    let broken = PackIndex::<H>::parse(path.with_extension("pack"), wrong)?;
    broken.prepare_repack_source()?;
    assert!(!broken.repack_source_checked());
    assert!(!broken.repack_blob(&omitted)?);
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let reuse = PackOptions { delta_base_offset: true, ..Default::default() };
    // Even an omitted member must be checked when a plan falls back.
    assert!(store.install_repack_from(&ids, &reuse, &Default::default(), &[&broken]).is_err());
    ids.push(omitted);
    assert!(store.install_repack_from(&ids, &reuse, &Default::default(), &[&broken]).is_err());
    ids.pop();
    assert!(broken.verify_repack_source().is_err());
    assert!(!broken.repack_source_checked());
    ids.push(store.write(ObjectKind::Tree, &[])?);
    let options = PackOptions { delta_base_offset: ofs, ..Default::default() };
    let receipt = store.install_repack_from(&ids, &options, &Default::default(), &[&source])?;
    let new = dir.join(format!("pack-{}.pack", receipt.checksum));
    let index = fs::read(new.with_extension("idx"))?;
    let dest = PackIndex::<H>::parse(new.clone(), index.clone())?;
    dest.verify_repack_output(&receipt)?;
    assert!(source.verify_repack_output(&receipt).is_err());
    dest.verify_repack_source()?;
    let tree = ids.last().ok_or("empty fixture")?;
    assert!(!dest.repack_blob(tree)?);
    assert_eq!(dest.repack_kind(tree)?, Some(ObjectKind::Tree));
    assert_eq!(dest.repack_kind(&omitted)?, None);
    for id in ids.iter().take(ids.len() - 1) {
        assert!(dest.repack_blob(id)?);
    }
    let pack = fs::read(&new)?;
    properties::validate(&pack, receipt.checksum, &ids, options.depth)?;
    repo.git(&["verify-pack", "-v", new.with_extension("idx").to_str().ok_or("fixture path")?], b"");
    repo.git(&["fsck", "--full", "--strict", "--no-dangling"], b"");
    // A v1 index cannot authorize the CRC path. Even with the writer's
    // pack checksum, both entry points must reconstruct the object names.
    let legacy = repo.0.join("legacy.idx");
    repo.git(
        &["index-pack", "--strict", "--index-version=1", "-o", "legacy.idx", new.to_str().ok_or("pack path")?],
        b"",
    );
    let mut v1 = fs::read(legacy)?;
    let valid = PackIndex::<H>::parse(new.clone(), v1.clone())?;
    assert_eq!(valid.crc(0)?, None);
    valid.verify_repack_source()?;
    assert!(valid.verified_blob(ids.first().ok_or("missing blob")?)?);
    let adopted = PackIndex::<H>::parse(new.clone(), v1.clone())?;
    adopted.verify_repack_output(&receipt)?;
    assert!(adopted.verified_blob(ids.first().ok_or("missing blob")?)?);
    *v1.get_mut(1024 + 4 + H::LEN - 1).ok_or("short v1 name")? ^= 1;
    resign::<H>(&mut v1)?;
    let forged = PackIndex::<H>::parse(new.clone(), v1)?;
    forged.verify_checksum()?;
    assert!(forged.verify_repack_source().is_err());
    assert!(forged.verify_repack_output(&receipt).is_err());

    // A rechecksummed name, CRC or offset is not the writer's row.
    let crc = 1032 + H::LEN * ids.len();
    for pos in [1032 + H::LEN - 1, crc, crc + 4 * ids.len() + 3] {
        let mut wrong = index.clone();
        *wrong.get_mut(pos).ok_or("short index")? ^= 1;
        resign::<H>(&mut wrong)?;
        let forged = PackIndex::<H>::parse(new.clone(), wrong)?;
        forged.verify_checksum()?;
        assert!(forged.verify_repack_output(&receipt).is_err());
    }
    // A repeat verification may reuse the earlier source digest only for
    // the same generation; replacement below must still read the bytes.
    dest.verify_repack_output(&receipt)?;
    let mut damaged = pack.clone();
    *damaged.get_mut(pack.len() / 2).ok_or("short pack")? ^= 1;
    fs::remove_file(&new)?;
    fs::write(&new, damaged)?;
    assert!(dest.verify_repack_output(&receipt).is_err());
    fs::write(&new, pack)?;
    dest.verify_repack_output(&receipt)?;
    // Even byte-identical source substitution must not transfer the
    // pinned snapshot's authorization to produce new index rows.
    let old = path.with_extension("pack");
    fs::rename(&old, old.with_extension("saved"))?;
    fs::write(&old, original)?;
    assert!(store.install_repack_from(&[omitted], &options, &Default::default(), &[&source]).is_err());
    Ok(())
}

#[test]
fn streaming_fallback_checks_the_omitted_base_delta_crc() -> Test {
    let repo = Repo::new::<Sha1>("large-fallback-crc")?;
    let mut seed = 47u32;
    let mut byte = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    let mut data = (0..2 << 20).map(|_| byte()).collect::<Vec<_>>();
    let mut names = repo.git(&["hash-object", "-w", "--stdin"], &data);
    for b in data.get_mut(1_300_000..).ok_or("short body")? {
        *b = byte();
    }
    names.extend(repo.git(&["hash-object", "-w", "--stdin"], &data));
    let bytes = repo.git(&["pack-objects", "--stdout", "--delta-base-offset", "--threads=1"], &names);
    let report = repo.git(&["index-pack", "--strict", "--stdin"], &bytes);
    let sum = std::str::from_utf8(&report)?.split_ascii_whitespace().next_back().ok_or("no pack id")?;
    let path = repo.objects().join(format!("pack/pack-{sum}.idx"));
    repo.git(&["prune-packed"], b"");
    let mut index = fs::read(&path)?;
    let source = PackIndex::<Sha1>::parse(path.with_extension("pack"), index.clone())?;
    let &(at, row) = source.reverse()?.last().ok_or("missing entry")?;
    let delta = bytes.get(at as usize..).ok_or("short pack")?;
    assert!(delta.len() > (512 << 10) + Sha1::LEN);
    assert_eq!((delta.first().ok_or("missing header")? >> 4) & 7, 6);
    let ids = [source.id(row)?];
    let write = |out: &mut Vec<u8>| {
        let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
        store.write_pack(&ids, &[], &Default::default(), out)
    };
    let mut out = Vec::new();
    let checksum = write(&mut out)?;
    properties::validate(&out, checksum, &ids, 0)?;
    *index.get_mut(1032 + 2 * Sha1::LEN + 4 * row).ok_or("short CRC")? ^= 1;
    resign::<Sha1>(&mut index)?;
    fs::remove_file(&path)?;
    fs::write(path, index)?;
    out.clear();
    assert!(write(&mut out).is_err());
    Ok(())
}

fn checked_run<H: HashKind>(depth: usize, omit: bool) -> Test {
    let (repo, original, mut ids) = fixture::<H>("checked-run")?;
    let dir = repo.objects().canonicalize()?.join("pack");
    let path = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "idx"))
        .ok_or("missing index")?;
    let prior = PackIndex::<H>::parse(path.with_extension("pack"), fs::read(&path)?)?;
    prior.prepare_repack_source()?;
    assert!(!prior.repack_source_checked());
    for id in &ids {
        assert_eq!(prior.repack_hint(id)?, Some(ObjectKind::Blob));
        assert_eq!(prior.repack_kind(id)?, None);
    }
    if omit {
        // The extra tip below keeps the count high enough to try the
        // complete path. Force the very last lookup by name to miss.
        let last = prior.id(prior.count() - 1)?;
        ids.retain(|id| *id != last);
    }
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let first = ids.first().ok_or("empty fixture")?;
    let tag = format!("object {first}\ntype blob\ntag tip\ntagger A <a@b> 1234567890 +0000\n\ntip\n");
    ids.push(store.write(ObjectKind::Tag, tag.as_bytes())?);
    let options = PackOptions { depth, delta_base_offset: true, ..Default::default() };
    let receipt = store.install_repack_from(&ids, &options, &Default::default(), &[&prior])?;
    assert!(prior.repack_source_checked());
    assert!(prior.repack_blob(ids.first().ok_or("empty fixture")?)?);
    let path = dir.join(format!("pack-{}.pack", receipt.checksum));
    let pack = fs::read(&path)?;
    let output = PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?;
    output.verify_repack_output(&receipt)?;
    if !omit && depth >= 1 {
        // The new tag precedes the unchanged run, including an entry
        // spanning multiple read buffers. All OFS references still work.
        let start = output.reverse()?.get(1).ok_or("no run")?.0 as usize;
        assert!(start > 12);
        assert!(pack.get(start..pack.len() - H::LEN) == original.get(12..original.len() - H::LEN));
    }
    properties::validate(&pack, receipt.checksum, &ids, depth)
}

#[test]
fn matching_member_crc_cannot_replace_source_digest() -> Test {
    let (repo, mut bytes, ids) = fixture::<Sha1>("source-digest")?;
    let dir = repo.objects().canonicalize()?.join("pack");
    let path = fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "idx"))
        .ok_or("missing index")?;
    let mut table = fs::read(&path)?;
    let pack = path.with_extension("pack");
    let prior = PackIndex::<Sha1>::parse(pack.clone(), table.clone())?;
    let order = prior.reverse()?;
    let end = bytes.len() - Sha1::LEN;
    // Change a byte inside the large member, then update both the row
    // CRC and the index checksum. The untouched pack digest must fail.
    let (start, row, next) = order
        .iter()
        .enumerate()
        .find_map(|(rank, &(at, row))| {
            let next = order.get(rank + 1).map_or(end, |r| r.0 as usize);
            (next - at as usize > 512 << 10).then_some((at as usize, row, next))
        })
        .ok_or("no large entry")?;
    *bytes.get_mut(start + 4096).ok_or("short body")? ^= 1;
    let crc = crc32fast::hash(bytes.get(start..next).ok_or("invalid entry")?);
    let offset = 1032 + ids.len() * Sha1::LEN + 4 * row;
    table.get_mut(offset..offset + 4).ok_or("short CRC")?.copy_from_slice(&crc.to_be_bytes());
    resign::<Sha1>(&mut table)?;
    fs::remove_file(&pack)?;
    fs::write(&pack, bytes)?;
    let broken = PackIndex::<Sha1>::parse(pack, table)?;
    broken.prepare_repack_source()?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let reuse = PackOptions { delta_base_offset: true, ..Default::default() };
    let error =
        store.install_repack_from(&ids, &reuse, &Default::default(), &[&broken]).err().ok_or("bad digest accepted")?;
    assert!(error.to_string().contains("bad source pack checksum"));
    assert!(!broken.repack_source_checked());
    Ok(())
}

#[test]
fn checked_complete_and_rejected_runs() -> Test {
    for (limit, omit) in [(1, false), (0, false), (1, true)] {
        checked_run::<Sha1>(limit, omit)?;
        checked_run::<Sha256>(limit, omit)?;
    }
    Ok(())
}

#[test]
fn source_and_replacement_checks_are_separate() -> Test {
    receipt::<Sha1>(true)?;
    receipt::<Sha256>(false)
}
