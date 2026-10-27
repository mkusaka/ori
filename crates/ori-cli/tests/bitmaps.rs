mod support;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use support::Twin;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn repo() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"one\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "one"]);
    t.write("repo/file", b"two\n");
    t.fixture("repo", &["commit", "-qam", "two"]);
    t
}

fn git(repo: &Path, args: &[&str]) -> Output {
    Command::new(support::reference_git())
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_AUTHOR_DATE", "1112911993 -0700")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_COMMITTER_DATE", "1112911993 -0700")
        .output()
        .unwrap()
}

fn ori(repo: &Path, args: &[&str]) -> Output {
    ori_command(repo, args, false)
}

fn ori_command(repo: &Path, args: &[&str], external_midx_rev: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ori"));
    command
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_AUTHOR_DATE", "1112911993 -0700")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_COMMITTER_DATE", "1112911993 -0700");
    if external_midx_rev {
        command.env("GIT_TEST_MIDX_WRITE_REV", "1");
    }
    command.output().unwrap()
}

fn standalone_repo() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ori-bitmap-git-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    assert!(git(&path, &["init", "-q"]).status.success());
    assert!(
        git(&path, &["config", "user.name", "A U Thor"])
            .status
            .success()
    );
    assert!(
        git(&path, &["config", "user.email", "author@example.com"])
            .status
            .success()
    );
    std::fs::write(path.join("file"), b"one\n").unwrap();
    assert!(git(&path, &["add", "file"]).status.success());
    assert!(git(&path, &["commit", "-q", "-m", "one"]).status.success());
    path
}

