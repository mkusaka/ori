mod support;
use support::Twin;

#[test]
fn restoring_a_different_source_does_not_refresh_the_index_stat_cache() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file.txt", b"one\n")
        .fixture("repo", &["add", "file.txt"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .write("repo/file.txt", b"two\n")
        .fixture("repo", &["add", "file.txt"])
        .fixture("repo", &["commit", "-q", "-m", "two"]);

    t.both_stdin(
        "repo",
        &["restore", "--pathspec-from-file=-", "--source=HEAD^"],
        b"file.txt\n",
    );
    let status = t.both("repo", &["status", "--porcelain", "--untracked-files=no"]);
    assert_eq!(status.stdout, " M file.txt\n");
    t.assert_same_state("repo");
}
