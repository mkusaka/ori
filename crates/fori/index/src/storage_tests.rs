use super::*;
use fori_core::{ObjectKind, Sha1, hash_object};

fn entries(version: u32, rows: &[(&[u8], u8)]) -> Result<Image<Sha1>> {
    Image::open(encoded(version, rows)?, Timestamp::default(), false)
}

fn encoded(version: u32, rows: &[(&[u8], u8)]) -> Result<Vec<u8>> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&(rows.len() as u32).to_be_bytes());
    let mut previous: &[u8] = b"";
    for &(path, stage) in rows {
        let e = Entry::<Sha1> {
            path,
            stage,
            mode: 0o100644,
            id: Id::null(),
            flags: Flags::default(),
            stat: StatData::default(),
        };
        encode::entry(&mut bytes, e, version == 4, previous)?;
        previous = path;
    }
    encode::finish::<Sha1>(&mut bytes, 0, true)?;
    Ok(bytes)
}

#[test]
fn complete_replacement_preserves_encoding_and_rejects_nonadjacent_conflicts() -> Result<()> {
    let old = entries(4, &[(b"unrelated", 0)])?;
    let id = hash_object(ObjectKind::Blob, b"replacement")?;
    let put = |path: &'static [u8]| {
        Edit::Put(Entry { path, id, stage: 0, mode: 0o100644, stat: StatData::default(), flags: Flags::default() })
    };
    let opts = WriteOptions::default();
    for edits in [
        [put(b"a"), put(b"a.b"), put(b"a/k")],
        [put(b"a"), put(b"a.b"), put(b"a/.git")],
        [put(b"a/z"), put(b"a/z"), put(b"b")],
    ] {
        assert!(old.replace_entries(&edits, &opts).is_err());
    }
    let edits = [put(b"a.b"), put(b"a/k"), put(b"z")];
    let mut direct = Vec::new();
    old.replace_entries(&edits, &opts)?.write(None, &mut direct)?;
    let mut spliced = Vec::new();
    old.splice(&[edits[0], edits[1], Edit::Remove(b"unrelated"), edits[2]], &opts)?.write(None, &mut spliced)?;
    assert_eq!(direct, spliced);
    assert_eq!(Index::<Sha1>::parse(direct)?.version(), 4);
    Ok(())
}

fn parse<H: HashKind>(extensions: &[u8]) -> Result<Index<H>> {
    let mut bytes = b"DIRC\0\0\0\x02\0\0\0\0".to_vec();
    bytes.extend_from_slice(extensions);
    encode::finish::<H>(&mut bytes, 0, false)?;
    Index::parse(bytes)
}

fn delta<H: HashKind>(base: &Index<H>, maps: &[u8]) -> Result<Index<H>> {
    let mut ext = b"link".to_vec();
    ext.extend_from_slice(&((H::LEN + maps.len()) as u32).to_be_bytes());
    ext.extend_from_slice(base.checksum().as_bytes());
    ext.extend_from_slice(maps);
    parse(&ext)
}

