mod support;

use support::Twin;

#[test]
fn bare_epoch_dates_take_the_local_zone_offset() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"]);
    t.both_with_env(
        "repo",
        &["commit", "-q", "-m", "utc"],
        &[("GIT_AUTHOR_DATE", "1112912233")],
    );
    t.both_with_env(
        "repo",
        &["commit", "-q", "--allow-empty", "-m", "zone"],
        &[
            ("GIT_AUTHOR_DATE", "1112912293"),
            ("TZ", "America/New_York"),
        ],
    );
    t.both_with_env(
        "repo",
        &["commit", "-q", "--allow-empty", "-m", "small"],
        &[("GIT_AUTHOR_DATE", "99999999")],
    );
    t.assert_same_state("repo");
}

#[test]
fn name_rev_keeps_tags_prefix_unless_tags_and_name_only() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .fixture("repo", &["tag", "A"])
        .write("repo/file", b"two\n")
        .fixture("repo", &["commit", "-q", "-am", "two"])
        .fixture("repo", &["checkout", "-q", "--detach"])
        .fixture("repo", &["branch", "-q", "-D", "main"]);
    t.both("repo", &["name-rev", "--tags", "HEAD~1"]);
    t.both("repo", &["name-rev", "--name-only", "HEAD~1"]);
    t.both("repo", &["name-rev", "--tags", "--name-only", "HEAD~1"]);
    let log = t.reference("repo", &["log", "--format=%H %s"]);
    t.both_stdin(
        "repo",
        &["name-rev", "--tags", "--annotate-stdin"],
        log.stdout.as_bytes(),
    );
}

#[test]
fn merge_resolved_to_the_head_tree_still_commits() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/lost", b"initial\n")
        .fixture("repo", &["add", "lost"])
        .fixture("repo", &["commit", "-q", "-m", "A"])
        .fixture("repo", &["branch", "other"])
        .write("repo/lost", b"second\n")
        .fixture("repo", &["commit", "-q", "-am", "B"])
        .fixture("repo", &["checkout", "-q", "other"])
        .write("repo/lost", b"")
        .fixture("repo", &["commit", "-q", "-am", "C"]);
    t.both("repo", &["merge", "-m", "merge", "main"]);
    t.write("repo/lost", b"");
    t.both("repo", &["commit", "-q", "-a", "-m", "merge"]);
    t.assert_same_state("repo");
}

#[test]
fn commit_without_message_uses_merge_msg() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "A"])
        .fixture("repo", &["checkout", "-q", "-b", "side"])
        .write("repo/other", b"side\n")
        .fixture("repo", &["add", "other"])
        .fixture("repo", &["commit", "-q", "-m", "S"])
        .fixture("repo", &["checkout", "-q", "main"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-q", "-am", "B"])
        .fixture("repo", &["merge", "-q", "--no-commit", "side"]);
    t.both("repo", &["commit", "-q"]);
    t.assert_same_state("repo");
}

#[test]
fn switch_create_on_unborn_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.both("repo", &["switch", "-c", "topic"]);
    t.both("repo", &["symbolic-ref", "HEAD"]);
}