#[test]
fn repack_bitmap_is_readable_by_git_and_rev_list() {
    let t = repo();
    t.fixture("repo", &["repack", "-a", "-d", "-q", "-b"]);

    let written = t.candidate(
        "repo",
        &["repack", "-a", "-d", "-q", "--write-bitmap-index"],
    );
    assert_eq!(
        written.code,
        Some(0),
        "ori failed to write bitmap: {written:?}"
    );

    let actual = t.candidate("repo", &["rev-list", "--test-bitmap", "HEAD"]);
    assert_eq!(
        actual.code,
        Some(0),
        "ori failed to test pack bitmap: {actual:?}"
    );
    assert!(
        actual.stdout.contains("OK!"),
        "bitmap was not verified: {actual:?}"
    );

    t.both(
        "repo",
        &["rev-list", "--use-bitmap-index", "--count", "--all"],
    );
    t.both(
        "repo",
        &[
            "rev-list",
            "--use-bitmap-index",
            "--count",
            "--objects",
            "--all",
        ],
    );
    let object_args = [
        "rev-list",
        "--use-bitmap-index",
        "--objects",
        "--no-object-names",
        "--all",
    ];
    let expected = t.reference("repo", &object_args);
    let actual = t.candidate("repo", &object_args);
    assert_eq!(actual.code, expected.code);
    let sorted_lines = |output: &str| {
        let mut lines = output.lines().map(str::to_owned).collect::<Vec<_>>();
        lines.sort_unstable();
        lines
    };
    assert_eq!(sorted_lines(&actual.stdout), sorted_lines(&expected.stdout));
    let path = standalone_repo();
    assert!(
        git(&path, &["config", "pack.writeBitmapLookupTable", "true"])
            .status
            .success()
    );
    let written = ori(&path, &["repack", "-a", "-d", "-q", "-b"]);
    assert!(written.status.success(), "ori repack failed: {written:?}");
    let loaded = git(&path, &["rev-list", "--test-bitmap", "HEAD"]);
    assert!(
        loaded.status.success(),
        "Git rejected ori's bitmap: {loaded:?}"
    );
    assert!(
        String::from_utf8_lossy(&loaded.stderr).contains("OK!"),
        "Git output: {loaded:?}"
    );
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn repack_bitmap_skips_refs_to_non_commit_objects() {
    let t = repo();
    let blob = t.both_stdin("repo", &["hash-object", "-w", "--stdin"], b"tagged blob\n");
    t.both("repo", &["tag", "tagged-blob", blob.stdout.trim()]);
    t.both("repo", &["repack", "-adbq"]);
    let actual = t.candidate("repo", &["rev-list", "--test-bitmap", "HEAD"]);
    assert!(
        actual.stdout.contains("OK!"),
        "bitmap was not verified: {actual:?}"
    );
}

#[test]
fn name_hash_cache_is_in_index_order_for_pack_and_midx_bitmaps() {
    let path = standalone_repo();
    assert!(
        git(&path, &["config", "pack.writeBitmapLookupTable", "true"])
            .status
            .success()
    );
    std::fs::write(path.join("base2.t"), b"base2\n").unwrap();
    assert!(git(&path, &["add", "base2.t"]).status.success());
    assert!(
        git(&path, &["commit", "-q", "-m", "base2"])
            .status
            .success()
    );
    let written = ori(&path, &["repack", "-a", "-d", "-q", "-b"]);
    assert!(written.status.success(), "ori repack failed: {written:?}");
    let test_tool =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git/t/helper/test-tool");
    let dump_hashes = || {
        Command::new(&test_tool)
            .args(["bitmap", "dump-hashes"])
            .current_dir(&path)
            .output()
            .unwrap()
    };
    let pack_hashes = dump_hashes();
    assert!(pack_hashes.status.success(), "{pack_hashes:?}");

    std::fs::write(path.join("new.t"), b"new\n").unwrap();
    assert!(git(&path, &["add", "new.t"]).status.success());
    assert!(git(&path, &["commit", "-q", "-m", "new"]).status.success());
    let repacked = ori(&path, &["repack", "-q"]);
    assert!(repacked.status.success(), "ori repack failed: {repacked:?}");
    let written = ori(
        &path,
        &["multi-pack-index", "write", "--bitmap", "--no-progress"],
    );
    assert!(
        written.status.success(),
        "ori MIDX write failed: {written:?}"
    );

    let midx_hashes = dump_hashes();
    assert!(midx_hashes.status.success(), "{midx_hashes:?}");
    let midx_hashes = String::from_utf8(midx_hashes.stdout).unwrap();
    let pack_hashes = String::from_utf8(pack_hashes.stdout).unwrap();
    let missing = pack_hashes
        .lines()
        .filter(|line| !midx_hashes.lines().any(|midx_line| midx_line == *line))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "MIDX bitmap dropped cached hashes: {missing:?}"
    );
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn multi_pack_index_bitmap_is_readable_by_git() {
    let t = repo();
    t.fixture("repo", &["repack", "-a", "-d", "-q", "-b"]);
    t.write("repo/file", b"three\n");
    t.fixture("repo", &["commit", "-qam", "three"]);
    t.fixture("repo", &["repack", "-q"]);
    t.fixture(
        "repo",
        &["multi-pack-index", "write", "--bitmap", "--no-progress"],
    );

    let written = t.candidate(
        "repo",
        &["multi-pack-index", "write", "--bitmap", "--no-progress"],
    );
    assert_eq!(
        written.code,
        Some(0),
        "ori failed to write MIDX bitmap: {written:?}"
    );

    let actual = t.candidate("repo", &["rev-list", "--test-bitmap", "HEAD"]);
    assert_eq!(
        actual.code,
        Some(0),
        "ori failed to test MIDX bitmap: {actual:?}"
    );
    assert!(
        actual.stdout.contains("OK!"),
        "bitmap was not verified: {actual:?}"
    );

    let path = standalone_repo();
    assert!(
        git(&path, &["config", "pack.writeBitmapLookupTable", "true"])
            .status
            .success()
    );
    let written = ori(&path, &["repack", "-a", "-d", "-q", "-b"]);
    assert!(
        written.status.success(),
        "ori initial repack failed: {written:?}"
    );
    std::fs::write(path.join("file"), b"two\n").unwrap();
    assert!(git(&path, &["commit", "-qam", "two"]).status.success());
    let repacked = ori(&path, &["repack", "-q"]);
    assert!(
        repacked.status.success(),
        "ori incremental repack failed: {repacked:?}"
    );
    let preferred_pack = std::fs::read_dir(path.join(".git/objects/pack"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|candidate| {
            candidate
                .extension()
                .is_some_and(|extension| extension == "idx")
        })
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let preferred_option = format!("--preferred-pack={preferred_pack}");
    let written = ori_command(
        &path,
        &[
            "multi-pack-index",
            "write",
            "--bitmap",
            "--no-progress",
            &preferred_option,
        ],
        true,
    );
    assert!(
        written.status.success(),
        "ori MIDX write failed: {written:?}"
    );
    let loaded = git(&path, &["rev-list", "--test-bitmap", "HEAD"]);
    assert!(
        loaded.status.success(),
        "Git rejected ori's MIDX bitmap: {loaded:?}"
    );
    assert!(
        String::from_utf8_lossy(&loaded.stderr).contains("OK!"),
        "Git output: {loaded:?}"
    );
    let expected_count = git(&path, &["rev-list", "--count", "HEAD"]);
    let actual_count = ori(
        &path,
        &["rev-list", "--count", "--use-bitmap-index", "HEAD"],
    );
    assert_eq!(
        actual_count.stdout, expected_count.stdout,
        "ori failed to use an external MIDX reverse index"
    );
    std::fs::remove_dir_all(path).unwrap();
}

fn history_repo(commits: usize) -> std::path::PathBuf {
    let path = standalone_repo();
    // Background auto-maintenance would repack while the test inspects packs.
    assert!(
        git(&path, &["config", "maintenance.auto", "false"])
            .status
            .success()
    );
    for i in 0..commits {
        let dir = path.join(format!("d{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), format!("{i}\n")).unwrap();
        std::fs::write(path.join(format!("f{i}")), format!("{i}\n")).unwrap();
        assert!(git(&path, &["add", "-A"]).status.success());
        assert!(
            git(&path, &["commit", "-q", "-m", &format!("c{i}")])
                .status
                .success()
        );
    }
    path
}

fn assert_bitmap_verified(output: Output, who: &str, commit: &str) {
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("OK!"),
        "{who} could not verify the bitmap for {commit}: {output:?}"
    );
}

#[test]
fn git_reads_ori_pack_and_midx_bitmaps_for_every_commit() {
    let path = history_repo(12);
    let written = ori(&path, &["repack", "-a", "-d", "-q", "-b"]);
    assert!(written.status.success(), "ori repack failed: {written:?}");
    for commit in ["HEAD", "HEAD~3", "HEAD~7", "HEAD~12"] {
        assert_bitmap_verified(
            git(&path, &["rev-list", "--test-bitmap", commit]),
            "Git",
            commit,
        );
    }
    let clone = path.with_extension("clone");
    let cloned = git(
        &path,
        &["clone", "-q", "--no-local", ".", clone.to_str().unwrap()],
    );
    assert!(cloned.status.success(), "Git clone failed: {cloned:?}");
    std::fs::remove_dir_all(&clone).unwrap();

    for i in 0..3 {
        std::fs::write(path.join(format!("extra{i}")), b"x\n").unwrap();
        assert!(git(&path, &["add", "-A"]).status.success());
        assert!(
            git(&path, &["commit", "-q", "-m", "extra"])
                .status
                .success()
        );
        assert!(git(&path, &["repack", "-q"]).status.success());
    }
    let written = ori(
        &path,
        &["multi-pack-index", "write", "--bitmap", "--no-progress"],
    );
    assert!(written.status.success(), "ori MIDX failed: {written:?}");
    for commit in ["HEAD", "HEAD~3", "HEAD~7", "HEAD~12"] {
        assert_bitmap_verified(
            git(&path, &["rev-list", "--test-bitmap", commit]),
            "Git",
            commit,
        );
    }
    let cloned = git(
        &path,
        &["clone", "-q", "--no-local", ".", clone.to_str().unwrap()],
    );
    assert!(cloned.status.success(), "Git clone failed: {cloned:?}");
    std::fs::remove_dir_all(&clone).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn ori_reads_git_pack_and_midx_bitmaps() {
    let path = history_repo(12);
    assert!(
        git(&path, &["repack", "-a", "-d", "-q", "-b"])
            .status
            .success()
    );
    for commit in ["HEAD", "HEAD~3"] {
        assert_bitmap_verified(
            ori(&path, &["rev-list", "--test-bitmap", commit]),
            "ori",
            commit,
        );
    }
    for i in 0..3 {
        std::fs::write(path.join(format!("extra{i}")), b"x\n").unwrap();
        assert!(git(&path, &["add", "-A"]).status.success());
        assert!(
            git(&path, &["commit", "-q", "-m", "extra"])
                .status
                .success()
        );
        assert!(git(&path, &["repack", "-q"]).status.success());
    }
    assert!(
        git(
            &path,
            &["multi-pack-index", "write", "--bitmap", "--no-progress"]
        )
        .status
        .success()
    );
    assert_bitmap_verified(
        ori(&path, &["rev-list", "--test-bitmap", "HEAD"]),
        "ori",
        "HEAD",
    );
    std::fs::remove_dir_all(path).unwrap();
}

fn quiet_repo() -> Twin {
    let t = repo();
    t.fixture("repo", &["config", "maintenance.auto", "false"]);
    t
}

#[test]
fn incremental_repack_keeps_bitmaps_and_refuses_to_write_one() {
    let t = quiet_repo();
    t.fixture("repo", &["repack", "-adbq"]);
    t.write("repo/file", b"three\n");
    t.fixture("repo", &["commit", "-qam", "three"]);
    t.both("repo", &["repack", "-d", "-q"]);
    t.fixture("repo", &["rev-list", "--test-bitmap", "HEAD~1"]);

    t.write("repo/file", b"four\n");
    t.fixture("repo", &["commit", "-qam", "four"]);
    t.both("repo", &["repack", "-d", "-q", "-b"]);
    t.both("repo", &["-c", "pack.writeBitmaps=true", "repack", "-q"]);
    t.both("repo", &["repack", "-q", "-b", "--no-write-bitmap-index"]);
    t.fixture("repo", &["rev-list", "--test-bitmap", "HEAD~2"]);
}

#[test]
fn full_repack_without_bitmap_drops_the_bitmap_of_an_identical_pack() {
    let t = quiet_repo();
    t.both("repo", &["repack", "-adbq"]);
    t.both("repo", &["repack", "-adq"]);
    t.both("repo", &["rev-list", "--test-bitmap", "HEAD"]);
}

#[test]
fn full_repack_removes_multi_pack_index_of_deleted_packs() {
    let t = quiet_repo();
    t.fixture("repo", &["repack", "-adbq"]);
    t.write("repo/file", b"three\n");
    t.fixture("repo", &["commit", "-qam", "three"]);
    t.fixture("repo", &["repack", "-q"]);
    t.fixture(
        "repo",
        &["multi-pack-index", "write", "--bitmap", "--no-progress"],
    );
    t.write("repo/file", b"four\n");
    t.fixture("repo", &["commit", "-qam", "four"]);
    t.both("repo", &["repack", "-a", "-d", "-q"]);
    t.fixture("repo", &["fsck"]);
    t.both("repo", &["rev-list", "--count", "--objects", "--all"]);
}

#[test]
fn rev_list_walks_refs_to_tags_trees_and_blobs() {
    let t = quiet_repo();
    let blob = t.both_stdin("repo", &["hash-object", "-w", "--stdin"], b"tagged blob\n");
    let blob = blob.stdout.trim();
    t.fixture("repo", &["tag", "tagged-blob", blob]);
    t.fixture("repo", &["tag", "-a", "-m", "blob", "annotated-blob", blob]);
    t.fixture(
        "repo",
        &["tag", "-a", "-m", "commit", "annotated", "HEAD~1"],
    );
    t.fixture("repo", &["update-ref", "refs/tree", "HEAD~1^{tree}"]);
    for args in [
        &["rev-list", "--all"][..],
        &["log", "--oneline", "--all"],
        &["rev-list", "tagged-blob"],
        &["rev-list", "--objects", "--all"],
        &["rev-list", "--objects", "annotated-blob"],
        &["rev-list", "--objects", "--no-object-names", "annotated"],
        &["rev-list", "--objects", "tagged-blob", "HEAD"],
        &["rev-list", "--objects", "refs/tree"],
        &["rev-list", "--count", "--objects", "--all"],
    ] {
        t.both("repo", args);
    }
    t.fixture("repo", &["repack", "-adbq"]);
    for args in [
        &[
            "rev-list",
            "--use-bitmap-index",
            "--count",
            "--objects",
            "--all",
        ][..],
        &[
            "rev-list",
            "--use-bitmap-index",
            "--count",
            "--objects",
            "tagged-blob",
            "HEAD",
        ],
    ] {
        t.both("repo", args);
    }
    let args = [
        "rev-list",
        "--use-bitmap-index",
        "--objects",
        "--no-object-names",
        "tagged-blob",
        "HEAD",
    ];
    let expected = t.reference("repo", &args);
    let actual = t.candidate("repo", &args);
    let sorted = |output: &str| {
        let mut lines = output.lines().map(str::to_owned).collect::<Vec<_>>();
        lines.sort_unstable();
        lines
    };
    assert_eq!(actual.code, expected.code, "{actual:?}");
    assert_eq!(sorted(&actual.stdout), sorted(&expected.stdout));
}

#[test]
fn full_repack_keeps_multi_pack_index_when_its_packs_survive() {
    let t = quiet_repo();
    let pack_args = [
        "pack-objects",
        "--revs",
        "--all",
        "-q",
        ".git/objects/pack/pack",
    ];
    t.fixture("repo", &pack_args);
    let pack = t.reference("repo", &pack_args).stdout.trim().to_owned();
    t.write(&format!("repo/.git/objects/pack/pack-{pack}.keep"), b"");
    t.fixture("repo", &["multi-pack-index", "write", "--no-progress"]);
    t.write("repo/file", b"three\n");
    t.fixture("repo", &["commit", "-qam", "three"]);
    t.fixture("repo", &["repack", "-q"]);
    t.both("repo", &["repack", "-a", "-d", "-q"]);
    t.both("repo", &["multi-pack-index", "verify"]);
    t.fixture("repo", &["fsck"]);
}
