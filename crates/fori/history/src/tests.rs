use fori_core::{Format, HashKind, Id, ObjectKind, Sha1, Sha256};

use crate::{Commit, Tag};

fn sample<H: HashKind>() -> String {
    let id = Id::<H>::null();
    format!(
        "tree {id}\nparent {id}\nauthor A <a> 23 +0100\ncommitter B <broken> <> 42bad\nencoding latin1\ngpgsig first\n second\ngpgsig-sha256 other\n\nbody\n"
    )
}

#[test]
fn folded_headers_and_dates() {
    let raw = sample::<Sha256>();
    let c = Commit::<Sha256>::parse(raw.as_bytes()).unwrap();
    assert_eq!(c.parents().collect::<Vec<_>>(), [Id::null()]);
    assert_eq!((c.author_time(), c.time), (23, 42));
    assert_eq!(c.encoding(), Some(b"latin1".as_slice()));
    assert_eq!(c.message(), b"body\n");
    let spans: Vec<_> = c.signatures().map(|(f, r)| (f, raw.get(r))).collect();
    assert_eq!(
        spans,
        [(Format::Sha1, Some("gpgsig first\n second\n")), (Format::Sha256, Some("gpgsig-sha256 other\n"))]
    );
}

#[test]
fn mandatory_lines_only() {
    let id = Id::<Sha1>::null();
    for suffix in ["", "\nparent ", "\nparent bogus\n"] {
        let raw = format!("tree {id}\n{suffix}");
        assert_eq!(Commit::<Sha1>::parse(raw.as_bytes()).is_ok(), !suffix.is_empty());
    }
    assert!(Commit::<Sha1>::parse(format!("tree {id}\nparent {id}\n").as_bytes()).is_err());
    assert!(Commit::<Sha1>::parse(format!("tree {id}\nparent {id}x\n\n").as_bytes()).is_err());
}

#[test]
fn signed_tag() {
    let raw = format!(
        "object {}\ntype commit\ntag v1\ntagger T <t> 123 +0000\n\nmsg\n-----BEGIN SSH SIGNATURE-----\ndata\n",
        Id::<Sha1>::null()
    );
    let tag = Tag::<Sha1>::parse(raw.as_bytes()).unwrap();
    assert_eq!(tag.kind, ObjectKind::Commit);
    assert_eq!(tag.time, 123);
    assert_eq!(tag.name, b"v1");
    let (_, range) = tag.signatures().next().unwrap();
    assert_eq!(raw.get(range), Some("-----BEGIN SSH SIGNATURE-----\ndata\n"));
}

#[test]
fn damaged_headers() {
    let mut seed = 7349u32;
    let mut random = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as usize
    };
    let raw = sample::<Sha1>();
    for _ in 0..4096 {
        let mut bytes = raw.as_bytes().to_vec();
        if let Some(b) = bytes.get_mut(random() % raw.len()) {
            *b = (random() >> 16) as u8;
        }
        if random() & 4 == 0 {
            bytes.truncate(random() % raw.len());
        }
        if let Ok(c) = Commit::<Sha1>::parse(&bytes) {
            let _ = (c.parents().count(), c.signatures().count(), c.author_time(), c.encoding(), c.message());
        }
        let _ = Tag::<Sha1>::parse(&bytes);
    }
}
