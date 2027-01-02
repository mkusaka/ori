use super::{PackedRefs, Peel, RefName};
use fori_core::{HashKind, Id, Sha1, Sha256};
use std::path::Path;

type Test = Result<(), Box<dyn std::error::Error>>;

#[test]
fn sorted_windows_seek_rows_with_and_without_peels() -> Test {
    fn check<H: HashKind>() -> Test {
        use super::{DECODED, View};
        use std::io::Write;
        let path = std::env::temp_dir();
        let mut file = fori_core::TempFile::new(&path, fori_core::FileMode::Private)?;
        let id = Id::<H>::parse("ab".repeat(H::LEN).as_bytes())?;
        let peeled = Id::<H>::parse("cd".repeat(H::LEN).as_bytes())?;
        let name = |i: usize| format!("refs/tags/r{i:04}/{}", "a".repeat(i % 131 + 1));
        writeln!(file, "# pack-refs with: fully-peeled sorted")?;
        for i in 0..2400 {
            writeln!(file, "{id} {}", name(i))?;
            if i % 3 == 0 {
                writeln!(file, "^{peeled}")?;
            }
        }
        let mut view = View::open(file.path(), &path)?;
        for i in [0, 1, 71, 137, 255, 666, 1497, 2016, 2399] {
            DECODED.set(0);
            let key = name(i);
            let expected = if i % 3 == 0 { Peel::Peeled(peeled) } else { Peel::NotTag };
            assert_eq!(view.lookup(RefName::new(key.as_bytes())?)?, Some((id, expected)));
            assert!(DECODED.get() < 50, "the point query decoded the whole file");
            let next = view.first::<H>(b"refs/tags/", Some(key.as_bytes()))?.map(|(n, _, _)| n);
            assert_eq!(next, (i < 2399).then(|| name(i + 1).into_bytes()));
        }
        assert_eq!(view.lookup::<H>(RefName::new(b"refs/tags/r2400")?)?, None);
        assert_eq!(view.first::<H>(b"refs/heads/", None)?, None);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

fn check_records<H: HashKind>() -> Test {
    let hex = "Ab".repeat(H::LEN);
    let target = "dC".repeat(H::LEN);
    let id = Id::<H>::parse(hex.as_bytes())?;
    let peeled = Peel::Peeled(Id::parse(target.as_bytes())?);
    let a = format!("{hex} refs/heads/a\n");
    let b = format!("{hex} refs/replace/{hex}\n^{target}\n");
    let c = format!("{hex} refs/tags/end\n");
    for (traits, head, tag) in [
        ("", Peel::Unknown, Peel::Unknown),
        ("peeled", Peel::Unknown, Peel::NotTag),
        ("fully-peeled", Peel::NotTag, Peel::NotTag),
    ] {
        for sorted in [false, true] {
            let header = format!("# pack-refs with: {traits} {}\n", if sorted { "sorted" } else { "" });
            let input = if sorted { format!("{header}{a}{b}{c}") } else { format!("{header}{c}{b}{a}") };
            let bytes = input.as_bytes();
            let all = PackedRefs::<H>::parse(bytes)?;
            let expected = all.scan(b"").collect::<Vec<_>>();
            assert_eq!(expected.iter().map(|r| r.peel).collect::<Vec<_>>(), [head, peeled, tag]);
            assert!(expected.iter().all(|r| r.id == id));
            let index = super::PointIndex::build::<H>(bytes, Path::new("repo"))?;
            assert_eq!(index.names.len(), expected.len());
            for row in &expected {
                assert_eq!(PackedRefs::lookup(bytes, Path::new("repo"), row.name)?, Some(*row));
                assert_eq!(index.lookup(bytes, row.name)?, Some(*row));
            }
            for absent in [b"HEAD".as_slice(), b"refs/heads/aa", b"refs/tags/en", b"refs/tags/zzz"] {
                assert!(index.lookup::<H>(bytes, RefName::new(absent)?)?.is_none());
            }
            for prefix in [b"refs/replace/".as_slice(), b"refs/heads", b"refs/X", b""] {
                let filtered = PackedRefs::<H>::select(bytes, None, |name| name.as_bytes().starts_with(prefix))?;
                assert_eq!(filtered.scan(b"").collect::<Vec<_>>(), all.scan(prefix).collect::<Vec<_>>());
                for after in [None, Some(b"refs/heads".as_slice()), Some(b"refs/heads/z"), Some(b"refs/tags/end")]
                    .into_iter()
                    .chain(expected.iter().map(|r| Some(r.name.as_bytes())))
                {
                    let rows = index.scan::<H>(bytes, prefix, after).collect::<Result<Vec<_>, _>>()?;
                    let wanted = all.scan(prefix).filter(|r| after.is_none_or(|last| r.name.as_bytes() > last));
                    assert!(rows.into_iter().eq(wanted));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn selections_preserve_peel_traits_and_unsorted_input() -> Test {
    check_records::<Sha1>()?;
    check_records::<Sha256>()
}

fn damaged<H: HashKind>() -> Test {
    let hex = "ac".repeat(H::LEN);
    let width = hex.len();
    let before = format!("# pack-refs with: sorted\n{hex} refs/heads/a\n");
    let row = format!("{hex} refs/heads/b\n^{hex}\n");
    let after = format!("{hex} refs/heads/c\n");
    let peel_start = row.find('^').ok_or("missing peel")? + 1;
    let selected = RefName::new(b"refs/heads/a")?;
    let root = Path::new("repo");
    let reject = |record: &[u8]| {
        let data = [before.as_bytes(), record, after.as_bytes()].concat();
        assert!(PackedRefs::<H>::parse(&data).is_err(), "{record:?}");
        assert!(PackedRefs::<H>::lookup(&data, root, selected).is_err(), "{record:?}");
        assert!(super::PointIndex::build::<H>(&data, root).is_err(), "{record:?}");
        assert!(PackedRefs::<H>::select(&data, None, |_| false).is_err(), "{record:?}");
    };
    for start in [0, peel_start] {
        for at in start..start + width {
            for bad in [b'\n', b' ', b'^', b'g', 0, 0xff] {
                let mut bytes = row.as_bytes().to_vec();
                bytes[at] = bad;
                reject(&bytes);
            }
            // The following ID is long enough to satisfy a blind fixed-width read.
            let mut short = row.as_bytes()[..at].to_vec();
            short.push(b'\n');
            reject(&short);
        }
        let mut long = row.as_bytes().to_vec();
        long.insert(start + width, b'a');
        reject(&long);
    }
    for at in [width, peel_start - 2, row.len() - 1] {
        let mut bytes = row.as_bytes().to_vec();
        bytes[at] = b'\t';
        reject(&bytes);
    }
    for invalid in [
        format!("{hex} refs/heads/b\n^{hex}\n^{hex}\n"),
        format!("{hex} refs/heads/a\n"),
        format!("{hex} refs/heads/z\n"),
        format!("{hex} \n"),
        format!("{hex} refs/heads/b\n\n"),
    ] {
        reject(invalid.as_bytes());
    }
    Ok(())
}

#[test]
fn skipped_rows_never_borrow_hex_or_delimiters_from_the_next_row() -> Test {
    damaged::<Sha1>()?;
    damaged::<Sha256>()
}

#[test]
fn diagnostics_keep_the_first_physical_line_and_final_termination_precedence() {
    let hex = "ab".repeat(20);
    let later = format!("{hex} refs/heads/later\n");
    for bad in [
        "".to_owned(),
        "ab".repeat(19),
        format!("{hex}a"),
        format!("{hex}\trefs/heads/a"),
        format!("{hex} refs/.hidden"),
    ] {
        for tail in ["", "unfinished"] {
            let input = format!("{bad}\n{later}{tail}");
            let Err(err) = PackedRefs::<Sha1>::parse_in(input.as_bytes(), Some(Path::new("repo"))) else {
                panic!("accepted malformed image: {input:?}");
            };
            let message = if tail.is_empty() {
                format!("unexpected line in repo/packed-refs: {bad}")
            } else {
                format!("unterminated line in repo/packed-refs: {tail}")
            };
            assert!(err.to_string().ends_with(&message), "{err}");
        }
    }
}

#[test]
fn unsorted_selection_validates_duplicates_and_peels_outside_the_prefix() -> Test {
    let hex = "23".repeat(20);
    let key = format!("{hex} refs/replace/{hex}\n");
    let tag = format!("{hex} refs/tags/z\n^{hex}\n");
    let head = format!("{hex} refs/heads/main\n");
    let select = |input: &str| {
        PackedRefs::<Sha1>::select(input.as_bytes(), None, |name| name.as_bytes().starts_with(b"refs/replace/"))
            .map(|refs| refs.scan(b"").map(|r| r.id).collect::<Vec<_>>())
    };
    for header in ["", "# pack-refs with: peeled\n"] {
        let image = format!("{header}{tag}{key}{head}");
        assert_eq!(select(&image)?, [Id::parse(hex.as_bytes())?]);
        assert!(select(&format!("{image}{tag}")).is_err());
        assert!(select(&format!("{image}{head}")).is_err());
        assert!(select(&format!("{image}^bad\n")).is_err());
        assert!(select(&format!("{image}^{hex}\n^{hex}\n")).is_err());
    }
    Ok(())
}

#[test]
fn only_complete_record_boundaries_end_a_snapshot() -> Test {
    let hex = "12".repeat(32);
    let data = format!("# pack-refs with: sorted\n{hex} refs/heads/a\n^{hex}\n{hex} refs/tags/z\n");
    for end in 0..=data.len() {
        let partial = &data.as_bytes()[..end];
        assert_eq!(PackedRefs::<Sha256>::parse(partial).is_ok(), end == 0 || partial.ends_with(b"\n"));
    }
    let mut raw = format!("{hex} refs/tags/").into_bytes();
    raw.extend_from_slice(b"\xff\n");
    let packed = PackedRefs::<Sha256>::parse(&raw)?;
    assert_eq!(packed.scan(b"refs/tags/").next().map(|r| r.name.as_bytes()), Some(b"refs/tags/\xff".as_slice()));
    Ok(())
}
