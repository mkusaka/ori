mod support;

use support::Twin;

#[test]
fn checkout_dash_restores_the_previous_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["tag", "-a", "-m", "release", "release"])
        .write("repo/file", b"second\n")
        .fixture("repo", &["commit", "-qam", "second"]);

    let expected = t.reference("repo", &["checkout", "release"]);
    let actual = t.candidate("repo", &["checkout", "release"]);
    assert_eq!(actual.code, expected.code);
    let expected = t.reference("repo", &["checkout", "-"]);
    let actual = t.candidate("repo", &["checkout", "-"]);
    assert_eq!(actual.code, expected.code);
    let branch = t.both("repo", &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(branch.stdout.trim(), "main");
}

#[test]
fn fast_forward_rebase_updates_a_branch_with_config_only_enabled() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["branch", "side"])
        .write("repo/file", b"updated\n")
        .fixture("repo", &["commit", "-qam", "main update"])
        .fixture("repo", &["checkout", "-q", "side"])
        .fixture("repo", &["config", "user.useConfigOnly", "true"]);

    let expected = t.reference("repo", &["rebase", "main"]);
    let actual = t.candidate("repo", &["rebase", "main"]);
    assert_eq!(actual.code, expected.code, "{actual:?}");
    t.assert_same_state("repo");
}

#[test]
fn checkout_from_an_unborn_orphan_branch_restores_an_existing_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);

    let expected = t.reference("repo", &["checkout", "--orphan", "unborn"]);
    let actual = t.candidate("repo", &["checkout", "--orphan", "unborn"]);
    assert_eq!(actual.code, expected.code);
    let expected = t.reference("repo", &["commit", "-q", "-m", "orphan"]);
    let actual = t.candidate("repo", &["commit", "-q", "-m", "orphan"]);
    assert_eq!(actual.code, expected.code, "{actual:?}");
    let expected = t.reference("repo", &["checkout", "main"]);
    let actual = t.candidate("repo", &["checkout", "main"]);
    assert_eq!(actual.code, expected.code);
    let branch = t.candidate("repo", &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(branch.stdout.trim(), "main", "{branch:?}");
}

#[test]
fn orphan_checkout_reports_sparse_skip_worktree_modes_consistently() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/root", b"root\n")
        .write("repo/outside/file", b"outside\n")
        .write("repo/deep/file", b"inside\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["sparse-checkout", "init", "--cone"])
        .fixture("repo", &["sparse-checkout", "set", "deep"])
        .fixture("repo", &["checkout", "--orphan", "orphan"]);

    t.both("repo", &["status", "--porcelain=v2"]);
}

#[test]
fn switch_to_an_orphan_branch_clears_the_index() {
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
    t.assert_same_state("repo");
}

#[test]
fn returning_to_a_branch_from_an_unborn_branch_preserves_matching_index_entries() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["config", "branch.autosetupmerge", "always"]);

    t.both("repo", &["checkout", "--orphan", "orphan"]);
    t.both("repo", &["checkout", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn repeated_orphan_checkout_keeps_the_existing_branch_checkoutable() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/foo", b"Initial\n")
        .fixture("repo", &["add", "foo"])
        .fixture("repo", &["commit", "-q", "-m", "First Commit"])
        .write("repo/foo", b"Initial\nState 1\n")
        .fixture("repo", &["add", "foo"])
        .fixture("repo", &["commit", "-q", "-m", "Second Commit"]);

    t.both("repo", &["checkout", "--orphan", "alpha"]);
    t.fixture("repo", &["commit", "-q", "-m", "Third Commit"]);
    t.both("repo", &["checkout", "main"]);
    t.both("repo", &["config", "branch.autosetupmerge", "always"]);
    t.both("repo", &["checkout", "--orphan", "gamma"]);
    let expected = t.reference("repo", &["rev-parse", "--verify", "HEAD^"]);
    let actual = t.candidate("repo", &["rev-parse", "--verify", "HEAD^"]);
    assert_eq!(actual.code, expected.code);
    assert_ne!(actual.code, Some(0));
    t.both("repo", &["checkout", "main"]);
}

#[test]
fn orphan_switch_rejects_start_points_and_branch_creation_options() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);

    for args in [
        &["switch", "--orphan", "orphan", "HEAD"][..],
        &["checkout", "--orphan", "orphan", "-b", "another"][..],
    ] {
        let expected = t.reference("repo", args);
        let actual = t.candidate("repo", args);
        assert_ne!(
            expected.code,
            Some(0),
            "reference unexpectedly accepted {args:?}"
        );
        assert_ne!(actual.code, Some(0), "ori unexpectedly accepted {args:?}");
        assert_eq!(
            t.both("repo", &["symbolic-ref", "--short", "HEAD"]).stdout,
            "main\n"
        );
    }
}

