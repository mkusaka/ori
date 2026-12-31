use super::{Operands, Patterns, Plan};
use fori_core::{Id, Sha1};
use fori_net::session::push::Update;
use std::{collections::HashMap, fs};

#[test]
fn operand_priority_and_inverse_exclusions() -> Result<(), Box<dyn std::error::Error>> {
    let main = b"refs/heads/main";
    let exact = b"+refs/heads/main:refs/heads/first".as_slice();
    let other = b"refs/heads/main:refs/heads/second".as_slice();
    let pattern = b"refs/heads/*:refs/archive/*".as_slice();
    for (rules, target) in [
        ([exact, pattern, other], b"refs/heads/first".as_slice()),
        ([pattern, exact, other], b"refs/archive/*".as_slice()),
        ([other, exact, pattern], b"refs/heads/second".as_slice()),
    ] {
        let mapping = Operands::parse::<Sha1>(&rules)?.lookup(main)?.unwrap();
        assert_eq!(mapping.destination, Some(target));
    }
    let rules = Operands::parse::<Sha1>(&[exact, b"refs/tmp/*:refs/heads/*", b"^refs/tmp/main"])?;
    assert!(rules.lookup(main)?.is_none());
    let rules = Operands::parse::<Sha1>(&[pattern, b"^refs/heads/main"])?;
    assert!(rules.lookup(main)?.is_some());
    Ok(())
}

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
        assert!(!patterns.reverse_sources(&out, &mut inverse)?);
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
fn prune_distinguishes_unmatched_and_nonlocal_inverses() -> Result<(), Box<dyn std::error::Error>> {
    let mut patterns = Patterns::default();
    patterns.parse::<Sha1>(b"*:refs/saved/*")?;
    patterns.check_prune()?;
    let mut names = Vec::new();
    assert!(!patterns.reverse_sources(b"refs/else/main", &mut names)?);
    for dest in [b"refs/saved/HEAD".as_slice(), b"refs/saved/heads/main", b"refs/saved/refs/short"] {
        assert!(patterns.reverse_sources(dest, &mut names)?);
    }
    assert!(names.is_empty());
    assert!(!patterns.reverse_sources(b"refs/saved/refs/heads/main", &mut names)?);
    assert_eq!(names, [b"refs/heads/main".to_vec()]);
    patterns.parse::<Sha1>(b"refs/tags/*:refs/saved/*")?;
    assert!(patterns.reverse_sources(b"refs/saved/main", &mut names)?);
    assert_eq!(names[1], b"refs/tags/main");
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
    let mut literal = Patterns::default();
    literal.parse::<Sha1>(b"*:refs/heads/*")?;
    literal.parse::<Sha1>(b"refs/heads/other-*:refs/heads/*")?;
    let mut shadowed = Plan::default();
    shadowed.patterns(&refs, &remote, &literal, true)?;
    assert_eq!(shadowed.rows.len(), 1);
    let mut effective = Patterns::default();
    effective.parse::<Sha1>(b"heads/*:refs/heads/*")?;
    effective.parse::<Sha1>(b"refs/heads/other-*:refs/heads/*")?;
    let mut later = Plan::default();
    later.patterns(&refs, &remote, &effective, true)?;
    assert_eq!(later.rows.len(), 1);
    fs::write(root.join("refs/heads/other-out"), format!("{old}\n"))?;
    // A source present in a custom preflight can disappear before discovery.
    // Its old destination, not every reverse match, is protected from pruning.
    for (plan, rules, blocked) in
        [(&shadowed, &literal, false), (&later, &effective, true), (&overlap, &patterns, true)]
    {
        let mut before = Plan::default();
        before.select(&refs, rules, false, false)?;
        let saved = before.local_selection(&[], HashMap::new(), Default::default())?;
        assert_eq!(saved.changed(plan, rules)?.contains(name), blocked);
    }
    shadowed.verify_deletions(&refs, &changes, &literal)?;
    assert!(later.verify_deletions(&refs, &changes, &effective).is_err());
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