#[test]
fn split_links_require_a_matching_plain_base_and_complete_bitmap_pair() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let base = parse::<H>(b"")?;
        let other = parse::<H>(b"TEST\0\0\0\0")?;
        let split = delta(&base, b"")?;
        assert_eq!(split.shared_id()?, Some(base.checksum()));
        assert_ne!(base.checksum(), other.checksum());
        assert!(split.expand_split(&other).is_err());
        let nested = delta(&split, b"")?;
        assert_eq!(nested.shared_id()?, Some(split.checksum()));
        assert!(nested.expand_split(&split).is_err());
        let mut maps = Vec::new();
        bitmap::write(&mut maps, &[])?;
        assert!(delta(&base, &maps)?.expand_split(&base).is_err());
        bitmap::write(&mut maps, &[])?;
        assert!(delta(&base, &maps)?.expand_split(&base)?.is_empty());
        maps.push(0);
        assert!(delta(&base, &maps)?.expand_split(&base).is_err());
        Ok(())
    }

    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn index_header_never_borrows_count_or_version_bytes_from_the_trailer() -> Result<()> {
    use fori_core::{Reason, Sha256};

    fn check<H: HashKind>() -> Result<()> {
        let mut header = *b"DIRC\0\0\0\x02\0\0\0\0";
        for version in [1, 2, 3, 4, 5, 0x0100_0002] {
            header[4..8].copy_from_slice(&u32::to_be_bytes(version));
            for cut in 0..=12 {
                let mut bytes = header[..cut].to_vec();
                bytes.resize(cut + H::LEN, 0);
                let result = Index::<H>::parse(bytes);
                if cut >= 8 && !(2..=4).contains(&version) {
                    assert!(matches!(result, Err(e) if matches!(e.reason(), Reason::Unsupported(_))));
                } else if cut < 12 {
                    assert!(matches!(result, Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
                } else {
                    let index = result?;
                    assert_eq!(index.version(), version);
                    assert_eq!(index.end, 12);
                    assert!(index.is_empty());
                }
            }
        }
        let mut bytes = b"DIRC\0\0\0\x04\0\0\0\0TEST\0\0\0\x01xREUC\0\0\0\x02yz".to_vec();
        let trailer = vec![0xa5; H::LEN];
        bytes.extend_from_slice(&trailer);
        let index = Index::<H>::parse(bytes)?;
        assert_eq!(index.end, 12);
        assert_eq!(index.extension(b"REUC"), Some(b"yz".as_slice()));
        assert_eq!(index.checksum().as_bytes(), trailer);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn extension_offsets_follow_the_last_stage_in_each_index_version() -> Result<()> {
    use fori_core::Reason;

    for version in 2..=4 {
        let mut bytes = encoded(version, &[(b"dir/a", 0), (b"dir/b", 1), (b"dir/b", 3)])?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        // Three 62-byte headers. V4 stores a full name, one changed byte, then an empty suffix.
        let end = 12 + if version == 4 { 3 * 62 + 7 + 3 + 2 } else { 3 * 72 };
        assert_eq!(bytes.len(), end);
        bytes.extend_from_slice(b"TEST\0\0\0\x08REUC\0\0\0\0REUC\0\0\0\x03end");
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let index = Index::<Sha1>::parse(bytes.clone())?;
        assert_eq!(index.end, end);
        assert_eq!(index.row(2)?.stage, 3);
        assert_eq!(index.extensions.len(), 1);
        assert_eq!(index.extensions[0].payload, end + 24..end + 27);
        assert_eq!(index.extension(b"REUC"), Some(b"end".as_slice()));
        index.verify_checksum()?;

        // A fourth payload byte would have to come from the stored checksum.
        bytes[end + 23] = 4;
        bytes.truncate(end + 27);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        assert!(matches!(Index::<Sha1>::parse(bytes), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    }
    Ok(())
}

#[test]
fn extension_scan_never_reads_a_header_from_the_trailer() -> Result<()> {
    use fori_core::{Reason, Sha256};

    fn check<H: HashKind>() -> Result<()> {
        let mut bytes = b"TREE\0\0\0\0TEST\0\0\x01\0".to_vec();
        // An ignored 256-byte payload starts with a mandatory-looking header.
        bytes.extend_from_slice(b"abcd\0\0\0\0");
        bytes.resize(16 + 256, 0);
        bytes.extend_from_slice(b"REUC\0\0\0\x03end");
        let index = parse::<H>(&bytes)?;
        assert_eq!(index.extensions.len(), 2);
        assert_eq!(index.extension(b"REUC"), Some(b"end".as_slice()));
        assert_eq!(index.extensions[1].payload.end, index.as_bytes().len() - H::LEN);

        let end = bytes.len();
        bytes.extend_from_slice(b"abcd\0\0\0\x01!");
        for n in 1..=8 {
            assert!(matches!(parse::<H>(&bytes[..end + n]), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
        }
        assert!(matches!(parse::<H>(&bytes), Err(e) if matches!(e.reason(), Reason::Unsupported(_))));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn extension_dispatch_keeps_the_first_payload_and_skips_only_optional_tags() -> Result<()> {
    use fori_core::Reason;

    let mut data = Vec::new();
    for tag in [b"TREE", b"REUC", b"UNTR", b"EOIE", b"IEOT"] {
        data.extend_from_slice(tag);
        data.extend_from_slice(b"\0\0\0\x04");
        data.extend_from_slice(tag);
    }
    data.extend_from_slice(b"TREE\0\0\0\x01!sdir\0\0\0\0sdir\0\0\0\x01!");
    let index = parse::<Sha1>(&data)?;
    for tag in [b"TREE", b"REUC", b"UNTR", b"EOIE", b"IEOT"] {
        assert_eq!(index.extension(tag), Some(tag.as_slice()));
    }
    assert_eq!(index.extension(b"sdir"), Some(b"".as_slice()));
    assert_eq!(index.extensions.len(), 8);

    for lead in 0..=u8::MAX {
        let tag = [lead, 0, 255, b'!'];
        let mut bytes = tag.to_vec();
        bytes.extend_from_slice(b"\0\0\0\x04linkTREE\0\0\0\x01x");
        let result = parse::<Sha1>(&bytes);
        if lead.is_ascii_uppercase() {
            let index = result?;
            assert_eq!(index.extension(&tag), None);
            assert_eq!(index.extension(b"TREE"), Some(b"x".as_slice()));
        } else {
            assert!(matches!(result, Err(e) if matches!(e.reason(), Reason::Unsupported(_))));
        }
    }
    Ok(())
}

#[test]
fn monitor_selection_uses_first_payloads_even_when_the_link_follows() -> Result<()> {
    use fori_core::{Reason, Sha256};

    let mut valid = Vec::new();
    bitmap::Monitor::baseline(b"first", 0)?.write(&mut valid, &[])?;
    let invalid = b"FSMN\0\0\0\x01!";
    let plain = parse::<Sha256>(&[valid.as_slice(), invalid].concat())?;
    assert_eq!(plain.monitor.as_ref().ok_or_else(bad)?.token, b"first");

    let mut data = invalid.to_vec();
    data.extend_from_slice(&valid);
    assert!(matches!(parse::<Sha256>(&data), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));

    // A later link defers the first monitor, rather than falling back to the second.
    let short = b"link\0\0\0\x14abcdefghijklmnopqrst";
    let mut link = b"link\0\0\0\x20".to_vec();
    link.extend_from_slice(&[1; Sha256::LEN]);
    let split = parse::<Sha256>(&[data.as_slice(), &link, short].concat())?;
    assert!(split.monitor.is_none());
    assert_eq!(split.extension(b"FSMN"), Some(b"!".as_slice()));
    assert_eq!(split.extension(b"link"), Some(&link[8..]));
    let malformed = [data.as_slice(), short, &link].concat();
    assert!(matches!(parse::<Sha256>(&malformed), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    Ok(())
}

#[test]
fn monitor_errors_wait_for_framing_and_metadata_before_using_the_row_count() -> Result<()> {
    use fori_core::Reason;

    let unsupported = b"FSMN\0\0\0\x04\0\0\0\x03";
    let sparse = b"sdir\0\0\0\x01!";
    let mandatory = b"abcd\0\0\0\0";
    for (tail, reason) in [
        (&[][..], "fsmonitor version"),
        (&sparse[..], "sparse directory extension payload"),
        (&mandatory[..], "mandatory index extension"),
    ] {
        let data = [unsupported.as_slice(), tail].concat();
        assert!(matches!(parse::<Sha1>(&data), Err(e) if matches!(e.reason(), Reason::Unsupported(s) if s == reason)));
    }
    let truncated = [unsupported.as_slice(), sparse, &mandatory[..7]].concat();
    assert!(matches!(parse::<Sha1>(&truncated), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));

    // The same first monitor exceeds a two-row budget, but marks only the
    // last entry dirty in a three-row conflict. A later empty map cannot rescue it.
    let mut monitors = Vec::new();
    bitmap::Monitor::baseline(b"first", 3)?.write(&mut monitors, &[4])?;
    bitmap::Monitor::baseline(b"second", 3)?.write(&mut monitors, &[])?;
    let rows = [(b"a".as_slice(), 1), (b"a", 2), (b"a", 3)];
    let read = |count| {
        let mut bytes = encoded(4, &rows[..count])?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(&monitors);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)
    };
    assert!(matches!(read(2), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    let index = read(3)?;
    assert_eq!(index.monitor.as_ref().ok_or_else(bad)?.token, b"first");
    for i in [2, 0, 1] {
        assert_eq!(index.row(i)?.flags.fsmonitor_valid, i != 2);
    }
    Ok(())
}

#[test]
fn extension_payloads_stop_before_the_trailer_and_split_monitors_wait() -> Result<()> {
    use fori_core::{Reason, Sha256};

    fn check<H: HashKind>() -> Result<()> {
        let mut data = b"TEST\0\0\0\x01xsdir\0\0\0\0link".to_vec();
        data.extend_from_slice(&(H::LEN as u32).to_be_bytes());
        let base = parse::<H>(b"")?;
        data.extend_from_slice(base.checksum().as_bytes());
        let end = data.len();
        // A missing payload byte cannot come from the checksum trailer.
        assert!(parse::<H>(&data[..end - 1]).is_err());
        assert!(parse::<H>(&data)?.expand_split(&base)?.is_empty());
        data.extend_from_slice(b"FSMN\0\0\0\x01!");
        let split = parse::<H>(&data)?;
        assert_eq!(split.extension(b"sdir"), Some(b"".as_slice()));
        assert_eq!(split.extension(b"link"), Some(&data[end - H::LEN..end]));
        assert_eq!(split.extension(b"FSMN"), Some(b"!".as_slice()));
        assert!(split.monitor.is_none());
        assert!(split.expand_split(&base).is_err());
        assert!(parse::<H>(&data[end..]).is_err());
        Ok(())
    }

    check::<Sha1>()?;
    check::<Sha256>()?;
    let short = b"link\0\0\0\x01!";
    assert!(matches!(parse::<Sha1>(short), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    let both = b"link\0\0\0\x01!sdir\0\0\0\x01!";
    assert!(matches!(parse::<Sha1>(both), Err(e) if matches!(e.reason(), Reason::Unsupported(_))));
    Ok(())
}

#[test]
fn sparse_prefix_excludes_descendants_but_not_later_siblings() -> Result<()> {
    let tree = Entry::<Sha1> {
        path: b"p/a/",
        stage: 0,
        mode: 0o040000,
        id: Id::null(),
        flags: Flags { skip_worktree: true, ..Default::default() },
        stat: StatData::default(),
    };
    // An ordinary file can prefix the next name even after a sparse row.
    for (path, accepted) in [(b"p/a/file".as_slice(), false), (b"p/a0", true), (b"p/b", true)] {
        let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x03".to_vec();
        let file = Entry { path, mode: 0o100644, flags: Flags::default(), ..tree };
        encode::entry(&mut bytes, tree, true, b"")?;
        encode::entry(&mut bytes, file, true, tree.path)?;
        encode::entry(&mut bytes, Entry { path: b"p/b2", ..file }, true, file.path)?;
        bytes.extend_from_slice(b"sdir\0\0\0\0");
        encode::finish::<Sha1>(&mut bytes, 0, true)?;
        let full = Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false);
        let compact = Image::<Sha1>::open_for_diff(bytes);
        for result in [full, compact] {
            assert_eq!(result.is_ok(), accepted, "{path:?}");
            if let Ok(image) = result {
                assert_eq!(image.directory(b"p/a"), 0..1);
                assert_eq!(image.directory(b"p"), 0..3);
            }
        }
    }
    Ok(())
}

#[test]
fn sparse_marker_is_required_even_after_the_last_tree_closes() -> Result<()> {
    let tree = Entry::<Sha1> {
        path: b"a/",
        stage: 0,
        mode: 0o040000,
        id: Id::null(),
        flags: Flags { skip_worktree: true, ..Default::default() },
        stat: StatData::default(),
    };
    let file = Entry { path: b"a0", mode: 0o100644, flags: Flags::default(), ..tree };
    let other = Entry { path: b"b/c/", ..tree };
    let marker = b"sdir\0\0\0\0".as_slice();
    for (second, last, extension, valid) in [
        (other, b"b/c0".as_slice(), marker, true),
        (other, b"b/c/d", marker, false),
        (Entry { stage: 1, ..other }, b"z", marker, false),
        (Entry { flags: Flags::default(), ..other }, b"z", marker, false),
        (other, b"z", b"", false),
        (other, b"z", b"sdir\0\0\0\x01!", false),
    ] {
        let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x04".to_vec();
        let mut prev = b"".as_slice();
        for row in [tree, file, second, Entry { path: last, ..file }] {
            encode::entry(&mut bytes, row, true, prev)?;
            prev = row.path;
        }
        bytes.extend_from_slice(extension);
        encode::finish::<Sha1>(&mut bytes, 0, true)?;
        let full = Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false);
        let compact = Image::<Sha1>::open_for_diff(bytes);
        for result in [full, compact] {
            assert_eq!(result.is_ok(), valid, "{last:?} {extension:?}");
            if let Ok(image) = result {
                assert_eq!(image.directory(b"a"), 0..1);
                assert_eq!(image.directory(b"b/c"), 2..3);
            }
        }
    }
    Ok(())
}

#[test]
fn split_sparse_marker_precedes_the_first_deferred_monitor() -> Result<()> {
    use fori_core::Reason;

    let tree = Entry::<Sha1> {
        path: b"a/",
        stage: 0,
        mode: 0o040000,
        id: Id::null(),
        flags: Flags { skip_worktree: true, ..Default::default() },
        stat: StatData::default(),
    };
    let marker = b"sdir\0\0\0\0";
    let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x01".to_vec();
    encode::entry(&mut bytes, tree, true, b"")?;
    bytes.extend_from_slice(marker);
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let base = Index::<Sha1>::parse(bytes)?;
    let expand = |delete: bool, extensions: &[u8]| -> Result<Result<Index<Sha1>>> {
        let mut link = base.checksum().as_bytes().to_vec();
        bitmap::write(&mut link, &[u64::from(delete)])?;
        bitmap::write(&mut link, &[])?;
        let mut delta = encoded(4, &[(b"z", 0)])?;
        delta.truncate(delta.len() - Sha1::LEN);
        delta.extend_from_slice(b"link");
        delta.extend_from_slice(&(link.len() as u32).to_be_bytes());
        delta.extend_from_slice(&link);
        delta.extend_from_slice(b"IEOT\0\0\0\0");
        delta.extend_from_slice(extensions);
        encode::finish::<Sha1>(&mut delta, 0, false)?;
        let parsed = Index::<Sha1>::parse(delta)?;
        assert!(parsed.monitor.is_none());
        Ok(parsed.expand_split(&base))
    };

    // The base marker is not forwarded. Even an invalid monitor version
    // must wait for the inherited tree's missing marker to be diagnosed.
    let invalid = b"FSMN\0\0\0\x04\0\0\0\x03";
    assert!(matches!(expand(false, invalid)?, Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    assert!(matches!(expand(true, invalid)?, Err(e)
        if matches!(e.reason(), Reason::Unsupported(s) if s == "fsmonitor version")));
    let mut extensions = marker.to_vec();
    extensions.extend_from_slice(b"sdir\0\0\0\x01!");
    bitmap::Monitor::baseline(b"first", 2)?.write(&mut extensions, &[2])?;
    extensions.extend_from_slice(invalid);
    let merged = expand(false, &extensions)??;
    assert!(merged.layout.sparse);
    assert_eq!(merged.extension(b"sdir"), Some(b"".as_slice()));
    assert_eq!(merged.extension(b"link"), None);
    assert_eq!(merged.extension(b"IEOT"), None);
    assert_eq!(merged.monitor.as_ref().ok_or_else(bad)?.token, b"first");
    assert_eq!(merged.row(0)?.path, b"a/");
    assert!(merged.row(0)?.flags.fsmonitor_valid);
    assert_eq!(merged.row(1)?.path, b"z");
    assert!(!merged.row(1)?.flags.fsmonitor_valid);
    merged.verify_checksum()?;
    let plain = expand(true, b"")??;
    assert!(!plain.layout.sparse);
    assert_eq!(plain.len(), 1);
    assert_eq!(plain.row(0)?.path, b"z");
    Ok(())
}

#[test]
fn split_monitor_uses_merged_ordinals_across_the_word_boundary() -> Result<()> {
    use fori_core::Reason;

    let paths: Vec<_> = (0..64).map(|i| format!("file{i:02}")).collect();
    let rows: Vec<_> = paths.iter().map(|name| (name.as_bytes(), 0)).collect();
    let base = Index::<Sha1>::parse(encoded(4, &rows)?)?;
    let expand = |delete: bool, monitors: &[u8]| -> Result<Result<Index<Sha1>>> {
        let mut link = base.checksum().as_bytes().to_vec();
        bitmap::write(&mut link, &[u64::from(delete)])?;
        bitmap::write(&mut link, &[1 << 63])?;
        // The first anonymous update replaces file63. The named addition
        // sorts before the entire base and shifts that update to bit 64.
        let mut delta = encoded(4, &[(b"", 0), (b"a", 0)])?;
        delta.truncate(delta.len() - Sha1::LEN);
        delta[12 + 60] |= 0x80;
        delta.extend_from_slice(monitors);
        delta.extend_from_slice(b"link");
        delta.extend_from_slice(&(link.len() as u32).to_be_bytes());
        delta.extend_from_slice(&link);
        encode::finish::<Sha1>(&mut delta, 0, false)?;
        let parsed = Index::<Sha1>::parse(delta)?;
        assert_eq!(parsed.len(), 2);
        assert!(parsed.monitor.is_none());
        Ok(parsed.expand_split(&base))
    };

    let mut monitors = Vec::new();
    bitmap::Monitor::baseline(b"first", 65)?.write(&mut monitors, &[1, 1])?;
    let mut clean = Vec::new();
    bitmap::Monitor::baseline(b"second", 65)?.write(&mut clean, &[])?;
    monitors.extend_from_slice(&clean);
    let merged = expand(false, &monitors)??;
    assert_eq!(merged.len(), 65);
    assert_eq!(merged.monitor.as_ref().ok_or_else(bad)?.token, b"first");
    assert_eq!(merged.row(0)?.path, b"a");
    assert_eq!(merged.row(64)?.path, b"file63");
    for i in 0..65 {
        let row = merged.row(i)?;
        assert_eq!(row.flags.fsmonitor_valid, i != 0 && i != 64);
        assert_eq!(row.flags.assume_valid, i == 64);
    }
    // Now bit 64 is out of range. A later clean monitor cannot rescue it.
    assert!(matches!(expand(true, &monitors)?, Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    for (data, valid) in [(clean.as_slice(), true), (b"".as_slice(), false)] {
        let shorter = expand(true, data)??;
        assert_eq!(shorter.len(), 64);
        let replacement = shorter.row(63)?;
        assert_eq!(replacement.path, b"file63");
        assert!(replacement.flags.assume_valid);
        assert_eq!(replacement.flags.fsmonitor_valid, valid);
    }
    Ok(())
}

#[test]
fn closing_nested_directories_keeps_only_shared_ancestors() -> Result<()> {
    let image = entries(
        4,
        &[
            (b"a/b/c/f", 1),
            (b"a/b/c/f", 3),
            (b"a/b/d/f", 0),
            (b"a/e/c/f", 0),
            (b"a/e/c/g", 0),
            (b"a0/b/f", 0),
            (b"z/f", 0),
        ],
    )?;
    // Closing c and d leaves holes between the active table indexes for a and e.
    for (dir, expected) in [
        ("a", 0..5),
        ("a/b", 0..3),
        ("a/b/c", 0..2),
        ("a/b/d", 2..3),
        ("a/e", 3..5),
        ("a/e/c", 3..5),
        ("a0", 5..6),
        ("a0/b", 5..6),
        ("z", 6..7),
    ] {
        assert_eq!(image.directory(dir.as_bytes()), expected, "{dir}");
    }
    Ok(())
}

#[test]
fn compact_and_full_layouts_agree_at_shared_component_limits() -> Result<()> {
    let parent = "x/".repeat(128);
    let first = format!("{parent}!");
    let last = format!("{parent}b");
    let bytes = encoded(
        4,
        &[(first.as_bytes(), 1), (first.as_bytes(), 2), (first.as_bytes(), 3), (last.as_bytes(), 0), (b"z/a", 0)],
    )?;
    let full = Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false)?;
    let compact = Image::<Sha1>::open_for_diff(bytes)?;
    for image in [&full, &compact] {
        assert_eq!(image.directory(parent.as_bytes()), 0..4);
        assert_eq!(image.directory(b"z"), 4..5);
    }
    for bad in [format!("{parent}/b"), format!("{parent}b/c"), String::from("z/")] {
        let bytes = encoded(4, &[(first.as_bytes(), 0), (bad.as_bytes(), 0)])?;
        assert!(Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false).is_err());
        assert!(Image::<Sha1>::open_for_diff(bytes).is_err());
    }
    Ok(())
}

#[test]
fn compact_scan_distinguishes_bad_components_from_excess_depth_after_reuse() -> Result<()> {
    use fori_core::Reason;

    let parent = "x/".repeat(127);
    let first = format!("{parent}!");
    let second = format!("{parent}a/!");
    // Reuse 127 components, extend to 128, then reuse all 128.
    for (leaf, depth) in [("/z", false), ("b/c", true), ("b\0/c", false), ("b/c\0", true)] {
        let third = format!("{parent}a/{leaf}");
        let bytes = encoded(2, &[(first.as_bytes(), 0), (second.as_bytes(), 0), (third.as_bytes(), 0)])?;
        for result in
            [Image::<Sha1>::open_for_diff(bytes.clone()), Image::<Sha1>::open(bytes, Timestamp::default(), false)]
        {
            let Err(error) = result else { panic!("accepted invalid component") };
            if depth {
                assert!(
                    matches!(error.reason(), Reason::Unsupported(msg) if msg == "index nesting exceeds 128 levels")
                );
            } else {
                assert!(matches!(error.reason(), Reason::Corrupt(_)));
            }
        }
    }
    Ok(())
}

fn two_word_image() -> Result<Image<Sha1>> {
    let names: Vec<_> = (0..66).map(|i| format!("file{i:02}")).collect();
    let rows: Vec<_> = names.iter().map(|name| (name.as_bytes(), 0)).collect();
    entries(4, &rows)
}

#[test]
fn compressed_restart_recovers_the_block_without_the_preceding_stage() -> Result<()> {
    let path = [b'b'; 128];
    let mut later = path.to_vec();
    later.push(b'x');
    let rows: &[(&[u8], u8)] = &[(b"a", 0), (&path, 1), (&path, 2), (&path, 3), (&later, 0), (b"c", 0)];
    let image = entries(4, rows)?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    image.splice(&[], &options)?.with_acceleration(true, 2).write(None, &mut bytes)?;
    let full = Index::<Sha1>::parse(bytes)?;
    full.verify_checksum()?;
    assert_eq!(full.blocks()?, [0, 3]);
    let start = full.offset(3)?;
    let field = start + 40 + Sha1::LEN + 2;
    let mut tail = &full.as_bytes()[field..full.end];
    assert_eq!(varint::decode(&mut tail), Some(128));
    assert_eq!(&tail[..128], &path);
    assert_eq!(tail[128], 0);

    // A standalone index starts with no predecessor. Replace just the
    // restart strip, leaving every suffix and subsequent field untouched.
    let mut block = b"DIRC\0\0\0\x04\0\0\0\x03".to_vec();
    block.extend_from_slice(&full.as_bytes()[start..field]);
    block.push(0);
    block.extend_from_slice(tail);
    encode::finish::<Sha1>(&mut block, 0, false)?;
    let isolated = Index::<Sha1>::parse(block)?;
    isolated.verify_checksum()?;
    for i in 0..3 {
        let entry = isolated.row(i)?;
        let expected = full.row(3 + i)?;
        assert_eq!((entry.path, entry.stage), (expected.path, expected.stage));
        let saved = usize::from(i != 0);
        assert_eq!(isolated.offset(i)? - 12 + saved, full.offset(3 + i)? - start);
    }
    assert_eq!(isolated.end - 12 + 1, full.end - start);
    Ok(())
}

#[test]
fn compressed_restart_strips_the_full_previous_name_even_for_equal_paths() -> Result<()> {
    let image = entries(4, &[(b"file", 0)])?;
    let mut row = image.cursor().advance()?.ok_or_else(bad)?;
    let path = [b'a'; 128];
    let later = [b'a'; 129];
    let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x04".to_vec();
    let mut previous = &[][..];
    for (name, stage, restart, strip, suffix) in [
        (&path[..], 1, false, &[0][..], &path[..]),
        (&path[..], 2, false, &[0][..], &[][..]),
        (&path[..], 3, true, &[0x80, 0][..], &path[..]),
        (&later[..], 0, false, &[0][..], b"a".as_slice()),
    ] {
        row.path = name;
        row.stage = stage;
        let at = bytes.len() + 40 + Sha1::LEN + 2;
        encode::entry_at(&mut bytes, row, true, previous, restart)?;
        assert_eq!(&bytes[at..], [strip, suffix, &[0]].concat());
        previous = name;
    }
    encode::finish::<Sha1>(&mut bytes, 0, true)?;
    let index = Index::<Sha1>::parse(bytes)?;
    let mut cursor = index.cursor();
    for stage in [1, 2, 3, 0] {
        let entry = cursor.advance()?.ok_or_else(bad)?;
        assert_eq!(entry.stage, stage);
        assert_eq!(entry.path, if stage == 0 { &later[..] } else { &path[..] });
    }
    assert!(cursor.advance()?.is_none());
    Ok(())
}

#[test]
fn diff_projection_checks_sparse_modes_and_each_unshared_component() -> Result<()> {
    for version in [2, 3, 4] {
        let rows: &[(&[u8], u8)] = &[(b"a/b/c", 0), (b"a/b/d", 0), (b"a/e/f/g", 0), (b"z", 0)];
        let bytes = encoded(version, rows)?;
        let diff = Image::<Sha1>::open_for_diff(bytes.clone())?;
        assert!(diff.racy().is_empty());
        for (i, &(path, _)) in rows.iter().enumerate() {
            let row = diff.row(i)?;
            assert_eq!((row.path, row.mode), (path, 0o100644));
        }
        let mut directory = bytes;
        directory[12 + 24..12 + 28].copy_from_slice(&0o040000u32.to_be_bytes());
        assert!(Image::<Sha1>::open_for_diff(directory).is_err());
        for bad in [b"a/b/d//e".as_slice(), b"a/b/d/", b"a//d"] {
            let data = encoded(version, &[(b"a/b/c", 0), (bad, 0)])?;
            assert!(Image::<Sha1>::open_for_diff(data).is_err());
        }
    }
    let mut nul = encoded(2, &[(b"a/b/c", 0), (b"a/b/def", 0)])?;
    let last = nul.len() - Sha1::LEN - 72;
    nul[last + 62 + 5] = 0;
    assert!(Image::<Sha1>::open_for_diff(nul).is_err());
    Ok(())
}

#[test]
fn staged_rows_keep_only_tree_fields_and_reject_foreign_slots() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        assert!(size_of::<DiffEntry<H>>() < size_of::<Entry<H>>());
        eprintln!(
            "{} staged/full row: {}/{} bytes",
            H::FORMAT.name(),
            size_of::<DiffEntry<H>>(),
            size_of::<Entry<H>>()
        );
        for version in [2u32, 3, 4] {
            let mut bytes = b"DIRC".to_vec();
            bytes.extend_from_slice(&version.to_be_bytes());
            let rows: &[(&[u8], u8, u32)] = &[
                (b"dir/conflict", 1, 0o100644),
                (b"dir/conflict", 2, 0o120000),
                (b"dir/conflict", 3, 0o100755),
                (b"dir/intent", 0, 0o100644),
                (b"dir/skip", 0, 0o160000),
                (b"\xff", 0, 0o100755),
            ];
            bytes.extend_from_slice(&(rows.len() as u32).to_be_bytes());
            let mut previous = b"".as_slice();
            for (i, &(path, stage, mode)) in rows.iter().enumerate() {
                let flags = Flags {
                    assume_valid: i == 5,
                    intent_to_add: version >= 3 && i == 3,
                    skip_worktree: version >= 3 && i == 4,
                    ..Default::default()
                };
                let mut id = H::Bytes::default();
                id.as_mut()[H::LEN - 1] = i as u8 + 1;
                let entry = Entry::<H> {
                    path,
                    mode,
                    stage,
                    flags,
                    id: Id::from_bytes(id.as_ref()).ok_or_else(bad)?,
                    stat: StatData { size: u32::MAX, uid: 0x12345678, ..Default::default() },
                };
                encode::entry(&mut bytes, entry, version == 4, previous)?;
                previous = path;
            }
            encode::finish::<H>(&mut bytes, 0, false)?;
            let image = Image::<H>::open_for_diff(bytes.clone())?;
            let other = Image::<H>::open(bytes, Timestamp::default(), true)?;
            for slot in image.slots() {
                let full = image.entry(slot)?;
                let row = image.diff_entry(slot)?;
                assert_eq!((row.path, row.stage, row.mode, row.id), (full.path, full.stage, full.mode, full.id));
                assert_eq!(row.skip_worktree, full.flags.skip_worktree);
                assert_eq!(row.intent_to_add, full.flags.intent_to_add);
                assert!(other.diff_entry(slot).is_err());
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn stat_words_preserve_wire_order_and_racy_scan_inputs() -> Result<()> {
    let stat = StatData {
        ctime: Timestamp { sec: 0x81020304, nsec: 0x05060708 },
        mtime: Timestamp { sec: 0x090a0b0c, nsec: 0x0d0e0f10 },
        dev: 0x11121314,
        ino: 0x15161718,
        uid: 0x1d1e1f20,
        gid: 0x21222324,
        size: 0x252627ff,
    };
    let mut bytes = b"DIRC\0\0\0\x02\0\0\0\x02".to_vec();
    for (path, mode) in [(b"a", 0o100755u32), (b"b", 0o160000)] {
        let row = Entry::<Sha1> { path, mode, stage: 0, id: Id::null(), stat, flags: Flags::default() };
        let start = bytes.len();
        encode::entry(&mut bytes, row, false, b"")?;
        let mut expected = (1..=40u8).collect::<Vec<_>>();
        expected[0] = 0x81;
        expected[24..28].copy_from_slice(&mode.to_be_bytes());
        expected[39] = 0xff;
        assert_eq!(&bytes[start..start + 40], expected);
    }
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let diff = Image::<Sha1>::open_for_diff(bytes.clone())?;
    let image = Image::<Sha1>::open(bytes.clone(), stat.mtime, true)?;
    assert_eq!(image.racy().iter().map(|s| s.index()).collect::<Vec<_>>(), [0]);
    for (i, mode) in [0o100755, 0o160000].into_iter().enumerate() {
        let row = image.row(i)?;
        assert_eq!((row.stat, row.mode), (stat, mode));
        let projected = diff.row(i)?;
        assert_eq!((projected.stat, projected.mode), (stat, mode));
    }
    let later = Timestamp { nsec: stat.mtime.nsec + 1, ..stat.mtime };
    assert!(Image::<Sha1>::open(bytes, later, true)?.racy().is_empty());
    Ok(())
}

#[test]
fn fixed_headers_keep_both_edges_of_the_object_id_out_of_the_flags() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for version in [3u32, 4] {
            let mut bytes = b"DIRC".to_vec();
            bytes.extend_from_slice(&version.to_be_bytes());
            bytes.extend_from_slice(&2u32.to_be_bytes());
            let mut previous = &[][..];
            for (path, edge, extra) in [(b"a", 0, true), (b"b", H::LEN - 1, false)] {
                let mut id = vec![0; H::LEN];
                id[edge] = 0xff;
                let row = Entry::<H> {
                    path,
                    mode: 0o100644,
                    stage: 0,
                    id: Id::from_bytes(&id).ok_or_else(bad)?,
                    stat: StatData { size: u32::MAX, ..Default::default() },
                    flags: Flags { assume_valid: true, skip_worktree: extra, ..Default::default() },
                };
                let start = bytes.len() + 40;
                encode::entry(&mut bytes, row, version == 4, previous)?;
                assert_eq!(&bytes[start..start + H::LEN], id);
                let words = if extra { &[0xc0, 1, 0x40, 0][..] } else { &[0x80, 1][..] };
                assert!(bytes[start + H::LEN..].starts_with(words));
                previous = path;
            }
            encode::finish::<H>(&mut bytes, 0, false)?;
            let index = Index::<H>::parse(bytes)?;
            assert!(!index.layout.has_null);
            assert_eq!(index.layout.extended, [0]);
            for (i, edge) in [0, H::LEN - 1].into_iter().enumerate() {
                let mut expected = vec![0; H::LEN];
                expected[edge] = 0xff;
                let row = index.row(i)?;
                assert_eq!(row.id.as_bytes(), expected);
                assert_eq!(row.stat.size, u32::MAX);
                assert_eq!(row.flags.skip_worktree, i == 0);
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn plain_name_padding_is_relative_to_each_entry_not_the_output_buffer() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for extended in [false, true] {
            let header = 40 + H::LEN + if extended { 4 } else { 2 };
            let mut bytes = b"prefix!DIRC".to_vec();
            bytes.extend_from_slice(&(if extended { 3u32 } else { 2 }).to_be_bytes());
            bytes.extend_from_slice(&8u32.to_be_bytes());
            let names = [b'a'; 8];
            for len in 1..=8 {
                let start = bytes.len();
                let entry = Entry::<H> {
                    path: &names[..len],
                    stage: 0,
                    mode: 0o100644,
                    id: Id::null(),
                    flags: Flags { skip_worktree: extended, ..Default::default() },
                    stat: StatData::default(),
                };
                encode::entry(&mut bytes, entry, false, b"")?;
                let size = (header + len + 1).next_multiple_of(8);
                assert_eq!(bytes.len(), start + size);
                assert_eq!(&bytes[start + header..start + header + len], entry.path);
                assert!(bytes[start + header + len..].iter().all(|&byte| byte == 0));
            }
            encode::finish::<H>(&mut bytes, 7, false)?;
            let index = Index::<H>::parse(bytes.split_off(7))?;
            assert_eq!(bytes, b"prefix!");
            for i in 0..8 {
                assert_eq!(index.row(i)?.path, &names[..=i]);
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn long_names_keep_stage_and_persistent_flags_but_not_monitor_state() -> Result<()> {
    use fori_core::Reason;

    let image = entries(3, &[(b"file", 0)])?;
    let mut row = image.cursor().advance()?.ok_or_else(bad)?;
    let name = vec![b'x'; 4096];
    row.flags = Flags { assume_valid: true, skip_worktree: true, intent_to_add: true, fsmonitor_valid: true };
    row.stage = 2;
    for version in [3u32, 4] {
        for (len, bits) in [(4094, 0xeffeu16), (4095, 0xefff), (4096, 0xefff)] {
            row.path = &name[..len];
            let mut bytes = b"DIRC".to_vec();
            bytes.extend_from_slice(&version.to_be_bytes());
            bytes.extend_from_slice(&1u32.to_be_bytes());
            encode::entry(&mut bytes, row, version == 4, b"")?;
            encode::finish::<Sha1>(&mut bytes, 0, true)?;
            let at = 12 + 40 + Sha1::LEN;
            assert_eq!(&bytes[at..at + 2], &bits.to_be_bytes());
            assert_eq!(&bytes[at + 2..at + 4], &[0x60, 0]);
            let index = Index::<Sha1>::parse(bytes.clone())?;
            let actual = index.cursor().advance()?.ok_or_else(bad)?;
            assert_eq!(actual.path, row.path);
            assert_eq!(actual.stage, 2);
            assert_eq!(actual.flags, Flags { fsmonitor_valid: false, ..row.flags });
            bytes[at + 3] |= 1;
            assert!(matches!(Index::<Sha1>::parse(bytes), Err(e) if matches!(e.reason(), Reason::Unsupported(_))));
        }
    }
    Ok(())
}

#[test]
fn split_stage_order_competes_with_the_last_name_budget() -> Result<()> {
    use fori_core::Reason;

    // The inputs are independently valid. A stage-zero base entry and a
    // stage-two addition compare unequal, but cannot coexist after merging.
    let paths: Vec<_> = (b'a'..=b'o')
        .map(|last| {
            let mut path = vec![b'x'; 1050];
            path.push(last);
            path
        })
        .collect();
    let originals: Vec<_> = paths.iter().step_by(2).map(|p| (p.as_slice(), 0)).collect();
    let base = Index::<Sha1>::parse(encoded(4, &originals)?)?;
    for tie in [0, 14] {
        let mut additions: Vec<_> = paths.iter().skip(1).step_by(2).map(|p| (p.as_slice(), 0)).collect();
        additions.insert(tie / 2, (paths[tie].as_slice(), 2));
        let mut delta = encoded(4, &additions)?;
        delta.truncate(delta.len() - Sha1::LEN);
        delta.extend_from_slice(b"link\0\0\0\x14");
        delta.extend_from_slice(base.checksum().as_bytes());
        // One empty suffix saves one byte on disk. The first fifteen names
        // fit, but the sixteenth exceeds the resulting budget by eight bytes.
        let body = 12 + 16 * 62 + 1050 + 15 * 3 + 2;
        assert_eq!(16 * paths[0].len(), 8 * body + 8);
        for retained in [b"".as_slice(), b"TREE\0\0\0\0"] {
            let mut bytes = delta.clone();
            bytes.extend_from_slice(retained);
            encode::finish::<Sha1>(&mut bytes, 0, true)?;
            let index = Index::<Sha1>::parse(bytes)?;
            let error = index.expand_split(&base).err().ok_or_else(bad)?;
            if tie == 14 && retained.is_empty() {
                assert!(matches!(error.reason(), Reason::Unsupported(msg)
                    if msg == "expanded index names exceed storage limit"));
            } else {
                assert!(matches!(error.reason(), Reason::Corrupt(msg) if msg == "unordered index entries"));
            }
        }
    }
    Ok(())
}

#[test]
fn compressed_names_charge_the_full_arena_up_to_the_last_byte() -> Result<()> {
    use fori_core::Reason;

    for extra in [0, 1] {
        // Sixteen 62-byte headers, one-byte strips and one changing byte per name.
        // A 1050-byte common prefix makes the expanded names exactly 8 times the body.
        let paths: Vec<_> = (b'a'..=b'p')
            .map(|last| {
                let mut path = vec![b'x'; 1050 + extra];
                path.push(last);
                if last == b'p' && extra == 1 {
                    path.push(b'z');
                }
                path
            })
            .collect();
        let rows: Vec<_> = paths.iter().map(|p| (p.as_slice(), 0)).collect();
        let bytes = encoded(4, &rows)?;
        let limit = (bytes.len() - Sha1::LEN) * 8;
        assert_eq!(paths.iter().map(Vec::len).sum::<usize>(), limit + extra);

        // Each half fits on its own. The merged image loses a copy of the
        // common prefix and the link, but still owes all sixteen full names.
        let originals: Vec<_> = rows.iter().step_by(2).copied().collect();
        let base = Index::<Sha1>::parse(encoded(4, &originals)?)?;
        let mut link = base.checksum().as_bytes().to_vec();
        bitmap::write(&mut link, &[])?;
        bitmap::write(&mut link, &[1])?;
        let mut additions = vec![(b"".as_slice(), 0)];
        additions.extend(rows.iter().skip(1).step_by(2).copied());
        let mut delta = encoded(4, &additions)?;
        delta.truncate(delta.len() - Sha1::LEN);
        delta.extend_from_slice(b"link");
        delta.extend_from_slice(&(link.len() as u32).to_be_bytes());
        delta.extend_from_slice(&link);
        delta.extend_from_slice(b"IEOT\0\0\0\0");
        for retained in [b"".as_slice(), b"TREE\0\0\0\0"] {
            let mut input = delta.clone();
            input.extend_from_slice(retained);
            encode::finish::<Sha1>(&mut input, 0, true)?;
            let parsed = Index::<Sha1>::parse(input)?;
            let expanded = parsed.expand_split(&base);
            if extra == 1 && retained.is_empty() {
                assert!(matches!(expanded.err().ok_or_else(bad)?.reason(), Reason::Unsupported(msg)
                    if msg == "expanded index names exceed storage limit"));
            } else {
                // The retained header adds 64 bytes of budget; IEOT does not.
                let expanded = expanded?;
                let cut = bytes.len() - Sha1::LEN;
                assert_eq!(expanded.offset(rows.len())?, cut);
                assert_eq!(&expanded.as_bytes()[..cut], &bytes[..cut]);
                assert_eq!(&expanded.as_bytes()[cut..expanded.as_bytes().len() - Sha1::LEN], retained);
                for (i, path) in paths.iter().enumerate() {
                    assert_eq!(expanded.row(i)?.path, path);
                }
            }
        }
        let full = Index::<Sha1>::parse(bytes.clone());
        let compact = Image::<Sha1>::open_for_diff(bytes);
        if extra == 0 {
            let index = full?;
            let image = compact?;
            let mut cursor = image.cursor();
            for (i, path) in paths.iter().enumerate() {
                assert_eq!(index.row(i)?.path, path);
                assert_eq!(cursor.advance()?.ok_or_else(bad)?.path, path);
            }
        } else {
            for error in [full.err(), compact.err()] {
                assert!(matches!(error.ok_or_else(bad)?.reason(), Reason::Unsupported(msg)
                    if msg == "expanded index names exceed storage limit"));
            }
        }
    }
    Ok(())
}

#[test]
fn compressed_rows_keep_the_full_name_length_across_header_changes_and_restart() -> Result<()> {
    use fori_core::Sha256;

    let mut bytes = b"prefix!DIRC\0\0\0\x04\0\0\0\x03".to_vec();
    let name = [b'x'; 4096];
    let mut lengths = Vec::new();
    let mut previous = &[][..];
    for (i, len) in [4094, 4095, 4096].into_iter().enumerate() {
        let row = Entry::<Sha256> {
            path: &name[..len],
            stage: 2,
            mode: 0o100755,
            id: Id::from_bytes(&[i as u8 + 1; 32]).ok_or_else(bad)?,
            flags: Flags { assume_valid: true, skip_worktree: i == 1, ..Default::default() },
            stat: StatData { size: len as u32, ..Default::default() },
        };
        let start = bytes.len();
        encode::entry_at(&mut bytes, row, true, previous, i == 2)?;
        let flags = start + 40 + Sha256::LEN;
        lengths.push(flags - 7);
        match i {
            0 => assert!(bytes[flags..].starts_with(&[0xaf, 0xfe, 0])),
            1 => assert_eq!(&bytes[flags..], &[0xef, 0xff, 0x40, 0, 0, b'x', 0]),
            _ => assert!(bytes[flags..].starts_with(&[0xaf, 0xff, 0x9e, 0x7f])),
        }
        previous = row.path;
    }
    // Recompute the checksum so only the full path length can reject the row.
    for (at, wrong) in lengths.into_iter().zip([0xafffu16, 0xe001, 0xaffe]) {
        let mut malformed = bytes[7..].to_vec();
        malformed[at..at + 2].copy_from_slice(&wrong.to_be_bytes());
        encode::finish::<Sha256>(&mut malformed, 0, false)?;
        assert!(
            matches!(Index::<Sha256>::parse(malformed), Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_)))
        );
    }
    encode::finish::<Sha256>(&mut bytes, 7, false)?;
    assert_eq!(&bytes[..7], b"prefix!");
    let index = Index::<Sha256>::parse(bytes.split_off(7))?;
    for i in 0..3 {
        let row = index.row(i)?;
        assert_eq!(row.path, &name[..4094 + i]);
        assert_eq!(row.id.as_bytes(), &[i as u8 + 1; 32]);
        assert_eq!(row.stat.size, 4094 + i as u32);
        assert_eq!((row.mode, row.stage, row.flags.skip_worktree), (0o100755, 2, i == 1));
    }
    Ok(())
}

#[test]
fn split_output_promotes_version_two_only_for_extended_rows() -> Result<()> {
    let image = entries(3, &[(b"file", 0)])?;
    let mut row = image.cursor().advance()?.ok_or_else(bad)?;
    for (intent, skip, version) in [(false, false, 2), (false, true, 3), (true, false, 3)] {
        row.flags.intent_to_add = intent;
        row.flags.skip_worktree = skip;
        let mut bytes = b"DIRC\0\0\0\x03\0\0\0\x01".to_vec();
        encode::entry(&mut bytes, row, false, b"")?;
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let base = Index::<Sha1>::parse(bytes)?;
        let merged = delta(&base, &[])?.expand_split(&base)?;
        assert_eq!(merged.version(), version);
        assert_eq!(merged.cursor().advance()?, Some(row));
    }
    Ok(())
}

#[test]
fn split_additions_interleave_conflict_stages_without_replacing_a_base_key() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"b", 0), (b"dir/file", 2), (b"x", 0)])?)?;
    let expand = |rows: &[(&[u8], u8)]| -> Result<Index<Sha1>> {
        let mut bytes = encoded(4, rows)?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link\0\0\0\x14");
        bytes.extend_from_slice(base.checksum().as_bytes());
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)?.expand_split(&base)
    };
    let merged = expand(&[(b"a", 0), (b"dir/file", 1), (b"dir/file", 3), (b"z", 0)])?;
    assert_eq!(merged.version(), 4);
    assert_eq!(merged.len(), 7);
    let mut cursor = merged.cursor();
    for (path, stage) in [("a", 0), ("b", 0), ("dir/file", 1), ("dir/file", 2), ("dir/file", 3), ("x", 0), ("z", 0)] {
        let row = cursor.advance()?.ok_or_else(bad)?;
        assert_eq!((row.path, row.stage), (path.as_bytes(), stage));
    }
    assert!(cursor.advance()?.is_none());
    assert!(expand(&[(b"a", 0), (b"dir/file", 2)]).is_err());
    assert!(expand(&[(b"dir/file", 0)]).is_err());
    assert!(expand(&[(b"x", 0)]).is_err());
    Ok(())
}

#[test]
fn split_again_counts_recreated_names_and_interleaved_stages_as_additions() -> Result<()> {
    let mut bytes = encoded(4, &[(b"a", 1), (b"a", 3), (b"b", 0), (b"c", 0)])?;
    bytes.truncate(bytes.len() - Sha1::LEN);
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let base = Index::<Sha1>::parse(bytes)?;
    let mut maps = Vec::new();
    bitmap::write(&mut maps, &[1 << 2])?;
    bitmap::write(&mut maps, &[])?;
    let previous = delta(&base, &maps)?;
    let original = Image::<Sha1>::open_with(previous.as_bytes().to_vec(), Timestamp::default(), false, |id| {
        assert_eq!(id, base.checksum());
        Ok(base.as_bytes().to_vec())
    })?;
    assert_eq!(original.deleted_slots(), &[1 << 2]);

    // The original b slot stays deleted even though its key and value return.
    let current = Index::<Sha1>::parse(encoded(4, &[(b"a", 1), (b"a", 2), (b"a", 3), (b"b", 0)])?)?;
    assert!(current.split_again(&original, 49)?.base.is_some());
    let write = current.split_again(&original, 50)?;
    assert!(write.base.is_none());
    let split = Index::<Sha1>::parse(write.delta)?;
    assert_eq!(split.len(), 2);
    let mut cursor = split.cursor();
    for (name, stage) in [(b"a", 2), (b"b", 0)] {
        let row = cursor.raw_advance()?.ok_or_else(bad)?;
        assert_eq!((row.path, row.stage), (name.as_slice(), stage));
    }
    let (expanded, deleted) = split.expand_at(&base, Timestamp::default(), false)?;
    assert_eq!(deleted, [0b1100]);
    assert_eq!(expanded.as_bytes(), current.as_bytes());
    Ok(())
}

#[test]
fn split_writer_consumes_both_sides_across_gaps_and_empty_tails() -> Result<()> {
    let keys = [(b"a".as_slice(), 0), (b"b", 1), (b"b", 3), (b"c", 0)];
    let rows = |mask: u8| {
        keys.iter().enumerate().filter_map(|(i, &key)| (mask & (1 << i) != 0).then_some(key)).collect::<Vec<_>>()
    };
    for original in 0..16 {
        let base_rows = rows(original);
        let mut bytes = encoded(4, &base_rows)?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let base = Index::<Sha1>::parse(bytes)?;
        for logical in 0..16 {
            let current_rows = rows(logical);
            let mut bytes = encoded(4, &current_rows)?;
            if logical != 0 {
                bytes[12 + 39] = 9; // Change the first logical row, whether matched or added.
            }
            let current = Index::<Sha1>::parse(bytes)?;
            let write = current.split_write(Some(&base), 100)?;
            assert!(write.base.is_none());
            let delta = Index::<Sha1>::parse(write.delta)?;
            let replaced = logical != 0 && original & (1 << logical.trailing_zeros()) != 0;
            assert_eq!(delta.len(), (logical & !original).count_ones() as usize + usize::from(replaced));
            // Expansion alone cannot distinguish a replacement from deletion plus re-addition.
            let mut maps = &delta.extension(b"link").ok_or_else(bad)?[Sha1::LEN..];
            let deletions = bitmap::bitmap(&mut maps, base.len())?;
            let replacements = bitmap::bitmap(&mut maps, base.len())?;
            assert!(maps.is_empty());
            for (pos, key) in base_rows.iter().enumerate() {
                assert_eq!(bitmap::set(&deletions, pos), !current_rows.contains(key));
                assert_eq!(bitmap::set(&replacements, pos), current_rows.first() == Some(key));
            }
            if replaced {
                let update = delta.row(0)?;
                assert!(update.path.is_empty());
                assert_eq!(update.stat.size, 9);
            }
            for (i, key) in rows(logical & !original).iter().enumerate() {
                let addition = delta.row(i + usize::from(replaced))?;
                assert_eq!((addition.path, addition.stage), *key);
            }
            assert_eq!(delta.expand_split(&base)?.as_bytes(), current.as_bytes(), "{original:b} -> {logical:b}");
        }
    }
    Ok(())
}

#[test]
fn split_writer_uses_only_named_additions_as_v4_predecessors() -> Result<()> {
    let base =
        entries(4, &[(b"dir/b", 0), (b"dir/d", 0), (b"dir/e", 0)])?.split_write(None, 100)?.base.ok_or_else(bad)?;
    let rows: &[(&[u8], u8)] =
        &[(b"dir/a-long", 0), (b"dir/b", 0), (b"dir/c", 1), (b"dir/c", 2), (b"dir/d", 0), (b"dir/f", 0)];
    let original = Index::<Sha1>::parse(encoded(4, rows)?)?;
    let mut bytes = original.as_bytes().to_vec();
    bytes[original.offset(1)? + 39] = 7; // Replace b between two named additions.
    let current = Index::<Sha1>::parse(bytes)?;
    // Four additions among six rows, not five changes among six.
    assert!(current.split_write(Some(&base), 66)?.base.is_some());
    let write = current.split_write(Some(&base), 67)?;
    assert!(write.base.is_none());
    let split = Index::<Sha1>::parse(write.delta)?;
    assert_eq!(split.len(), 5);
    let names: &[&[u8]] = &[b"\0\0", b"\0dir/a-long\0", b"\x06c\0", b"\0\0", b"\x01f\0"];
    for (i, name) in names.iter().enumerate() {
        let start = split.offset(i)? + 40 + Sha1::LEN + 2;
        assert_eq!(&split.as_bytes()[start..split.offset(i + 1)?], *name);
    }
    let merged = split.expand_split(&base)?;
    assert_eq!(merged.as_bytes(), current.as_bytes());
    // Expansion switches between delta, inherited base name, delta, base and delta.
    let fields: &[&[u8]] = &[b"\0dir/a-long\0", b"\x06b\0", b"\x01c\0", b"\0\0", b"\x01d\0", b"\x01f\0"];
    for (i, field) in fields.iter().enumerate() {
        let start = merged.offset(i)? + 40 + Sha1::LEN + 2;
        assert_eq!(&merged.as_bytes()[start..merged.offset(i + 1)?], *field, "merged row {i}");
    }
    Ok(())
}

#[test]
fn split_rollover_counts_only_added_names_and_keeps_exact_ties() -> Result<()> {
    use fori_core::Reason;

    let mut bytes = encoded(4, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0), (b"old", 0)])?;
    let unhashed = Index::<Sha1>::parse(bytes.clone())?;
    bytes.truncate(bytes.len() - Sha1::LEN);
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let base = Index::<Sha1>::parse(bytes)?;
    // One deletion, one addition and one replacement among five current rows.
    let mut bytes = encoded(4, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0), (b"new", 0)])?;
    bytes[12 + 39] = 7; // First entry's stat size, not its key.
    let current = Index::<Sha1>::parse(bytes)?;
    for (percent, fresh) in [(0, true), (19, true), (20, false), (100, false)] {
        let write = current.split_write(Some(&base), percent)?;
        assert_eq!(write.base.is_some(), fresh);
        let selected = write.base.as_ref().unwrap_or(&base);
        let delta = Index::<Sha1>::parse(write.delta)?;
        assert_eq!(delta.shared_id()?, Some(selected.checksum()));
        assert_eq!(delta.len(), if fresh { 0 } else { 2 });
        // A fresh base must not inherit either map, even for an old slot
        // that is still in range in the new index.
        let link = delta.extension(b"link").ok_or_else(bad)?;
        let mut maps = &link[Sha1::LEN..];
        let deleted = bitmap::bitmap(&mut maps, selected.len())?;
        let replaced = bitmap::bitmap(&mut maps, selected.len())?;
        assert!(maps.is_empty());
        if fresh {
            assert!(deleted.is_empty() && replaced.is_empty());
            assert_eq!(&delta.as_bytes()[12..16], b"link");
        } else {
            assert_eq!(deleted, [1 << 4]);
            assert_eq!(replaced, [1]);
            assert_eq!(delta.row(0)?.path, b"");
            assert_eq!(delta.row(0)?.stat.size, 7);
            assert_eq!(delta.row(1)?.path, b"new");
        }
        assert_eq!(delta.expand_split(selected)?.as_bytes(), current.as_bytes());
    }
    assert!(current.split_write(None, 100)?.base.is_some());
    assert!(current.split_write(Some(&unhashed), 0)?.base.is_some());
    assert!(matches!(current.split_write(Some(&unhashed), 20), Err(e) if matches!(e.reason(), Reason::Corrupt(_))));
    assert!(matches!(current.split_write(None, 101), Err(e) if matches!(e.reason(), Reason::Invalid(_))));
    let sparse = parse::<Sha1>(b"sdir\0\0\0\0")?;
    assert!(current.split_write(Some(&sparse), 20).is_err());
    assert!(sparse.split_write(None, 0).is_err());
    Ok(())
}

#[test]
fn split_round_trip_preserves_extension_bytes_but_not_old_offsets() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let first = b"TREE\0\0\0\x04link";
        let last = b"REUC\0\0\0\0TREE\0\0\0\x04EOIE";
        let mut wire = b"IEOT\0\0\0\x01!".to_vec();
        wire.extend_from_slice(first);
        wire.extend_from_slice(b"EOIE\0\0\0\x01?TEST\0\0\0\x04TREE");
        wire.extend_from_slice(last);
        let index = parse::<H>(&wire)?;
        let split = index.split_write(None, 100)?;
        let base = split.base.ok_or_else(bad)?;
        let delta = Index::<H>::parse(split.delta)?;
        delta.verify_checksum()?;
        assert_eq!(delta.shared_id()?, Some(base.checksum()));
        assert_eq!(delta.extensions.len(), 4);
        let mut expected = first.to_vec();
        expected.extend_from_slice(last);
        let body = &delta.as_bytes()[..delta.as_bytes().len() - H::LEN];
        assert_eq!(&body[delta.extensions[0].payload.end..], expected);
        let expanded = delta.expand_split(&base)?;
        expanded.verify_checksum()?;
        assert_eq!(expanded.as_bytes(), parse::<H>(&expected)?.as_bytes());
        // The same three payloads move twice. The first TREE must still win.
        for (image, offset) in [(&delta, delta.extensions[0].payload.end), (&expanded, 12)] {
            let rows = &image.extensions[image.extensions.len() - 3..];
            assert_eq!(rows[0].payload, offset + 8..offset + 12);
            assert_eq!(rows[1].payload, offset + 20..offset + 20);
            assert_eq!(rows[2].payload, offset + 28..offset + 32);
            assert_eq!(image.extension(b"TREE"), Some(b"link".as_slice()));
            assert_eq!(image.extension(b"REUC"), Some(b"".as_slice()));
            assert_eq!(image.extension(b"TEST"), None);
            assert_eq!(image.extension(b"IEOT"), None);
            assert_eq!(image.extension(b"EOIE"), None);
        }
        assert_eq!(expanded.shared_id()?, None);
        Ok(())
    }
    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn split_expansion_patches_the_merged_count_before_forwarding_extensions() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"dir/b", 0), (b"dir/d", 0)])?)?;
    let kept = b"TREE\0\0\0\x04link";
    let mut bytes = encoded(4, &[(b"dir/a", 0), (b"dir/c", 0)])?;
    bytes.truncate(bytes.len() - Sha1::LEN);
    bytes.extend_from_slice(b"IEOT\0\0\0\0link\0\0\0\x14");
    bytes.extend_from_slice(base.checksum().as_bytes());
    // Unknown optional tags are skipped by dispatch before forwarding.
    bytes.extend_from_slice(b"TEST\0\0\0\x04link");
    bytes.extend_from_slice(kept);
    bytes.extend_from_slice(b"EOIE\0\0\0\0");
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let expanded = Index::<Sha1>::parse(bytes)?.expand_split(&base)?;
    let mut expected = encoded(4, &[(b"dir/a", 0), (b"dir/b", 0), (b"dir/c", 0), (b"dir/d", 0)])?;
    expected.truncate(expected.len() - Sha1::LEN);
    expected.extend_from_slice(kept);
    encode::finish::<Sha1>(&mut expected, 0, false)?;
    assert_eq!(expanded.as_bytes(), expected);
    Ok(())
}

#[test]
fn split_header_and_extension_cut_follow_only_surviving_extended_rows() -> Result<()> {
    let mut wire = b"DIRC\0\0\0\x03\0\0\0\x01".to_vec();
    let entry = Entry::<Sha1> {
        path: b"dir/file",
        stage: 0,
        mode: 0o100644,
        id: Id::from_bytes(&[7; 20]).ok_or_else(bad)?,
        flags: Flags { skip_worktree: true, ..Default::default() },
        stat: StatData::default(),
    };
    encode::entry(&mut wire, entry, false, b"")?;
    encode::finish::<Sha1>(&mut wire, 0, false)?;
    let base = Index::<Sha1>::parse(wire)?;
    let first = b"REUC\0\0\0\x04linkTREE\0\0\0\0";
    let last = b"TREE\0\0\0\x04IEOTREUC\0\0\0\x04EOIE";
    for deleted in [false, true] {
        let mut link = base.checksum().as_bytes().to_vec();
        bitmap::write(&mut link, &[u64::from(deleted)])?;
        bitmap::write(&mut link, &[])?;
        let mut delta = b"DIRC\0\0\0\x02\0\0\0\0IEOT\0\0\0\0link".to_vec();
        delta.extend_from_slice(&(link.len() as u32).to_be_bytes());
        delta.extend_from_slice(&link);
        delta.extend_from_slice(first);
        // Leave a gap in the source table. The skipped tag even contains a
        // complete, plausible extension which must not become a record.
        delta.extend_from_slice(b"TEST\0\0\0\x08TREE\0\0\0\0EOIE\0\0\0\0");
        delta.extend_from_slice(last);
        encode::finish::<Sha1>(&mut delta, 0, false)?;
        let delta = Index::<Sha1>::parse(delta)?;
        assert_eq!(delta.extension(b"TREE"), Some(b"".as_slice()));
        assert_eq!(delta.extension(b"REUC"), Some(b"link".as_slice()));
        let expanded = delta.expand_split(&base)?;
        let mut expected = if deleted {
            b"DIRC\0\0\0\x02\0\0\0\0".to_vec()
        } else {
            base.as_bytes()[..base.as_bytes().len() - Sha1::LEN].to_vec()
        };
        let cut = expected.len();
        expected.extend_from_slice(first);
        expected.extend_from_slice(last);
        encode::finish::<Sha1>(&mut expected, 0, false)?;
        assert_eq!(expanded.as_bytes(), expected);
        assert_eq!(expanded.offset(expanded.len())?, cut);
        assert_eq!(expanded.extensions.len(), 4);
        assert_eq!(expanded.extensions[0].payload, cut + 8..cut + 12);
        assert_eq!(expanded.extensions[1].payload, cut + 20..cut + 20);
        assert_eq!(expanded.extensions[2].payload, cut + 28..cut + 32);
        assert_eq!(expanded.extensions[3].payload, cut + 40..cut + 44);
        assert_eq!(cut + 44, expanded.as_bytes().len() - Sha1::LEN);
        for tag in [b"TREE", b"REUC"] {
            assert_eq!(expanded.extension(tag), delta.extension(tag));
        }
        for tag in [b"link", b"TEST", b"IEOT", b"EOIE"] {
            assert_eq!(expanded.extension(tag), None);
        }
        expanded.verify_checksum()?;
    }
    Ok(())
}

#[test]
fn expanded_split_rows_stop_before_extensions_after_saturated_stage_names() -> Result<()> {
    let long = [b'x'; 4096];
    let path = &long[..4095];
    let mut wire = b"DIRC\0\0\0\x03\0\0\0\x02".to_vec();
    for stage in [1, 3] {
        let entry = Entry::<Sha1> {
            path,
            stage,
            mode: 0o100644,
            id: Id::from_bytes(&[stage; 20]).ok_or_else(bad)?,
            flags: Flags { skip_worktree: stage == 1, assume_valid: stage == 3, ..Default::default() },
            stat: StatData { ino: u32::from(stage), size: 4095, ..Default::default() },
        };
        encode::entry(&mut wire, entry, false, b"")?;
    }
    encode::finish::<Sha1>(&mut wire, 0, false)?;
    let base = Index::<Sha1>::parse(wire)?;
    for version in 2..=4 {
        let mut bytes = encoded(version, &[(path, 2), (&long, 0)])?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link\0\0\0\x14");
        bytes.extend_from_slice(base.checksum().as_bytes());
        bytes.extend_from_slice(b"REUC\0\0\0\x04\0end");
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let expanded = Index::<Sha1>::parse(bytes)?.expand_split(&base)?;
        // Plain rows each pad to 4160. V4 emits two empty suffixes, then one byte.
        let end = 12 + if version == 4 { 64 + 3 * 62 + 4097 + 2 + 2 + 3 } else { 4 * 4160 };
        assert_eq!(expanded.version(), version.max(3));
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded.end, end);
        assert_eq!(expanded.extensions[0].payload, end + 8..end + 12);
        assert_eq!(expanded.extension(b"REUC"), Some(b"\0end".as_slice()));
        for (i, stage) in [1, 2, 3, 0].into_iter().enumerate() {
            let row = expanded.row(i)?;
            assert_eq!(row.stage, stage);
            assert_eq!(row.flags.skip_worktree, i == 0);
            assert_eq!(row.path, if i == 3 { &long[..] } else { path });
        }
        if version == 4 {
            // Revisit earlier stages after the arena has grown. Their empty
            // suffixes still occupy separate full spans, not the same slice.
            assert_eq!(expanded.names().len(), 3 * 4095 + 4096);
            for i in (0..4).rev() {
                let span = expanded.layout.rows[i];
                let name = span.path(expanded.names())?;
                assert_eq!(name.as_ptr(), expanded.names()[i * 4095..].as_ptr());
                assert_eq!(span.offset, [12, 4173, 4237, 4301][i]);
                let tag = [1, 0, 3, 0][i];
                for valid in [false, true] {
                    let projected = span.entry::<Sha1>(expanded.as_bytes(), name, valid)?;
                    assert_eq!(projected.id.as_bytes(), &[tag; Sha1::LEN]);
                    assert_eq!(projected.stat.ino, u32::from(tag));
                    assert_eq!(projected.stat.size, if tag == 0 { 0 } else { 4095 });
                    assert_eq!(projected.mode, 0o100644);
                    assert_eq!(projected.stage, [1, 2, 3, 0][i]);
                    assert_eq!(projected.flags.assume_valid, i == 2);
                    assert_eq!(projected.flags.skip_worktree, i == 0);
                    assert_eq!(projected.flags.fsmonitor_valid, valid);
                }
            }
        }
        expanded.verify_checksum()?;
    }
    Ok(())
}

#[test]
fn split_base_scan_keeps_additions_pending_across_deleted_slots() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"b", 0), (b"d", 0), (b"f", 0), (b"h", 0)])?)?;
    let additions = [b"a", b"c", b"e", b"g", b"i"];
    // A delta row's ID identifies its absolute ordinal, not its base or output slot.
    let delta_id = |pos: u32| Id::<Sha1>::from_bytes(&[pos as u8 + 1; Sha1::LEN]).ok_or_else(bad);
    for deleted in 0..16u64 {
        for replaced in 0..16u64 {
            if deleted & replaced != 0 {
                continue;
            }
            let mut bytes = b"DIRC\0\0\0\x04".to_vec();
            bytes.extend_from_slice(&(5 + replaced.count_ones()).to_be_bytes());
            let mut ordinal = 0;
            let mut expected = Vec::new();
            for (i, path) in additions.iter().enumerate() {
                expected.push((path.as_slice(), 0, delta_id(replaced.count_ones() + i as u32)?));
                if i == base.len() || deleted & (1 << i) != 0 {
                    continue;
                }
                let mut row = base.row(i)?;
                let name = row.path;
                if replaced & (1 << i) != 0 {
                    row.path = b"";
                    row.stat.size = 10 + i as u32;
                    row.id = delta_id(ordinal)?;
                    ordinal += 1;
                    encode::entry(&mut bytes, row, true, b"")?;
                }
                let id = if replaced & (1 << i) != 0 {
                    delta_id((replaced & ((1 << i) - 1)).count_ones())?
                } else {
                    Id::null()
                };
                expected.push((name, row.stat.size, id));
            }
            let mut previous = b"".as_slice();
            for path in additions {
                let id = delta_id(ordinal)?;
                ordinal += 1;
                encode::entry(&mut bytes, Entry { path, id, ..base.row(0)? }, true, previous)?;
                previous = path;
            }
            let mut link = base.checksum().as_bytes().to_vec();
            bitmap::write(&mut link, &[deleted])?;
            bitmap::write(&mut link, &[replaced])?;
            bytes.extend_from_slice(b"link");
            bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&link);
            encode::finish::<Sha1>(&mut bytes, 0, false)?;
            let merged = Index::<Sha1>::parse(bytes)?.expand_split(&base)?;
            assert_eq!(merged.len(), expected.len());
            for (i, key) in expected.into_iter().enumerate() {
                let row = merged.row(i)?;
                assert_eq!((row.path, row.stat.size, row.id), key, "deleted={deleted} replaced={replaced} output={i}");
            }
        }
    }
    Ok(())
}