#[test]
fn quiet_conflicted_merge_tree_does_not_leave_loose_objects() {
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
        .fixture("repo", &["switch", "-q", "side1"])
        .write("repo/numbers", b"1\n2\n3\n4\n5\n6\n")
        .write("repo/greeting", b"hi\n")
        .write("repo/whatever", b"bar\n")
        .fixture("repo", &["add", "numbers", "greeting", "whatever"])
        .fixture("repo", &["commit", "-q", "-m", "modify-stuff"])
        .fixture("repo", &["switch", "-q", "side3"])
        .fixture("repo", &["mv", "numbers", "sequence"])
        .fixture("repo", &["commit", "-q", "-m", "rename-numbers"])
        .fixture("repo", &["switch", "-q", "side4"])
        .write("repo/numbers", b"0\n1\n2\n3\n4\n5\n")
        .write("repo/greeting", b"yo\n")
        .fixture("repo", &["add", "numbers", "greeting"])
        .fixture(
            "repo",
            &["commit", "-q", "-m", "other-content-modifications"],
        )
        .fixture("repo", &["switch", "-q", "side2"])
        .write("repo/numbers", b"0\n1\n2\n3\n4\n5\n")
        .write("repo/greeting", b"yo\n")
        .fixture("repo", &["rm", "-q", "whatever"])
        .mkdir("repo/whatever")
        .write("repo/whatever/empty", b"")
        .fixture("repo", &["add", "numbers", "greeting", "whatever/empty"])
        .fixture("repo", &["commit", "-q", "-m", "other-modifications"])
        .fixture("repo", &["switch", "-q", "--orphan", "unrelated"])
        .write("repo/something-else", b"\n")
        .fixture("repo", &["add", "something-else"])
        .fixture("repo", &["commit", "-q", "-m", "first-commit"]);

    let renames_disabled = [
        "-c",
        "diff.renames=false",
        "merge-tree",
        "--write-tree",
        "side1",
        "side3",
    ];
    let expected = t.reference("repo", &renames_disabled);
    let actual = t.candidate("repo", &renames_disabled);
    assert_eq!(actual.code, expected.code, "{actual:?}");
    assert_ne!(actual.code, Some(0));
    let _ = t.reference("repo", &["gc"]);
    let _ = t.candidate("repo", &["gc"]);

    let before = t.both("repo", &["count-objects"]).stdout;
    let result = t.both(
        "repo",
        &["merge-tree", "--write-tree", "--quiet", "side1", "side2"],
    );
    assert_eq!(result.code, Some(1));
    assert!(result.stdout.is_empty());
    assert_eq!(t.both("repo", &["count-objects"]).stdout, before);
}

#[test]
fn resolve_merge_strategy_rejects_criss_cross_merge_bases() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "Initial commit", "file"])
        .fixture("repo", &["branch", "A"])
        .fixture("repo", &["branch", "B"])
        .fixture("repo", &["checkout", "-q", "A"])
        .write(
            "repo/file",
            b"1\n2\n3\n4\n5\n6\n7\n8 changed in B8, branch A\n9\n",
        )
        .fixture("repo", &["commit", "-qm", "B8", "file"])
        .fixture("repo", &["checkout", "-q", "B"])
        .write(
            "repo/file",
            b"1\n2\n3 changed in C3, branch B\n4\n5\n6\n7\n8\n9\n",
        )
        .fixture("repo", &["commit", "-qm", "C3", "file"])
        .fixture("repo", &["branch", "C3"])
        .fixture("repo", &["merge", "-q", "-m", "pre E3 merge", "A"])
        .write(
            "repo/file",
            b"1\n2\n3 changed in E3, branch B. New file size\n4\n5\n6\n7\n8 changed in B8, branch A\n9\n",
        )
        .fixture("repo", &["commit", "-qm", "E3", "file"])
        .fixture("repo", &["checkout", "-q", "A"])
        .fixture("repo", &["merge", "-q", "-m", "pre D8 merge", "C3"])
        .write(
            "repo/file",
            b"1\n2\n3 changed in C3, branch B\n4\n5\n6\n7\n8 changed in D8, branch A. New file size 2\n9\n",
        )
        .fixture("repo", &["commit", "-qm", "D8", "file"])
        .fixture("repo", &["merge", "-q", "-m", "final merge", "B"])
        .fixture("repo", &["reset", "-q", "--hard", "A^"]);

    let expected = t.reference(
        "repo",
        &["merge", "-s", "resolve", "-m", "final merge", "B"],
    );
    let actual = t.candidate(
        "repo",
        &["merge", "-s", "resolve", "-m", "final merge", "B"],
    );
    assert_ne!(expected.code, Some(0));
    assert_ne!(
        actual.code,
        Some(0),
        "ori accepted the criss-cross merge: {actual:?}"
    );
}

