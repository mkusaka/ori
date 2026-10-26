mod support;

use ori_core::hash::HashKind;
use ori_core::object::{GitObject, ObjectKind};
use support::Twin;

#[test]
fn index_info_accepts_explicit_object_types() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    let oid = GitObject {
        kind: ObjectKind::Blob,
        data: b"missing object\n".to_vec(),
    }
    .oid(HashKind::Sha1)
    .to_hex();
    let record = format!("100644 blob {oid}\tmissing-file\n");
    t.both_stdin("repo", &["update-index", "--index-info"], record.as_bytes());
}

#[test]
fn update_index_requires_add_for_new_paths() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/new-file", b"");
    t.both("repo", &["update-index", "new-file"]);
}

#[test]
fn init_branch_can_be_renamed_before_first_commit() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "initial", "repo"]);
    t.both("repo", &["branch", "-m", "renamed"]);
    t.both("repo", &["symbolic-ref", "--short", "HEAD"]);
}

#[test]
fn diff_does_not_reject_safecrlf_conversion_of_worktree_content() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "core.autocrlf", "input"])
        .write("repo/tracked.txt", b"first\nsecond\n");
    t.fixture("repo", &["add", "tracked.txt"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["config", "core.safecrlf", "true"])
        .write("repo/tracked.txt", b"first\nsecond\r\n");

    t.both("repo", &["diff", "HEAD"]);
}

#[test]
fn rev_list_topo_order_keeps_each_head_chain_together() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n");
    t.fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "a"])
        .fixture("repo", &["checkout", "-q", "a"])
        .write("repo/a", b"a1\n")
        .fixture("repo", &["add", "a"])
        .fixture("repo", &["commit", "-q", "-m", "a1"])
        .fixture("repo", &["branch", "a1"])
        .write("repo/a", b"a2\n")
        .fixture("repo", &["add", "a"])
        .fixture("repo", &["commit", "-q", "-m", "a2"])
        .fixture("repo", &["branch", "a2"])
        .fixture("repo", &["checkout", "-q", "main"])
        .fixture("repo", &["branch", "b"])
        .fixture("repo", &["checkout", "-q", "b"])
        .write("repo/b", b"b1\n")
        .fixture("repo", &["add", "b"])
        .fixture("repo", &["commit", "-q", "-m", "b1"])
        .fixture("repo", &["branch", "b1"])
        .write("repo/b", b"b2\n")
        .fixture("repo", &["add", "b"])
        .fixture("repo", &["commit", "-q", "-m", "b2"])
        .fixture("repo", &["branch", "b2"])
        .fixture("repo", &["checkout", "-q", "main"])
        .fixture("repo", &["branch", "c"])
        .fixture("repo", &["checkout", "-q", "c"])
        .write("repo/c", b"c1\n")
        .fixture("repo", &["add", "c"])
        .fixture("repo", &["commit", "-q", "-m", "c1"])
        .fixture("repo", &["branch", "c1"])
        .write("repo/c", b"c2\n")
        .fixture("repo", &["add", "c"])
        .fixture("repo", &["commit", "-q", "-m", "c2"])
        .fixture("repo", &["branch", "c2"])
        .fixture("repo", &["checkout", "-q", "a2"])
        .fixture("repo", &["merge", "-q", "--no-edit", "b2"])
        .fixture("repo", &["merge", "-q", "--no-edit", "c2"]);

    t.both("repo", &["rev-list", "--topo-order", "HEAD"]);
}

#[test]
fn diff_accepts_a_range_of_blob_paths_from_a_tree() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/one", b"one\n")
        .write("repo/two", b"two\n")
        .chmod("repo/two", 0o755);
    t.fixture("repo", &["add", "one", "two"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);

    t.both("repo", &["diff", "HEAD:one..HEAD:two"]);
}

#[test]
fn blame_honors_disabled_indent_heuristic_for_ambiguous_lines() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/spaces.txt", b"1\n2\na\n\nb\n3\n4\n");
    t.fixture("repo", &["add", "spaces.txt"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["branch", "old"])
        .write("repo/spaces.txt", b"1\n2\na\n\nb\na\n\nb\n3\n4\n")
        .fixture("repo", &["add", "spaces.txt"])
        .fixture("repo", &["commit", "-q", "-m", "insert duplicate block"])
        .fixture("repo", &["branch", "new"])
        .fixture("repo", &["config", "diff.indentHeuristic", "false"]);

    t.both("repo", &["blame", "old..new", "--", "spaces.txt"]);
}