#[test]
fn split_named_additions_compare_against_the_replacement_stage_and_drain_the_tail() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"b", 2), (b"d", 0)])?)?;
    let mut link = base.checksum().as_bytes().to_vec();
    bitmap::write(&mut link, &[])?;
    bitmap::write(&mut link, &[1])?;
    let expand = |stage| -> Result<Index<Sha1>> {
        // The replacement moves b to stage 3, freeing stage 2 for a named addition.
        let mut bytes = encoded(4, &[(b"", 3), (b"a", 0), (b"b", 1), (b"b", stage), (b"e", 0), (b"f", 0)])?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&link);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)?.expand_split(&base)
    };
    let merged = expand(2)?;
    let expected = [(b"a", 0), (b"b", 1), (b"b", 2), (b"b", 3), (b"d", 0), (b"e", 0), (b"f", 0)];
    assert_eq!(merged.len(), expected.len());
    for (i, (name, stage)) in expected.into_iter().enumerate() {
        let entry = merged.row(i)?;
        assert_eq!((entry.path, entry.stage), (name.as_slice(), stage));
    }
    assert!(expand(3).is_err());
    Ok(())
}

#[test]
fn split_pending_addition_crosses_survivors_before_a_late_stage_tie() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"b", 0), (b"c", 0), (b"d", 0), (b"e", 0), (b"g", 2)])?)?;
    let mut link = base.checksum().as_bytes().to_vec();
    bitmap::write(&mut link, &[1 << 1])?;
    bitmap::write(&mut link, &[1 << 4])?;
    let expand = |stage| -> Result<Index<Sha1>> {
        // The pending g survives b, d and e. Its comparison uses the updated stage, not 2.
        let mut bytes = encoded(4, &[(b"", 3), (b"a", 0), (b"g", stage), (b"h", 0), (b"i", 0)])?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&link);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)?.expand_split(&base)
    };
    let merged = expand(2)?;
    let expected = [(b"a", 0), (b"b", 0), (b"d", 0), (b"e", 0), (b"g", 2), (b"g", 3), (b"h", 0), (b"i", 0)];
    assert_eq!(merged.len(), expected.len());
    for (i, (path, stage)) in expected.into_iter().enumerate() {
        let row = merged.row(i)?;
        assert_eq!((row.path, row.stage), (path.as_slice(), stage));
    }
    assert!(expand(3).is_err());
    Ok(())
}