#[test]
fn checkout_from_a_clean_tip_to_an_ancestor_tree_stays_clean() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file0", b"break it\n")
        .write("repo/file", b"Wohlauf\n")
        .fixture("repo", &["add", "file0", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/file", b"die Luft\n")
        .write("repo/file2", b"geht frisch\n")
        .fixture("repo", &["add", "file", "file2"])
        .fixture("repo", &["commit", "-q", "-m", "second"])
        .write("repo/file2", b"und\n")
        .fixture("repo", &["add", "file2"])
        .fixture("repo", &["commit", "-q", "-m", "third"])
        .fixture("repo", &["tag", "rein"])
        .fixture("repo", &["checkout", "-q", "-b", "wer", "HEAD^"])
        .write("repo/file2", b"lange\n")
        .fixture("repo", &["add", "file2"])
        .fixture("repo", &["commit", "-q", "-m", "sits"])
        .fixture("repo", &["tag", "-a", "-m", "valentin", "muss"])
        .fixture(
            "repo",
            &["merge", "-q", "-s", "ours", "-m", "merge", "main"],
        );

    let expected = t.reference("repo", &["checkout", "-b", "ssh-signing", "main"]);
    let actual = t.candidate("repo", &["checkout", "-b", "ssh-signing", "main"]);
    assert_eq!(actual.code, expected.code);
    t.write("repo/file", b"SSH content\n")
        .fixture("repo", &["add", "file"]);
    assert_ne!(
        t.candidate("repo", &["commit", "-S", "-m", "SSH signed commit"])
            .code,
        Some(0)
    );

    let expected = t.reference("repo", &["checkout", "-f", "main"]);
    let actual = t.candidate("repo", &["checkout", "-f", "main"]);
    assert_eq!(actual.code, expected.code);
    t.write("repo/submodule-marker", b"submodule changed\n")
        .fixture("repo", &["add", "submodule-marker"])
        .fixture("repo", &["commit", "-q", "-m", "submodule change"]);

    let expected = t.reference("repo", &["checkout", "-b", "copy", "rein"]);
    let actual = t.candidate("repo", &["checkout", "-b", "copy", "rein"]);
    assert_eq!(actual.code, expected.code, "{actual:?}");
}

#[test]
fn autosquash_resolves_targets_with_a_custom_instruction_format() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file0", b"0\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "initial commit"])
        .write("repo/file1", b"0\n")
        .write("repo/file2", b"2\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "first commit"])
        .fixture("repo", &["tag", "first-commit"])
        .write("repo/file3", b"3\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "second commit"])
        .fixture("repo", &["tag", "base"])
        .fixture(
            "repo",
            &["config", "rebase.instructionFormat", "[%an @ %ar] %s"],
        );

    t.write("repo/file1", b"2\n")
        .fixture("repo", &["add", "-u"]);
    let first = t.both("repo", &["rev-parse", "--short", "HEAD^"]);
    let message = format!("squash! {}", first.stdout.trim());
    t.fixture(
        "repo",
        &[
            "commit",
            "-q",
            "-m",
            &message,
            "-m",
            "extra paragraph for first",
        ],
    );
    t.write("repo/file1", b"1\n")
        .fixture("repo", &["add", "-u"]);
    t.fixture(
        "repo",
        &[
            "commit",
            "-q",
            "-m",
            "squash! first commit",
            "-m",
            "second extra paragraph for first",
        ],
    )
    .fixture("repo", &["tag", "final-squash-instFmt"]);

    let expected = t.reference("repo", &["rebase", "--autosquash", "-i", "HEAD~4"]);
    let actual = t.candidate("repo", &["rebase", "--autosquash", "-i", "HEAD~4"]);
    assert_eq!(actual.code, expected.code, "{actual:?}");
    assert_eq!(t.both("repo", &["status", "--porcelain"]).stdout, "");
    assert_eq!(
        t.both("repo", &["diff", "--exit-code", "final-squash-instFmt"])
            .code,
        Some(0)
    );
    assert_eq!(
        t.both("repo", &["rev-list", "--count", "HEAD"]).stdout,
        "3\n"
    );
    let squashed = t.candidate("repo", &["cat-file", "commit", "HEAD^"]);
    assert!(!squashed.stdout.contains("squash!"), "{squashed:?}");
    assert_eq!(squashed.stdout.matches("first").count(), 3, "{squashed:?}");
}

#[test]
fn interactive_rebase_removes_state_when_the_sequence_editor_fails() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write(
            "repo/sequence-editor.sh",
            b"#!/bin/sh\ncat \"$1\"\nexit 1\n",
        )
        .chmod("repo/sequence-editor.sh", 0o755)
        .fixture(
            "repo",
            &["config", "sequence.editor", "./sequence-editor.sh"],
        )
        .write("repo/file", b"changed\n")
        .fixture("repo", &["commit", "-qam", "fixup! initial"])
        .fixture(
            "repo",
            &[
                "config",
                "alias.check-no-rebase-state",
                "!test ! -d .git/rebase-merge",
            ],
        );

    assert_ne!(
        t.reference("repo", &["rebase", "-i", "--autosquash", "HEAD^"])
            .code,
        Some(0)
    );
    assert_ne!(
        t.candidate("repo", &["rebase", "-i", "--autosquash", "HEAD^"])
            .code,
        Some(0)
    );
    let state = t.candidate("repo", &["check-no-rebase-state"]);
    assert_eq!(state.code, Some(0), "rebase state leaked: {state:?}");
}