#[test]
fn safecrlf_rejects_irreversible_autocrlf_conversions() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "core.autocrlf", "input"])
        .fixture("repo", &["config", "core.safecrlf", "true"])
        .write("repo/input-crlf.txt", b"first\r\nsecond\r\n")
        .write("repo/input-mixed.txt", b"first\nsecond\r\n")
        .write("repo/true-lf.txt", b"first\nsecond\n")
        .write("repo/true-mixed.txt", b"first\nsecond\r\n");
    t.both("repo", &["add", "input-crlf.txt"]);
    t.both("repo", &["add", "input-mixed.txt"]);
    t.fixture("repo", &["config", "core.autocrlf", "true"]);
    t.both("repo", &["add", "true-lf.txt"]);
    t.both("repo", &["add", "true-mixed.txt"]);
}

#[test]
fn discovery_inside_git_directory_treats_repository_as_bare() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo/.git", &["status"]);
}

#[test]
fn git_dir_from_inside_object_store_is_absolute() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo/.git/objects", &["rev-parse", "--git-dir"]);
}

#[test]
fn cached_gitlink_changes_are_detected_by_diff() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .mkdir("repo/sub1")
        .mkdir("repo/sub2")
        .fixture("repo/sub1", &["init", "-q"])
        .fixture("repo/sub2", &["init", "-q"])
        .write("repo/sub1/Makefile", b"all:\n\ttrue\n")
        .write("repo/sub2/Makefile", b"all:\n\ttrue\n");
    t.fixture("repo/sub1", &["add", "Makefile"])
        .fixture("repo/sub1", &["commit", "-q", "-m", "subproject 1"])
        .fixture("repo/sub2", &["add", "Makefile"])
        .fixture("repo/sub2", &["commit", "-q", "-m", "subproject 2"])
        .fixture("repo", &["update-index", "--add", "sub1"])
        .fixture("repo", &["add", "sub2"])
        .fixture("repo", &["commit", "-q", "-m", "subprojects added"])
        .fixture("repo", &["branch", "save", "HEAD"])
        .write("repo/sub1/Makefile", b"all:\n\ttrue\n# changed\n")
        .fixture("repo/sub1", &["commit", "-qam", "make all"]);
    let worktree_diff = t.both("repo", &["diff-files", "--exit-code"]);
    assert_eq!(worktree_diff.code, Some(1));
    assert_eq!(
        t.both("repo", &["commit", "-qam", "sub1 changed"]).code,
        Some(0)
    );
    let index_diff = t.both(
        "repo",
        &[
            "diff-index",
            "--exit-code",
            "--cached",
            "save",
            "--",
            "sub1",
        ],
    );
    assert_eq!(index_diff.code, Some(1));
    let tree_diff = t.both(
        "repo",
        &["diff-tree", "--exit-code", "HEAD^", "HEAD", "--", "sub1"],
    );
    assert_eq!(tree_diff.code, Some(1));
}

#[test]
fn word_diff_accepts_builtin_userdiff_patterns() {
    let t = Twin::new();
    t.write(".gitattributes", b"*.py diff=python\n")
        .write("A.py", b"before\n")
        .write("B.py", b"after\n");
    t.both("", &["diff", "--no-index", "--word-diff", "A.py", "B.py"]);
}

#[test]
fn forced_checkout_clears_interrupted_cherry_pick_state() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["branch", "initial"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .write("repo/file", b"picked\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "picked"])
        .fixture("repo", &["branch", "picked"])
        .fixture("repo", &["config", "advice.mergeConflict", "false"])
        .fixture("repo", &["checkout", "-q", "initial"]);

    t.both("repo", &["cherry-pick", "picked"]);
    t.both("repo", &["checkout", "-q", "-f", "initial"]);
    t.both("repo", &["cherry-pick", "picked"]);
}

#[test]
fn merge_rejects_incompatible_squash_options() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "side"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-qam", "main"])
        .fixture("repo", &["switch", "-q", "side"])
        .write("repo/file", b"side\n")
        .fixture("repo", &["commit", "-qam", "side"])
        .fixture("repo", &["switch", "-q", "main"]);

    t.both("repo", &["merge", "--squash", "--no-ff", "side"]);
    t.both("repo", &["merge", "--no-ff", "--squash", "side"]);
    t.both("repo", &["merge", "--squash", "--commit", "side"]);
    t.both("repo", &["merge", "--commit", "--squash", "side"]);
}