#[test]
fn split_stream_drains_between_replacement_stages_and_after_the_final_deletion() -> Result<()> {
    let base = Index::<Sha1>::parse(encoded(4, &[(b"a", 0), (b"d", 1), (b"d", 2), (b"f", 0), (b"z", 0)])?)?;
    let mut link = base.checksum().as_bytes().to_vec();
    bitmap::write(&mut link, &[0b10001])?;
    bitmap::write(&mut link, &[0b01100])?;
    let retained = b"REUC\0\0\0\x04\0d\0yTREE\0\0\0\0";
    let expand = |stage| -> Result<Index<Sha1>> {
        // Both replacements inherit their names. The pending d:2 must pass d:1
        // and precede d:3, even though it tied the original second d slot.
        let delta = encoded(4, &[(b"", 3), (b"", 2), (b"b", 0), (b"d", stage), (b"f", 1), (b"y", 0)])?;
        // Anonymous names are valid only in an index with a link extension.
        let mut bytes = delta;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&link);
        bytes.extend_from_slice(b"IEOT\0\0\0\0");
        bytes.extend_from_slice(retained);
        encode::finish::<Sha1>(&mut bytes, 0, true)?;
        let index = Index::<Sha1>::parse(bytes)?;
        let mut bytes = index.as_bytes()[..index.as_bytes().len() - Sha1::LEN].to_vec();
        for i in 0..index.len() {
            let at = index.offset(i)?;
            let tag = i as u8 + 1;
            bytes[at + 39] = tag;
            bytes[at + 40..at + 40 + Sha1::LEN].fill(tag);
            if i == 0 {
                bytes[at + 26] = 0x81;
                bytes[at + 27] = 0xed; // executable replacement
                bytes[at + 60] |= 0x80; // assume-valid
            }
        }
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)?.expand_split(&base)
    };
    let merged = expand(2)?;
    let expected = [(b"b", 0), (b"d", 1), (b"d", 2), (b"d", 3), (b"f", 1), (b"f", 2), (b"y", 0)];
    assert_eq!(merged.len(), expected.len());
    for (i, (path, stage)) in expected.into_iter().enumerate() {
        let row = merged.row(i)?;
        assert_eq!((row.path, row.stage), (path.as_slice(), stage));
    }
    // Expected wire bytes use the merged ordinal order, not delta order.
    let plain = Index::<Sha1>::parse(encoded(4, &expected.map(|(p, s)| (p.as_slice(), s)))?)?;
    let mut wire = plain.as_bytes().to_vec();
    wire.truncate(wire.len() - Sha1::LEN);
    for (i, tag) in [3, 0, 4, 1, 5, 2, 6].into_iter().enumerate() {
        let at = plain.offset(i)?;
        assert_eq!(merged.offset(i)?, at);
        let row = merged.row(i)?;
        assert_eq!(row.id.as_bytes(), &[tag; Sha1::LEN]);
        assert_eq!(row.stat.size, u32::from(tag));
        assert_eq!(row.mode, if i == 3 { 0o100755 } else { 0o100644 });
        assert_eq!(row.flags.assume_valid, i == 3);
        wire[at + 39] = tag;
        wire[at + 40..at + 40 + Sha1::LEN].fill(tag);
    }
    let replacement = plain.offset(3)?;
    wire[replacement + 24..replacement + 28].copy_from_slice(&0o100755u32.to_be_bytes());
    wire[replacement + 60] |= 0x80;
    // The two anonymous replacements are not the merged count. Stop after
    // the seventh name, including both zero-length suffixes for d:2 and d:3.
    let cut = wire.len();
    wire.extend_from_slice(retained);
    encode::finish::<Sha1>(&mut wire, 0, false)?;
    assert_eq!(merged.as_bytes(), wire);
    assert_eq!(merged.offset(merged.len())?, cut);
    assert_eq!(merged.extensions[0].payload, cut + 8..cut + 12);
    assert_eq!(merged.extension(b"REUC"), Some(b"\0d\0y".as_slice()));
    assert_eq!(merged.extension(b"TREE"), Some(b"".as_slice()));
    assert_eq!(merged.extension(b"IEOT"), None);
    merged.verify_checksum()?;
    assert!(expand(1).is_err());
    assert!(expand(3).is_err());
    Ok(())
}

