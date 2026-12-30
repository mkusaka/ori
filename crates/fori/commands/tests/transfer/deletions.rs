use super::{Patterns, Plan};
use fori_core::{Id, Sha1};
use fori_net::session::push::Update;
use std::{collections::HashMap, fs};

#[test]
fn implicit_deletions_require_absence() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-push-absence-{}", std::process::id()));
    fs::create_dir(&root)?;
    fs::create_dir_all(root.join("refs/heads"))?;
    let refs = fori_refs::Files::<Sha1>::new(&root, &root);
    let name = b"refs/heads/out".as_slice();
    let old = Id::parse("ab".repeat(20).as_bytes())?;
    let remote = HashMap::from([(name, old)]);
    let changes = [Update { name, old, new: Id::null() }];
    let mut patterns = Patterns::default();
    patterns.parse::<Sha1>(b"refs/heads/local-*:refs/heads/*")?;
    let mut prune = Plan::default();
    prune.patterns(&refs, &remote, &patterns, true)?;
    let mut mirror = Plan::default();
    mirror.mirror(&refs, &remote, None, false)?;
    assert!(mirror.rows[0].peerless);
    let mut mapped = Plan::default();
    patterns.parse::<Sha1>(b"refs/heads/other-*:refs/heads/*")?;
    patterns.mirror_matching()?;
    mapped.mirror(&refs, &remote, Some(&patterns), true)?;
    assert!(!mapped.rows[0].peerless);
    mapped.verify_deletions(&refs, &changes)?;
    fs::write(root.join("refs/heads/other-out"), format!("{old}\n"))?;
    assert!(mapped.verify_deletions(&refs, &changes).is_err());
    mapped.verify_deletions(&refs, &[])?;
    for plan in [&prune, &mirror] {
        assert_eq!(plan.rows.len(), 1);
        plan.verify_deletions(&refs, &changes)?;
    }
    fs::write(root.join("refs/heads/out"), b"ref: refs/heads/unborn\n")?;
    assert!(mirror.verify_deletions(&refs, &changes).is_err());
    prune.verify_deletions(&refs, &changes)?;
    fs::write(root.join("packed-refs"), format!("{old} refs/heads/local-out\n"))?;
    assert!(prune.verify_deletions(&refs, &changes).is_err());
    prune.verify_deletions(&refs, &[])?;
    fs::remove_dir_all(root)?;
    Ok(())
}
