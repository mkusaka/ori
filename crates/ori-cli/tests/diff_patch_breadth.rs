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

#[test]
fn pull_from_local_repository_merges_named_branch_with_strategy() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/a", "a\n");
    twin.fixture("repo", &["add", "a"]);
    twin.fixture("repo", &["commit", "-q", "-m", "a"]);
    twin.fixture("repo", &["branch", "side"]);
    twin.fixture("repo", &["checkout", "-q", "side"]);
    twin.write("repo/b", "b\n");
    twin.fixture("repo", &["add", "b"]);
    twin.fixture("repo", &["commit", "-q", "-m", "b"]);
    twin.fixture("repo", &["checkout", "-q", "main"]);
    twin.write("repo/c", "c\n");
    twin.fixture("repo", &["add", "c"]);
    twin.fixture("repo", &["commit", "-q", "-m", "c"]);
    let env = [
        ("GIT_AUTHOR_DATE", "2006-06-26 00:04:00 +0000"),
        ("GIT_COMMITTER_DATE", "2006-06-26 00:04:00 +0000"),
    ];
    twin.both_with_env(
        "repo",
        &["pull", "-q", "-s", "ours", "--no-rebase", ".", "side"],
        &env,
    );
    twin.assert_same_state("repo");
    twin.both("repo", &["log", "-1", "--format=%H %P%n%B"]);
}

#[test]
fn update_index_remove_still_updates_present_paths() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/kept", "1\n");
    twin.fixture("repo", &["add", "kept"]);
    let blob = "100644,d00491fd7e5bb6fa28c517a0bb32b8b506539d4d,gone";
    twin.fixture("repo", &["update-index", "--add", "--cacheinfo", blob]);
    twin.write("repo/kept", "1\n2\n");
    twin.both("repo", &["update-index", "--remove", "kept", "gone"]);
    twin.assert_same_state("repo");
}

fn merged_history() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/file", "1\n2\n3\n");
    twin.fixture("repo", &["add", "file"]);
    twin.fixture("repo", &["commit", "-q", "-m", "initial"]);
    twin.fixture("repo", &["checkout", "-q", "-b", "side"]);
    twin.write("repo/file", "1\n2\n3\nside\n");
    twin.fixture("repo", &["commit", "-q", "-am", "side"]);
    twin.fixture("repo", &["checkout", "-q", "main"]);
    twin.write("repo/file", "main\n1\n2\n3\n");
    twin.fixture("repo", &["commit", "-q", "-am", "main"]);
    twin.fixture("repo", &["merge", "-q", "--no-edit", "side"]);
    twin
}

#[test]
fn log_m_follows_log_diff_merges_and_needs_a_diff_for_from_headers() {
    let twin = merged_history();
    twin.both("repo", &["log", "-m"]);
    twin.both(
        "repo",
        &["-c", "log.diffMerges=first-parent", "log", "-p", "-m"],
    );
    twin.both(
        "repo",
        &[
            "-c",
            "log.diffMerges=first-parent",
            "log",
            "-p",
            "--diff-merges=on",
        ],
    );
}

#[test]
fn diff_no_index_pairs_directory_entries_by_relative_path() {
    let twin = Twin::new();
    twin.write("left/sub", "A\nB\n");
    twin.write("left/only", "x\n");
    twin.write("right/sub", "A\nC\n");
    twin.write("same/sub", "A\nB\n");
    twin.write("same/only", "x\n");
    twin.both("", &["diff", "--no-index", "left", "right"]);
    twin.both("", &["diff", "--no-index", "--raw", "left", "right"]);
    twin.both("", &["diff", "--no-index", "left", "same"]);
}

#[test]
fn raw_blob_pair_names_the_old_path() {
    let twin = merged_history();
    twin.write("repo/other", "other\n");
    twin.fixture("repo", &["add", "other"]);
    twin.fixture("repo", &["commit", "-q", "-m", "other"]);
    twin.both("repo", &["diff", "--raw", "HEAD:file", "HEAD:other"]);
    twin.both("repo", &["diff", "--name-only", "HEAD:file", "HEAD:other"]);
}

fn merged_tree_history() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/file0", "1\n2\n");
    twin.write("repo/dir/sub", "A\nB\n");
    twin.fixture("repo", &["add", "."]);
    twin.fixture("repo", &["commit", "-q", "-m", "initial"]);
    twin.fixture("repo", &["checkout", "-q", "-b", "side"]);
    twin.write("repo/file0", "1\n2\nside\n");
    twin.write("repo/dir/sub", "A\nB\nside\n");
    twin.write("repo/file3", "new\n");
    twin.fixture("repo", &["add", "."]);
    twin.fixture("repo", &["commit", "-q", "-m", "side"]);
    twin.fixture("repo", &["checkout", "-q", "main"]);
    twin.write("repo/file0", "main\n1\n2\n");
    twin.write("repo/dir/sub", "main\nA\nB\n");
    twin.fixture("repo", &["commit", "-q", "-am", "main"]);
    twin.fixture("repo", &["merge", "-q", "--no-edit", "side"]);
    twin
}