#[test]
fn split_replacement_count_separates_dense_updates_from_additions() -> Result<()> {
    let base = two_word_image()?;
    let mut link = base.checksum().as_bytes().to_vec();
    bitmap::write(&mut link, &[])?;
    // A full word followed by just file65; file64 is not a replacement.
    bitmap::write(&mut link, &[u64::MAX, 2])?;
    let expand = |updates: usize, add: bool| -> Result<Index<Sha1>> {
        let mut rows = vec![(b"".as_slice(), 0); updates];
        if add {
            rows.push((b"file64a", 0));
        }
        let mut bytes = encoded(4, &rows)?;
        bytes.truncate(bytes.len() - Sha1::LEN);
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&link);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::<Sha1>::parse(bytes)?.expand_split(&base)
    };
    assert!(expand(64, false).is_err());
    assert!(expand(64, true).is_err());
    assert!(expand(66, false).is_err());
    assert_eq!(expand(65, false)?.len(), 66);
    let merged = expand(65, true)?;
    let mut cursor = merged.cursor();
    cursor.seek(64)?;
    for path in [b"file64".as_slice(), b"file64a", b"file65"] {
        assert_eq!(cursor.advance()?.ok_or_else(bad)?.path, path);
    }
    assert!(cursor.advance()?.is_none());
    Ok(())
}

#[test]
fn split_writer_keeps_a_full_word_and_a_sparse_tail_in_separate_maps() -> Result<()> {
    let base = two_word_image()?.split_write(None, 100)?.base.ok_or_else(bad)?;
    for delete_first in [true, false] {
        let mut bytes = b"DIRC\0\0\0\x04".to_vec();
        bytes.extend_from_slice(&if delete_first { 2u32 } else { 65u32 }.to_be_bytes());
        let mut previous: &[u8] = b"";
        for i in 0..base.len() {
            if (delete_first && i < 64) || (!delete_first && i == 65) {
                continue;
            }
            let mut row = base.row(i)?;
            if i != 64 {
                row.stat.size = i as u32 + 1;
            }
            encode::entry(&mut bytes, row, true, previous)?;
            previous = row.path;
        }
        encode::finish::<Sha1>(&mut bytes, 0, true)?;
        let current = Index::<Sha1>::parse(bytes)?;
        let write = current.split_write(Some(&base), 100)?;
        assert!(write.base.is_none());
        let split = Index::<Sha1>::parse(write.delta)?;
        let (id, mut maps) = split.extension(b"link").ok_or_else(bad)?.split_at(Sha1::LEN);
        assert_eq!(id, base.checksum().as_bytes());
        let deleted = bitmap::bitmap(&mut maps, base.len())?;
        let replaced = bitmap::bitmap(&mut maps, base.len())?;
        assert!(maps.is_empty());
        let (full, sparse) = if delete_first { (deleted, replaced) } else { (replaced, deleted) };
        assert_eq!(full, [u64::MAX]);
        assert_eq!(sparse, [0, 2]);
        assert_eq!(split.expand_split(&base)?.as_bytes(), current.as_bytes());
    }
    Ok(())
}

#[test]
fn split_replacements_use_original_slots_across_word_boundaries() -> Result<()> {
    let base = two_word_image()?;
    let delta = |removed: u64, second: &[u8]| -> Result<Index<Sha1>> {
        let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x03".to_vec();
        let mut previous: &[u8] = b"";
        for (path, size) in [(b"".as_slice(), 101), (second, 102), (b"file62", 103)] {
            let mut entry = base.cursor().advance()?.ok_or_else(bad)?;
            entry.path = path;
            entry.stat.size = size;
            encode::entry(&mut bytes, entry, true, previous)?;
            previous = path;
        }
        let mut link = base.checksum().as_bytes().to_vec();
        bitmap::write(&mut link, &[removed])?;
        bitmap::write(&mut link, &[1 << 63, 1])?;
        bytes.extend_from_slice(b"link");
        bytes.extend_from_slice(&(link.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&link);
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        Index::parse(bytes)
    };
    // Deleting and re-adding file62 must not renumber the following updates.
    let expanded = delta(1 << 62, b"")?.expand_split(&base)?;
    let mut cursor = expanded.cursor();
    cursor.seek(61)?;
    for (name, size) in [("file61", 0), ("file62", 103), ("file63", 101), ("file64", 102), ("file65", 0)] {
        let entry = cursor.advance()?.ok_or_else(bad)?;
        assert_eq!((entry.path, entry.stat.size), (name.as_bytes(), size));
    }
    assert!(cursor.advance()?.is_none());
    assert!(delta((1 << 62) | (1 << 63), b"")?.expand_split(&base).is_err());
    assert!(delta(1 << 62, b"file61")?.expand_split(&base).is_err());
    Ok(())
}

#[test]
fn monitor_delta_preserves_omitted_clean_words_and_rejects_foreign_slots() -> Result<()> {
    let original = two_word_image()?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut baseline = original.monitor_update(Some(b"before"))?;
    for slot in original.slots().skip(1) {
        baseline.checked(slot)?;
    }
    let mut bytes = Vec::new();
    original.splice(&[], &options)?.with_monitor(&baseline)?.write(None, &mut bytes)?;
    let image = Image::<Sha1>::open(bytes, Timestamp::default(), false)?;
    let saved = image.monitor().ok_or_else(bad)?;
    let foreign = original.slot(64).ok_or_else(bad)?;
    let target = image.slot(64).ok_or_else(bad)?;
    assert!(saved.valid(target));
    assert!(!saved.valid(foreign));
    let coverage = changes::Coverage::reported(b"after".to_vec(), b"file64\0".to_vec());
    let mut update = image.after_monitor(&coverage, false)?;
    assert!(update.checked(foreign).is_err());
    assert!(update.checked(Slot(target.0, 66)).is_err());
    for slot in image.slots() {
        assert_eq!(update.valid(slot), !matches!(slot.index(), 0 | 64));
    }
    update.checked(target)?;
    assert!(update.invalidate(foreign).is_err());
    assert!(update.valid(target));
    assert!(!update.valid(foreign));
    assert!(original.splice(&[], &options)?.with_monitor(&update).is_err());
    Ok(())
}

#[test]
fn splice_monitor_relocates_raw_runs_around_changed_stages() -> Result<()> {
    let original = two_word_image()?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut update = original.monitor_update(Some(b"after"))?;
    for slot in original.slots() {
        if !matches!(slot.index(), 0 | 62 | 63 | 65) {
            update.checked(slot)?;
        }
    }
    let entry = original.entry(original.slot(62).ok_or_else(bad)?)?;
    let clean = Flags { fsmonitor_valid: true, ..entry.flags };
    let edits = [
        Edit::Remove(b"file00"),
        Edit::Put(Entry { stage: 1, ..entry }),
        Edit::Put(Entry { stage: 3, flags: clean, ..entry }),
        Edit::Put(Entry { path: b"file62a", ..entry }),
    ];
    let plan = original.splice(&edits, &options)?.with_monitor(&update)?;
    let mut bytes = Vec::new();
    plan.write(None, &mut bytes)?;
    let index = Index::<Sha1>::parse(bytes)?;
    assert_eq!(index.len(), 67);
    assert_eq!(index.monitor.as_ref().ok_or_else(bad)?.token, b"after");
    // The deleted dirty bit must not stick to file01. The replacement
    // stages disagree, then the raw file63 moves from bit 63 to bit 64.
    for i in 0..index.len() {
        let row = index.row(i)?;
        let expected = plan.entry(i)?;
        assert_eq!((row.path, row.stage), (expected.path, expected.stage));
        assert_eq!(row.flags.fsmonitor_valid, !matches!(i, 61 | 63 | 64 | 66), "row {i}");
    }
    assert_eq!(index.row(0)?.path, b"file01");
    assert_eq!(index.row(61)?.stage, 1);
    assert_eq!(index.row(62)?.stage, 3);
    assert_eq!(index.row(63)?.path, b"file62a");
    assert_eq!(index.row(64)?.path, b"file63");
    Ok(())
}

#[test]
fn splice_monitor_wire_length_ends_at_the_last_surviving_dirty_bit() -> Result<()> {
    let original = two_word_image()?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    // Deleting file00 shifts the last two source positions to 63 and 64.
    // A dirty deletion alone must leave an empty map, not an absent FSMN.
    for (dirty, bits) in [(0, 0u32), (1, 1), (64, 64), (65, 65)] {
        let mut update = original.monitor_update(Some(b"next"))?;
        for slot in original.slots() {
            if slot.index() != dirty {
                update.checked(slot)?;
            }
        }
        let mut bytes = Vec::new();
        original.splice(&[Edit::Remove(b"file00")], &options)?.with_monitor(&update)?.write(None, &mut bytes)?;
        let index = Index::<Sha1>::parse(bytes)?;
        assert_eq!(index.len(), 65);
        let data = index.extension(b"FSMN").ok_or_else(bad)?;
        assert_eq!(&data[..9], b"\0\0\0\x02next\0");
        assert_eq!(&data[9..13], &((data.len() - 13) as u32).to_be_bytes());
        assert_eq!(&data[13..17], &bits.to_be_bytes());
        for i in 0..index.len() {
            assert_eq!(index.row(i)?.flags.fsmonitor_valid, i + 1 != dirty, "source {dirty}, row {i}");
        }
    }
    Ok(())
}

#[test]
fn splice_monitor_is_selected_between_offset_tables_and_the_sparse_marker() -> Result<()> {
    use fori_core::FileDigest;

    let mut bytes = encoded(4, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0), (b"e", 0)])?;
    bytes.truncate(bytes.len() - Sha1::LEN);
    bitmap::Monitor::baseline(b"old", 5)?.write(&mut bytes, &[1])?;
    bytes.extend_from_slice(b"sdir\0\0\0\0");
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let image = Image::<Sha1>::open(bytes, Timestamp::default(), false)?;
    let mut update = image.monitor_update(Some(b"FSMNsdirEOIE"))?;
    for slot in image.slots() {
        if slot.index() != 3 {
            update.checked(slot)?;
        }
    }
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let plan = image.splice(&[Edit::Remove(b"b")], &options)?.with_monitor(&update)?.with_acceleration(true, 2);
    let mut output = b"prefix".to_vec();
    let offsets = plan.write_with_offsets(None, &mut output)?;
    let index = Index::<Sha1>::parse(output.split_off(6))?;
    assert_eq!(output, b"prefix");
    index.verify_checksum()?;
    let rows = &index.extensions;
    assert_eq!(rows.iter().map(|row| &row.tag).collect::<Vec<_>>(), [b"IEOT", b"FSMN", b"sdir", b"EOIE"]);
    let cut = rows[0].payload.start - 8;
    let ieot = [1, offsets[0], 2, offsets[2], 2].map(u32::to_be_bytes);
    assert_eq!(index.extension(b"IEOT"), Some(ieot.as_flattened()));
    let eoie = index.extension(b"EOIE").ok_or_else(bad)?;
    assert_eq!(&eoie[..4], &(cut as u32).to_be_bytes());
    let mut digest = <Sha1 as HashKind>::File::default();
    digest.update(b"IEOT\0\0\0\x14");
    digest.update(b"FSMN\0\0\0\x31");
    digest.update(b"sdir\0\0\0\0");
    assert_eq!(&eoie[4..], digest.finish().as_bytes());
    assert_eq!(rows[1].payload.start, rows[0].payload.end + 8);
    assert_eq!(rows[1].payload.end + 8, rows[2].payload.start);
    assert!(rows[2].payload.is_empty());
    assert_eq!(rows[3].payload.end + Sha1::LEN, index.as_bytes().len());
    assert_eq!(index.monitor.as_ref().ok_or_else(bad)?.token, b"FSMNsdirEOIE");
    assert_eq!(index.len(), 4);
    for n in 0..index.len() {
        assert_eq!(index.row(n)?.flags.fsmonitor_valid, n != 2);
    }
    // Changing only payload bytes must not affect EOIE.
    let mut other = image.monitor_update(Some(b"EOIEsdirFSMN"))?;
    for slot in image.slots() {
        if slot.index() != 4 {
            other.checked(slot)?;
        }
    }
    let mut changed = Vec::new();
    image
        .splice(&[Edit::Remove(b"b")], &options)?
        .with_monitor(&other)?
        .with_acceleration(true, 2)
        .write(None, &mut changed)?;
    let changed = Index::<Sha1>::parse(changed)?;
    changed.verify_checksum()?;
    assert_ne!(changed.extension(b"FSMN"), index.extension(b"FSMN"));
    assert_eq!(changed.extension(b"EOIE"), Some(eoie));
    assert!(changed.row(2)?.flags.fsmonitor_valid);
    assert!(!changed.row(3)?.flags.fsmonitor_valid);
    Ok(())
}

#[test]
fn monitor_budget_exhaustion_discards_inherited_clean_bits() -> Result<()> {
    let original = entries(4, &[(b"Dir", 0), (b"dir/a", 0), (b"dir/b", 0), (b"direct", 0)])?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut clean = original.monitor_update(Some(b"before"))?;
    for slot in original.slots() {
        clean.checked(slot)?;
    }
    let mut bytes = Vec::new();
    original.splice(&[], &options)?.with_monitor(&clean)?.write(None, &mut bytes)?;
    let image = Image::<Sha1>::open(bytes, Timestamp::default(), false)?;
    let observe = |events, fold| image.after_monitor(&changes::Coverage::reported(b"after".to_vec(), events), fold);
    let folded = observe(b"DIR/\0".to_vec(), true)?;
    let valid = |update: &changes::MonitorUpdate| image.slots().map(|slot| update.valid(slot)).collect::<Vec<_>>();
    assert_eq!(valid(&folded), [false, false, false, true]);
    // Two descendants per event, 4 + 1024 visits available. An exact fit is allowed.
    assert_eq!(valid(&observe(b"dir/\0".repeat(514), false)?), [true, false, false, true]);
    let full = observe(b"dir/\0".repeat(515), false)?;
    assert_eq!(valid(&full), [false; 4]);
    let mut result = Vec::new();
    image.splice(&[], &options)?.with_monitor(&full)?.write(None, &mut result)?;
    let reopened = Image::<Sha1>::open(result, Timestamp::default(), false)?;
    let saved = reopened.monitor().ok_or_else(bad)?;
    assert_eq!(saved.token(), b"after");
    assert!(reopened.slots().all(|slot| !saved.valid(slot)));
    Ok(())
}

