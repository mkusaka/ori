use super::{Snapshot, encode::Delta};
use crate::{PackedRefs, Peel, Target, parse_loose, transaction::log_record};
use fori_core::{HashKind, Id, Result, Sha1, Sha256};
use std::cmp::Reverse;

fn mutate(mut seed: u64, input: &[u8], mut read: impl FnMut(&[u8])) {
    for _ in 0..2048 {
        let mut bytes = input.to_vec();
        for _ in 0..=seed % 4 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let pos = (seed as usize) % input.len();
            if seed.is_multiple_of(13) {
                bytes.truncate(pos);
            } else if let Some(byte) = bytes.get_mut(pos) {
                *byte ^= (seed >> 32) as u8;
            }
        }
        read(&bytes);
    }
}

fn check<H: HashKind>() -> Result<()> {
    let name = b"refs/heads/main";
    let id = Id::<H>::parse("ab".repeat(H::LEN).as_bytes())?;
    let mut delta = Delta::default();
    delta.refs.insert(name.to_vec(), (1, Some(Target::Direct(id, Peel::Unknown))));
    delta.refs.insert(b"HEAD".to_vec(), (1, Some(Target::Symbolic(name.to_vec()))));
    delta.logs.insert(
        (name.to_vec(), Reverse(1)),
        Some(log_record(Id::null(), id, b"Test <test@example.org> 1700000000 +0000", b"commit: first")),
    );
    let table = delta.encode(1, 1)?;
    Snapshot::<H>::default().apply(&table)?;
    mutate(91, &table, |bytes| {
        let _ = Snapshot::<H>::default().apply(bytes);
    });
    let packed = format!(
        "# pack-refs with: peeled fully-peeled sorted \n{} refs/tags/v1\n^{}\n",
        id.hex().as_str(),
        id.hex().as_str()
    );
    mutate(37, packed.as_bytes(), |bytes| {
        let _ = PackedRefs::<H>::parse(bytes);
    });
    for data in [id.hex().as_bytes(), b"ref: refs/heads/main\n"] {
        mutate(73, data, |bytes| {
            let _ = parse_loose::<H>(bytes);
        });
    }
    Ok(())
}

#[test]
fn mutated_tables_packed_and_loose() -> Result<()> {
    check::<Sha1>()?;
    check::<Sha256>()
}