#[test]
fn diff_tree_recursion_merges_and_output_combinations() {
    let twin = merged_tree_history();
    for args in [
        &["diff-tree", "HEAD^"][..],
        &["diff-tree", "--root", "--abbrev", "HEAD~2"],
        &["diff-tree", "-r", "HEAD~2"],
        &["diff-tree", "HEAD~2", "side", "--", "dir/sub"],
        &["diff-tree", "--name-only", "HEAD~2", "side"],
        &["diff-tree", "--stat", "HEAD~2", "side"],
        &["diff-tree", "HEAD"],
        &["diff-tree", "-m", "HEAD"],
        &["diff-tree", "-p", "-m", "HEAD"],
        &["diff-tree", "-c", "HEAD"],
        &["diff-tree", "--cc", "HEAD"],
        &["diff-tree", "-c", "--stat", "--summary", "HEAD"],
        &["diff-tree", "--cc", "--patch-with-stat", "HEAD"],
        &["diff-tree", "--patch-with-stat", "HEAD~2", "side"],
        &["diff-tree", "--patch-with-raw", "HEAD~2", "side"],
        &["diff", "--stat", "--summary", "HEAD~2", "side"],
        &["diff", "--summary", "-p", "HEAD~2", "side"],
        &["diff", "-p", "--summary", "HEAD~2", "side"],
    ] {
        twin.both("repo", args);
    }
    let ellipsis = [("GIT_PRINT_SHA1_ELLIPSIS", "yes")];
    twin.both_with_env(
        "repo",
        &["diff-tree", "-r", "--abbrev", "HEAD~2", "side"],
        &ellipsis,
    );
    twin.both_with_env("repo", &["diff-tree", "-c", "--abbrev", "HEAD"], &ellipsis);
}

#[test]
fn log_root_diff_follows_log_showroot() {
    let twin = merged_tree_history();
    twin.fixture("repo", &["config", "log.showroot", "false"]);
    twin.both("repo", &["log", "-p", "--first-parent"]);
    twin.both("repo", &["log", "--root", "--stat", "--first-parent"]);
    twin.both("repo", &["show", "--stat", "HEAD~2"]);
}

const WHITESPACE_SAMPLE: &str = "An SP in an ordinary line\tand a HT.
\tA HT (%).
 \tA SP and a HT (@%).
 \t A SP, a HT and a SP (@%).
       Seven SP.
        Eight SP (#).
       \tSeven SP and a HT (@%).
        \tEight SP and a HT (@#%).
        \t Eight SP, a HT and a SP (@#%).
                Sixteen SP (#=).
     a  Five SP, a non WS, two SP.
A line with a (!) trailing SP 
A line with a (!) trailing HT\t
";

fn whitespace_patch() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/target", "");
    twin.fixture("repo", &["add", "target"]);
    twin.write("repo/target", WHITESPACE_SAMPLE);
    twin.write("repo/patch", whitespace_patch_text());
    twin
}

fn whitespace_patch_text() -> String {
    let mut patch = String::from(
        "diff --git a/target b/target\nindex e69de29..0000000 100644\n--- a/target\n+++ b/target\n",
    );
    let lines = WHITESPACE_SAMPLE.lines().count();
    patch.push_str(&format!("@@ -0,0 +1,{lines} @@\n"));
    for line in WHITESPACE_SAMPLE.lines() {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch
}

#[test]
fn apply_reports_and_fixes_whitespace_by_rule() {
    let twin = whitespace_patch();
    for rule in [
        None,
        Some("-trailing,-space,-indent,tab"),
        Some("indent,tabwidth=16"),
        Some("trailing,space,indent,-tab"),
    ] {
        for action in ["warn", "error", "error-all", "fix", "nowarn"] {
            twin.write("repo/target", "");
            let whitespace = format!("--whitespace={action}");
            let mut args = Vec::new();
            let config;
            if let Some(rule) = rule {
                config = format!("core.whitespace={rule}");
                args.extend(["-c", config.as_str()]);
            }
            args.extend(["apply", whitespace.as_str(), "patch"]);
            twin.both("repo", &args);
            twin.assert_same_state("repo");
        }
    }
    twin.write("repo/.gitattributes", "target -whitespace\n");
    twin.write("repo/target", "");
    twin.both("repo", &["apply", "--whitespace=error-all", "patch"]);
}

#[test]
fn format_patch_keeps_index_modes_beside_a_new_file() {
    let twin = merged_tree_history();
    twin.both("repo", &["format-patch", "--stdout", "-1", "side"]);
}