#[test]
fn ordinals_are_bound_to_one_open_image() -> Result<()> {
    let a = entries(2, &[(b"a", 0)])?;
    let b = entries(2, &[(b"b", 0)])?;
    let again = Image::<Sha1>::open(a.as_bytes().to_vec(), Timestamp::default(), false)?;
    let slot = a.slot(0).ok_or_else(bad)?;
    assert!(a.owns(slot));
    for other in [&b, &again] {
        assert_ne!(Some(slot), other.slot(0));
        assert!(!other.owns(slot));
        assert!(other.path(slot).is_err());
        assert!(other.entry(slot).is_err());
    }
    Ok(())
}

#[test]
fn cursor_misses_consume_candidates_but_errors_preserve_position() -> Result<()> {
    let image = entries(4, &[(b"prefix/a", 1), (b"prefix/a", 3), (b"prefix/c", 0), (b"prefix/d", 0)])?;
    let mut cursor = image.cursor();
    assert_eq!(cursor.get(b"prefix/a", 3)?.map(|e| e.stage), Some(3));
    assert!(cursor.get(b"prefix/a", 2)?.is_none());
    assert_eq!(cursor.position(), 2);
    assert_eq!(cursor.advance_path()?, Some(b"prefix/c".as_slice()));
    assert!(cursor.get(b"prefix/b", 0)?.is_none());
    assert_eq!(cursor.position(), 3);
    assert!(cursor.seek(usize::MAX).is_err());
    assert_eq!(cursor.advance()?.ok_or_else(bad)?.path, b"prefix/d");
    cursor.seek(image.len())?;
    assert!(cursor.advance_path()?.is_none());
    assert!(cursor.advance()?.is_none());
    assert!(cursor.get(b"z", 0)?.is_none());
    assert_eq!(cursor.position(), image.len());

    // Simulate a failed stat projection. The independent v4 name arena is still readable.
    let mut damaged = Index::<Sha1>::parse(image.as_bytes().to_vec())?;
    damaged.bytes.truncate(damaged.offset(2)?);
    let mut cursor = damaged.cursor();
    cursor.seek(2)?;
    assert!(cursor.advance().is_err());
    assert_eq!(cursor.position(), 2);
    assert_eq!(cursor.advance_path()?, Some(b"prefix/c".as_slice()));
    Ok(())
}

#[test]
fn virtual_slash_bounds_match_materialized_keys() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[
        (b"a", 1),
        (b"a", 3),
        (b"a.", 0),
        (b"a/b", 0),
        (b"a/b.c", 0),
        (b"a/b/d", 0),
        (b"a/b0", 0),
        (b"a/\xff", 0),
        (b"a0", 0),
        (b"\xff/x", 0),
    ];
    let full = entries(4, rows)?;
    let compact = Image::<Sha1>::open_for_diff(full.as_bytes().to_vec())?;
    for key in [b"0".as_slice(), b"a", b"a.", b"a/b", b"a/b.", b"a/b/d", b"a/\xff", b"a0", b"\xff", b"\xff/x"] {
        let mut prefix = key.to_vec();
        prefix.push(b'/');
        let first = rows.iter().take_while(|(name, _)| *name < prefix.as_slice()).count();
        let count = rows.iter().filter(|(name, _)| name.starts_with(&prefix)).count();
        for image in [&full, &compact] {
            assert_eq!(image.directory(key), first..first + count);
            assert_eq!(image.directory(&prefix), first..first + count);
            for stage in 0..=4 {
                let expected = rows.iter().take_while(|&&row| row < (key, stage)).count();
                assert_eq!(image.lower(key, stage), expected);
            }
        }
    }
    Ok(())
}

#[test]
fn directory_misses_return_row_offsets_not_table_positions() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[
        (b"a", 1),
        (b"a", 3),
        (b"a-", 0),
        (b"a/b", 1),
        (b"a/b", 2),
        (b"a/c/x", 0),
        (b"a0", 0),
        (b"z/a", 0),
        (b"z/b", 0),
    ];
    let full = entries(4, rows)?;
    let compact = Image::<Sha1>::open_for_diff(full.as_bytes().to_vec())?;
    for (dir, expected) in [
        ("0", 0..0),
        ("a-", 3..3),
        ("a/", 3..6),
        ("a/b", 5..5),
        ("a/c", 5..6),
        ("a/c/x", 6..6),
        ("a0", 7..7),
        ("z", 7..9),
        ("z/c", 9..9),
    ] {
        for image in [&full, &compact] {
            assert_eq!(image.directory(dir.as_bytes()), expected, "{dir}");
        }
    }
    Ok(())
}

#[test]
fn every_directory_prefix_remains_searchable_after_its_stack_entry_closes() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[
        (b"a-/x/y", 0),
        (b"a/x/y", 1),
        (b"a/x/y", 3),
        (b"a/z/k/l", 0),
        (b"a/z/m", 0),
        (b"a0/x/y", 0),
        (b"b/x/y", 0),
        (b"\xff/x/y", 0),
    ];
    let image = entries(4, rows)?;
    for &(path, _) in rows {
        for slash in memchr::memchr_iter(b'/', path) {
            let prefix = &path[..=slash];
            let first = rows.iter().position(|(p, _)| p.starts_with(prefix)).unwrap();
            let last = rows.iter().rposition(|(p, _)| p.starts_with(prefix)).unwrap();
            assert_eq!(image.directory(prefix), first..last + 1);
            assert_eq!(image.directory(&path[..slash]), first..last + 1);
        }
    }
    Ok(())
}

#[test]
fn compact_and_full_order_agree_on_stage_ties_and_prefix_resets() -> Result<()> {
    for first in 0..=3 {
        for second in 0..=3 {
            let bytes = encoded(4, &[(b"a/deep/a", 0), (b"a/deep/b", first), (b"a/deep/b", second), (b"b", 0)])?;
            let valid = first != 0 && first < second;
            let full = Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false);
            let compact = Image::<Sha1>::open_for_diff(bytes);
            for result in [full, compact] {
                assert_eq!(result.is_ok(), valid, "stages {first}, {second}");
                if let Err(error) = result {
                    assert!(error.to_string().contains("unordered index entries"), "{error}");
                }
            }
        }
    }
    for next in [b"a/deep/a".as_slice(), b"a/deep", b"a-/z"] {
        let bytes = encoded(4, &[(b"a/deep/b", 1), (next, 3)])?;
        assert!(Image::<Sha1>::open(bytes.clone(), Timestamp::default(), false).is_err());
        assert!(Image::<Sha1>::open_for_diff(bytes).is_err());
    }
    Ok(())
}

#[test]
fn order_and_directory_bounds() -> Result<()> {
    for version in [2, 3, 4] {
        for (a, b) in [(1, 1), (3, 2), (0, 1)] {
            assert!(entries(version, &[(b"a", a), (b"a", b)]).is_err());
        }
        assert!(entries(version, &[(b"b", 0), (b"a", 0)]).is_err());
        let img = entries(
            version,
            &[(b"a", 1), (b"a", 2), (b"a.c", 0), (b"a/b/c", 0), (b"a/b/z", 0), (b"a/d", 0), (b"a0", 0)],
        )?;
        assert_eq!(img.conflicts().map(Slot::index).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(img.directory(b""), 0..7);
        assert_eq!(img.directory(b"a"), 3..6);
        assert_eq!(img.directory(b"a/b/"), 3..5);
        assert_eq!(img.directory(b"a/c"), 5..5);
        assert_eq!(img.directory(b"z"), 7..7);
        let scan = Image::<Sha1>::open_for_scan(img.as_bytes().to_vec(), Timestamp::default(), |_| Err(bad()))?;
        assert_eq!(scan.directory(b"a/b"), 3..5);
        assert_eq!(scan.conflicts().map(Slot::index).collect::<Vec<_>>(), [0, 1]);
        let diff = Image::<Sha1>::open_for_diff(img.as_bytes().to_vec())?;
        for dir in [b"".as_slice(), b"a", b"a/b/", b"a/c", b"z"] {
            assert_eq!(img.directory(dir), diff.directory(dir));
        }
        for (a, b) in img.slots().zip(diff.slots()) {
            assert_eq!(img.entry(a)?, diff.entry(b)?);
        }
        assert_eq!(diff.conflicts().map(Slot::index).collect::<Vec<_>>(), [0, 1]);
        // Keep the directory prefix intact but put a/b/z before a/b/c.
        let mut unordered = img.as_bytes().to_vec();
        let suffix = img.offset(4)? + 62 + if version == 4 { 1 } else { 4 };
        assert_eq!(unordered.get(suffix), Some(&b'z'));
        *unordered.get_mut(suffix).ok_or_else(bad)? = b'a';
        assert!(Image::<Sha1>::open_for_scan(unordered.clone(), Timestamp::default(), |_| Err(bad())).is_err());
        assert!(Image::<Sha1>::open_for_diff(unordered).is_err());
        let mut damaged = img.as_bytes().to_vec();
        let pos = img.offset(0)?.checked_add(62 + usize::from(version == 4)).ok_or_else(bad)?;
        *damaged.get_mut(pos).ok_or_else(bad)? = b'/';
        assert!(Image::<Sha1>::open_for_diff(damaged).is_err());
    }
    Ok(())
}

#[test]
fn untracked_all_invalidates_only_the_containing_directory() -> Result<()> {
    let header = UntrackedHeader::<Sha1> {
        ident: b"fixture\0",
        dir_flags: 0,
        exclude_per_dir: b".gitignore",
        info_exclude: (StatData::default(), Id::null()),
        excludes_file: (StatData::default(), Id::null()),
    };
    let root = UntrackedDir {
        name: b"",
        children: 192,
        stat: Some(StatData::default()),
        ignore: None,
        untracked: b"one\0two/\0",
        check_only: false,
    };
    let mut builder = UntrackedBuilder::new(header)?;
    builder.push(root)?;
    for i in 0..192 {
        builder.push(UntrackedDir {
            name: format!("dir{i:03}").as_bytes(),
            children: 0,
            check_only: i > 131,
            ..root
        })?;
    }
    let data = builder.finish()?;
    let mut cache = UntrackedCache::<Sha1>::parse(&data)?;
    assert_eq!(cache.directories.first(), Some(&root));
    assert_eq!(cache.children(0).count(), 192);
    let slot = cache.child(0, b"dir176").ok_or_else(bad)?;
    assert!(cache.directories.get(slot).is_some_and(|d| d.check_only));
    cache.invalidate(b"dir176/one");
    assert!(cache.directories.get(slot).is_some_and(|d| !d.check_only && d.stat.is_none() && d.untracked.is_empty()));
    assert_eq!(cache.directories.iter().filter(|d| d.stat.is_some()).count(), 192);
    assert_eq!(cache.directories.first(), Some(&root));
    Ok(())
}

#[test]
fn offset_table_uses_decoded_boundaries_before_the_first_extension() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[(b"aa", 0), (b"bbbbbbbbb", 0), (b"c", 1), (b"c", 3)];
    // Plain rows round up separately. The last v4 row has an empty suffix.
    for (version, starts, cut) in [(3, [12, 84, 156, 220], 284), (4, [12, 78, 151, 216], 280)] {
        let mut body = encoded(version, rows)?;
        body.truncate(body.len() - Sha1::LEN);
        assert_eq!(body.len(), cut);
        body.extend_from_slice(b"TEST\0\0\0\x08IEOT\0\0\0\0");
        body.extend_from_slice(b"IEOT\0\0\0\x1c");
        for candidate in [starts[2], starts[1], starts[3], cut, starts[2] + Sha1::LEN] {
            let mut bytes = body.clone();
            for word in [1, starts[0], 1, starts[1], 1, candidate, 2] {
                bytes.extend_from_slice(&(word as u32).to_be_bytes());
            }
            encode::finish::<Sha1>(&mut bytes, 0, false)?;
            let index = Index::<Sha1>::parse(bytes)?;
            index.verify_checksum()?;
            assert_eq!(index.end, cut);
            for (i, expected) in starts.iter().enumerate() {
                assert_eq!(index.offset(i)?, *expected);
                assert_eq!(index.row(i)?.stage, rows[i].1);
            }
            if candidate == starts[2] {
                assert_eq!(index.blocks()?, [0, 1, 2]);
            } else {
                assert!(index.blocks().is_err());
            }
        }
    }
    Ok(())
}

#[test]
fn offset_table_requires_exact_row_starts_and_complete_coverage() -> Result<()> {
    let mut bytes = encoded(4, &[(b"aa", 0), (b"ab", 0), (b"ac", 0)])?;
    let original = Index::<Sha1>::parse(bytes.clone())?;
    assert!(original.blocks()?.is_empty());
    let third = original.offset(2)? as u32;
    bytes.truncate(bytes.len() - Sha1::LEN);
    let with_table = |words: &[u32], tail: &[u8]| -> Result<Index<Sha1>> {
        let mut index = bytes.clone();
        index.extend_from_slice(b"IEOT");
        index.extend_from_slice(&((4 * words.len() + tail.len()) as u32).to_be_bytes());
        for word in words {
            index.extend_from_slice(&word.to_be_bytes());
        }
        index.extend_from_slice(tail);
        encode::finish::<Sha1>(&mut index, 0, true)?;
        Index::parse(index)
    };
    let valid = [1, 12, 2, third, 1];
    assert_eq!(with_table(&valid, &[])?.blocks()?, [0, 2]);
    assert!(with_table(&valid, &[0])?.blocks().is_err());
    for words in [
        &[1][..],
        &[2, 12, 3],
        &[1, 12, 0, 12, 3],
        &[1, 12, 2, third + 1, 1],
        &[1, 12, 1, third, 2],
        &[1, 12, 2],
        &[1, 12, 2, third, u32::MAX],
    ] {
        let bad = with_table(words, &[])?;
        assert!(bad.blocks().is_err());
        assert!(bad.splice(&[], &WriteOptions { allow_null: true, ..Default::default() }).is_err());
    }
    Ok(())
}

#[test]
fn relocated_offsets_stop_at_the_first_unrepresentable_row() {
    use super::offsets::raw::relocate;

    let mut out = vec![12];
    let base = u32::MAX as usize - 64;
    assert_eq!(relocate(&[100, 164, 228], |&n| n, 100, base, &mut out), None);
    assert_eq!(out, [12, u32::MAX - 64, u32::MAX]);
    assert_eq!(relocate(&[99], |&n| n, 100, 0, &mut out), None);
    assert_eq!(relocate::<u32>(&[], |&n| n, usize::MAX, usize::MAX, &mut out), Some(()));
    assert_eq!(out, [12, u32::MAX - 64, u32::MAX]);
}

#[test]
fn mixed_v4_append_rolls_back_after_records_and_can_retry_at_the_same_origin() -> Result<()> {
    let paths = ["dir/a", "dir/b", "dir/c", "dir/d", "dir/e", "dir/f", "dir/g"];
    let rows = paths.map(|name| (name.as_bytes(), 0));
    let seed = Index::<Sha1>::parse(encoded(4, &rows)?)?;
    let mut puts = Vec::new();
    for i in 0..rows.len() {
        let id = Id::from_bytes(&[i as u8 + 1; Sha1::LEN]).ok_or_else(bad)?;
        puts.push(Edit::Put(Entry { id, ..seed.row(i)? }));
    }
    let mut bytes = Vec::new();
    seed.splice(&puts, &Default::default())?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    let edits = [Edit::Remove(b"dir/a"), Edit::Put(Entry { path: b"dir/b-long", ..original.row(1)? })];
    let plan = original.splice(&edits, &Default::default())?.with_acceleration(true, 3);
    let prefix = original.as_bytes();
    let mut out = prefix.to_vec();
    // A non-null index reaches TREE validation only after writing the row and IEOT bytes.
    assert!(plan.write_with_offsets(Some(b"invalid"), &mut out).is_err());
    assert_eq!(out, prefix);
    assert!(plan.write(Some(b"invalid"), &mut out).is_err());
    assert_eq!(out, prefix);
    let marks = plan.write_with_offsets(None, &mut out)?;
    let index = Index::<Sha1>::parse(out.split_off(prefix.len()))?;
    assert_eq!(out, prefix);
    index.verify_checksum()?;
    assert_eq!(marks.len(), 7);
    assert_eq!(marks[0], 12);
    assert_eq!(index.blocks()?, [0, 3, 6]);
    let words = [1, marks[0], 3, marks[3], 3, marks[6], 1].map(u32::to_be_bytes);
    assert_eq!(index.extension(b"IEOT"), Some(words.as_flattened()));
    for (i, mark) in marks.into_iter().enumerate() {
        assert_eq!(index.offset(i)?, mark as usize);
        assert_eq!(index.row(i)?, plan.entry(i)?);
    }
    Ok(())
}

#[test]
fn truncated_last_run_rolls_back_the_whole_appended_image() -> Result<()> {
    let mut index = Index::<Sha1>::parse(encoded(2, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0)])?)?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut out = b"existing bytes".to_vec();
    let start = out.len();
    let offsets = index.splice(&[], &options)?.with_acceleration(true, 2).write_with_offsets(None, &mut out)?;
    let complete = out.clone();
    assert_eq!(offsets.len(), 4);
    assert_eq!(offsets[2] as usize, index.offset(2)?);
    assert_eq!(&out[start..start + index.end], &index.bytes[..index.end]);

    // Keep all row starts and the first block intact, but lose the last padding byte.
    index.bytes.truncate(index.end - 1);
    let plan = index.splice(&[], &options)?.with_acceleration(true, 2);
    assert!(plan.write_with_offsets(None, &mut out).is_err());
    assert_eq!(out, complete);
    assert!(plan.write(None, &mut out).is_err());
    assert_eq!(out, complete);
    Ok(())
}

