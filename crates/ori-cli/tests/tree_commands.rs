mod support;
use support::Twin;

fn committed_tree() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/root.txt", b"root\n");
    t.write("repo/nested/file.txt", b"nested\n");
    t.fixture("repo", &["add", "."]);
    t.fixture("repo", &["commit", "-q", "-m", "tree fixture"]);
    t
}

#[test]
fn ls_tree_default_recursive_and_custom_fields_match_git() {
    let t = committed_tree();
    t.both("repo", &["ls-tree", "HEAD"]);
    t.both("repo", &["ls-tree", "-r", "HEAD"]);
    t.both("repo", &["ls-tree", "--name-only", "-r", "HEAD"]);
}

#[test]
fn mktree_round_trips_ls_tree_input() {
    let t = committed_tree();
    let listing = t.both("repo", &["ls-tree", "HEAD"]);
    t.both_stdin("repo", &["mktree"], listing.stdout.as_bytes());
    let mut reversed = listing.stdout.lines().rev().collect::<Vec<_>>().join("\n");
    reversed.push('\n');
    t.both_stdin("repo", &["mktree"], reversed.as_bytes());
}

#[test]
fn commit_tree_creates_a_commit_with_requested_parent_and_message() {
    let t = committed_tree();
    let tree = t.both("repo", &["rev-parse", "HEAD^{tree}"]);
    let head = t.both("repo", &["rev-parse", "HEAD"]);
    t.both(
        "repo",
        &[
            "commit-tree",
            tree.stdout.trim(),
            "-p",
            head.stdout.trim(),
            "-m",
            "child",
        ],
    );
}

#[test]
fn merge_base_rev_list_and_log_walk_commit_history() {
    let t = committed_tree();
    t.fixture("repo", &["branch", "feature"]);
    t.write("repo/main.txt", b"main\n");
    t.fixture("repo", &["add", "main.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "main tip"]);
    t.both("repo", &["rev-list", "main", "--", "main.txt"]);
    t.fixture("repo", &["checkout", "-q", "feature"]);
    t.write("repo/feature.txt", b"feature\n");
    t.fixture("repo", &["add", "feature.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "feature tip"]);
    t.both("repo", &["merge-base", "main", "feature"]);
    t.both("repo", &["merge-base", "--fork-point", "main", "feature"]);
    t.both("repo", &["rev-list", "--count", "main"]);
    t.both("repo", &["rev-list", "--branches"]);
    t.both("repo", &["rev-list", "--branches=feature*"]);
    t.both("repo", &["rev-list", "--max-parents=1", "main"]);
    t.both("repo", &["rev-list", "--max-count=1", "main"]);
    t.both("repo", &["rev-list", "--objects", "main"]);
    t.both("repo", &["log", "--oneline", "main"]);
    t.both("repo", &["log", "--format=%s", "main"]);
    t.both("repo", &["rev-list", "--left-right", "main...feature"]);
    t.fixture("repo", &["checkout", "-q", "main"]);
    t.fixture(
        "repo",
        &["merge", "--no-ff", "-q", "feature", "-m", "merge"],
    );
    t.both("repo", &["rev-list", "main..HEAD"]);
    t.both("repo", &["rev-list", "--boundary", "main..HEAD"]);
    t.both("repo", &["rev-list", "--ancestry-path", "main..HEAD"]);
    t.both("repo", &["rev-list", "HEAD^@"]);
    t.both("repo", &["rev-list", "HEAD^!"]);
    t.both("repo", &["rev-list", "HEAD^-"]);
}

#[test]
fn mktag_writes_a_valid_annotated_tag_object() {
    let t = committed_tree();
    let commit = t.both("repo", &["rev-parse", "HEAD"]);
    let body = format!(
        "object {}\ntype commit\ntag annotated\ntagger A U Thor <author@example.com> 1112911993 -0700\n\ntag message\n",
        commit.stdout.trim()
    );
    t.both_stdin("repo", &["mktag"], body.as_bytes());
}
