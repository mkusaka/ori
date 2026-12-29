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
    assert!(broken.verify_repack_source().is_err());
    assert!(!broken.repack_blob(&omitted)?);

    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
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
fn source_and_replacement_checks_are_separate() -> Test {
    receipt::<Sha1>(true)?;
    receipt::<Sha256>(false)
}