#[test]
fn reset_without_a_separator_does_not_unstage_a_missing_path() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/secondfile", b"original\n")
        .fixture("repo", &["add", "secondfile"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/secondfile", b"staged\n")
        .fixture("repo", &["add", "secondfile"])
        .fixture(
            "repo",
            &["config", "alias.remove-worktree-file", "!rm -- secondfile"],
        )
        .fixture("repo", &["remove-worktree-file"]);

    let expected = t.reference("repo", &["reset", "secondfile"]);
    let actual = t.candidate("repo", &["reset", "secondfile"]);
    assert_ne!(expected.code, Some(0));
    assert_ne!(
        actual.code,
        Some(0),
        "ori treated the missing path as a pathspec: {actual:?}"
    );
    t.assert_same_state("repo");
}

#[test]
fn rebase_apply_context_rejects_incompatible_options() {
    let incompatible = [
        vec!["rebase", "-C4", "--merge", "A"],
        vec!["rebase", "-C4", "--strategy=ours", "A"],
        vec!["rebase", "-C4", "--strategy-option=ours", "A"],
        vec!["rebase", "-C4", "--autosquash", "A"],
        vec!["rebase", "-C4", "--interactive", "A"],
        vec!["rebase", "-C4", "--exec=true", "A"],
        vec!["rebase", "-C4", "--keep-empty", "A"],
        vec!["rebase", "-C4", "--empty=ask", "A"],
        vec!["rebase", "-C4", "--no-reapply-cherry-picks", "A"],
        vec!["rebase", "-C4", "--reapply-cherry-picks", "A"],
        vec!["rebase", "-C4", "--rebase-merges", "A"],
        vec!["rebase", "-C4", "--update-refs", "A"],
    ];
    for args in incompatible {
        let t = Twin::new();
        t.fixture("", &["init", "-q", "-b", "main", "repo"])
            .write("repo/file", b"initial\n")
            .fixture("repo", &["add", "file"])
            .fixture("repo", &["commit", "-q", "-m", "initial"])
            .fixture("repo", &["branch", "A"])
            .write("repo/file", b"changed\n")
            .fixture("repo", &["commit", "-qam", "main"]);

        assert_ne!(t.reference("repo", &args).code, Some(0), "{args:?}");
        let actual = t.candidate("repo", &args);
        assert_ne!(actual.code, Some(0), "ori accepted {args:?}: {actual:?}");
    }
}

#[test]
fn interactive_autosquash_rejects_an_invalid_instruction_format() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write("repo/file", b"changed\n")
        .fixture("repo", &["commit", "-qam", "fixup! initial"]);

    let args = [
        "-c",
        "rebase.instructionFormat=blah",
        "rebase",
        "--autosquash",
        "--force-rebase",
        "-i",
        "HEAD^",
    ];
    let expected = t.reference("repo", &args);
    let actual = t.candidate("repo", &args);
    assert_ne!(expected.code, Some(0));
    assert_ne!(
        actual.code,
        Some(0),
        "ori accepted an invalid instruction format: {actual:?}"
    );
    t.fixture(
        "repo",
        &[
            "config",
            "alias.check-no-rebase-state",
            "!test ! -d .git/rebase-merge",
        ],
    )
    .both("repo", &["check-no-rebase-state"]);
}

