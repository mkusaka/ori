use super::{Expectation, stale_leases};
use fori_core::{Id, Sha1};
use std::{collections::HashSet, fs};

#[test]
fn tracking_authority_expires_before_send() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-push-tracking-{}", std::process::id()));
    fs::create_dir(&root)?;
    let refs = fori_refs::Files::<Sha1>::new(&root, &root);
    fs::create_dir_all(root.join("refs/remotes/up"))?;
    let old = Id::parse("ab".repeat(20).as_bytes())?;
    let other = Id::<Sha1>::parse("cd".repeat(20).as_bytes())?;
    let tip = b"refs/remotes/up/tip".as_slice();
    let next = b"refs/remotes/up/next".as_slice();
    let existing = Expectation { old, tracking: Some(tip.to_vec()) };
    let absent = Expectation { old: Id::null(), tracking: Some(next.to_vec()) };
    let exact = Expectation { old, tracking: None };
    let checks = [&absent, &existing, &exact, &existing];
    let packed = root.join("packed-refs");
    fs::write(&packed, format!("{old} refs/remotes/up/tip\n"))?;
    assert!(stale_leases(&refs, checks.into_iter(), false)?.is_empty());
    assert!(stale_leases(&refs, checks.into_iter(), true)?.is_empty());
    fs::write(&packed, format!("{other} refs/remotes/up/tip\n"))?;
    assert_eq!(stale_leases(&refs, checks.into_iter(), true)?, HashSet::from([tip]));
    fs::write(&packed, format!("{old} refs/heads/base\n"))?;
    assert_eq!(stale_leases(&refs, checks.into_iter(), false)?, HashSet::from([tip]));
    fs::write(root.join("refs/remotes/up/tip"), b"ref: refs/heads/base\n")?;
    fs::write(root.join("refs/remotes/up/next"), b"ref: refs/heads/unborn\n")?;
    assert!(stale_leases(&refs, checks.into_iter(), false)?.is_empty());
    assert_eq!(stale_leases(&refs, checks.into_iter(), true)?, HashSet::from([tip, next]));
    fs::write(&packed, b"broken\n")?;
    assert!(stale_leases(&refs, checks.into_iter(), true).is_err());
    assert!(stale_leases(&refs, [&exact].into_iter(), true)?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}
