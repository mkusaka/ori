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
    check::<Sha256>()?;
    eprintln!("2048 mutations each of reftable, packed-refs, loose OID and loose symref for each hash (16384 total)");
    Ok(())
}

#[test]
fn indexed_object_and_ref_blocks_validate_pointers() -> Result<()> {
    let mut delta = Delta::<Sha1>::default();
    for i in 0..800u32 {
        let name = format!("refs/heads/topic-{i:04}");
        let id = Id::parse(format!("{i:08x}{}", "ab".repeat(16)).as_bytes())?;
        delta.refs.insert(name.into_bytes(), (1, Some(Target::Direct(id, Peel::Unknown))));
    }
    let bytes = delta.encode(1, 1)?;
    let mut loaded = Snapshot::<Sha1>::default();
    loaded.apply(&bytes)?;
    assert_eq!(loaded.refs.len(), 800);
    let mut footer = bytes.last_chunk::<44>().ok_or_else(|| fori_core::Error::invalid("missing footer"))?.as_slice();
    let mut field = || -> Result<usize> {
        let (value, tail) = footer.split_first_chunk::<8>().ok_or_else(|| fori_core::Error::invalid("short footer"))?;
        footer = tail;
        usize::try_from(u64::from_be_bytes(*value)).map_err(|_| fori_core::Error::invalid("offset out of bounds"))
    };
    let index = field()?;
    let objects = field()? >> 5;
    for (pos, kind) in [(index, b'i'), (objects, b'o')] {
        assert_eq!(bytes.get(pos), Some(&kind));
        let mut damaged = bytes.clone();
        if let Some(tag) = damaged.get_mut(pos) {
            *tag = b'x';
        }
        assert!(Snapshot::<Sha1>::default().apply(&damaged).is_err());
    }
    Ok(())
}
