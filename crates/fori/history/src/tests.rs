use fori_core::{Format, HashKind, Id, ObjectKind, Sha1, Sha256};

use crate::{Commit, Tag};

#[test]
fn parsed_commits_store_one_boundary_beside_the_raw_slice() {
    use std::mem::size_of;
    fn check<H: HashKind>() {
        let bytes = size_of::<Commit<'_, H>>();
        let limit = (H::LEN + size_of::<u64>() + 3 * size_of::<usize>()).next_multiple_of(8);
        eprintln!("{} parsed commit: {bytes} bytes, limit {limit}", H::FORMAT.name());
        assert!(bytes <= limit);
    }
    check::<Sha1>();
    check::<Sha256>();
}

fn sample<H: HashKind>() -> String {
    let id = Id::<H>::null();
    format!(
        "tree {id}\nparent {id}\nauthor A <a> 23 +0100\ncommitter B <broken> <> 42bad\nencoding latin1\ngpgsig first\n second\ngpgsig-sha256 other\n\nbody\n"
    )
}

#[test]
fn folded_headers_and_dates() -> fori_core::Result<()> {
    let raw = sample::<Sha256>();
    let c = Commit::<Sha256>::parse(raw.as_bytes())?;
    assert_eq!(c.parents().collect::<Vec<_>>(), [Id::null()]);
    assert_eq!((c.author_time(), c.time), (23, 42));
    assert_eq!(c.encoding(), Some(b"latin1".as_slice()));
    assert_eq!(c.message(), b"body\n");
    let spans: Vec<_> = c.signatures().map(|(f, r)| (f, raw.get(r))).collect();
    assert_eq!(
        spans,
        [(Format::Sha1, Some("gpgsig first\n second\n")), (Format::Sha256, Some("gpgsig-sha256 other\n"))]
    );
    Ok(())
}

#[test]
fn author_order_requires_zone_while_committer_time_accepts_a_prefix() -> fori_core::Result<()> {
    for (date, expected) in [("123", 0), ("123oops +01", 0), ("123-07", 123), ("123 +", 0), ("123 +07", 123)] {
        let raw = format!("tree {}\nauthor A <a> {date}\ncommitter B <b> {date}\n\n", Id::<Sha1>::null());
        let commit = Commit::<Sha1>::parse(raw.as_bytes())?;
        assert_eq!(commit.author_time(), expected);
        assert_eq!(commit.time, 123);
    }
    Ok(())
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
fn last_armor_line_in_message_bytes() {
    let raw = b"-----BEGIN PGP MESSAGE-----\n\xff\0\n-----BEGIN SSH SIGNATURE-----";
    assert_eq!(
        crate::detached_signature(raw).and_then(|r| raw.get(r)),
        Some(b"-----BEGIN SSH SIGNATURE-----".as_slice())
    );
    assert_eq!(crate::detached_signature(b"inline -----BEGIN SIGNED MESSAGE-----"), None);
}

#[test]
fn folded_armor_must_start_at_the_first_byte() {
    assert!(crate::check_armor(b"-----BEGIN PGP SIGNATURE-----\nbody").is_ok());
    assert!(crate::check_armor(b"-----BEGIN SIGNED MESSAGE-----").is_ok());
    assert!(crate::check_armor(b"-----BEGIN SSH SIGNATURE-----").is_ok());
    assert!(crate::check_armor(b"\n-----BEGIN PGP MESSAGE-----").is_err());
    assert!(crate::check_armor(b"unknown\n-----BEGIN SSH SIGNATURE-----").is_err());
}

#[test]
fn signer_is_the_first_physical_identity_before_the_message() {
    assert!(crate::has_signer(b"tree t\ncommitter A <a>\n\nmessage"));
    assert!(crate::has_signer(b"object o\ntagger T <t>\n"));
    assert!(!crate::has_signer(b"object o\ncommitter A <a>\n\ntagger T <t>"));
    assert!(!crate::has_signer(b"tree t\ncommitter bad\ncommitter A <a>"));
    assert!(!crate::has_signer(b"tree t\ncommitter bad\n <a>"));
    assert!(!crate::has_signer(b"tree t\ncommitter >wrong<\n"));
    assert!(!crate::has_signer(b"tree t\0\ncommitter A <a>"));
}

#[test]
fn signed_tag() -> Result<(), Box<dyn std::error::Error>> {
    let raw = format!(
        "object {}\ntype commit\ntag v1\ntagger T <t> 123 +0000\n\nmsg\n-----BEGIN SSH SIGNATURE-----\ndata\n",
        Id::<Sha1>::null()
    );
    let tag = Tag::<Sha1>::parse(raw.as_bytes())?;
    assert_eq!(tag.kind, ObjectKind::Commit);
    assert_eq!(tag.time, 123);
    assert_eq!(tag.name, b"v1");
    let (_, range) = tag.signatures().next().ok_or("missing signature")?;
    assert_eq!(raw.get(range), Some("-----BEGIN SSH SIGNATURE-----\ndata\n"));
    Ok(())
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
            let _ = (c.parents().count(), c.author_time());
            assert_eq!(c.encoding(), c.headers().find_map(|h| h.value(b"encoding")));
            let message = bytes.windows(2).position(|pair| pair == b"\n\n").map_or(&[][..], |at| &bytes[at + 2..]);
            assert_eq!(c.message(), message);
            let expected = c.headers().filter_map(|header| {
                let format = if header.bytes.starts_with(b"gpgsig ") {
                    Format::Sha1
                } else if header.bytes.starts_with(b"gpgsig-sha256 ") {
                    Format::Sha256
                } else {
                    return None;
                };
                Some((format, header.range))
            });
            assert!(c.signatures().eq(expected));
        }
        let _ = Tag::<Sha1>::parse(&bytes);
    }
    println!("4096 commit header mutations");
}
