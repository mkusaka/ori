#![forbid(unsafe_code)]
use fori_core::{HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{PackedRefs, Peel, RefName};

fn check<H: HashKind>() -> Result<()> {
    let hex = "ab".repeat(H::LEN);
    let target = "cd".repeat(H::LEN);
    let input =
        format!("# pack-refs with: peeled \n{hex} refs/tags/z\n^{target}\n{hex} refs/heads/b\n{hex} refs/tags/a\n");
    let packed = PackedRefs::<H>::parse(input.as_bytes())?;
    let mut tags = packed.scan(b"refs/tags/");
    assert_eq!(tags.next().map(|r| r.peel), Some(Peel::NotTag));
    assert_eq!(tags.next().map(|r| r.peel), Some(Peel::Peeled(Id::parse(target.as_bytes())?)));
    assert!(tags.next().is_none());
    let branch = RefName::new(b"refs/heads/b")?;
    assert_eq!(packed.get(branch).map(|r| r.peel), Some(Peel::Unknown));
    let sorted = format!("# pack-refs with: fully-peeled sorted \n{hex} refs/heads/b\n");
    assert_eq!(PackedRefs::<H>::parse(sorted.as_bytes())?.get(branch).map(|r| r.peel), Some(Peel::NotTag));
    assert!(PackedRefs::<H>::parse(sorted.trim_end().as_bytes()).is_err());
    Ok(())
}

#[test]
fn packed_traits() -> Result<()> {
    check::<Sha1>()?;
    check::<Sha256>()
}
