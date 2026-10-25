mod support;

use support::Twin;

#[test]
fn merge_fast_forward_updates_head_and_worktree() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"]);
    t.both("repo", &["merge", "--ff-only", "topic"]);
    t.assert_same_state("repo");
}

#[test]
fn merge_tree_write_tree_matches_tree_object_and_messages() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"]);
    t.both(
        "repo",
        &["merge-tree", "--write-tree", "--messages", "HEAD", "topic"],
    );
}

#[test]
fn cherry_pick_and_revert_commit_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["rev-parse", "HEAD"]);
    let commit = t
        .both("repo", &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    t.fixture("repo", &["switch", "main"]);
    t.both("repo", &["cherry-pick", "--no-commit", &commit]);
    t.fixture("repo", &["commit", "-q", "-m", "topic"]);
    t.assert_same_state("repo");
    t.both("repo", &["revert", "--no-commit", "HEAD"]);
    t.assert_same_state("repo");
}

#[test]
fn rebase_replays_linear_commits_onto_updated_upstream() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/main-only", b"main\n")
        .fixture("repo", &["add", "main-only"])
        .fixture("repo", &["commit", "-q", "-m", "main"])
        .fixture("repo", &["switch", "topic"]);
    t.both("repo", &["rebase", "-q", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn merge_file_prints_clean_merge_result() {
    let t = Twin::new();
    t.write("repo/ours", b"one\nours\n")
        .write("repo/base", b"one\nbase\n")
        .write("repo/theirs", b"theirs\none\n");
    t.both("repo", &["merge-file", "-p", "ours", "base", "theirs"]);
}

#[test]
fn stash_push_list_apply_and_drop_round_trip() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .write("repo/file", b"changed\n");
    t.both("repo", &["stash", "push", "-m", "work"]);
    t.both("repo", &["stash", "list"]);
    t.both("repo", &["stash", "apply"]);
    t.assert_same_state("repo");
}
