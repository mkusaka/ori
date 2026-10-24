//! Discovery must never escape a ceiling directory into an enclosing
//! repository; Git's own test suite relies on this to protect the checkout
//! it runs in.
mod support;

use std::fs;
use std::process::Command;

fn run(
    git: &std::path::Path,
    cwd: &std::path::Path,
    ceiling: &str,
    args: &[&str],
) -> (Option<i32>, String) {
    let out = Command::new(git)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn unnormalized_ceiling_stops_discovery_before_enclosing_repository() {
    let root = std::env::temp_dir().join(format!("ori-ceiling-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let trash = root.join("outer/a/trash");
    fs::create_dir_all(trash.join("sub")).unwrap();
    let reference = support::reference_git();
    assert!(
        Command::new(&reference)
            .args(["init", "-q"])
            .arg(root.join("outer"))
            .status()
            .unwrap()
            .success()
    );
    let config = root.join("outer/.git/config");
    let before = fs::read(&config).unwrap();
    let ceiling = format!("{}/..", trash.display());
    let ori = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ori"));
    for args in [
        &["rev-parse", "--git-dir"][..],
        &["config", "foo.bar", "baz"],
    ] {
        let want = run(&reference, &trash.join("sub"), &ceiling, args);
        let got = run(&ori, &trash.join("sub"), &ceiling, args);
        assert_eq!(got, want, "{args:?}");
    }
    assert_eq!(
        fs::read(&config).unwrap(),
        before,
        "enclosing repository config was modified"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn current_directory_is_checked_even_when_it_is_a_ceiling() {
    let root = std::env::temp_dir().join(format!("ori-ceiling-cwd-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let reference = support::reference_git();
    assert!(
        Command::new(&reference)
            .args(["init", "-q"])
            .arg(root.join("repo"))
            .status()
            .unwrap()
            .success()
    );
    let repo = root.join("repo");
    let ceiling = repo.display().to_string();
    let ori = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ori"));
    let want = run(
        &reference,
        &repo,
        &ceiling,
        &["rev-parse", "--is-inside-work-tree"],
    );
    assert_eq!(want.0, Some(0));
    assert_eq!(
        run(
            &ori,
            &repo,
            &ceiling,
            &["rev-parse", "--is-inside-work-tree"]
        ),
        want
    );
    fs::remove_dir_all(&root).unwrap();
}