#[test]
fn merge_tree_quiet_suppresses_conflicted_tree_output() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-q", "-c", "side"])
        .write("repo/file", b"side\n")
        .fixture("repo", &["commit", "-qam", "side"])
        .fixture("repo", &["switch", "-q", "main"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-qam", "main"]);

    t.fixture("repo", &["gc", "--quiet"]);
    let objects_before = t.both("repo", &["count-objects"]).stdout;
    let result = t.both(
        "repo",
        &["merge-tree", "--write-tree", "--quiet", "main", "side"],
    );
    assert_eq!(result.code, Some(1));
    assert!(result.stdout.is_empty());
    assert_eq!(t.both("repo", &["count-objects"]).stdout, objects_before);
}

#[test]
fn merge_tree_quiet_conflict_writes_no_loose_objects_after_gc() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/numbers", b"1\n2\n3\n4\n5\n")
        .write("repo/greeting", b"hello\n")
        .write("repo/whatever", b"foo\n")
        .fixture("repo", &["add", "numbers", "greeting", "whatever"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["branch", "side1"])
        .fixture("repo", &["branch", "side2"])
        .fixture("repo", &["branch", "side3"])
        .fixture("repo", &["branch", "side4"])
        .fixture("repo", &["checkout", "-q", "side1"])
        .write("repo/numbers", b"1\n2\n3\n4\n5\n6\n")
        .write("repo/greeting", b"hi\n")
        .write("repo/whatever", b"bar\n")
        .fixture("repo", &["add", "numbers", "greeting", "whatever"])
        .fixture("repo", &["commit", "-q", "-m", "modify-stuff"])
        .fixture("repo", &["checkout", "-q", "side2"])
        .write("repo/numbers", b"0\n1\n2\n3\n4\n5\n")
        .write("repo/greeting", b"yo\n")
        .fixture("repo", &["rm", "whatever"])
        .mkdir("repo/whatever")
        .write("repo/whatever/empty", b"")
        .fixture("repo", &["add", "numbers", "greeting", "whatever/empty"])
        .fixture("repo", &["commit", "-q", "-m", "other-modifications"])
        .fixture("repo", &["checkout", "-q", "side3"])
        .fixture("repo", &["mv", "numbers", "sequence"])
        .fixture("repo", &["commit", "-q", "-m", "rename-numbers"])
        .fixture("repo", &["checkout", "-q", "side4"])
        .write("repo/numbers", b"0\n1\n2\n3\n4\n5\n")
        .write("repo/greeting", b"yo\n")
        .fixture("repo", &["add", "numbers", "greeting"])
        .fixture(
            "repo",
            &["commit", "-q", "-m", "other-content-modifications"],
        )
        .fixture("repo", &["switch", "--orphan", "unrelated"])
        .write("repo/something-else", b"")
        .fixture("repo", &["add", "something-else"])
        .fixture("repo", &["commit", "-q", "-m", "first-commit"]);

    t.both(
        "repo",
        &["merge-tree", "--write-tree", "--quiet", "side1", "side3"],
    );
    t.both("repo", &["merge-tree", "--write-tree", "side1", "side3"]);
    t.both("repo", &["gc"]);
    let objects_before = t.both("repo", &["count-objects"]);
    assert_eq!(objects_before.stdout, "0 objects, 0 kilobytes\n");

    let merge = t.both(
        "repo",
        &["merge-tree", "--write-tree", "--quiet", "side1", "side2"],
    );
    assert_eq!(merge.code, Some(1));
    assert!(merge.stdout.is_empty());
    assert_eq!(t.both("repo", &["count-objects"]), objects_before);
}

#[test]
fn reset_clears_cherry_pick_head() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "base"])
        .write("repo/file", b"picked\n")
        .fixture("repo", &["commit", "-qam", "picked"])
        .fixture("repo", &["branch", "picked"])
        .fixture("repo", &["checkout", "-q", "base"])
        .write("repo/file", b"other\n")
        .fixture("repo", &["commit", "-qam", "other"])
        .fixture("repo", &["branch", "other"])
        .fixture("repo", &["config", "advice.mergeConflict", "false"])
        .fixture("repo", &["checkout", "-q", "other"]);

    t.both("repo", &["cherry-pick", "picked"]);
    t.both("repo", &["reset", "--quiet"]);
    t.both(
        "repo",
        &["rev-parse", "--verify", "--quiet", "CHERRY_PICK_HEAD"],
    );
}

