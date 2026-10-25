mod support;

use support::Twin;

fn committed_repo(twin: &Twin) {
    twin.fixture("", &["init", "-q"])
        .write("top.txt", b"top\n")
        .write("a/one.txt", b"one\n")
        .write("a/deep/two.txt", b"two\n")
        .write("b/three.txt", b"three\n");
    twin.both("", &["add", "."]);
    twin.both("", &["commit", "-qm", "initial"]);
}

#[test]
fn worktree_add_list_lock_remove_and_repair() {
    let twin = Twin::new();
    committed_repo(&twin);

    twin.both(
        "",
        &["worktree", "add", "--quiet", "--detach", "linked", "HEAD"],
    );
    twin.both("", &["worktree", "list", "--porcelain"]);
    twin.both("", &["worktree", "lock", "linked", "--reason", "offline"]);
    twin.both("", &["worktree", "list", "--verbose"]);
    twin.both("", &["worktree", "list", "--porcelain"]);
    twin.both("", &["worktree", "unlock", "linked"]);
    twin.both("", &["worktree", "repair", "linked"]);
    twin.both("", &["worktree", "remove", "linked"]);
    twin.both("", &["worktree", "prune", "--verbose"]);
    twin.assert_same_state("");
}

#[test]
fn worktree_branch_creation_and_sparse_checkout_are_per_worktree() {
    let twin = Twin::new();
    committed_repo(&twin);

    twin.both(
        "",
        &[
            "worktree", "add", "--quiet", "-b", "topic", "linked", "HEAD",
        ],
    );
    twin.both("linked", &["sparse-checkout", "init", "--cone"]);
    twin.both("linked", &["sparse-checkout", "set", "a"]);
    twin.both("linked", &["sparse-checkout", "list"]);
    twin.both("linked", &["status", "--short"]);
    twin.both("", &["sparse-checkout", "list"]);
    twin.both("linked", &["sparse-checkout", "add", "b"]);
    twin.both("linked", &["sparse-checkout", "list"]);
    twin.both("linked", &["sparse-checkout", "disable"]);
    twin.both("linked", &["sparse-checkout", "list"]);
    twin.both("", &["worktree", "remove", "-f", "linked"]);
    twin.assert_same_state("");
}

#[test]
fn sparse_index_expands_for_plumbing_and_preserves_the_tree() {
    let twin = Twin::new();
    committed_repo(&twin);

    twin.both("", &["sparse-checkout", "init", "--cone", "--sparse-index"]);
    twin.both(
        "",
        &["sparse-checkout", "set", "--cone", "--sparse-index", "a"],
    );
    twin.both("", &["ls-files", "--sparse"]);
    twin.both("", &["ls-files"]);
    twin.both("", &["status", "--short"]);
    twin.both("", &["write-tree"]);
    twin.both("", &["checkout-index", "-a", "-f"]);
    twin.both("", &["sparse-checkout", "disable"]);
    twin.assert_same_state("");
}

#[test]
fn sparse_clean_reports_and_removes_only_out_of_cone_untracked_files() {
    let twin = Twin::new();
    committed_repo(&twin);

    twin.both("", &["sparse-checkout", "init", "--cone"]);
    twin.both("", &["sparse-checkout", "set", "a/deep"]);
    twin.write("b/extra/untracked.txt", b"b\n");
    twin.write("c/other/untracked.txt", b"c\n");
    twin.both("", &["sparse-checkout", "clean", "--dry-run"]);
    twin.both("", &["sparse-checkout", "clean", "--dry-run", "--verbose"]);
    twin.both("", &["sparse-checkout", "clean", "--force"]);
    twin.assert_same_state("");
}

#[test]
fn sparse_checkout_non_cone_skip_worktree_and_checkout_respect_sparse_paths() {
    let twin = Twin::new();
    committed_repo(&twin);

    twin.both("", &["sparse-checkout", "init", "--no-cone"]);
    twin.both("", &["sparse-checkout", "set", "--no-cone", "/a/*"]);
    twin.both("", &["sparse-checkout", "list"]);
    twin.both("", &["ls-files", "-t"]);
    twin.both("", &["status", "--short"]);
    twin.both("", &["sparse-checkout", "check-rules"]);
    twin.both("", &["sparse-checkout", "disable"]);
    twin.both("", &["status", "--short"]);
    twin.assert_same_state("");
}