#[test]
fn splice_visits_stop_at_the_first_failing_piece_with_its_actual_predecessor() -> Result<()> {
    let original = entries(4, &[(b"dir/a", 0), (b"dir/b", 0), (b"dir/d", 0), (b"dir/f", 0)])?;
    let base = original.row(0)?;
    let edits = [Edit::Put(Entry { path: b"dir/c-long", ..base }), Edit::Put(Entry { path: b"dir/e", ..base })];
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let plan = original.splice(&edits, &options)?;
    let starts = [0, 2, 3, 4, 5];
    for (i, &fail) in starts.iter().enumerate() {
        let mut called = Vec::new();
        let result = splice::visit(&plan.pieces, b"".as_slice(), |previous, first, source| {
            called.push(first);
            let prior = if first == 0 { b"".as_slice() } else { plan.entry(first - 1).unwrap().path };
            assert_eq!(previous, prior);
            if first == fail {
                return Err(first);
            }
            Ok(match source {
                splice::Source::Raw(range) => original.row(range.end - 1).unwrap().path,
                splice::Source::Changed(e) => e.path,
            })
        });
        assert_eq!(result, Err(fail));
        assert_eq!(called, starts[..=i]);
    }
    let mut out = Vec::new();
    let offsets = plan.write_with_offsets(None, &mut out)?;
    let result = Index::<Sha1>::parse(out)?;
    assert_eq!(offsets.len(), 6);
    for (i, strip) in [0, 1, 1, 6, 1, 1].into_iter().enumerate() {
        assert_eq!(result.as_bytes()[offsets[i] as usize + 40 + Sha1::LEN + 2], strip);
        assert_eq!(result.row(i)?, plan.entry(i)?);
    }
    Ok(())
}

#[test]
fn converted_conflict_stages_use_the_inserted_predecessor_and_restart_once() -> Result<()> {
    let original = entries(2, &[(b"dir/b", 1), (b"dir/b", 2), (b"dir/b", 3), (b"dir/c", 0), (b"dir/d", 0)])?;
    let inserted = Entry { path: b"dir/a-long", stage: 0, ..original.row(0)? };
    let edits = [Edit::Put(inserted)];
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let plan = original.splice(&edits, &options)?.with_version(4)?.with_acceleration(true, 2);
    let mut out = Vec::new();
    let offsets = plan.write_with_offsets(None, &mut out)?;
    let index = Index::<Sha1>::parse(out)?;
    assert_eq!(index.blocks()?, [0, 3]);
    assert_eq!(offsets.len(), 6);
    // The third stage restarts despite having the same name as the second.
    for (i, strip) in [0, 6, 0, 5, 1, 1].into_iter().enumerate() {
        let name = offsets[i] as usize + 40 + Sha1::LEN + 2;
        assert_eq!(index.as_bytes()[name], strip);
        assert_eq!(index.row(i)?, plan.entry(i)?);
    }
    Ok(())
}

#[test]
fn converted_restarts_match_decoded_positions_after_a_caller_prefix() -> Result<()> {
    let path = [b'b'; 128];
    let mut child = path.to_vec();
    child.push(b'x');
    let rows: &[(&[u8], u8)] = &[(b"a", 0), (&path, 1), (&path, 2), (&path, 3), (&child, 0), (b"d", 0)];
    let image = entries(3, rows)?;
    let inserted = Entry {
        path: b"c",
        flags: Flags { assume_valid: true, skip_worktree: true, ..Default::default() },
        ..image.row(0)?
    };
    let edits = [Edit::Put(inserted)];
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let plan = image.splice(&edits, &options)?.with_version(4)?.with_acceleration(true, 3);
    let mut out = b"prefix!".to_vec();
    let marks = plan.write_with_offsets(None, &mut out)?;
    let bytes = out.split_off(7);
    assert_eq!(out, b"prefix!");
    let index = Index::<Sha1>::parse(bytes)?;
    index.verify_checksum()?;
    assert_eq!(index.blocks()?, [0, 3, 6]);
    assert_eq!(marks.len(), 7);
    let pairs = [1, marks[0], 3, marks[3], 3, marks[6], 1].map(u32::to_be_bytes);
    assert_eq!(index.extension(b"IEOT"), Some(pairs.as_flattened()));
    for (i, &mark) in marks.iter().enumerate() {
        assert_eq!(mark as usize, index.offset(i)?);
        assert_eq!(index.row(i)?, plan.entry(i)?);
    }
    // Stage two uses an empty suffix. Stage three must repeat the full
    // name, even though the block starts in the middle of a stage group.
    let name = |i: usize| marks[i] as usize + 40 + Sha1::LEN + 2;
    assert_eq!(&index.as_bytes()[name(2)..marks[3] as usize], &[0, 0]);
    assert_eq!(&index.as_bytes()[name(3)..marks[4] as usize], [&[0x80, 0][..], &path, &[0]].concat());
    assert_eq!(&index.as_bytes()[name(4)..marks[5] as usize], b"\0x\0");
    assert_eq!(&index.as_bytes()[name(5) + 2..marks[6] as usize], b"\x80\x01c\0");
    assert_eq!(&index.as_bytes()[name(6)..index.end], b"\x01d\0");
    Ok(())
}

#[test]
fn raw_runs_stop_on_the_failing_block_and_convert_shifted_rows() -> Result<()> {
    let mut calls = Vec::new();
    let result = offsets::walk::runs(3, 11, 1, |pos, ordinal, remaining| {
        calls.push((pos, ordinal, remaining));
        if ordinal == 4 { Err(pos) } else { Ok(3) }
    });
    assert_eq!(result, Err(6));
    assert_eq!(calls, [(3, 1, 8), (6, 4, 5)]);

    let options = WriteOptions { allow_null: true, ..Default::default() };
    let rows: &[(&[u8], u8)] = &[
        (b"dir/a", 0),
        (b"dir/b", 0),
        (b"dir/c", 0),
        (b"dir/d", 0),
        (b"dir/e", 0),
        (b"dir/f", 0),
        (b"dir/g", 0),
        (b"dir/h", 0),
    ];
    for (source, target) in [(2, 4), (4, 2)] {
        let original = entries(source, rows)?;
        let edits = [Edit::Remove(b"dir/a"), Edit::Remove(b"dir/b")];
        let plan = original.splice(&edits, &options)?.with_version(target)?.with_acceleration(true, 3);
        let mut out = Vec::new();
        let offsets = plan.write_with_offsets(None, &mut out)?;
        let mut fresh = Vec::new();
        entries(target, &rows[2..])?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut fresh)?;
        assert_eq!(out, fresh);
        let index = Index::<Sha1>::parse(out)?;
        assert_eq!(index.blocks()?, [0, 2, 4]);
        assert_eq!(offsets.len(), 6);
        for (i, offset) in offsets.into_iter().enumerate() {
            assert_eq!(offset as usize, index.offset(i)?);
            assert_eq!(index.row(i)?.path, rows[i + 2].0);
        }
    }
    Ok(())
}

#[test]
fn splice_promotes_only_for_extended_rows_that_survive_the_cuts() -> Result<()> {
    let image = entries(2, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0)])?;
    let opts = WriteOptions { allow_null: true, ..Default::default() };
    let mut c = image.row(2)?;
    c.flags.skip_worktree = true;
    let mut bytes = Vec::new();
    image.splice(&[Edit::Put(c)], &opts)?.write(None, &mut bytes)?;
    let index = Index::<Sha1>::parse(bytes)?;
    assert_eq!(index.version(), 3);
    let inserted = Entry { path: b"aa", ..index.row(0)? };
    for (remove, version) in [(b"b", 3), (b"c", 2), (b"d", 3)] {
        let edits = [Edit::Put(inserted), Edit::Remove(remove)];
        let plan = index.splice(&edits, &opts)?.with_version(2)?;
        let mut out = Vec::new();
        plan.write(None, &mut out)?;
        let result = Index::<Sha1>::parse(out)?;
        assert_eq!(result.version(), version);
        assert_eq!(result.len(), 4);
        assert_eq!(result.row(1)?.path, b"aa");
        for i in 0..result.len() {
            let row = result.row(i)?;
            assert_ne!(row.path, remove);
            assert_eq!(row.flags.skip_worktree, row.path == b"c");
        }
    }
    Ok(())
}

#[test]
fn splice_directory_cut_suppresses_interior_smudges_but_keeps_the_next_one() -> Result<()> {
    let rows = ["a", "dir/b", "dir/c", "dir/d", "h", "y", "z"].map(|name| (name.as_bytes(), 0));
    let timestamp = Timestamp { sec: 3, nsec: 0 };
    let stat = StatData { mtime: timestamp, size: 17, ..Default::default() };
    let initial = WriteOptions { allow_null: true, ..Default::default() };
    let refresh = rows.map(|(path, _)| Edit::Stat(path, stat));
    let mut bytes = Vec::new();
    entries(4, &rows)?.splice(&refresh, &initial)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let index = Index::<Sha1>::parse(bytes)?;
    let a = index.row(0)?;
    let h = index.row(4)?;
    let edits = [
        Edit::Put(Entry { path: b"dir", ..a }),
        Edit::Put(Entry { stage: 1, ..h }),
        Edit::Put(Entry { stage: 3, ..h }),
        Edit::Put(Entry { path: b"x", ..a }),
    ];
    let opts = WriteOptions { timestamp, racily_dirty: &[b"dir/b", b"dir/c", b"dir/d", b"h", b"y"], ..initial };
    let plan = index.splice(&edits, &opts)?.with_acceleration(true, 3);
    let mut out = Vec::new();
    let marks = plan.write_with_offsets(None, &mut out)?;
    let parsed = Index::<Sha1>::parse(out)?;
    parsed.verify_checksum()?;
    assert_eq!(parsed.blocks()?, [0, 3, 6]);
    // The insertion before y consumes no source row, so y still needs its stat smudge.
    let expected: &[(&[u8], u8, u32)] =
        &[(b"a", 0, 17), (b"dir", 0, 17), (b"h", 1, 17), (b"h", 3, 17), (b"x", 0, 17), (b"y", 0, 0), (b"z", 0, 17)];
    assert_eq!(marks.len(), expected.len());
    assert_eq!(parsed.len(), expected.len());
    for (i, &key) in expected.iter().enumerate() {
        let row = parsed.row(i)?;
        assert_eq!((row.path, row.stage, row.stat.size), key);
        assert_eq!(row, plan.entry(i)?);
        assert_eq!(parsed.offset(i)?, marks[i] as usize);
    }
    Ok(())
}

#[test]
fn splice_ordinals_skip_deleted_smudges_and_keep_both_replacement_stages() -> Result<()> {
    let image = entries(4, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0), (b"e", 0)])?;
    let timestamp = Timestamp { sec: 1, nsec: 0 };
    let stat = StatData { mtime: timestamp, size: 7, ..Default::default() };
    let mut bytes = Vec::new();
    let initial = WriteOptions { allow_null: true, ..Default::default() };
    image.splice(&[Edit::Stat(b"b", stat), Edit::Stat(b"c", stat)], &initial)?.write(None, &mut bytes)?;
    let index = Index::<Sha1>::parse(bytes)?;
    let c = index.row(2)?;
    let edits = [
        Edit::Remove(b"b"),
        Edit::Put(Entry { stage: 1, ..c }),
        Edit::Put(Entry { stage: 3, ..c }),
        Edit::Put(Entry { path: b"cc", ..c }),
    ];
    let opts = WriteOptions { timestamp, racily_dirty: &[b"b", b"c"], ..initial };
    let smudged = index.splice(&[], &opts)?;
    assert_eq!((smudged.entry(1)?.stat.size, smudged.entry(2)?.stat.size), (0, 0));
    let plan = index.splice(&edits, &opts)?;
    let mut out = Vec::new();
    plan.write(None, &mut out)?;
    let parsed = Index::<Sha1>::parse(out)?;
    let expected: &[(&[u8], u8)] = &[(b"a", 0), (b"c", 1), (b"c", 3), (b"cc", 0), (b"d", 0), (b"e", 0)];
    assert_eq!(plan.len(), expected.len());
    assert_eq!(parsed.len(), expected.len());
    for (n, &key) in expected.iter().enumerate() {
        let row = plan.entry(n)?;
        assert_eq!((row.path, row.stage), key);
        assert_eq!(parsed.row(n)?, row);
    }
    assert!(plan.entry(plan.len()).is_err());
    Ok(())
}

#[test]
fn raw_offsets_follow_reencoded_prefixes_relative_to_the_appended_index() -> Result<()> {
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let rows: &[(&[u8], u8)] =
        &[(b"dir/a", 0), (b"dir/b", 0), (b"dir/c", 0), (b"dir/d", 0), (b"dir/e", 0), (b"dir/f", 0), (b"dir/g", 0)];
    let mut bytes = Vec::new();
    entries(4, rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let index = Index::<Sha1>::parse(bytes)?;
    let inserted = Entry { path: b"dir/a-longer-name", ..index.row(0)? };
    let edits = [Edit::Put(inserted), Edit::Remove(b"dir/f")];
    let plan = index.splice(&edits, &options)?.with_acceleration(true, 2);
    let mut out = b"prefix".to_vec();
    let offsets = plan.write_with_offsets(None, &mut out)?;
    let result = Index::<Sha1>::parse(out.split_off(6))?;
    assert_eq!(out, b"prefix");
    assert_eq!(index.blocks()?, [0, 3, 6]);
    assert_eq!(result.blocks()?, [0, 4]);
    assert_eq!(offsets.len(), 7);
    for (i, offset) in offsets.into_iter().enumerate() {
        assert_eq!(offset as usize, result.offset(i)?);
        assert_eq!(result.row(i)?, plan.entry(i)?);
    }
    Ok(())
}

#[test]
fn eoie_uses_only_headers_and_an_image_relative_offset() -> Result<()> {
    use fori_core::FileDigest;

    fn check<H: HashKind>() -> Result<()> {
        let mut out = b"prefix:DIRC\0\0\0\x04\0\0\0\0".to_vec();
        let end = out.len();
        out.extend_from_slice(b"TEST\0\0\0\x08EOIE\0\0\0\0TEST\0\0\0\0");
        let before = out.clone();
        Index::<H>::eoie(&mut out, 7, end)?;
        let mut digest = H::File::default();
        digest.update(b"TEST\0\0\0\x08TEST\0\0\0\0");
        let mut expected = before.clone();
        expected.extend_from_slice(b"EOIE");
        expected.extend_from_slice(&((H::LEN + 4) as u32).to_be_bytes());
        expected.extend_from_slice(&12u32.to_be_bytes());
        expected.extend_from_slice(digest.finish().as_bytes());
        assert_eq!(out, expected);

        for cut in (1..16).chain(17..24) {
            let mut partial = before[..end + cut].to_vec();
            assert!(Index::<H>::eoie(&mut partial, 7, end).is_err());
            assert_eq!(partial, &before[..end + cut]);
        }
        let mut invalid = before.clone();
        assert!(Index::<H>::eoie(&mut invalid, end + 1, end).is_err());
        assert_eq!(invalid, before);
        Ok(())
    }
    check::<Sha1>()?;
    check::<fori_core::Sha256>()
}

#[test]
fn offset_records_count_across_pieces_and_reject_partial_pairs() -> Result<()> {
    use super::offsets::Blocks;

    let mut blocks = Blocks::new(7, 2);
    assert_eq!(blocks.run(0, 1, 12)?, (1, true));
    assert_eq!(blocks.run(1, 6, usize::MAX)?, (3, false));
    assert_eq!(blocks.run(4, 3, 0x12345678)?, (3, true));
    let mut out = vec![0xff];
    blocks.write(&mut out)?;
    assert_eq!(&out[..5], b"\xffIEOT");
    assert_eq!(&out[5..], [20u32, 1, 12, 4, 0x12345678, 3].map(u32::to_be_bytes).as_flattened());

    #[cfg(target_pointer_width = "64")]
    {
        let mut oversized = Blocks::new(1usize << 33, 2);
        assert!(oversized.run(0, 1, 12).is_err());
        let mut invalid = Blocks::new(2, 2);
        assert!(invalid.run(0, 1, 1usize << 32).is_err());
        let mut prefix = vec![0xff];
        oversized.write(&mut prefix)?;
        invalid.write(&mut prefix)?;
        assert_eq!(prefix, [0xff]);
    }
    Ok(())
}

#[test]
fn splice_records_count_across_changed_stages_and_shifted_raw_restarts() -> Result<()> {
    let paths = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    let rows = paths.map(|path| (path.as_bytes(), 0));
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, &rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let image = Image::<Sha1>::open(bytes, Timestamp::default(), false)?;
    let d = image.entry(image.slot(3).ok_or_else(bad)?)?;
    let edits = [
        Edit::Remove(b"a"),
        Edit::Put(Entry { path: b"bb", ..d }),
        Edit::Put(Entry { stage: 1, ..d }),
        Edit::Put(Entry { stage: 3, ..d }),
    ];
    let mut update = image.monitor_update(Some(b"new"))?;
    for slot in image.slots() {
        if slot.index() != 6 {
            update.checked(slot)?;
        }
    }
    let plan = image.splice(&edits, &options)?.with_monitor(&update)?.with_acceleration(true, 4);
    let mut out = Vec::new();
    let offsets = plan.write_with_offsets(None, &mut out)?;
    let index = Index::<Sha1>::parse(out)?;
    index.verify_checksum()?;
    // Block two starts at stage 1 and spans stage 3 and e. Block three
    // starts at f; the old restart g is now inside it, not a fifth pair.
    assert_eq!(index.blocks()?, [0, 3, 6, 9]);
    assert_eq!(offsets.len(), 10);
    let table = [1, offsets[0], 3, offsets[3], 3, offsets[6], 3, offsets[9], 1].map(u32::to_be_bytes);
    assert_eq!(index.extension(b"IEOT"), Some(table.as_flattened()));
    let range = index.extensions.iter().find(|row| &row.tag == b"IEOT").ok_or_else(bad)?.payload.clone();
    // Substitute another real row start without changing the record counts,
    // framing or EOIE header digest. Even a late mismatch must reject the table.
    for (pair, wrong) in [1, 4, 7, 8].into_iter().enumerate() {
        let mut bytes = index.as_bytes().to_vec();
        bytes.truncate(bytes.len() - Sha1::LEN);
        let at = range.start + 4 + 8 * pair;
        bytes[at..at + 4].copy_from_slice(&offsets[wrong].to_be_bytes());
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let misplaced = Index::<Sha1>::parse(bytes)?;
        misplaced.verify_checksum()?;
        assert_eq!(misplaced.extension(b"EOIE"), index.extension(b"EOIE"));
        assert!(misplaced.blocks().is_err(), "pair {pair}");
    }
    for (i, offset) in offsets.into_iter().enumerate() {
        assert_eq!(offset as usize, index.offset(i)?);
        let row = index.row(i)?;
        let expected = plan.entry(i)?;
        assert_eq!((row.path, row.stage), (expected.path, expected.stage));
        assert_eq!(row.flags.fsmonitor_valid, !matches!(i, 1 | 3 | 4 | 7));
    }
    Ok(())
}

#[test]
fn splice_omits_stale_restarts_but_distinguishes_an_empty_table() -> Result<()> {
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, &[(b"a", 0), (b"b", 0), (b"c", 0)])?
        .splice(&[], &options)?
        .with_acceleration(true, 3)
        .write(None, &mut bytes)?;
    let image = Image::<Sha1>::open(bytes, Timestamp::default(), false)?;
    let mut update = image.monitor_update(Some(b"IEOT"))?;
    update.checked(image.slot(2).ok_or_else(bad)?)?;
    let edits = [Edit::Remove(b"a"), Edit::Remove(b"b"), Edit::Remove(b"c")];
    for (removed, requested) in [(1, 0), (1, 1), (2, 3), (3, 3)] {
        let plan = image.splice(&edits[..removed], &options)?.with_monitor(&update)?.with_acceleration(true, requested);
        let mut out = Vec::new();
        let offsets = plan.write_with_offsets(None, &mut out)?;
        let index = Index::<Sha1>::parse(out)?;
        index.verify_checksum()?;
        assert_eq!(index.len(), 3 - removed);
        assert_eq!(index.extension(b"IEOT"), None);
        assert!(index.blocks()?.is_empty());
        let rows = &index.extensions;
        assert_eq!(rows.iter().map(|r| &r.tag).collect::<Vec<_>>(), [b"FSMN", b"EOIE"]);
        if !offsets.is_empty() {
            assert!(index.row(offsets.len() - 1)?.flags.fsmonitor_valid);
        }
        let cut = rows[0].payload.start - 8;
        let mut body = index.as_bytes()[..rows[0].payload.end].to_vec();
        body.extend_from_slice(b"TEST\0\0\0\x08IEOT\0\0\0\0");
        for empty in [false, true] {
            let mut copy = body.clone();
            if empty {
                copy.extend_from_slice(b"IEOT\0\0\0\0");
            }
            Index::<Sha1>::eoie(&mut copy, 0, cut)?;
            encode::finish::<Sha1>(&mut copy, 0, false)?;
            let reopened = Index::<Sha1>::parse(copy)?;
            reopened.verify_checksum()?;
            assert_eq!(reopened.extension(b"FSMN"), index.extension(b"FSMN"));
            assert_eq!(reopened.extension(b"IEOT"), empty.then_some(&[][..]));
            assert_eq!(reopened.blocks().is_err(), empty);
        }
    }
    Ok(())
}

