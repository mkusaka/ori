mod support;

use support::Twin;

#[test]
fn commit_creates_root_commit_and_reports_summary() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"hello\n")
        .fixture("repo", &["add", "file"]);
    t.both("repo", &["commit", "-m", "initial"]);
    t.assert_same_state("repo");
}

#[test]
fn status_porcelain_reports_staged_worktree_and_untracked_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/tracked", b"base\n")
        .fixture("repo", &["add", "tracked"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/tracked", b"worktree\n")
        .write("repo/new", b"new\n");
    t.both("repo", &["status", "--porcelain"]);
}

#[test]
fn reset_restore_and_switch_update_repository_state() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"topic\n")
        .fixture("repo", &["add", "file"]);
    t.both("repo", &["commit", "-q", "-m", "topic"]);
    t.both("repo", &["switch", "main"]);
    t.both("repo", &["restore", "--source=topic", "--worktree", "file"]);
    t.both("repo", &["reset", "--hard", "HEAD"]);
    t.assert_same_state("repo");
}

#[test]
fn amend_replaces_head_without_changing_parent() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "first"])
        .write("repo/file", b"two\n")
        .fixture("repo", &["add", "file"]);
    t.both("repo", &["commit", "--amend", "-m", "amended"]);
    t.assert_same_state("repo");
}
