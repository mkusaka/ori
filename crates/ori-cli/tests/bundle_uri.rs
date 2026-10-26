mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use support::Twin;

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shared_bundle_fixture() -> (FixtureDir, String, String) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("ori-bundle-uri-{nonce}"));
    fs::create_dir_all(&root).unwrap();
    let fixture = FixtureDir(root.clone());
    let home = root.join("home");
    let repo = root.join("source");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    let git = support::reference_git();
    let run = |cwd: &Path, args: &[&str]| {
        let output = Command::new(&git)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_AUTHOR_DATE", "1112911993 -0700")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_COMMITTER_DATE", "1112911993 -0700")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "reference Git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("file.txt"), "from bundle\n").unwrap();
    run(&repo, &["add", "file.txt"]);
    run(&repo, &["commit", "-m", "bundle fixture"]);
    run(
        &repo,
        &["bundle", "create", "../fixture.bundle", "refs/heads/main"],
    );
    run(&repo, &["checkout", "-b", "topic"]);
    fs::write(repo.join("topic.txt"), "incremental bundle\n").unwrap();
    run(&repo, &["add", "topic.txt"]);
    run(&repo, &["commit", "-m", "incremental bundle"]);
    run(
        &repo,
        &[
            "bundle",
            "create",
            "../increment.bundle",
            "refs/heads/topic",
            "--not",
            "refs/heads/main",
        ],
    );

    let bundle = root.join("fixture.bundle");
    let incremental_bundle = root.join("increment.bundle");
    let list = root.join("bundle-list");
    let bundle_uri = format!("file://{}", bundle.display());
    let incremental_bundle_uri = format!("file://{}", incremental_bundle.display());
    fs::write(
        &list,
        format!(
            "[bundle]\n\tversion = 1\n\tmode = all\n\theuristic = creationToken\n\n[bundle \"seed\"]\n\turi = {bundle_uri}\n\tcreationToken = 7\n\n[bundle \"increment\"]\n\turi = {incremental_bundle_uri}\n\tcreationToken = 8\n"
        ),
    )
    .unwrap();
    let list_uri = format!("file://{}", list.display());
    (fixture, bundle_uri, list_uri)
}

#[test]
fn clone_with_bundle_uri_imports_all_bundle_refs() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "clone-from-tags"])
        .fixture("clone-from-tags", &["checkout", "-b", "base"])
        .fixture("clone-from-tags", &["checkout", "-b", "topic"])
        .write("clone-from-tags/file.txt", "A\n")
        .fixture("clone-from-tags", &["add", "file.txt"])
        .fixture("clone-from-tags", &["commit", "-m", "A"])
        .fixture("clone-from-tags", &["tag", "tag-A"])
        .fixture("clone-from-tags", &["checkout", "-b", "base"])
        .fixture("clone-from-tags", &["branch", "-D", "topic"])
        .write("clone-from-tags/file.txt", "B\n")
        .fixture("clone-from-tags", &["commit", "-am", "B"])
        .fixture(
            "clone-from-tags",
            &["bundle", "create", "ALL.bundle", "--all"],
        );

    twin.both(
        ".",
        &[
            "clone",
            "--bundle-uri=clone-from-tags/ALL.bundle",
            "clone-from-tags",
            "clone-tags-path",
        ],
    );
    twin.both(
        "clone-tags-path",
        &["for-each-ref", "--format=%(refname)", "refs/bundles"],
    );
}

#[test]
fn clone_with_file_bundle_list_imports_bundle_and_persists_creation_token() {
    let (_fixture, bundle_uri, list_uri) = shared_bundle_fixture();
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/remote.txt", "remote\n")
        .fixture("source", &["add", "remote.txt"])
        .fixture("source", &["commit", "-m", "remote"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);

    twin.both(
        ".",
        &[
            "clone",
            &format!("--bundle-uri={list_uri}"),
            "remote.git",
            "clone-list",
        ],
    );
    twin.both(
        "clone-list",
        &["for-each-ref", "--format=%(refname)", "refs/bundles"],
    );
    twin.both("clone-list", &["config", "--get", "fetch.bundleURI"]);
    twin.both(
        "clone-list",
        &["config", "--get", "fetch.bundleCreationToken"],
    );

    twin.both(
        ".",
        &[
            "clone",
            &format!("--bundle-uri={bundle_uri}"),
            "remote.git",
            "clone-file-bundle",
        ],
    );
    twin.both(
        "clone-file-bundle",
        &["for-each-ref", "--format=%(refname)", "refs/bundles"],
    );
    twin.both_with_env(
        ".",
        &[
            "clone",
            &format!("--bundle-uri={bundle_uri}"),
            "remote.git",
            "clone-sha256-env",
        ],
        &[("GIT_DEFAULT_HASH", "sha256")],
    );
    twin.both(
        "clone-sha256-env",
        &["for-each-ref", "--format=%(refname)", "refs/bundles"],
    );
}