#[test]
fn splice_restart_lookup_keeps_the_first_table_across_monitor_and_duplicate() -> Result<()> {
    let image = entries(4, &[(b"a", 0), (b"b", 0), (b"c", 0), (b"d", 0)])?;
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut update = image.monitor_update(Some(b"IEOT"))?;
    update.checked(image.slot(2).ok_or_else(bad)?)?;
    let plan = image.splice(&[Edit::Remove(b"b")], &options)?.with_monitor(&update)?.with_acceleration(false, 2);
    let mut bytes = Vec::new();
    let offsets = plan.write_with_offsets(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    let rows = &original.extensions;
    assert_eq!(rows.iter().map(|r| &r.tag).collect::<Vec<_>>(), [b"IEOT", b"FSMN"]);
    let cut = rows[0].payload.start - 8;
    let body = &original.as_bytes()[..rows[1].payload.end];
    let valid = &body[cut..rows[0].payload.end];
    let mut wrong = valid.to_vec();
    // The second pair points at row one rather than the final row.
    wrong[20..24].copy_from_slice(&offsets[1].to_be_bytes());
    for good_first in [true, false] {
        let mut out = body.to_vec();
        if !good_first {
            out[cut..rows[0].payload.end].copy_from_slice(&wrong);
        }
        out.extend_from_slice(b"TEST\0\0\0\x08IEOT\0\0\0\0");
        out.extend_from_slice(if good_first { &wrong } else { valid });
        Index::<Sha1>::eoie(&mut out, 0, cut)?;
        encode::finish::<Sha1>(&mut out, 0, false)?;
        let index = Index::<Sha1>::parse(out)?;
        index.verify_checksum()?;
        assert_eq!(index.extension(b"IEOT"), Some(if good_first { &valid[8..] } else { &wrong[8..] }));
        assert_eq!(index.extension(b"FSMN"), original.extension(b"FSMN"));
        assert!(index.row(1)?.flags.fsmonitor_valid);
        if good_first {
            assert_eq!(index.blocks()?, [0, 2]);
        } else {
            assert!(index.blocks().is_err());
        }
    }
    Ok(())
}

#[test]
fn raw_restart_rewrites_a_changed_predecessor_and_relocates_the_untouched_tail() -> Result<()> {
    let paths = ["dir/a", "dir/b", "dir/c", "dir/d", "dir/e", "dir/f", "dir/g", "dir/h", "dir/i"];
    let rows = paths.map(|name| (name.as_bytes(), 0));
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, &rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    assert_eq!(original.blocks()?, [0, 3, 6]);
    let mut inserted = [b'x'; 128];
    inserted[..5].copy_from_slice(b"dir/c");
    let edits = [Edit::Put(Entry { path: &inserted, ..original.row(0)? })];
    let plan = original.splice(&edits, &options)?.with_acceleration(true, 3);
    let mut out = b"prefix".to_vec();
    let marks = plan.write_with_offsets(None, &mut out)?;
    let index = Index::<Sha1>::parse(out.split_off(6))?;
    assert_eq!(out, b"prefix");
    index.verify_checksum()?;
    assert_eq!(index.blocks()?, [0, 4, 8]);
    assert_eq!(marks.len(), 10);
    for (i, &mark) in marks.iter().enumerate() {
        assert_eq!(mark as usize, index.offset(i)?);
        assert_eq!(index.row(i)?, plan.entry(i)?);
    }
    // d remains a restart, but its predecessor now needs a two-byte strip.
    let name = 40 + Sha1::LEN + 2;
    assert_eq!(&original.as_bytes()[original.offset(3)? + name..original.offset(4)?], b"\x05dir/d\0");
    assert_eq!(&index.as_bytes()[index.offset(4)? + name..index.offset(5)?], b"\x80\0dir/d\0");
    assert_eq!(
        &original.as_bytes()[original.offset(4)?..original.offset(6)?],
        &index.as_bytes()[index.offset(5)?..index.offset(7)?]
    );
    // g loses its restart, h gains one, and the final row remains reusable.
    assert_eq!(&index.as_bytes()[index.offset(7)? + name..index.offset(8)?], b"\x01g\0");
    assert_eq!(&index.as_bytes()[index.offset(8)? + name..index.offset(9)?], b"\x05dir/h\0");
    assert_eq!(&original.as_bytes()[original.offset(8)?..original.end], &index.as_bytes()[index.offset(9)?..index.end]);
    Ok(())
}

#[test]
fn mixed_v4_pieces_use_the_last_emitted_path_at_every_join() -> Result<()> {
    let rows = ["dir/a", "dir/b", "dir/c", "dir/d", "dir/e", "dir/f", "dir/g", "dir/h", "dir/i", "dir/j"]
        .map(|name| (name.as_bytes(), 0));
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, &rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    let mut long = [b'x'; 132];
    long[..5].copy_from_slice(b"dir/e");
    let b = original.row(1)?;
    let edits = [
        Edit::Put(Entry { stage: 1, ..b }),
        Edit::Put(Entry { stage: 3, mode: 0o100755, ..b }),
        Edit::Remove(b"dir/d"),
        Edit::Put(Entry { path: &long, ..b }),
        Edit::Remove(b"dir/h"),
        Edit::Put(Entry { mode: 0o100755, ..original.row(9)? }),
    ];
    let plan = original.splice(&edits, &options)?.with_acceleration(true, 3);
    let mut out = b"DIRC\0IEOT".to_vec();
    let marks = plan.write_with_offsets(None, &mut out)?;
    let index = Index::<Sha1>::parse(out.split_off(9))?;
    assert_eq!(out, b"DIRC\0IEOT");
    index.verify_checksum()?;
    assert_eq!(index.blocks()?, [0, 4, 8]);
    let paths: &[&[u8]] =
        &[b"dir/a", b"dir/b", b"dir/b", b"dir/c", b"dir/e", &long, b"dir/f", b"dir/g", b"dir/i", b"dir/j"];
    assert_eq!(marks.len(), paths.len());
    for (i, &path) in paths.iter().enumerate() {
        let row = index.row(i)?;
        assert_eq!(row, plan.entry(i)?);
        assert_eq!(row.path, path);
        assert_eq!(row.stage, [0, 1, 3, 0, 0, 0, 0, 0, 0, 0][i]);
        assert_eq!(row.mode, if i == 2 || i == 9 { 0o100755 } else { 0o100644 });
        assert_eq!(index.offset(i)?, marks[i] as usize);
    }
    // The stage change preserves c's predecessor name. f must strip 128 bytes from the insertion.
    let name = 40 + Sha1::LEN + 2;
    assert_eq!(&index.as_bytes()[index.offset(3)? + name..index.offset(4)?], b"\x01c\0");
    assert_eq!(&index.as_bytes()[index.offset(6)? + name..index.offset(7)?], b"\x80\0f\0");
    Ok(())
}

#[test]
fn raw_range_keeps_the_changed_prefix_and_predecessors_across_windows() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[
        (b"dir/a", 0),
        (b"dir/b", 1),
        (b"dir/b", 2),
        (b"dir/b", 3),
        (b"dir/c", 0),
        (b"dir/d", 0),
        (b"dir/e", 0),
        (b"dir/f", 0),
        (b"dir/g", 0),
        (b"dir/h", 0),
    ];
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    assert_eq!(original.blocks()?, [0, 4, 8]);
    let edits = [
        Edit::Remove(b"dir/a"),
        Edit::Put(Entry { path: b"dir/aa", ..original.row(0)? }),
        Edit::Put(Entry { path: b"dir/ab", ..original.row(0)? }),
    ];
    let plan = original.splice(&edits, &options)?.with_acceleration(true, 4);
    let mut out = Vec::new();
    let marks = plan.write_with_offsets(None, &mut out)?;
    let mut expected: Vec<(&[u8], u8)> = vec![(b"dir/aa", 0), (b"dir/ab", 0)];
    expected.extend_from_slice(&rows[1..]);
    let mut fresh = Vec::new();
    entries(3, &expected)?
        .splice(&[], &options)?
        .with_version(4)?
        .with_acceleration(true, 4)
        .write(None, &mut fresh)?;
    assert_eq!(out, fresh);
    let index = Index::<Sha1>::parse(out)?;
    index.verify_checksum()?;
    assert_eq!(index.blocks()?, [0, 3, 6, 9]);
    assert_eq!(marks.len(), expected.len());
    // Stage one follows the changed path. Stage two restarts; stage three reuses its entire name.
    for (i, &mark) in marks.iter().enumerate() {
        assert_eq!(index.offset(i)?, mark as usize);
        assert_eq!(index.row(i)?, plan.entry(i)?);
        let name = mark as usize + 40 + Sha1::LEN + 2;
        assert_eq!(index.as_bytes()[name], [0, 1, 2, 5, 0, 1, 5, 1, 1, 5, 1][i]);
    }
    Ok(())
}

#[test]
fn raw_restarts_clip_uneven_source_blocks_without_shortening_output_records() -> Result<()> {
    let rows =
        ["dir/a", "dir/b", "dir/c", "dir/d", "dir/e", "dir/f", "dir/g", "dir/h"].map(|name| (name.as_bytes(), 0));
    let plain = Index::<Sha1>::parse(encoded(4, &rows)?)?;
    let mut bytes = plain.as_bytes()[..12].to_vec();
    let mut table = vec![1u32];
    // The old starts are not multiples of a single width. Two interrupt the first new block.
    for (first, count) in [(0, 1), (1, 1), (2, 3), (5, 3)] {
        table.extend([bytes.len() as u32, count as u32]);
        for i in first..first + count {
            let previous = if i == 0 { &[][..] } else { rows[i - 1].0 };
            encode::entry_at(&mut bytes, plain.row(i)?, true, previous, i == first)?;
        }
    }
    bytes.extend_from_slice(b"IEOT\0\0\0\x24");
    for word in table {
        bytes.extend_from_slice(&word.to_be_bytes());
    }
    encode::finish::<Sha1>(&mut bytes, 0, false)?;
    let original = Index::<Sha1>::parse(bytes)?;
    assert_eq!(original.blocks()?, [0, 1, 2, 5]);
    let options = WriteOptions { allow_null: true, ..Default::default() };
    for requested in [0, 3] {
        let mut out = Vec::new();
        let marks =
            original.splice(&[], &options)?.with_acceleration(false, requested).write_with_offsets(None, &mut out)?;
        let mut fresh = Vec::new();
        plain.splice(&[], &options)?.with_acceleration(false, requested).write(None, &mut fresh)?;
        assert_eq!(out, fresh);
        let index = Index::<Sha1>::parse(out)?;
        index.verify_checksum()?;
        assert_eq!(index.blocks()?, if requested == 0 { vec![] } else { vec![0, 3, 6] });
        assert_eq!(marks.len(), rows.len());
        let words = [1, marks[0], 3, marks[3], 3, marks[6], 2].map(u32::to_be_bytes);
        assert_eq!(index.extension(b"IEOT"), (requested != 0).then_some(words.as_flattened()));
        for (i, mark) in marks.into_iter().enumerate() {
            assert_eq!(index.offset(i)?, mark as usize);
            assert_eq!(index.row(i)?, plain.row(i)?);
        }
    }
    Ok(())
}

#[test]
fn shifted_v4_blocks_rewrite_old_and_new_boundaries() -> Result<()> {
    let rows: &[(&[u8], u8)] = &[
        (b"dir/a", 0),
        (b"dir/b", 0),
        (b"dir/c", 0),
        (b"dir/d", 0),
        (b"dir/e", 0),
        (b"dir/f", 0),
        (b"dir/g", 0),
        (b"dir/h", 0),
    ];
    let options = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    entries(4, rows)?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut bytes)?;
    let original = Index::<Sha1>::parse(bytes)?;
    assert_eq!(original.blocks()?, [0, 3, 6]);

    // Removing the first row moves both old restart rows into block interiors.
    let mut shifted = Vec::new();
    let offsets = original
        .splice(&[Edit::Remove(b"dir/a")], &options)?
        .with_acceleration(true, 3)
        .write_with_offsets(None, &mut shifted)?;
    let mut fresh = Vec::new();
    entries(4, &rows[1..])?.splice(&[], &options)?.with_acceleration(true, 3).write(None, &mut fresh)?;
    assert_eq!(shifted, fresh);
    let result = Index::<Sha1>::parse(shifted)?;
    assert_eq!(result.blocks()?, [0, 3, 6]);
    assert_eq!(offsets.len(), 7);
    for (i, offset) in offsets.into_iter().enumerate() {
        assert_eq!(offset as usize, result.offset(i)?);
        assert_eq!(result.row(i)?.path, rows[i + 1].0);
        let name = offset as usize + 40 + Sha1::LEN + 2;
        assert_eq!(result.as_bytes()[name], [0, 1, 1, 5, 1, 1, 5][i]);
    }
    Ok(())
}

#[test]
fn reusable_storage() -> Result<()> {
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"test")?;
    for version in [2u32, 3, 4] {
        let mut bytes = b"DIRC".to_vec();
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&256u32.to_be_bytes());
        let mut previous = String::new();
        for i in 0..256 {
            let name = format!("path/to/a/file-{i:03}");
            let entry = Entry {
                path: name.as_bytes(),
                id,
                mode: 0o100644,
                stage: 0,
                stat: StatData::default(),
                flags: Flags { skip_worktree: version == 3, ..Default::default() },
            };
            encode::entry(&mut bytes, entry, version == 4, previous.as_bytes())?;
            previous = name;
        }
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let index = Index::<Sha1>::parse(bytes)?;
        let mut threaded = Vec::new();
        index.splice(&[], &Default::default())?.with_acceleration(true, 3).write(None, &mut threaded)?;
        let threaded = Index::<Sha1>::parse(threaded)?;
        assert_eq!(threaded.blocks()?, [0, 86, 172]);
        let mut plain = Vec::new();
        threaded.splice(&[], &Default::default())?.with_acceleration(false, 0).write(None, &mut plain)?;
        assert_eq!(plain, index.as_bytes());
        let mut cursor = index.cursor();
        let storage = index.names().as_ptr();
        while let Some(entry) = cursor.advance()? {
            assert!(index.names().as_ptr_range().contains(&entry.path.as_ptr()));
            assert_eq!(storage, index.names().as_ptr());
        }
        for path in [b"path/to/a/file-255", b"path/to/a/file-004", b"path/to/a/file-130"] {
            assert_eq!(cursor.get(path, 0)?.map(|e| e.id), Some(id));
            assert_eq!(storage, index.names().as_ptr());
        }
        let mut out = Vec::with_capacity(index.as_bytes().len());
        let start = out.as_ptr();
        index
            .splice(&[Edit::Stat(b"path/to/a/file-127", StatData::default())], &WriteOptions::default())?
            .write(None, &mut out)?;
        assert_eq!(out.as_ptr(), start);
        assert_eq!(out, index.as_bytes());
        let edits = [
            Edit::Remove(b"path/to/a/file-001"),
            Edit::Stat(b"path/to/a/file-127", StatData { size: 17, ..Default::default() }),
        ];
        let plan = index.splice(&edits, &Default::default())?;
        assert_eq!(plan.pieces.len(), 4);
        let mut buf = b"prefix".to_vec();
        assert!(plan.write(Some(b"invalid"), &mut buf).is_err());
        assert_eq!(buf, b"prefix");
        let offsets = plan.write_with_offsets(None, &mut buf)?;
        let result = Index::<Sha1>::parse(buf.split_off(6))?;
        assert_eq!(offsets.len(), result.len());
        for (i, offset) in offsets.into_iter().enumerate() {
            assert_eq!(offset as usize, result.offset(i)?);
            assert_eq!(plan.entry(i)?, result.row(i)?);
        }
        assert_eq!(result.row(126)?.stat.size, 17);
        assert_eq!(
            result.bytes.get(result.offset(2)?..result.offset(126)?),
            index.bytes.get(index.offset(3)?..index.offset(127)?)
        );
    }
    Ok(())
}
