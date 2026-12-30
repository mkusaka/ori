use super::{Patterns, Plan};
use fori_core::{Id, Sha1};
use fori_net::session::push::Update;
use std::{collections::HashMap, fs};

#[test]
fn push_patterns_preserve_captured_namespaces() -> Result<(), Box<dyn std::error::Error>> {
    let src = b"refs/heads/a/b";
    let mut out = Vec::new();
    for pattern in [b"*:*-copy".as_slice(), b"ref*:ref*-copy", b"refs/*:refs/*-copy"] {
        let mut patterns = Patterns::default();
        patterns.parse::<Sha1>(pattern)?;
        patterns.check_prune()?;
        assert!(patterns.mapping(src, &mut out)?.is_some());
        assert_eq!(out, b"refs/heads/a/b-copy");
        let mut inverse = Vec::new();
        patterns.reverse_sources(&out, &mut inverse)?;
        assert_eq!(inverse, [src.to_vec()]);
    }
    for pattern in [b"refs/heads/*:tags/*".as_slice(), b"refs/heads/*:*", b"refs/heads/*:heads/*"] {
        let mut patterns = Patterns::default();
        patterns.parse::<Sha1>(pattern)?;
        assert!(patterns.check_prune().is_err());
        assert!(patterns.mapping(src, &mut out).is_err());
    }
    let mut invalid = Patterns::default();
    invalid.parse::<Sha1>(b"*main:*")?;
    assert!(invalid.mapping(b"refs/heads/main", &mut out).is_err());
    Ok(())
}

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
    let mut single = Patterns::default();
    single.parse::<Sha1>(b"refs/heads/local-*:refs/heads/*")?;
    let mut prune = Plan::default();
    prune.patterns(&refs, &remote, &single, true)?;
    let mut mirror = Plan::default();
    mirror.mirror(&refs, &remote, None, false)?;
    assert!(mirror.rows[0].peerless);
    let mut mapped = Plan::default();
    let mut patterns = Patterns::default();
    patterns.parse::<Sha1>(b"refs/heads/local-*:refs/heads/*")?;
    patterns.parse::<Sha1>(b"refs/heads/other-*:refs/heads/*")?;
    patterns.mirror_matching()?;
    mapped.mirror(&refs, &remote, Some(&patterns), true)?;
    assert!(!mapped.rows[0].peerless);
    let mut overlap = Plan::default();
    overlap.patterns(&refs, &remote, &patterns, true)?;
    let plain = Patterns::default();
    for (plan, rules) in [(&prune, &single), (&mirror, &plain), (&mapped, &patterns), (&overlap, &patterns)] {
        assert_eq!(plan.rows.len(), 1);
        plan.verify_deletions(&refs, &changes, rules)?;
    }
    fs::write(root.join("refs/heads/other-out"), format!("{old}\n"))?;
    for plan in [&mapped, &overlap] {
        assert!(plan.verify_deletions(&refs, &changes, &patterns).is_err());
        plan.verify_deletions(&refs, &[], &patterns)?;
    }
    let mut guarded = Plan::default();
    guarded.patterns(&refs, &remote, &patterns, true)?;
    assert!(guarded.rows.is_empty());
    let mut matching = Patterns::default();
    matching.parse::<Sha1>(b":")?;
    matching.parse::<Sha1>(b"refs/heads/local-*:refs/heads/*")?;
    let mut fallback = Plan::default();
    fallback.patterns(&refs, &remote, &matching, true)?;
    fs::write(root.join("refs/heads/out"), b"ref: refs/heads/unborn\n")?;
    assert!(fallback.verify_deletions(&refs, &changes, &matching).is_err());
    assert!(mirror.verify_deletions(&refs, &changes, &plain).is_err());
    prune.verify_deletions(&refs, &changes, &single)?;
    fs::write(root.join("packed-refs"), format!("{old} refs/heads/local-out\n"))?;
    assert!(prune.verify_deletions(&refs, &changes, &single).is_err());
    prune.verify_deletions(&refs, &[], &single)?;
    fs::remove_dir_all(root)?;
    Ok(())
}