#[test]
fn interactive_rebase_rejects_an_empty_reworded_commit_message() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .write(
            "repo/sequence-editor.sh",
            b"#!/bin/sh\nsed '1s/^pick/reword/' \"$1\" >\"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n",
        )
        .chmod("repo/sequence-editor.sh", 0o755)
        .write(
            "repo/message-editor.sh",
            b"#!/bin/sh\nprintf ' \\n' >\"$1\"\n",
        )
        .chmod("repo/message-editor.sh", 0o755)
        .fixture(
            "repo",
            &["config", "sequence.editor", "./sequence-editor.sh"],
        )
        .fixture("repo", &["config", "core.editor", "./message-editor.sh"])
        .write("repo/file", b"changed\n")
        .fixture("repo", &["commit", "-qam", "change"]);

    let expected = t.reference("repo", &["rebase", "-i", "HEAD^"]);
    let actual = t.candidate("repo", &["rebase", "-i", "HEAD^"]);
    assert_ne!(expected.code, Some(0));
    assert_ne!(
        actual.code,
        Some(0),
        "ori accepted a reworded commit with an empty message: {actual:?}"
    );
}

#[test]
fn ls_tree_pads_non_blob_object_sizes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);
    let commit = t
        .both("repo", &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    let cacheinfo = format!("160000,{commit},submodule");
    t.fixture(
        "repo",
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    )
    .fixture("repo", &["commit", "-q", "-m", "add gitlink"]);

    let result = t.both(
        "repo",
        &[
            "ls-tree",
            "--format=%(objectmode) %(objecttype) %(objectname) %(objectsize:padded)%x09%(path)",
            "-r",
            "HEAD",
        ],
    );
    assert!(
        result
            .stdout
            .lines()
            .any(|line| line.ends_with("      -\tsubmodule"))
    );
}

#[test]
fn rebase_abort_preserves_an_untracked_replacement_for_a_tracked_file() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "master", "repo"])
        .write("repo/init.t", b"init\n")
        .fixture("repo", &["add", "init.t"])
        .fixture("repo", &["commit", "-q", "-m", "init"])
        .write("repo/filler", b"this file has some words\n")
        .fixture("repo", &["add", "filler"])
        .fixture("repo", &["commit", "-q", "-m", "filler"])
        .mkdir("repo/foo/bar")
        .write("repo/foo/bar/baz.t", b"baz\n")
        .fixture("repo", &["add", "foo/bar/baz.t"])
        .fixture("repo", &["commit", "-q", "-m", "foo/bar/baz"])
        .fixture("repo", &["branch", "simple"])
        .fixture("repo", &["branch", "fooey"])
        .fixture("repo", &["checkout", "-q", "fooey"])
        .fixture("repo", &["rm", "foo/bar/baz.t"])
        .write("repo/filler", b"this file has some words\nstuff\n")
        .fixture("repo", &["add", "-u"])
        .fixture("repo", &["commit", "-q", "-m", "changes"])
        .fixture("repo", &["checkout", "-q", "simple"])
        .write("repo/filler", b"this file has some words\nitems\n")
        .write("repo/newfile", b"newstuff\n")
        .fixture("repo", &["add", "filler", "newfile"])
        .fixture("repo", &["commit", "-q", "-m", "another"])
        .fixture("repo", &["checkout", "-q", "fooey"]);

    assert_ne!(t.reference("repo", &["rebase", "simple"]).code, Some(0));
    assert_ne!(t.candidate("repo", &["rebase", "simple"]).code, Some(0));
    t.fixture("repo", &["rm", "init.t"])
        .write("repo/init.t", b"precious\n");
    let expected = t.reference("repo", &["rebase", "--abort"]);
    let actual = t.candidate("repo", &["rebase", "--abort"]);
    assert_ne!(expected.code, Some(0));
    assert_ne!(
        actual.code,
        Some(0),
        "ori overwrote the untracked replacement: {actual:?}"
    );
    t.fixture(
        "repo",
        &[
            "config",
            "alias.check-precious",
            "!test \"$(cat init.t)\" = precious",
        ],
    )
    .both("repo", &["check-precious"]);
}

