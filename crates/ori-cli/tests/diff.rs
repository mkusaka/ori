mod support;
use ori_core::hash::HashKind;
use ori_core::object::typed::{Tree, TreeEntry};
use ori_core::object::{GitObject, ObjectKind};
use support::Twin;

fn committed_repo() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/alpha.txt", "one\ntwo\nthree\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "initial"]);
    twin
}

#[test]
fn worktree_patch_and_exit_code() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\nchanged\nthree\n");
    twin.both("repo", &["diff"]);
    twin.both("repo", &["diff", "--exit-code"]);
    twin.both("repo", &["diff", "--quiet"]);
}

#[test]
fn staged_tree_diff_formats_and_pathspec() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\nstaged\nthree\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.both("repo", &["diff", "--cached"]);
    twin.both("repo", &["diff", "--cached", "--name-status"]);
    twin.both("repo", &["diff", "--cached", "--raw", "--", "alpha.txt"]);
}

#[test]
fn diff_index_and_diff_tree_commands() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\nchanged\nthree\n");
    twin.both("repo", &["diff-files"]);
    twin.both("repo", &["diff-index", "HEAD"]);
    twin.both("repo", &["diff-tree", "--root", "-r", "HEAD"]);
}

#[test]
fn diff_two_dot_revision_range() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\nchanged\nthree\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "update"]);
    twin.both("repo", &["diff", "HEAD~1..HEAD", "--stat"]);
}

#[test]
fn diff_no_index_compares_files() {
    let twin = committed_repo();
    twin.write("repo/left", "before\n");
    twin.write("repo/right", "after\n");
    twin.both("repo", &["diff", "--no-index", "left", "right"]);
}

#[test]
fn diff_rename_detection_and_stat_formats() {
    let twin = committed_repo();
    twin.fixture("repo", &["mv", "alpha.txt", "renamed.txt"]);
    twin.both("repo", &["diff", "--cached", "-M", "--summary"]);
    twin.both("repo", &["diff", "--cached", "-M", "--stat"]);
    twin.both("repo", &["diff", "--cached", "-M", "--numstat"]);
}

#[test]
fn copy_detection_uses_unchanged_index_sources() {
    let twin = committed_repo();
    twin.write("repo/copy.txt", "one\ntwo\nthree\n");
    twin.fixture("repo", &["add", "copy.txt"]);
    twin.both(
        "repo",
        &["diff-index", "-C", "--find-copies-harder", "HEAD"],
    );
    twin.both(
        "repo",
        &[
            "diff-index",
            "-C",
            "--find-copies-harder",
            "--cached",
            "HEAD",
        ],
    );
    twin.both(
        "repo",
        &["diff", "--cached", "--find-copies-harder", "HEAD"],
    );
    twin.both(
        "repo",
        &[
            "diff",
            "--quiet",
            "--cached",
            "--find-copies-harder",
            "HEAD",
        ],
    );
}

#[test]
fn quiet_copy_detection_from_unborn_tree() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/source", "payload\n");
    twin.fixture("repo", &["add", "source"]);
    let blob = GitObject {
        kind: ObjectKind::Blob,
        data: b"payload\n".to_vec(),
    }
    .oid(HashKind::Sha1);
    let tree = Tree {
        entries: vec![TreeEntry {
            mode: 0o100644,
            name: b"source".to_vec(),
            oid: blob,
        }],
    }
    .into_object(HashKind::Sha1)
    .unwrap()
    .oid(HashKind::Sha1);
    twin.write("repo/copy", "payload\n");
    twin.fixture("repo", &["add", "copy"]);
    twin.both(
        "repo",
        &[
            "diff",
            "--quiet",
            "--cached",
            "--find-copies-harder",
            &tree.to_hex(),
        ],
    );
}

#[test]
fn log_patch_and_stat_output() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\nchanged\nthree\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "update"]);
    twin.both("repo", &["log", "-1", "-p"]);
    twin.both("repo", &["show", "--stat", "--format=oneline", "HEAD"]);
}
