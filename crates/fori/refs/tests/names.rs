#![forbid(unsafe_code)]
use fori_core::Sha1;
use fori_refs::{RefName, Resolved, Scope, Target};
use std::{path::PathBuf, process::Command};

#[test]
fn check_ref_format() -> std::io::Result<()> {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    assert!(git.is_file(), "set FORI_GIT to upstream git");
    for name in [
        "HEAD",
        "@",
        "refs/@",
        "a./b",
        "a/.b",
        "a/b.",
        "a..b/c",
        "a/b.lock/c",
        "a/b.locked",
        "a@{b/c",
        "a//b",
        "a/b]",
        "a/b[",
        "a/b*",
        "a/b\\c",
        "a/é",
    ] {
        let status = Command::new(&git)
            .env("HOME", std::env::temp_dir())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["check-ref-format", "--allow-onelevel", name])
            .status()?;
        assert_eq!(RefName::new(name.as_bytes()).is_ok(), status.success(), "{name}");
    }
    for pattern in ["refs/heads/*", "refs/*/x*", "*/main", "*", "refs/head*x", "refs/no-star"] {
        let status = Command::new(&git)
            .env("HOME", std::env::temp_dir())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["check-ref-format", "--refspec-pattern", pattern])
            .status()?;
        assert_eq!(RefName::check_pattern(pattern.as_bytes()).is_ok(), status.success(), "{pattern}");
    }
    Ok(())
}

#[test]
fn repair_names_stay_inside_the_reference_namespace() -> fori_core::Result<()> {
    let broken = b"refs/heads/broken...name";
    assert!(RefName::new(broken).is_err());
    assert_eq!(RefName::for_deletion(broken)?.as_bytes(), broken);
    for path in [
        "refs/../config",
        "refs/heads/../../HEAD",
        "refs//heads/a",
        "refs/heads/.",
        "refs/heads/a.lock",
        "refs/heads/a\nb",
        "refs/heads/a\\b",
        "/refs/heads/name",
    ] {
        assert!(RefName::for_deletion(path.as_bytes()).is_err(), "{path}");
    }
    Ok(())
}

// Independent, component-based specification for the byte scanner. A key
// allowed for repair must not automatically become a valid update target.
fn check_rules(name: &[u8]) {
    let qualified = name.contains(&b'/');
    let safe =
        name.split(|&b| b == b'/').all(|part| !part.is_empty() && !part.starts_with(b".") && !part.ends_with(b".lock"))
            && !name.iter().any(|&b| b < 32 || b == b'\\');
    let common = safe
        && name != b"@"
        && !name.ends_with(b".")
        && !name.windows(2).any(|pair| pair == b".." || pair == b"@{")
        && !name.iter().any(|b| b" ~^:?[\x7f".contains(b));
    let stars = name.iter().filter(|&&b| b == b'*').count();
    let strict = common && stars == 0;
    let pattern = common && stars <= 1;
    let stored = strict || (safe && name.starts_with(b"refs/"));
    assert_eq!(RefName::new(name).is_ok(), strict, "name {name:?}");
    assert_eq!(RefName::qualified(name).is_ok(), strict && qualified, "qualified {name:?}");
    assert_eq!(RefName::check_pattern(name).is_ok(), pattern && qualified, "pattern {name:?}");
    assert_eq!(RefName::check_onelevel_pattern(name).is_ok(), pattern, "one level {name:?}");
    assert_eq!(RefName::for_deletion(name).ok().map(RefName::as_bytes), stored.then_some(name), "repair {name:?}");
}

#[test]
fn every_byte_at_component_and_pair_boundaries() {
    for (left, right) in [
        (&b""[..], &b""[..]),
        (b"refs/", b""),
        (b"refs/heads/", b"name"),
        (b"refs/heads/x", b"/tail"),
        (b"refs/x@", b"."),
        (b"refs/x.", b"tail"),
        (b"refs/x", b"{y"),
        (b"refs/x", b".y"),
        (b"refs/x.lock", b"tail"),
        (b"refs/*/x", b"y"),
        (b"others/a", b"b"),
    ] {
        for byte in 0..=u8::MAX {
            check_rules(&[left, &[byte], right].concat());
        }
    }
}

#[test]
fn only_exact_lock_suffixes_block_a_component() {
    for prefix in [&b""[..], b"refs/", b"refs/heads/", b"refs/bad../"] {
        for suffix in [&b""[..], b"/next", b"ed", b".lock", b"/next.locked"] {
            let mut key = [prefix, b"branch.lock", suffix].concat();
            check_rules(&key);
            for i in prefix.len() + 6..prefix.len() + 11 {
                let old = key[i];
                for byte in [b'/', b'.', b'K', b'*', 0, 255] {
                    key[i] = byte;
                    check_rules(&key);
                }
                key[i] = old;
            }
        }
    }
}

#[test]
fn repairable_spelling_never_hides_a_later_unsafe_component() {
    for key in ["bad..name", "bad@{name", "bad name", "bad*name", "bad?name", "bad."] {
        let path = format!("refs/{key}");
        assert!(RefName::for_deletion(path.as_bytes()).is_ok());
        assert!(RefName::for_deletion(key.as_bytes()).is_err());
        for tail in ["", "/leaf", ".hidden", "..", "part.lock/leaf", "part\\leaf", "part\0leaf"] {
            let name = format!("{path}/{tail}");
            let Err(err) = RefName::for_deletion(name.as_bytes()) else { panic!("accepted {name:?}") };
            assert!(matches!(err.reason(), fori_core::Reason::Corrupt(_)), "{name:?}");
            check_rules(name.as_bytes());
        }
    }
}

#[test]
fn discovery_and_symbolic_hops_use_strict_names() -> fori_core::Result<()> {
    let head = RefName::new(b"HEAD")?;
    let first = Target::<Sha1>::from_discovery(head, b"ref: refs/heads/x./topic\n")?;
    let mut reads = Vec::new();
    let resolved = Resolved::follow(head, first, |name| {
        reads.push(name.as_bytes().to_vec());
        Ok((reads.len() == 1).then(|| Target::Symbolic(b"refs/heads/\xff".to_vec())))
    })?;
    assert_eq!(reads, [b"refs/heads/x./topic".to_vec(), b"refs/heads/\xff".to_vec()]);
    assert_eq!(resolved.name, reads[1]);
    assert!(resolved.id.is_none());

    for key in ["refs/x..y", "refs/x@{y", "refs/x.lock/leaf", "refs/x*", "refs//x", "refs/.x"] {
        let raw = format!("ref: {key}\n");
        assert!(Target::<Sha1>::from_discovery(head, raw.as_bytes()).is_err());
        let next = Target::<Sha1>::Symbolic(key.as_bytes().to_vec());
        let Err(err) = Resolved::follow(head, Some(next), |_| panic!("followed {key}")) else {
            panic!("accepted {key}");
        };
        assert_eq!(err.to_string(), "invalid reference name");
    }
    Ok(())
}

#[test]
fn worktree_names() -> fori_core::Result<()> {
    for (name, scope, bare) in [
        ("worktrees/id/HEAD", Scope::Linked(b"id"), "HEAD"),
        ("main-worktree/refs/bisect/bad", Scope::Main, "refs/bisect/bad"),
        ("refs/worktree/test", Scope::Current, "refs/worktree/test"),
        ("worktrees/id/refs/heads/x", Scope::Shared, "worktrees/id/refs/heads/x"),
    ] {
        assert_eq!(RefName::new(name.as_bytes())?.split_scope(), (scope, RefName::new(bare.as_bytes())?));
    }
    Ok(())
}
