#![forbid(unsafe_code)]
use fori_refs::{RefName, Scope};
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
