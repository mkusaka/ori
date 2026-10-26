mod support;
use support::Twin;

#[test]
fn log_revision_ranges_are_not_misclassified_as_paths() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["tag", "base"])
        .fixture("repo", &["checkout", "-qb", "left"])
        .write("repo/file", b"left\n")
        .fixture("repo", &["commit", "-qam", "left"])
        .fixture("repo", &["tag", "left-tip"])
        .fixture("repo", &["checkout", "-q", "main"])
        .write("repo/file", b"right\n")
        .fixture("repo", &["commit", "-qam", "right"])
        .fixture("repo", &["tag", "right-tip"]);

    t.both("repo", &["log", "--format=%s", "base..right-tip"]);
    t.both("repo", &["log", "--format=%s", "base...left-tip"]);
}

#[test]
fn pruned_topological_order_keeps_parent_lane_priority() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"root\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "root"])
        .fixture("repo", &["tag", "root"])
        .fixture("repo", &["checkout", "-qb", "left"])
        .write("repo/a1", b"a1\n")
        .fixture("repo", &["add", "a1"])
        .fixture("repo", &["commit", "-q", "-m", "a1"])
        .fixture("repo", &["tag", "a1"])
        .write("repo/a2", b"a2\n")
        .fixture("repo", &["add", "a2"])
        .fixture("repo", &["commit", "-q", "-m", "a2"])
        .fixture("repo", &["tag", "a2"])
        .write("repo/a3", b"a3\n")
        .fixture("repo", &["add", "a3"])
        .fixture("repo", &["commit", "-q", "-m", "a3"])
        .fixture("repo", &["tag", "a3"])
        .fixture("repo", &["checkout", "-qb", "right", "root"])
        .write("repo/b1", b"b1\n")
        .fixture("repo", &["add", "b1"])
        .fixture("repo", &["commit", "-q", "-m", "b1"])
        .fixture("repo", &["tag", "b1"])
        .write("repo/b2", b"b2\n")
        .fixture("repo", &["add", "b2"])
        .fixture("repo", &["commit", "-q", "-m", "b2"])
        .fixture("repo", &["tag", "b2"])
        .write("repo/b3", b"b3\n")
        .fixture("repo", &["add", "b3"])
        .fixture("repo", &["commit", "-q", "-m", "b3"])
        .fixture("repo", &["tag", "b3"])
        .fixture("repo", &["checkout", "-q", "left"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "b4", "right"])
        .fixture("repo", &["tag", "b4"])
        .fixture("repo", &["checkout", "-qb", "side", "root"])
        .write("repo/c1", b"c1\n")
        .fixture("repo", &["add", "c1"])
        .fixture("repo", &["commit", "-q", "-m", "c1"])
        .write("repo/c2", b"c2\n")
        .fixture("repo", &["add", "c2"])
        .fixture("repo", &["commit", "-q", "-m", "c2"])
        .fixture("repo", &["tag", "exclude-c2"])
        .write("repo/c3", b"c3\n")
        .fixture("repo", &["add", "c3"])
        .fixture("repo", &["commit", "-q", "-m", "c3"])
        .fixture("repo", &["tag", "c3"])
        .fixture("repo", &["checkout", "-q", "left"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "top", "side"])
        .fixture("repo", &["tag", "top"]);

    t.both(
        "repo",
        &["log", "--topo-order", "--format=%s", "top", "^exclude-c2"],
    );
}

#[test]
fn author_fixed_string_mode_applies_to_author_filters() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"literal\n")
        .fixture("repo", &["add", "file"])
        .fixture(
            "repo",
            &[
                "commit",
                "-q",
                "-m",
                "literal author",
                "--author=With [x] Asterisk <literal@example.com>",
            ],
        )
        .write("repo/other", b"regex\n")
        .fixture("repo", &["add", "other"])
        .fixture(
            "repo",
            &[
                "commit",
                "-q",
                "-m",
                "regex author",
                "--author=With x Asterisk <regex@example.com>",
            ],
        );

    let output = t.both(
        "repo",
        &["log", "--author=[x]", "-F", "--pretty=tformat:%s"],
    );
    assert_eq!(output.stdout, "literal author\n");
}

#[test]
fn show_preserves_trailing_newline_for_crlf_commit_bodies() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .fixture("repo", &["commit", "--allow-empty", "-q", "-m", "base"]);
    let tree = t.reference("repo", &["rev-parse", "HEAD^{tree}"]);
    let parent = t.reference("repo", &["rev-parse", "HEAD"]);
    t.write(
        "repo/message.txt",
        b"subject\r\n\r\nBody first line\r\nBody second line\r\n",
    );
    t.fixture(
        "repo",
        &[
            "commit-tree",
            tree.stdout.trim(),
            "-p",
            parent.stdout.trim(),
            "-F",
            "message.txt",
        ],
    );
    let commit = t.reference(
        "repo",
        &[
            "commit-tree",
            tree.stdout.trim(),
            "-p",
            parent.stdout.trim(),
            "-F",
            "message.txt",
        ],
    );
    let commit = commit.stdout.trim();
    t.fixture("repo", &["tag", "crlf", commit]);

    t.both("repo", &["show", "crlf", "--format=%B"]);
}

#[test]
fn show_rejects_relative_index_path_into_sparse_directory() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/folder1/a", b"outside\n")
        .write("repo/included/a", b"inside\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture(
            "repo",
            &["sparse-checkout", "init", "--cone", "--sparse-index"],
        )
        .fixture("repo", &["sparse-checkout", "set", "included"]);

    let reference = t.reference("repo", &["show", ":0:./folder1/"]);
    let candidate = t.candidate("repo", &["show", ":0:./folder1/"]);
    assert_eq!(candidate.code, reference.code);
    assert_ne!(
        candidate.code,
        Some(0),
        "show silently accepted a sparse index path"
    );
}

