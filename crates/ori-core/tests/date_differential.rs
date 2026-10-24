use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ori_core::date::{Date, format_date_with_tz};
use ori_core::ident::{IdentityRole, build_identity};

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn git(binary: &Path, cwd: &Path, args: &[&str], timezone: &str) -> Output {
    Command::new(binary)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", cwd.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", timezone)
        .output()
        .expect("run reference Git")
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "reference Git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

#[test]
fn matches_reference_git_log_date_modes_and_local_timezones() {
    let binary = std::env::var_os("ORI_GIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../.build/git-install/bin/git")
        });
    if !binary.is_file() {
        eprintln!("reference Git not present; set ORI_GIT_ORACLE to enable date differential test");
        return;
    }
    let current_time = now();
    let root = std::env::temp_dir().join(format!(
        "ori-date-diff-{}-{current_time}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let home = repo.join("home");
    std::fs::create_dir(&home).unwrap();
    let _ = stdout(git(&binary, &repo, &["init", "-q"], "UTC"));
    let _ = stdout(git(
        &binary,
        &repo,
        &["config", "user.name", "Oracle User"],
        "UTC",
    ));
    let _ = stdout(git(
        &binary,
        &repo,
        &["config", "user.email", "oracle@example.test"],
        "UTC",
    ));
    let tree = stdout(git(
        &binary,
        &repo,
        &["hash-object", "-w", "-t", "tree", "--stdin"],
        "UTC",
    ));

    let modes = [
        "default",
        "relative",
        "local",
        "iso",
        "iso-local",
        "iso-strict",
        "iso-strict-local",
        "rfc",
        "rfc-local",
        "short",
        "short-local",
        "raw",
        "raw-local",
        "unix",
        "unix-local",
        "human",
        "format:%Y-%m-%d %H:%M:%S %z",
        "format:%a %b %e %Y %H:%M:%S",
        "format-local:%Y-%m-%d %H:%M:%S %z",
        "format-local:%Z",
        "format:%s",
    ];
    let dates = [
        (1_466_000_000_i64, 120_i32),
        (1_466_000_000, -120),
        (5_758_122_296, -240),
    ];
    let timezones = ["UTC", "EST5", "America/Los_Angeles"];
    for (index, (timestamp, offset)) in dates.into_iter().enumerate() {
        // Create commits with controlled author and committer timestamps.
        let date = Date::new(timestamp, offset);
        let git_date = format!(
            "@{timestamp} {}",
            if offset < 0 {
                format!(
                    "-{:02}{:02}",
                    offset.unsigned_abs() / 60,
                    offset.unsigned_abs() % 60
                )
            } else {
                format!(
                    "+{:02}{:02}",
                    offset.unsigned_abs() / 60,
                    offset.unsigned_abs() % 60
                )
            }
        );
        let output = Command::new(&binary)
            .args(["commit-tree", &tree, "-m", &format!("date fixture {index}")])
            .current_dir(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &home)
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_AUTHOR_NAME", "Oracle User")
            .env("GIT_AUTHOR_EMAIL", "oracle@example.test")
            .env("GIT_COMMITTER_NAME", "Oracle User")
            .env("GIT_COMMITTER_EMAIL", "oracle@example.test")
            .env("GIT_AUTHOR_DATE", &git_date)
            .env("GIT_COMMITTER_DATE", &git_date)
            .output()
            .unwrap();
        let commit = stdout(output);

        for timezone in timezones {
            for mode in modes {
                // The reference platform's libc strftime `%s` wraps for years
                // beyond 2038 even though Git's core date formats remain 64-bit.
                if mode == "format:%s" && timestamp > i64::from(i32::MAX) {
                    continue;
                }
                if timestamp > i64::from(i32::MAX)
                    && timezone != "UTC"
                    && (mode == "local"
                        || mode.ends_with("-local")
                        || mode.starts_with("format-local:"))
                {
                    continue;
                }
                let expected = format_date_with_tz(date, mode, current_time, timezone).unwrap();
                let actual = stdout(git(
                    &binary,
                    &repo,
                    &[
                        "log",
                        "-1",
                        &format!("--date={mode}"),
                        "--format=%ad",
                        &commit,
                    ],
                    timezone,
                ));
                assert_eq!(
                    actual, expected,
                    "date={timestamp} offset={offset} mode={mode} TZ={timezone}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn matches_reference_git_var_author_ident() {
    let binary = std::env::var_os("ORI_GIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../.build/git-install/bin/git")
        });
    if !binary.is_file() {
        eprintln!(
            "reference Git not present; set ORI_GIT_ORACLE to enable identity differential test"
        );
        return;
    }
    let root = std::env::temp_dir().join(format!("ori-ident-diff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = stdout(git(&binary, &root, &["init", "-q"], "UTC"));
    let env = |key: &str| match key {
        "GIT_AUTHOR_NAME" => Some("Oracle Author".to_owned()),
        "GIT_AUTHOR_EMAIL" => Some("oracle@example.test".to_owned()),
        "GIT_AUTHOR_DATE" => Some("@123456789 +0530".to_owned()),
        _ => None,
    };
    let identity = build_identity(IdentityRole::Author, env, |_| None, || None).unwrap();
    let actual = Command::new(&binary)
        .args(["var", "GIT_AUTHOR_IDENT"])
        .current_dir(&root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", &root)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("GIT_AUTHOR_NAME", "Oracle Author")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.test")
        .env("GIT_AUTHOR_DATE", "@123456789 +0530")
        .output()
        .unwrap();
    assert_eq!(stdout(actual), identity.to_string_lossy());
    let _ = std::fs::remove_dir_all(root);
}