#[test]
fn cherry_pick_no_commit_does_not_leave_cherry_pick_head() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "base"])
        .write("repo/file", b"picked\n")
        .fixture("repo", &["commit", "-qam", "picked"])
        .fixture("repo", &["branch", "picked"])
        .fixture("repo", &["checkout", "-q", "base"]);

    t.both("repo", &["cherry-pick", "--no-commit", "picked"]);
    t.both(
        "repo",
        &["rev-parse", "--verify", "--quiet", "CHERRY_PICK_HEAD"],
    );
}

#[test]
fn interactive_rebase_empty_todo_fails_without_losing_worktree_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/file", b"later\n")
        .fixture("repo", &["commit", "-qam", "later"])
        .write("repo/editor.sh", b"#!/bin/sh\n: > \"$1\"\n")
        .chmod("repo/editor.sh", 0o755)
        .fixture("repo", &["config", "sequence.editor", "./editor.sh"])
        .write("repo/file", b"uncommitted\n");

    t.both("repo", &["rebase", "-i", "--autostash", "HEAD^"]);
    t.both("repo", &["status", "--short"]);
}

#[test]
fn interactive_rebase_editor_failure_preserves_worktree_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/file", b"later\n")
        .fixture("repo", &["commit", "-qam", "later"])
        .fixture("repo", &["config", "sequence.editor", "false"])
        .write("repo/file", b"uncommitted\n");

    t.both("repo", &["rebase", "-i", "--autostash", "HEAD^"]);
    t.both("repo", &["status", "--short"]);
}

#[test]
fn diff_rejects_invalid_inter_hunk_context_configuration() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "diff.interHunkContext", "invalid"]);
    t.both("repo", &["diff"]);
}

#[test]
fn quiet_diff_reports_unmerged_index_entries_as_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    let blobs = [b"base\n".as_slice(), b"ours\n", b"theirs\n"].map(|data| {
        GitObject {
            kind: ObjectKind::Blob,
            data: data.to_vec(),
        }
        .oid(HashKind::Sha1)
        .to_hex()
    });
    let records = format!(
        "100644 {} 1\tconflict\n100644 {} 2\tconflict\n100644 {} 3\tconflict\n",
        blobs[0], blobs[1], blobs[2]
    );
    t.both_stdin(
        "repo",
        &["update-index", "--index-info"],
        records.as_bytes(),
    );
    t.both("repo", &["diff", "--cached", "--quiet"]);
    t.both(
        "repo",
        &["diff", "--cached", "--quiet", "--ignore-all-space"],
    );
}

#[test]
fn minimal_no_index_diff_uses_minimal_algorithm() {
    let t = Twin::new();
    t.write("pre", b"x\nx\nx\nx\n")
        .write("post", b"x\nx\nx\nA\nB\nC\nD\nx\nE\nF\nG\n");
    t.both("", &["diff", "--no-index", "--minimal", "pre", "post"]);
}

#[test]
fn pretty_aliases_reject_unknown_targets_and_loops() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "first"])
        .fixture(
            "repo",
            &["config", "pretty.bad", "format-that-will-never-exist"],
        );
    t.both("repo", &["log", "--pretty=bad"]);
    t.fixture("repo", &["config", "pretty.loop-one", "loop-two"])
        .fixture("repo", &["config", "pretty.loop-two", "loop-one"]);
    t.both("repo", &["log", "--pretty=loop-one"]);
}