#[test]
fn dropping_middle_stash_preserves_reflog_order_for_following_drop() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);
    t.write("repo/file", b"first stash\n");
    let reference = t.reference("repo", &["stash"]);
    let candidate = t.candidate("repo", &["stash"]);
    assert_eq!(
        candidate.code, reference.code,
        "{candidate:?} != {reference:?}"
    );
    assert_eq!(candidate.code, Some(0));
    let previous_reference = t.reference("repo", &["rev-parse", "refs/stash"]);
    let previous_candidate = t.candidate("repo", &["rev-parse", "refs/stash"]);

    for contents in [b"second stash\n".as_slice(), b"third stash\n"] {
        t.write("repo/file", contents);
        let reference = t.reference("repo", &["stash"]);
        let candidate = t.candidate("repo", &["stash"]);
        assert_eq!(
            candidate.code, reference.code,
            "{candidate:?} != {reference:?}"
        );
        assert_eq!(candidate.code, Some(0));
    }
    for spec in ["stash@{1}", "stash@{0}"] {
        let reference_drop = t.reference("repo", &["stash", "drop", spec]);
        let candidate_drop = t.candidate("repo", &["stash", "drop", spec]);
        assert_eq!(candidate_drop.code, reference_drop.code);
    }
    let remaining_reference = t.reference("repo", &["rev-parse", "refs/stash"]);
    let remaining_candidate = t.candidate("repo", &["rev-parse", "refs/stash"]);
    assert_eq!(remaining_candidate.stdout, previous_candidate.stdout);
    assert_eq!(remaining_reference.stdout, previous_reference.stdout);
}

#[test]
fn rerere_treats_markdown_heading_as_resolution_content() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/a1", b"Title\n==========\nbase\n")
        .fixture("repo", &["add", "a1"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["config", "rerere.enabled", "true"])
        .fixture("repo", &["checkout", "-qb", "first"])
        .write("repo/a1", b"Title\n==========\nfirst\n")
        .fixture("repo", &["commit", "-qam", "first"])
        .fixture("repo", &["checkout", "-qb", "second", "main"])
        .write("repo/a1", b"Title\n==========\nsecond\n")
        .fixture("repo", &["commit", "-qam", "second"]);
    t.both("repo", &["show", "first:a1"]);

    for outcome in [
        t.reference("repo", &["merge", "first"]),
        t.candidate("repo", &["merge", "first"]),
    ] {
        assert_eq!(outcome.code, Some(1), "merge did not conflict: {outcome:?}");
    }
    t.write("repo/a1", b"Title\n==========\nresolved\n");
    let reference_commit = t.reference("repo", &["commit", "-q", "-a", "-m", "resolved"]);
    let candidate_commit = t.candidate("repo", &["commit", "-q", "-a", "-m", "resolved"]);
    assert_eq!(candidate_commit.code, reference_commit.code);
    t.fixture("repo", &["checkout", "-qb", "third", "main"])
        .write("repo/a1", b"Title\n==========\nsecond\n")
        .fixture("repo", &["commit", "-qam", "second"]);

    let reference = t.reference("repo", &["merge", "first"]);
    let candidate = t.candidate("repo", &["merge", "first"]);
    assert_eq!(
        candidate.code, reference.code,
        "{candidate:?} != {reference:?}"
    );
    assert_eq!(
        candidate.code,
        Some(1),
        "second merge should still conflict"
    );
    let reference_worktree = t.reference("repo", &["diff", "--no-index", "/dev/null", "a1"]);
    let candidate_worktree = t.candidate("repo", &["diff", "--no-index", "/dev/null", "a1"]);
    assert_eq!(candidate_worktree.stdout, reference_worktree.stdout);
    t.both("repo", &["rerere", "diff"]);
}

#[test]
fn rebase_skip_resolves_abbreviated_commits_from_persisted_todo() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["checkout", "-qb", "topic"])
        .write("repo/file", b"topic\n")
        .fixture("repo", &["commit", "-qam", "conflicting"])
        .write("repo/other", b"later\n")
        .fixture("repo", &["add", "other"])
        .fixture("repo", &["commit", "-q", "-m", "later"])
        .fixture("repo", &["checkout", "-q", "main"])
        .write("repo/file", b"upstream\n")
        .fixture("repo", &["commit", "-qam", "upstream"])
        .fixture("repo", &["checkout", "-q", "topic"]);

    let reference = t.reference("repo", &["rebase", "--merge", "main"]);
    let candidate = t.candidate("repo", &["rebase", "--merge", "main"]);
    assert_eq!(candidate.code, reference.code);
    assert_eq!(candidate.code, Some(1), "first pick should conflict");
    let reference = t.reference("repo", &["rebase", "--skip"]);
    let candidate = t.candidate("repo", &["rebase", "--skip"]);
    assert_eq!(candidate.code, reference.code);
    assert_eq!(candidate.code, Some(0));
    t.both("repo", &["rev-parse", "HEAD"]);
    t.both("repo", &["symbolic-ref", "HEAD"]);
}

#[test]
fn interactive_rebase_todo_uses_git_short_commit_names() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .write("repo/file", b"next\n")
        .fixture("repo", &["commit", "-qam", "next"])
        .fixture("repo", &["config", "sequence.editor", "cat"]);

    let reference = t.reference("repo", &["rebase", "-i", "HEAD~1"]);
    let candidate = t.candidate("repo", &["rebase", "-i", "HEAD~1"]);
    assert_eq!(candidate.code, reference.code);
    assert_eq!(
        candidate.stdout.lines().next(),
        reference.stdout.lines().next(),
        "ori emitted a different pick line: {candidate:?}"
    );
}
