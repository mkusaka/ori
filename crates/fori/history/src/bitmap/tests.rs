use super::{Bitmap, Group, expand, groups, invalid, nonzero};
use fori_core::{HashKind, Id, ObjectKind, Result, Sha1};
use fori_odb::{encode_bitmap_layer, encode_grouped_bitmap};

#[test]
fn appended_xor_rows_use_local_predecessors_and_global_bits() -> Result<()> {
    let names = (0..66u8).map(|n| Id::<Sha1>::from_bytes(&[n; 20]).ok_or_else(invalid)).collect::<Result<Vec<_>>>()?;
    let mut bitmap = Bitmap::<Sha1>::default();
    let checksum = Id::<Sha1>::null();
    let prefix = encode_bitmap_layer(checksum, 0, &[ObjectKind::Commit; 64], &[0], false, None, |_, mask| {
        mask[0] = 1;
        Ok(())
    })?;
    let ids = names.get(..64).ok_or_else(invalid)?;
    bitmap.decode(&prefix[..prefix.len() - Sha1::LEN], 1, ids, |pos| ids.get(pos).copied(), None, true)?;
    let kinds = [ObjectKind::Commit; 2];
    let layer = encode_bitmap_layer(checksum, 64, &kinds, &[64, 65], true, Some(&[0, 0]), |_, mask| {
        mask[0] = 3;
        mask[64] = 3;
        mask[65] = 2;
        Ok(())
    })?;
    bitmap.decode(&layer[..layer.len() - Sha1::LEN], 2, &names, |pos| names.get(pos).copied(), None, true)?;
    assert_eq!(bitmap.rows.get(2).map(|row| row.0), Some(1));
    for (pos, expected) in [(65, [1, 3]), (0, [1, 0]), (64, [1, 1])] {
        let id = names.get(pos).ok_or_else(invalid)?;
        let &(cursor, end) = bitmap.roots.get(id).ok_or_else(invalid)?;
        let mut words = [0; 2];
        expand(&bitmap.rows, cursor, pos, end, &mut words[..end.div_ceil(64)])?;
        assert_eq!(words, expected);
    }
    Ok(())
}

#[test]
fn shared_group_members_must_match_the_directory() -> Result<()> {
    let members = [vec![0, 64], vec![64]];
    let kinds = [ObjectKind::Commit; 65];
    let mut data = encode_grouped_bitmap(Id::<Sha1>::null(), &members, &kinds, &[], false, None, |_, _| Ok(()))?;
    data.truncate(data.len() - Sha1::LEN);
    let (start, parsed) = groups(&data, 0, 65, 0)?;
    assert_eq!(parsed.first().ok_or_else(invalid)?.members, [0, 64]);
    assert_eq!(parsed.get(1).ok_or_else(invalid)?.members, [64]);
    assert!(groups(&data, 1, 65, 0).is_err());
    let table =
        u64::from_be_bytes(data[data.len() - 16..data.len() - 8].try_into().map_err(|_| invalid())?) as usize + start;
    // Keep the references in bounds, but point at the wrong commit, an
    // interior byte of a group, or an overlapping extension respectively.
    for byte in [table + 3, table + 11, table + 23, table + 35, data.len() - 25] {
        let mut broken = data.clone();
        *broken.get_mut(byte).ok_or_else(invalid)? ^= 1;
        assert!(groups(&broken, 0, 65, 0).is_err());
    }
    Ok(())
}

#[test]
fn closures_cannot_borrow_later_objects_or_omit_members() {
    let check = |tail| {
        let closure = [2u64 << 33, 1, tail].into_iter().flat_map(u64::to_be_bytes).collect();
        Group { members: vec![64], closure, end: 65 }.visit(|_, _| Ok(()))
    };
    assert!(check(1).is_ok());
    assert!(check(3).is_err());
    assert!(check(0).is_err());
    assert!(nonzero(&u64::MAX.to_be_bytes(), 2, |_, _| Ok(())).is_err());
}
