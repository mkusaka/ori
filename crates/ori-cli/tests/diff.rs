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

#[test]
fn word_diff_modes_regex_and_color_words() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one two three\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "word base"]);
    twin.write("repo/alpha.txt", "one changed three\n");
    twin.both("repo", &["diff", "--word-diff=plain"]);
    twin.both("repo", &["diff", "--word-diff=porcelain"]);
    twin.both("repo", &["diff", "--word-diff=color", "--color=always"]);
    twin.both("repo", &["diff", "--word-diff-regex=[a-z]+"]);
    twin.both("repo", &["diff", "--color-words=[a-z]+", "--color=always"]);
}

#[test]
fn diff_color_config_and_moved_lines() {
    let twin = committed_repo();
    twin.write(
        "repo/alpha.txt",
        "one\ntwo\nthis-is-a-long-line-that-moves\nbase\n",
    );
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "move base"]);
    twin.write(
        "repo/alpha.txt",
        "this-is-a-long-line-that-moves\none\ntwo\n",
    );
    twin.both("repo", &["-c", "color.diff=always", "diff"]);
    twin.both("repo", &["diff", "--color=always", "--color-moved"]);
    twin.both(
        "repo",
        &[
            "diff",
            "--color=always",
            "--color-moved=zebra",
            "--color-moved-ws=allow-indentation-change",
        ],
    );
}

#[test]
fn diff_stat_dirstat_relative_rotation_and_line_prefix() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\ntwo\nthree\nbase\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "stat base"]);
    twin.mkdir("repo/sub");
    twin.write("repo/sub/z", "before\n");
    twin.fixture("repo", &["add", "sub/z"]);
    twin.fixture("repo", &["commit", "-q", "-m", "sub base"]);
    twin.write("repo/alpha.txt", "ONE\nTWO\nTHREE\n");
    twin.write("repo/sub/z", "after\n");
    twin.both(
        "repo",
        &["diff", "--stat", "--stat-width=40", "--stat-name-width=10"],
    );
    twin.both("repo", &["diff", "--dirstat=files,0,cumulative"]);
    twin.both("repo", &["diff", "--line-prefix=| "]);
    twin.both("repo", &["diff", "--rotate-to=sub/z"]);
    twin.both("repo", &["diff", "--skip-to=alpha.txt"]);
    twin.both("repo/sub", &["diff", "--relative"]);
    twin.both("repo", &["diff", "--output=diff-output"]);
    twin.both("repo", &["hash-object", "diff-output"]);
}

#[test]
fn function_context_and_word_regex_attributes() {
    let twin = committed_repo();
    twin.write(
        "repo/alpha.txt",
        "function first() {\n  old\n}\n\nfunction second() {\n  stay\n}\n",
    );
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "function base"]);
    twin.write("repo/.gitattributes", "*.txt diff=custom\n");
    twin.fixture("repo", &["config", "diff.custom.wordRegex", "[a-z]+"]);
    twin.fixture("repo", &["config", "diff.custom.xfuncname", "^function .*"]);
    twin.write(
        "repo/alpha.txt",
        "function first() {\n  changed\n}\n\nfunction second() {\n  stay\n}\n",
    );
    twin.both("repo", &["diff", "--function-context"]);
    twin.both("repo", &["diff", "--color-words"]);
}

#[test]
fn external_diff_textconv_and_output_file() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "old text\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "text base"]);
    twin.write("repo/alpha.txt", "new text\n");
    twin.fixture("repo", &["config", "diff.external", "printf EXTERNAL"]);
    twin.both("repo", &["diff"]);
    twin.both("repo", &["diff", "--no-ext-diff"]);
    twin.fixture("repo", &["config", "--unset", "diff.external"]);
    twin.write("repo/.gitattributes", "*.txt diff=uppercase\n");
    twin.write(
        "repo/uppercase",
        "#!/bin/sh\ntr '[:lower:]' '[:upper:]' < \"$1\"\n",
    );
    twin.chmod("repo/uppercase", 0o755);
    twin.fixture(
        "repo",
        &["config", "diff.uppercase.textconv", "./uppercase"],
    );
    twin.both("repo", &["diff"]);
    twin.both("repo", &["diff", "--no-textconv"]);
}

#[test]
fn format_patch_ignores_global_color_ui() {
    let twin = committed_repo();
    twin.write("repo/alpha.txt", "one\ntwo\nchanged\n");
    twin.fixture("repo", &["add", "alpha.txt"]);
    twin.fixture("repo", &["commit", "-q", "-m", "format patch"]);
    twin.fixture("repo", &["config", "color.ui", "always"]);
    let args = ["format-patch", "--stdout", "--no-stat", "-1"];
    let expected = twin.reference("repo", &args);
    let actual = twin.candidate("repo", &args);
    assert_eq!(actual.code, expected.code);
    assert!(!expected.stdout.contains("\u{1b}["));
    assert!(!actual.stdout.contains("\u{1b}["));
}

#[test]
fn combined_diff_for_merge_commits_in_diff_log_and_show() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "-b", "main", "repo"]);
    twin.write("repo/f", "base\nleft\nright\n");
    twin.fixture("repo", &["add", "f"]);
    twin.fixture("repo", &["commit", "-q", "-m", "base"]);
    twin.fixture("repo", &["branch", "side"]);
    twin.fixture("repo", &["checkout", "-q", "side"]);
    twin.write("repo/f", "base\nside\nright\n");
    twin.fixture("repo", &["commit", "-qam", "side"]);
    twin.fixture("repo", &["checkout", "-q", "main"]);
    twin.write("repo/f", "base\nmain\nright\n");
    twin.fixture("repo", &["commit", "-qam", "main"]);
    twin.fixture(
        "repo",
        &["merge", "-q", "--no-commit", "-s", "ours", "side"],
    );
    twin.write("repo/f", "base\nresolved\nright\n");
    twin.fixture("repo", &["add", "f"]);
    twin.fixture("repo", &["commit", "-q", "-m", "merge"]);
    twin.both("repo", &["diff-tree", "--cc", "-p", "HEAD"]);
    twin.both("repo", &["show", "--cc", "--format=", "HEAD"]);
    twin.both("repo", &["log", "-1", "-c", "--format=oneline"]);
}
