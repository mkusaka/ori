use ori_core::hash::HashKind;
use ori_core::oid::ObjectId;
use ori_core::packfile::{
    IndexEntry, MidxPack, MultiPackIndex, PackIndex, apply_delta, encode_delta,
};

#[test]
fn seeded_delta_round_trips_pseudorandom_buffers() {
    let mut state = 0x8f31_2a7d_u64;
    for case in 0..256 {
        let base_len = (case * 37 + 19) % 2048;
        let mut base = vec![0; base_len];
        for byte in &mut base {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            *byte = (state >> 32) as u8;
        }
        let mut target = base.clone();
        if !target.is_empty() {
            let start = case % target.len();
            let changed = (case * 13 % (target.len() - start + 1))
                .max(1)
                .min(target.len() - start);
            target[start..start + changed].fill(case as u8);
        }
        if case % 3 == 0 {
            target.extend_from_slice(&(case as u32).to_le_bytes());
        }
        if case % 5 == 0 && !target.is_empty() {
            target.drain(..target.len().min(case % 17));
        }
        let delta = encode_delta(&base, &target).unwrap();
        assert_eq!(apply_delta(&base, &delta).unwrap(), target, "case {case}");
    }
}

#[test]
fn malformed_delta_instructions_are_rejected() {
    assert!(apply_delta(b"base", &[4, 4, 0]).is_err());
    assert!(apply_delta(b"base", &[4, 1, 0x90, 9]).is_err());
    assert!(apply_delta(b"base", &[4, 3, 1, b'x']).is_err());
}

#[test]
fn idx_v1_round_trip_and_large_offsets_in_v2() {
    let hash = HashKind::Sha1;
    let oid1 = ObjectId::from_bytes(hash, &[1; 20]).unwrap();
    let oid2 = ObjectId::from_bytes(hash, &[2; 20]).unwrap();
    let pack_checksum = ObjectId::from_bytes(hash, &[3; 20]).unwrap();
    let index = PackIndex::new(
        hash,
        pack_checksum,
        vec![
            IndexEntry {
                oid: oid2,
                offset: 1_u64 << 33,
                crc32: 0x1122_3344,
            },
            IndexEntry {
                oid: oid1,
                offset: 0x7fff_ffff,
                crc32: 0x5566_7788,
            },
        ],
    )
    .unwrap();

    assert!(index.write_v1().is_err());
    let v1_index = PackIndex::new(
        hash,
        pack_checksum,
        index
            .entries()
            .iter()
            .map(|entry| IndexEntry {
                oid: entry.oid,
                offset: entry.offset % 1000,
                crc32: 0,
            })
            .collect(),
    )
    .unwrap();
    let v1 = v1_index.write_v1().unwrap();
    let parsed_v1 = PackIndex::parse(&v1, hash).unwrap();
    assert_eq!(
        parsed_v1
            .entries()
            .iter()
            .map(|entry| (entry.oid, entry.offset, entry.crc32))
            .collect::<Vec<_>>(),
        v1_index
            .entries()
            .iter()
            .map(|entry| (entry.oid, entry.offset, 0))
            .collect::<Vec<_>>()
    );
    assert_eq!(parsed_v1.pack_checksum(), pack_checksum);

    let v2 = index.write_v2().unwrap();
    let parsed_v2 = PackIndex::parse(&v2, hash).unwrap();
    assert_eq!(parsed_v2.entries(), index.entries());
    assert!(v2.windows(4).any(|window| window == [0x80, 0, 0, 0]));
}

#[test]
fn midx_round_trip_reads_large_offsets_and_sorted_pack_names() {
    let hash = HashKind::Sha256;
    let pack_checksum = ObjectId::from_bytes(hash, &[9; 32]).unwrap();
    let oid = ObjectId::from_bytes(hash, &[1; 32]).unwrap();
    let index = PackIndex::new(
        hash,
        pack_checksum,
        vec![IndexEntry {
            oid,
            offset: 1_u64 << 40,
            crc32: 0,
        }],
    )
    .unwrap();
    let bytes =
        MultiPackIndex::write(hash, &[MidxPack::new(b"pack-test.idx".to_vec(), index)]).unwrap();
    let parsed = MultiPackIndex::parse(&bytes, hash).unwrap();
    let location = parsed.lookup(&oid).unwrap();
    assert_eq!(location.offset, 1_u64 << 40);
    assert_eq!(location.pack_name, b"pack-test.idx");
}

#[test]
fn midx_deduplicates_objects_across_multiple_packs() {
    let hash = HashKind::Sha1;
    let checksum = ObjectId::from_bytes(hash, &[9; 20]).unwrap();
    let oid_a = ObjectId::from_bytes(hash, &[1; 20]).unwrap();
    let oid_b = ObjectId::from_bytes(hash, &[2; 20]).unwrap();
    let oid_c = ObjectId::from_bytes(hash, &[3; 20]).unwrap();
    let pack_z = PackIndex::new(
        hash,
        checksum,
        vec![
            IndexEntry {
                oid: oid_b,
                offset: 22,
                crc32: 0,
            },
            IndexEntry {
                oid: oid_c,
                offset: 33,
                crc32: 0,
            },
        ],
    )
    .unwrap();
    let pack_a = PackIndex::new(
        hash,
        checksum,
        vec![
            IndexEntry {
                oid: oid_a,
                offset: 11,
                crc32: 0,
            },
            IndexEntry {
                oid: oid_b,
                offset: 44,
                crc32: 0,
            },
        ],
    )
    .unwrap();
    let bytes = MultiPackIndex::write(
        hash,
        &[
            MidxPack::new(b"pack-z.idx".to_vec(), pack_z),
            MidxPack::new(b"pack-a.idx".to_vec(), pack_a),
        ],
    )
    .unwrap();
    let midx = MultiPackIndex::parse(&bytes, hash).unwrap();
    let duplicate = midx.lookup(&oid_b).unwrap();
    assert_eq!(duplicate.pack_id, 0);
    assert_eq!(duplicate.pack_name, b"pack-a.idx");
    assert_eq!(duplicate.offset, 44);
    assert_eq!(midx.lookup(&oid_c).unwrap().pack_name, b"pack-z.idx");
}

#[test]
fn idx_rejects_hash_kind_and_truncation_mismatches() {
    let hash = HashKind::Sha1;
    let index = PackIndex::new(
        hash,
        ObjectId::from_bytes(hash, &[0; 20]).unwrap(),
        vec![IndexEntry {
            oid: ObjectId::from_bytes(hash, &[1; 20]).unwrap(),
            offset: 12,
            crc32: 0,
        }],
    )
    .unwrap();
    let v2 = index.write_v2().unwrap();
    assert!(PackIndex::parse(&v2, HashKind::Sha256).is_err());
    assert!(PackIndex::parse(&v2[..v2.len() - 1], hash).is_err());
}

#[test]
fn empty_idx_tables_are_valid() {
    let hash = HashKind::Sha256;
    let index = PackIndex::new(hash, ObjectId::null(hash), Vec::new()).unwrap();
    for bytes in [index.write_v1().unwrap(), index.write_v2().unwrap()] {
        let parsed = PackIndex::parse(&bytes, hash).unwrap();
        assert_eq!(parsed.entries().len(), 0);
        assert_eq!(parsed.hash_kind(), hash);
    }
}
