use super::*;
use fori_core::{Sha1, Sha256};

#[test]
fn fixed_width_fields_match_line_parsing_at_every_byte() {
    fn check<H: HashKind>() {
        let mut cases = 0;
        for key in [b"tree ".as_slice(), b"parent ", b"object "] {
            let mut raw = key.to_vec();
            raw.extend(b"0123456789AbCdEf".iter().copied().cycle().take(2 * H::LEN));
            raw.extend_from_slice(b"\nnext header\n");
            let end = key.len() + 2 * H::LEN;
            let mut compare = |bytes: &[u8]| {
                let mut old = bytes;
                let mut new = bytes;
                let expected = field(&mut old, key).and_then(Id::<H>::parse);
                let actual = object_field::<H>(&mut new, key);
                if actual.is_ok() {
                    assert_eq!(new, old);
                }
                assert_eq!(actual.map_err(|e| e.to_string()), expected.map_err(|e| e.to_string()));
                cases += 1;
            };
            for len in 0..=raw.len() {
                compare(&raw[..len]);
            }
            for i in 0..=end {
                let saved = raw[i];
                for byte in [0, b'\n', b'\r', b' ', b'0', b'F', b'g', 255] {
                    raw[i] = byte;
                    compare(&raw);
                }
                raw[i] = saved;
            }
            raw.insert(end, b'0');
            compare(&raw);
        }
        eprintln!("{}: {cases} fixed-field comparisons", H::FORMAT.name());
    }
    check::<Sha1>();
    check::<Sha256>();
}

#[test]
fn optional_scans_keep_absolute_ranges_and_first_matching_values() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let tree = Id::<H>::null();
        let a = Id::<H>::parse(&vec![b'a'; 2 * H::LEN])?;
        let b = Id::<H>::parse(&vec![b'b'; 2 * H::LEN])?;
        let mut count = 0;
        for n in [0, 1, 2, 17] {
            let mut raw = format!("tree {tree}\n").into_bytes();
            let parents: Vec<_> = [a, b].into_iter().cycle().take(n).collect();
            for id in &parents {
                raw.extend_from_slice(format!("parent {id}\n").as_bytes());
            }
            let boundary = raw.len();
            for tail in [
                b"\nmessage\n\nmore".as_slice(),
                b"\n",
                b"parent short\n",
                b" folded\n author A <x> 7 +0000\n encoding false\n gpgsig skip\n",
                b"author A <x> 23 +0000\ncommitter B <y> 42 +0000\n\nbody",
                b"author bad\nauthor A <x> 23 +0000\nencoding first\nencoding second\n",
                b"gpgsig first\n second\ngpgsig-sha256 other\n\n\xff\0",
                b"author A <x> 77 +0000\n folded\nencoding name\n more\ngpgsig no newline",
                b"\nencoding body\ngpgsig body\nauthor A <x> 10 +0000\n",
            ] {
                raw.truncate(boundary);
                raw.extend_from_slice(tail);
                let commit = Commit::<H>::parse(&raw)?;
                assert_eq!(commit.metadata, boundary);
                assert_eq!(commit.tree, tree);
                assert_eq!(commit.parents().collect::<Vec<_>>(), parents);
                assert_eq!(commit.message(), message(&raw));
                let author = commit.headers().find_map(|h| h.value(b"author")).and_then(author_date);
                assert_eq!(commit.author_time(), author.unwrap_or_default());
                assert_eq!(commit.encoding(), commit.headers().find_map(|h| h.value(b"encoding")));
                let signatures: Vec<_> = commit.headers().filter_map(Header::signature).collect();
                assert_eq!(commit.signatures().collect::<Vec<_>>(), signatures);
                assert_eq!(commit.headers().next().map(|h| h.range.start), Some(0));
                for h in commit.metadata_headers() {
                    assert!(h.range.start >= boundary);
                    assert_eq!(raw.get(h.range), Some(h.bytes));
                }
                count += 1;
            }
        }
        eprintln!("{}: {count} optional header comparisons", H::FORMAT.name());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn count_still_validates_all_complete_parent_fields() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let id = Id::<H>::null();
        let prefix = format!("tree {id}\nparent {id}\n");
        let last = format!("parent {id}\n\n");
        for width in 0..=last.len() {
            let raw = format!("{prefix}{}", &last[..width]);
            let mut visits = 0;
            let parsed = Commit::<H>::collect(raw.as_bytes(), false, |parent| {
                assert_eq!(parent, id);
                visits += 1;
                Ok(())
            });
            assert_eq!(visits, 1 + usize::from(width >= last.len() - 1));
            // A short fragment is optional; a complete line needs a tail.
            assert_eq!(parsed.is_ok(), width != 0 && width != last.len() - 1);
        }
        let raw = format!("{prefix}{last}");
        let mut visits = 0;
        let err = Commit::<H>::collect(raw.as_bytes(), false, |_| {
            visits += 1;
            Err(Error::corrupt("parent refused"))
        });
        assert_eq!(visits, 1);
        assert!(matches!(err, Err(e) if e.to_string().contains("parent refused")));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
