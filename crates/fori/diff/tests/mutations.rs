#![forbid(unsafe_code)]
use fori_core::{ObjectKind, Result, Sha1, hash_object};
use fori_diff::TreeIter;
use fori_index::{Edit, Entry, Index, WriteOptions};

#[test]
fn damaged_records() -> Result<()> {
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"test")?;
    let mut tree = b"100664 a\0".to_vec();
    tree.extend_from_slice(id.as_bytes());
    assert_eq!(TreeIter::<Sha1>::new(&tree).next().transpose()?.map(|e| e.item.mode), Some(0o100644));
    let mut index = Vec::new();
    let opts = WriteOptions { skip_hash: true, ..Default::default() };
    let put = |path: &'static [u8]| {
        Edit::Put(Entry { path, mode: 0o100644, stage: 0, id, flags: Default::default(), stat: Default::default() })
    };
    Index::empty().splice(&[put(b"a"), put(b"b/file")], &opts)?.write(None, &mut index)?;
    let mut seed = 17u32;
    for _ in 0..4096 {
        let mut damage = |input: &[u8]| {
            let mut data = input.to_vec();
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let pos = seed as usize % data.len();
            if seed & 7 == 0 {
                data.truncate(pos);
            } else if let Some(c) = data.get_mut(pos) {
                *c ^= (seed >> 23) as u8;
            }
            data
        };
        for item in TreeIter::<Sha1>::new(&damage(&tree)) {
            if item.is_err() {
                break;
            }
        }
        if let Ok(parsed) = Index::<Sha1>::parse(damage(&index)) {
            let _ = parsed.cache_tree();
            let _ = parsed.cursor().get(b"a", 0);
            let _ = parsed.splice(&[put(b"a")], &opts).and_then(|p| p.write(None, &mut Vec::new()));
        }
    }
    Ok(())
}
