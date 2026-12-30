use super::*;
use fori_core::{FileDigest, FileMode, Sha1, Sha256, TempFile};
use std::time::SystemTime;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn incoming<H: HashKind>() -> Result<Vec<u8>> {
    let mut wire = b"PACK\0\0\0\x02\0\0\0\x01\x33".to_vec();
    let mut state = zlib_rs::Deflate::new(1, true, 15);
    crate::write::compress(&mut state, b"new", &mut wire)?;
    crate::write::compress(&mut state, &[], &mut wire)?;
    let mut hash = H::File::default();
    hash.update(&wire);
    wire.extend_from_slice(hash.finish().as_bytes());
    Ok(wire)
}

#[test]
fn only_checked_pack_frames_seed_the_first_window() -> Test {
    fn check<H: HashKind>() -> Test {
        // Framing only: a one-row v1 index and a patterned payload so a
        // misplaced header, trailer or offset is visible in the cached span.
        let mut raw = 1u32.to_be_bytes().repeat(256);
        raw.extend_from_slice(&12u32.to_be_bytes());
        raw.extend_from_slice(Id::<H>::null().as_bytes());
        raw.extend_from_slice(&vec![0xab; H::LEN]);
        let mut hash = H::File::default();
        hash.update(&raw);
        raw.extend_from_slice(hash.finish().as_bytes());
        let index = Index::<H>::parse("test.pack".into(), raw)?;
        for (pos, end, retained) in [
            (12, 13, 1),
            (12, 4108, 4096),
            (12, 4109, 4096),
            (12, 5000, 4096),
            (12, 65548, 4096),
            (903, 5000, 0),
            (904, 5000, 4096),
            (4999, 5000, 1),
        ] {
            let copy = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
            let file = copy.file();
            let mut bytes = b"PACK\0\0\0\x03\0\0\0\x01".to_vec();
            bytes.extend((12..end).map(|i| (i % 251) as u8));
            bytes.extend_from_slice(index.checksum().as_bytes());
            let region = Region { file, pos, end };
            let mut window = window::Window::<H>::default();
            // Short speculative reads must leave the window empty.
            assert!(window.opening(Region { file, pos, end }).is_none());
            for damage in [0, 7, 11, end as usize, bytes.len() - 1] {
                bytes[damage] ^= 0x80;
                file.write_all_at(&bytes, 0)?;
                assert!(pack_end(file, file.metadata()?, &index, None, &Frames::Required).is_err());
                assert!(pack_end(file, file.metadata()?, &index, Some((pos, &mut window)), &Frames::Required).is_err());
                assert!(matches!(pack_end(file, file.metadata()?, &index, None, &Frames::Inspect),
                    Err(err) if matches!(err.reason(), fori_core::Reason::Corrupt(_))));
                bytes[damage] ^= 0x80;
            }
            file.write_all_at(&bytes, 0)?;
            // A short read after stat must not look like a structurally invalid duplicate.
            for frames in [Frames::Inspect, Frames::Rejected] {
                assert!(matches!(frames.read(file, copy.path(), &mut [0; 12], bytes.len() as u64 - 1),
                    Err(err) if matches!(err.reason(), fori_core::Reason::Io { .. })));
            }
            let (limit, stamp) = pack_end(file, file.metadata()?, &index, Some((pos, &mut window)), &Frames::Required)?;
            assert_eq!(limit, end);
            window.bind(&stamp);
            let mut cursor = window.cursor(index.checksum(), region);
            let expected = &bytes[pos as usize..end as usize];
            assert_eq!(cursor.current_span(), &expected[..retained]);
            let mut body = Vec::new();
            let mut reads = decode_work::Refills::default();
            cursor.refills = Some(&mut reads);
            cursor.read_to_end(&mut body)?;
            assert_eq!(body, expected);
            if pos == 12 {
                // The seeded page has already had the pack header removed.
                // Appending must not shift its offsets or include the trailer.
                let remaining = expected.len() - retained;
                assert_eq!((reads.calls, reads.bytes), (u64::from(remaining != 0), remaining as u64));
                let mut again = window.cursor(index.checksum(), Region { file, pos, end });
                assert_eq!(again.current_span(), expected);
                let mut crossing = [0; 2];
                if remaining != 0 {
                    again.consume(retained - 1);
                    again.read_exact(&mut crossing)?;
                    assert_eq!(crossing, expected[retained - 1..=retained]);
                }
            }
            assert!(window.opening(Region { file, pos: 12, end }).is_none());
            let other = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
            window.bind(&other.file().metadata()?.into());
            let moved = window.cursor(index.checksum(), Region { file: other.file(), pos, end });
            assert!(moved.current_span().is_empty());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn verified_split_tree_keeps_its_header_without_a_full_scan() -> Test {
    fn check<H: HashKind>() -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut seed = 19u32;
        let random: Vec<_> = (0..80_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let mut tree = Vec::new();
        for (i, oid) in random.chunks_exact(H::LEN).take(240).enumerate() {
            write!(tree, "100644 f{i:03}\0")?;
            tree.extend_from_slice(oid);
        }
        let mut pack = store.open_pack(&Default::default(), 128 << 10)?;
        let id = pack.append(ObjectKind::Tree, &tree)?;
        let blob = pack.append(ObjectKind::Blob, &random)?;
        pack.finish(&Default::default())?;
        let catalog = store.indexes(true)?;
        let index = catalog.iter().next().ok_or("missing pack")?;
        assert_eq!(index.find(&id)?, Some(12));
        let next = index.find(&blob)?.ok_or("missing blob")?;
        assert!((4108..16396).contains(&next));
        let mut spans = Vec::new();
        for measure in [false, true] {
            let mut reader = store.reader();
            if measure {
                reader.measure_tree_work();
            }
            assert_eq!(reader.stored_header(&id)?, (ObjectKind::Tree, tree.len() as u64));
            let mut bytes = Vec::new();
            assert_eq!(reader.read(&id, &mut bytes)?, ObjectKind::Tree);
            assert_eq!(bytes, tree);
            let pack = index.opened.get().ok_or("missing pinned pack")?;
            let region = Region { file: &pack.file, pos: 12, end: pack.end };
            assert_eq!(reader.scratch.windows.len(), 1);
            let window = reader.scratch.windows.slot(0)?;
            spans.push(window.cursor(index.checksum(), region).current_span().len());
            assert_eq!(reader.read(&id, &mut bytes)?, ObjectKind::Tree);
            assert_eq!(bytes, tree);
            assert_eq!(reader.read(&blob, &mut bytes)?, ObjectKind::Blob);
            assert_eq!(bytes, random);
        }
        fs::remove_dir_all(root)?;
        assert_eq!(spans, [16384, 16384], "{} next={next}", H::FORMAT.name());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn verified_body_reuses_one_lookup_without_reordering_packs() -> Test {
    use std::sync::atomic::Ordering;

    fn check<H: HashKind>() -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut trees = Vec::new();
        for data in [b"one", b"two"] {
            let mut pack = store.open_pack(&Default::default(), 1024)?;
            let blob = pack.append(ObjectKind::Blob, data)?;
            let body = [b"100644 file\0".as_slice(), blob.as_bytes()].concat();
            let tree = pack.append(ObjectKind::Tree, &body)?;
            pack.finish(&Default::default())?;
            trees.push((tree, body, blob));
        }
        // Use the actual search order, including on a coarse directory clock.
        let catalog = store.indexes(true)?;
        let mut indexes = catalog.iter();
        let first = indexes.next().ok_or("missing first pack")?;
        let second = indexes.next().ok_or("missing second pack")?;
        if first.find(&trees[0].0)?.is_some() {
            trees.reverse();
        }
        let (id, expected, blob) = &trees[0];
        let counts = || (first.searches.load(Ordering::Relaxed), second.searches.load(Ordering::Relaxed));
        let mut reader = store.reader();
        let mut bytes = Vec::new();
        assert_eq!(reader.stored_header(id)?.0, ObjectKind::Tree);
        assert_eq!(reader.last, Some(1));
        let retained = reader.scratch.windows.len();
        let (a, b) = counts();
        assert_eq!(reader.read(id, &mut bytes)?, ObjectKind::Tree);
        assert_eq!(&bytes, expected);
        // A verified read must still check the earlier pack. Only the exact
        // successful lookup is redundant, not the earlier miss.
        assert_eq!(counts(), (a + 1, b));
        assert_eq!(reader.reused_lookups(), 1);
        let output = reader.scratch.output.len();
        eprintln!("{} second pack only: {retained} window(s), {output} output bytes", H::FORMAT.name());
        assert_eq!((retained, output), (1, 1024));
        reader.read(id, &mut bytes)?;
        assert_eq!(counts(), (a + 2, b + 1));

        reader.stored_header(id)?;
        reader.read(&trees[1].0, &mut bytes)?;
        assert_eq!(bytes, trees[1].1);
        assert_eq!(reader.scratch.windows.len(), 2);
        assert!(reader.next_body.is_none());
        reader.stored_header(blob)?;
        assert!(reader.next_body.is_none());
        reader.stored_header(id)?;
        assert!(reader.next_body.is_some());
        reader.catalog = None;
        reader.read(id, &mut bytes)?;
        assert_eq!(&bytes, expected);
        assert!(reader.next_body.is_none());
        assert_eq!(reader.reused_lookups(), 1);

        assert!(reader.scratch.tree_work.is_none());
        reader.measure_tree_work();
        reader.read_display(id, &mut bytes)?;
        reader.read(blob, &mut bytes)?;
        reader.stored_header(id)?;
        assert_eq!(reader.scratch.tree_work.as_ref().unwrap().count, 0);
        reader.read(id, &mut bytes)?;
        assert_eq!(&bytes, expected);
        let work = reader.scratch.tree_work.as_ref().unwrap();
        assert_eq!(work.count, 1);
        assert_eq!(work.bytes, expected.len() as u64);
        let compressed = work.compressed;
        assert!(compressed > 0);
        reader.read(id, &mut bytes)?;
        let work = reader.scratch.tree_work.as_ref().unwrap();
        assert_eq!((work.count, work.compressed), (2, compressed * 2));
        reader.report_tree_work();
        assert!(reader.scratch.tree_work.is_none());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn short_packed_history_grows_scratch_only_for_the_large_body() -> Test {
    fn check<H: HashKind>() -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 1024)?;
        let tree = pack.append(ObjectKind::Tree, b"")?;
        let mut commits = Vec::new();
        for i in 0..129 {
            let mut text = format!("tree {tree}\n");
            if let Some((parent, _)) = commits.last() {
                text.push_str(&format!("parent {parent}\n"));
            }
            let who = "A <a@b> 1700000000 +0000";
            text.push_str(&format!("author {who}\ncommitter {who}\n\n{i}\n"));
            commits.push((pack.append(ObjectKind::Commit, text.as_bytes())?, text));
        }
        let large = pack.append(ObjectKind::Blob, &[42; 765])?;
        pack.finish(&Default::default())?;
        let mut reader = store.reader();
        let mut body = Vec::new();
        for (id, text) in commits.iter().rev() {
            assert_eq!(reader.read(id, &mut body)?, ObjectKind::Commit);
            assert_eq!(body, text.as_bytes());
            assert_eq!(reader.scratch.output.len(), 1024);
        }
        assert_eq!(reader.scratch.windows.len(), 1);
        assert_eq!(reader.read(&large, &mut body)?, ObjectKind::Blob);
        assert_eq!(body, [42; 765]);
        assert_eq!(reader.scratch.output.len(), 4096);
        let allocation = reader.scratch.output.as_ptr();
        for (id, text) in &commits {
            assert_eq!(reader.read(id, &mut body)?, ObjectKind::Commit);
            assert_eq!(body, text.as_bytes());
            assert_eq!(reader.scratch.output.as_ptr(), allocation);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn ordered_boundaries_match_independent_chain_walks() -> Test {
    // Each slot is a whole blob, a wrong kind, or a delta to any of the
    // three slots. The walk oracle shares neither marks nor lookup order.
    fn expected(edges: &[usize; 3], mask: usize) -> Option<usize> {
        let mut union = [false; 3];
        for root in 0..3 {
            if mask & (1 << root) == 0 {
                continue;
            }
            let mut path = [false; 3];
            let mut row = root;
            loop {
                if std::mem::replace(&mut path[row], true) {
                    return None;
                }
                union[row] = true;
                match edges[row] {
                    3 => break,
                    4 => return None,
                    next => row = next,
                }
            }
        }
        Some(union.into_iter().filter(|&b| b).count())
    }
    fn check<H: HashKind>() -> Test {
        // A v1 index with three distinct, sorted names in bucket zero.
        let offsets = [12u64, 60, 108];
        let name = |n: usize| {
            let mut bytes = vec![0; H::LEN];
            bytes[1] = n as u8 + 1;
            bytes
        };
        let mut raw = 3u32.to_be_bytes().repeat(256);
        for (n, &offset) in offsets.iter().enumerate() {
            raw.extend_from_slice(&u32::try_from(offset)?.to_be_bytes());
            raw.extend_from_slice(&name(n));
        }
        raw.extend_from_slice(Id::<H>::null().as_bytes());
        let mut hash = H::File::default();
        hash.update(&raw);
        raw.extend_from_slice(hash.finish().as_bytes());
        let index = Index::<H>::parse("test.pack".into(), raw)?;
        let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        for code in 0..125 {
            let edges = [code % 5, code / 5 % 5, code / 25];
            let mut data = Vec::new();
            for (row, &edge) in edges.iter().enumerate() {
                data.resize(offsets[row] as usize, 0);
                match edge {
                    3 => data.push(0x31),
                    4 => data.push(0x21),
                    base if base < row && code % 2 == 0 => {
                        data.extend([0x62, u8::try_from(offsets[row] - offsets[base])?]);
                    }
                    base => {
                        data.push(0x72);
                        data.extend(name(base));
                    }
                }
                // Two compressed size bytes. No body is authorized by this probe.
                data.extend_from_slice(b"\x78\x9c\x63\x64\x04\0\0\x05\0\x03");
            }
            file.file().write_all_at(&data, 0)?;
            for mask in 1..8 {
                let requested: Vec<_> = (0..3).filter(|i| mask & (1 << i) != 0).map(|i| offsets[i]).collect();
                let workers = if mask == 7 { 2 } else { 1 };
                let result = blob_headers(&index, file.file(), data.len() as u64, &requested, workers)?;
                assert_eq!(result.map(|r| r.0), expected(&edges, mask), "edges={edges:?}, mask={mask}");
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn parallel_marks_follow_incidental_refs_back_to_their_requested_root() -> Test {
    fn check<H: HashKind>() -> Test {
        // A is a whole blob, B a REF, C an OFS to B. D and E share a
        // forward REF to F, which also reaches B. Exercise the same B
        // offset both in a worker slot and as an incidental base.
        let [a, b, c, d, e, f] = [12u64, 76, 140, 204, 268, 332];
        let mut names = vec![0; 6 * H::LEN];
        for (i, name) in names.chunks_exact_mut(H::LEN).enumerate() {
            name[1] = i as u8 + 1;
        }
        let mut pack = vec![0; 396];
        pack[a as usize] = 0x31;
        for (offset, target) in [(b, 0), (d, 5), (e, 5), (f, 1)] {
            let pos = offset as usize;
            pack[pos] = 0x72;
            let start = target * H::LEN;
            pack[pos + 1..][..H::LEN].copy_from_slice(&names[start..][..H::LEN]);
        }
        pack[c as usize..][..2].copy_from_slice(&[0x62, 64]);
        for (offset, header) in [(b, 1 + H::LEN), (c, 2), (d, 1 + H::LEN), (e, 1 + H::LEN), (f, 1 + H::LEN)] {
            pack[offset as usize + header..][..10].copy_from_slice(b"\x78\x9c\x63\x64\x04\0\0\x05\0\x03");
        }
        let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        file.file().write_all_at(&pack, 0)?;
        let end = pack.len() as u64;
        for base in [a, b, c, d, e, f, 0, 11, end, (1 << 32) + a, (1 << 63) + a, u64::MAX] {
            // A wide v2 slot controls the target of B. A high or reserved
            // offset must never alias A, a different kind or a completed row.
            let mut raw = b"\xfftOc\0\0\0\x02".to_vec();
            raw.extend_from_slice(&6u32.to_be_bytes().repeat(256));
            raw.extend_from_slice(&names);
            raw.extend_from_slice(&[0; 24]);
            raw.extend_from_slice(&0x8000_0000u32.to_be_bytes());
            for pos in [b, c, d, e, f] {
                raw.extend_from_slice(&u32::try_from(pos)?.to_be_bytes());
            }
            raw.extend_from_slice(&base.to_be_bytes());
            raw.extend_from_slice(Id::<H>::null().as_bytes());
            let mut hash = H::File::default();
            hash.update(&raw);
            raw.extend_from_slice(hash.finish().as_bytes());
            let index = Index::<H>::parse("test.pack".into(), raw)?;
            for (rows, visited) in [(&[b, c, d, e, f][..], 6), (&[c, d, e, f][..], 6), (&[d, e, f][..], 5)] {
                for workers in [1, 2] {
                    let result = blob_headers(&index, file.file(), end, rows, workers)?;
                    let expected = (base == a).then_some(visited);
                    assert_eq!(result.map(|r| r.0), expected, "{rows:?} base={base} workers={workers}");
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn parallel_headers_validate_cross_range_links_and_all_requested_prefixes() -> Test {
    fn compress(pack: &mut Vec<u8>, body: &[u8]) -> Result<()> {
        let mut state = zlib_rs::Deflate::new(1, true, 15);
        crate::write::compress(&mut state, body, pack)?;
        crate::write::compress(&mut state, &[], pack)
    }
    fn check<H: HashKind>() -> Test {
        // C and D are in the caller's range; A and B are in the worker's.
        // D -> C -> B -> A includes a forward REF between the ranges.
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x04\x76".to_vec();
        let c = 12;
        pack.extend_from_slice(hash_object::<H>(ObjectKind::Blob, b"ab")?.as_bytes());
        compress(&mut pack, &[2, 3, 0x90, 2, 1, b'c'])?;
        let d = pack.len() as u64;
        pack.extend([0x66, u8::try_from(d - c)?]);
        compress(&mut pack, &[3, 4, 0x90, 3, 1, b'd'])?;
        let a = pack.len() as u64;
        pack.push(0x31);
        compress(&mut pack, b"a")?;
        let b = pack.len() as u64;
        pack.extend([0x66, u8::try_from(b - a)?]);
        compress(&mut pack, &[1, 2, 0x90, 1, 1, b'b'])?;
        let end = pack.len() as u64;
        let mut digest = H::File::default();
        digest.update(&pack);
        pack.extend_from_slice(digest.finish().as_bytes());

        let copy = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = copy.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        store.receive_pack(pack.as_slice(), &Default::default())?;
        let catalog = store.indexes(true)?;
        let index = catalog.iter().next().ok_or("missing index")?;
        let file = copy.file();
        file.write_all_at(&pack, 0)?;
        let offsets = [c, d, a, b];
        let verify = |rows: &[u64], workers| blob_headers(index, file, end, rows, workers);
        for mask in 1..16 {
            let rows: Vec<_> = (0..4).filter(|i| mask & (1 << i) != 0).map(|i| offsets[i]).collect();
            let serial = verify(&rows, 1)?.ok_or("serial refusal")?;
            let parallel = verify(&rows, 2)?.ok_or("parallel refusal")?;
            assert_eq!(serial.0, parallel.0);
            assert_eq!((serial.1, parallel.1), (1, rows.len().min(2) as u64));
        }
        // A wrong whole kind in the worker cannot be hidden by the REF.
        file.write_all_at(&[0x21], a)?;
        assert!(verify(&offsets, 2)?.is_none());
        file.write_all_at(&[0x31], a)?;
        // B -> C closes a cycle across both ranges.
        file.write_all_at(&[u8::try_from(b - c)?], b + 1)?;
        assert!(verify(&offsets, 2)?.is_none());
        file.write_all_at(&[u8::try_from(b - a)?, 0], b + 1)?;
        // An incidental base needs a kind, but targeting it also needs its prefix.
        assert_eq!(verify(&[c, d], 2)?.ok_or("missing incidental base")?.0, 4);
        assert!(verify(&offsets, 2).is_err());
        assert!(verify(&[c, d, a, end], 2).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn loose_install_starts_one_fresh_boundary_snapshot() -> Test {
    fn check<H: HashKind>(retire: bool) -> Test {
        let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let root = guard.path().with_extension("objects");
        fs::create_dir(&root)?;
        let store = ObjectStore::<H>::open(&root, &Default::default())?;
        let mut pack = store.open_pack(&Default::default(), 1024)?;
        let old = pack.append(ObjectKind::Blob, b"old")?;
        pack.finish(&Default::default())?;
        let wire = incoming::<H>()?;
        let verified = store.receive(wire.as_slice(), &Default::default())?.verify(&mut &store)?;
        // The private pack is still present during collision checks. Force a
        // distinct timestamp even on filesystems with coarse directory clocks.
        let directory = File::open(root.join("pack"))?;
        directory.set_modified(SystemTime::UNIX_EPOCH)?;
        let before = store.indexes(true)?;
        let mut pinned = store.reader();
        assert_eq!(pinned.stored_header(&old)?, (ObjectKind::Blob, 3));
        if retire {
            // An old reader can still use its descriptor. Even a directory
            // clock collision must not lend that pin to a new walk.
            let index = before.iter().next().ok_or("missing pack")?;
            fs::remove_file(index.path.with_extension("idx"))?;
            fs::remove_file(&index.path)?;
            directory.set_modified(SystemTime::UNIX_EPOCH)?;
        }
        verified.install_loose()?;
        if retire {
            directory.set_modified(SystemTime::UNIX_EPOCH)?;
        }
        let mut walk = store.reader();
        let new = hash_object::<H>(ObjectKind::Blob, b"new")?;
        assert_eq!(walk.stored_header(&new)?, (ObjectKind::Blob, 3));
        if retire {
            assert_eq!(pinned.stored_header(&old)?, (ObjectKind::Blob, 3));
            assert!(matches!(walk.stored_header(&old).unwrap_err().reason(), fori_core::Reason::Missing(_)));
            assert_eq!(store.packed_blob_headers(&[old])?, None);
            fs::remove_dir_all(root)?;
            return Ok(());
        }
        assert_eq!(walk.stored_header(&old)?, (ObjectKind::Blob, 3));
        let ordinary = walk.catalog.as_ref().ok_or("no walk snapshot")?;
        assert_eq!(store.packed_blob_headers(&[old])?, Some(1));
        let batched = store.indexes(false)?;
        assert!(Arc::ptr_eq(&before, pinned.catalog.as_ref().ok_or("lost pin")?));
        fs::remove_dir_all(root)?;
        assert!(Arc::ptr_eq(ordinary, &batched), "batch reopened the ordinary walk's index");
        assert!(!Arc::ptr_eq(&before, ordinary));
        Ok(())
    }
    for retire in [false, true] {
        check::<Sha1>(retire)?;
        check::<Sha256>(retire)?;
    }
    Ok(())
}