#[test]
fn checkout_pathspec_file_nul_rejects_quoted_paths() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/fileA.t", b"first\n")
        .fixture("repo", &["add", "fileA.t"])
        .fixture("repo", &["commit", "-q", "-m", "first"])
        .write("repo/fileA.t", b"second\n")
        .fixture("repo", &["add", "fileA.t"])
        .fixture("repo", &["commit", "-q", "-m", "second"])
        .write("repo/list", b"\"file\\101.t\"\n");
    t.both(
        "repo",
        &[
            "checkout",
            "--pathspec-from-file=list",
            "--pathspec-file-nul",
            "HEAD^1",
        ],
    );
}

#[test]
fn pack_refs_preserves_headerless_existing_refs_when_pruning() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/file", b"contents\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["branch", "other"])
        .fixture("repo", &["pack-refs", "--all", "--prune"]);
    let oid = t
        .both("repo", &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    let branch = t
        .both("repo", &["symbolic-ref", "--short", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    t.write(
        "repo/.git/packed-refs",
        format!("{oid} refs/heads/{branch}\n{oid} refs/heads/other\n"),
    );
    t.both("repo", &["pack-refs", "--all", "--prune"]);
    t.both("repo", &["update-ref", "-d", "refs/heads/other"]);
    let main_ref = format!("refs/heads/{branch}");
    t.both("repo", &["rev-parse", &main_ref]);
}

#[test]
fn checkout_head_does_not_detach_or_report_a_switch_in_a_superproject() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .mkdir("repo/submodule")
        .fixture("repo/submodule", &["init", "-q", "-b", "main"])
        .write("repo/submodule/file", b"first\n")
        .fixture("repo/submodule", &["add", "file"])
        .fixture("repo/submodule", &["commit", "-q", "-m", "first"])
        .fixture("repo", &["add", "submodule"])
        .fixture("repo", &["commit", "-q", "-m", "superproject"])
        .fixture("repo", &["config", "diff.ignoreSubmodules", "none"])
        .fixture(
            "repo",
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.submodule.path",
                "submodule",
            ],
        )
        .fixture(
            "repo",
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.submodule.ignore",
                "untracked",
            ],
        )
        .write("repo/submodule/untracked", b"untracked\n");

    t.both("repo", &["checkout", "HEAD"]);
    t.both("repo", &["symbolic-ref", "HEAD"]);
}

#[test]
fn checkout_prefers_a_local_branch_over_a_same_named_tag() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "side"])
        .write("repo/side", b"side\n")
        .fixture("repo", &["add", "side"])
        .fixture("repo", &["commit", "-q", "-m", "side"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["tag", "both", "side"])
        .fixture("repo", &["branch", "both", "main"]);

    t.both("repo", &["checkout", "both"]);
    assert_eq!(
        t.both("repo", &["symbolic-ref", "HEAD"]).stdout.trim(),
        "refs/heads/both"
    );
}

#[test]
fn switch_requires_detach_for_a_commit_expression_even_when_advice_is_disabled() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"contents\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);

    t.both("repo", &["switch", "main^{commit}"]);
    t.fixture("repo", &["config", "advice.suggestDetachingHead", "false"]);
    t.both("repo", &["switch", "main^{commit}"]);
}

#[test]
fn orphan_switch_with_discard_changes_clears_the_index() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/tracked", b"tracked\n")
        .fixture("repo", &["add", "tracked"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/untracked", b"untracked\n");

    t.both(
        "repo",
        &["switch", "--discard-changes", "--orphan", "orphan"],
    );
    assert_eq!(t.both("repo", &["ls-files"]).stdout, "");
}

#[test]
fn merge_rejects_an_incompatible_configured_octopus_strategy() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "c2"])
        .fixture("repo", &["branch", "c3"])
        .fixture("repo", &["switch", "c2"])
        .write("repo/c2", b"c2\n")
        .fixture("repo", &["add", "c2"])
        .fixture("repo", &["commit", "-q", "-m", "c2"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["switch", "c3"])
        .write("repo/c3", b"c3\n")
        .fixture("repo", &["add", "c3"])
        .fixture("repo", &["commit", "-q", "-m", "c3"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["config", "pull.octopus", "recursive"]);

    let original_head = t.both("repo", &["rev-parse", "HEAD"]).stdout;
    let outcome = t.both("repo", &["merge", "c2", "c3"]);
    assert_eq!(outcome.code, Some(2));
    assert_eq!(t.both("repo", &["rev-parse", "HEAD"]).stdout, original_head);
    t.assert_same_state("repo");
}