#[test]
fn rebase_refuses_to_fast_forward_over_an_untracked_file() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "master", "repo"])
        .write("repo/init.t", b"init\n")
        .fixture("repo", &["add", "init.t"])
        .fixture("repo", &["commit", "-q", "-m", "init"])
        .write("repo/filler", b"this file has some words\n")
        .fixture("repo", &["add", "filler"])
        .fixture("repo", &["commit", "-q", "-m", "filler"])
        .mkdir("repo/foo/bar")
        .write("repo/foo/bar/baz.t", b"baz\n")
        .fixture("repo", &["add", "foo/bar/baz.t"])
        .fixture("repo", &["commit", "-q", "-m", "foo/bar/baz"])
        .fixture("repo", &["branch", "simple"])
        .fixture("repo", &["branch", "fooey"])
        .fixture("repo", &["checkout", "-q", "fooey"])
        .fixture("repo", &["rm", "foo/bar/baz.t"])
        .write("repo/filler", b"this file has some words\nstuff\n")
        .fixture("repo", &["add", "-u"])
        .fixture("repo", &["commit", "-q", "-m", "changes"])
        .fixture("repo", &["checkout", "-q", "simple"])
        .write("repo/filler", b"this file has some words\nitems\n")
        .write("repo/newfile", b"newstuff\n")
        .fixture("repo", &["add", "filler", "newfile"])
        .fixture("repo", &["commit", "-q", "-m", "another"])
        .fixture("repo", &["checkout", "--detach", "master~2"])
        .write("repo/filler", b"precious\n");

    assert_ne!(
        t.reference("repo", &["rebase", "master~2", "simple"]).code,
        Some(0)
    );
    let actual = t.candidate("repo", &["rebase", "master~2", "simple"]);
    let status = t.candidate("repo", &["status", "--short"]);
    assert_ne!(
        actual.code,
        Some(0),
        "ori accepted the untracked collision: {actual:?}; status {status:?}"
    );
    t.fixture(
        "repo",
        &[
            "config",
            "alias.check-precious",
            "!test \"$(cat filler)\" = precious",
        ],
    )
    .both("repo", &["check-precious"]);
}

#[test]
fn checkout_does_not_treat_tracked_directory_as_untracked_symlink_obstruction() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/frotz/filfre", b"hello\n")
        .fixture("repo", &["add", "frotz/filfre"])
        .fixture("repo", &["commit", "-q", "-m", "main has directory"])
        .fixture("repo", &["branch", "side"])
        .write("repo/nitfol", b"goodbye\n")
        .fixture("repo", &["add", "nitfol"])
        .fixture("repo", &["commit", "-q", "-m", "main adds file nitfol"])
        .fixture("repo", &["checkout", "-q", "side"])
        .fixture("repo", &["rm", "--cached", "frotz/filfre"])
        .fixture(
            "repo",
            &[
                "config",
                "alias.restructure",
                "!mv frotz xyzzy && ln -s xyzzy frotz && git add frotz xyzzy/filfre",
            ],
        )
        .fixture("repo", &["restructure"])
        .fixture(
            "repo",
            &["commit", "-q", "-m", "side moves directory behind symlink"],
        )
        .fixture("repo", &["checkout", "-q", "main"])
        .fixture(
            "repo",
            &[
                "config",
                "alias.clean-and-checkout-main",
                "!rm -fr frotz xyzzy nitfol && git checkout -f main",
            ],
        )
        .fixture("repo", &["clean-and-checkout-main"]);

    t.both("repo", &["checkout", "side"]);
    t.assert_same_state("repo");
}
