mod support;
use support::Twin;

fn nested_history() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.fixture("repo", &["commit", "-q", "--allow-empty", "-m", "empty"]);
    twin.fixture("repo", &["tag", "empty"]);
    for content in ["added\n", "modified\n"] {
        for path in ["file", "one/file", "one/two/file", "one/two/three/file"] {
            twin.write(&format!("repo/{path}"), content);
        }
        twin.fixture("repo", &["add", "."]);
        twin.fixture("repo", &["commit", "-q", "-m", content.trim()]);
    }
    twin
}

#[test]
fn diff_tree_max_depth_stops_at_boundary_trees() {
    let twin = nested_history();
    for depth in ["0", "1", "2", "-1"] {
        let depth = format!("--max-depth={depth}");
        twin.both("repo", &["diff-tree", &depth, "HEAD^", "HEAD"]);
        twin.both(
            "repo",
            &["diff-tree", &depth, "--name-only", "empty", "HEAD"],
        );
        twin.both(
            "repo",
            &["diff-tree", &depth, "--name-only", "HEAD", "empty"],
        );
        twin.both(
            "repo",
            &["diff-tree", &depth, "-p", "HEAD^", "HEAD", "--", "one"],
        );
    }
    for paths in [&["one"][..], &["one/two"], &["one", "one/two"]] {
        let mut args = vec![
            "diff-tree",
            "--max-depth=1",
            "--name-only",
            "HEAD^",
            "HEAD",
            "--",
        ];
        args.extend_from_slice(paths);
        twin.both("repo", &args);
    }
    twin.both(
        "repo",
        &["diff-tree", "--max-depth=0", "HEAD^", "HEAD", "--", "f*"],
    );
    twin.both("repo", &["diff-index", "--max-depth=1", "--cached", "HEAD"]);
    twin.both("repo", &["diff-files", "--max-depth=1"]);
}

#[test]
fn diff_max_depth_between_trees_and_unsupported_sides() {
    let twin = nested_history();
    twin.both(
        "repo",
        &["diff", "--max-depth=1", "--stat", "HEAD^", "HEAD"],
    );
    twin.both(
        "repo",
        &["diff", "--max-depth=0", "--name-status", "HEAD^..HEAD"],
    );
    twin.both("repo", &["diff", "--max-depth=1", "HEAD"]);
    twin.both("repo", &["diff", "--max-depth=1", "--cached"]);
    twin.both("repo", &["diff", "--max-depth=1"]);
    twin.both("repo", &["diff-tree", "--max-depth=abc", "HEAD^", "HEAD"]);
    twin.both("repo", &["diff-files", "--max-depth=-1", "--", "f*"]);
    twin.both(
        "repo",
        &["diff-index", "--max-depth=-1", "--name-only", "HEAD^"],
    );
}
