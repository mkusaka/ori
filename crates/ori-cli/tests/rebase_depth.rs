mod support;

use support::Twin;

fn linear_topic(t: &Twin) {
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .write("repo/topic", b"topic two\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic two"])
        .fixture("repo", &["switch", "main"])
        .write("repo/upstream", b"upstream\n")
        .fixture("repo", &["add", "upstream"])
        .fixture("repo", &["commit", "-q", "-m", "upstream"])
        .fixture("repo", &["switch", "topic"]);
}

#[test]
fn interactive_sequence_editor_can_drop_a_pick_and_preserves_state() {
    let t = Twin::new();
    linear_topic(&t);
    t.write(
        "repo/drop-second.sh",
        b"#!/bin/sh\nsed -i '' '2s/^pick /drop /' \"$1\"\n",
    )
    .chmod("repo/drop-second.sh", 0o755)
    .fixture("repo", &["config", "sequence.editor", "./drop-second.sh"]);
    t.both("repo", &["rebase", "-q", "-i", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn interactive_todo_resolves_revision_expressions() {
    let t = Twin::new();
    linear_topic(&t);
    t.write(
        "repo/revision-editor.sh",
        b"#!/bin/sh\ncat >\"$1\" <<'EOF'\nedit topic^\npick topic\nEOF\n",
    )
    .chmod("repo/revision-editor.sh", 0o755)
    .fixture(
        "repo",
        &["config", "sequence.editor", "./revision-editor.sh"],
    );

    let git_rebase = t.reference("repo", &["rebase", "-i", "main"]);
    let ori_rebase = t.candidate("repo", &["rebase", "-i", "main"]);
    assert_eq!(git_rebase.code, Some(0), "{git_rebase:?}");
    assert_eq!(ori_rebase.code, Some(0), "{ori_rebase:?}");
    let git_abort = t.reference("repo", &["rebase", "--abort"]);
    let ori_abort = t.candidate("repo", &["rebase", "--abort"]);
    assert_eq!(git_abort.code, Some(0), "{git_abort:?}");
    assert_eq!(ori_abort.code, Some(0), "{ori_abort:?}");
    t.assert_same_state("repo");
}

#[test]
fn root_rebase_onto_rewrites_root_and_descendants() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/first", b"first\n")
        .fixture("repo", &["add", "first"])
        .fixture("repo", &["commit", "-q", "-m", "first"])
        .write("repo/second", b"second\n")
        .fixture("repo", &["add", "second"])
        .fixture("repo", &["commit", "-q", "-m", "second"])
        .fixture("repo", &["branch", "old"])
        .fixture("repo", &["checkout", "--orphan", "new-root"])
        .fixture("repo", &["rm", "-rf", "."])
        .write("repo/new", b"new root\n")
        .fixture("repo", &["add", "new"])
        .fixture("repo", &["commit", "-q", "-m", "new root"])
        .fixture("repo", &["checkout", "old"]);
    t.both("repo", &["rebase", "-q", "--root", "--onto", "new-root"]);
    t.both("repo", &["cat-file", "-e", "HEAD:new"]);
    t.both("repo", &["status", "--porcelain"]);
}

#[test]
fn rebase_autostash_restores_uncommitted_work() {
    let t = Twin::new();
    linear_topic(&t);
    t.write("repo/base", b"base with a local change\n");
    t.both("repo", &["rebase", "-q", "--autostash", "main"]);
    t.both("repo", &["status", "--porcelain"]);
}

#[test]
fn empty_mode_keep_retains_a_commit_that_becomes_empty() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"changed\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "change"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"changed\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "upstream change"])
        .fixture("repo", &["switch", "topic"]);
    t.both("repo", &["rebase", "-q", "--empty=keep", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn configured_upstream_defaults_to_reflog_fork_point() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/A", b"A\n")
        .fixture("repo", &["add", "A"])
        .fixture("repo", &["commit", "-q", "-m", "A"])
        .write("repo/B", b"B\n")
        .fixture("repo", &["add", "B"])
        .fixture("repo", &["commit", "-q", "-m", "B"])
        .write("repo/C", b"C\n")
        .fixture("repo", &["add", "C"])
        .fixture("repo", &["commit", "-q", "-m", "C"])
        .fixture("repo", &["branch", "--track", "side", "main"])
        .fixture("repo", &["reset", "--hard", "HEAD^"])
        .write("repo/D", b"D\n")
        .fixture("repo", &["add", "D"])
        .fixture("repo", &["commit", "-q", "-m", "D"])
        .write("repo/E", b"E\n")
        .fixture("repo", &["add", "E"])
        .fixture("repo", &["commit", "-q", "-m", "E"])
        .fixture("repo", &["switch", "side"])
        .write("repo/F", b"F\n")
        .fixture("repo", &["add", "F"])
        .fixture("repo", &["commit", "-q", "-m", "F"])
        .write("repo/G", b"G\n")
        .fixture("repo", &["add", "G"])
        .fixture("repo", &["commit", "-q", "-m", "G"]);
    t.both("repo", &["rebase", "-q"]);
    assert_eq!(
        t.both("repo", &["log", "--format=%s"]).stdout,
        "G\nF\nE\nD\nB\nA\n"
    );
}

#[test]
fn update_refs_moves_other_branches_at_their_rebased_commit() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/one", b"one\n")
        .fixture("repo", &["add", "one"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .fixture("repo", &["branch", "alias"])
        .write("repo/two", b"two\n")
        .fixture("repo", &["add", "two"])
        .fixture("repo", &["commit", "-q", "-m", "two"])
        .fixture("repo", &["switch", "main"])
        .write("repo/upstream", b"upstream\n")
        .fixture("repo", &["add", "upstream"])
        .fixture("repo", &["commit", "-q", "-m", "upstream"])
        .fixture("repo", &["switch", "topic"]);
    t.both("repo", &["rebase", "-q", "--update-refs", "main"]);
    assert_eq!(
        t.both("repo", &["rev-parse", "alias"]).stdout,
        t.both("repo", &["rev-parse", "HEAD~1"]).stdout
    );
}

#[test]
fn rebase_merges_recreates_merge_topology_with_rewritten_labels() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "-c", "side", "main"])
        .write("repo/side", b"side\n")
        .fixture("repo", &["add", "side"])
        .fixture("repo", &["commit", "-q", "-m", "side"])
        .fixture("repo", &["switch", "topic"])
        .fixture("repo", &["merge", "--no-ff", "side", "-m", "merge side"])
        .fixture("repo", &["switch", "main"])
        .write("repo/upstream", b"upstream\n")
        .fixture("repo", &["add", "upstream"])
        .fixture("repo", &["commit", "-q", "-m", "upstream"])
        .fixture("repo", &["switch", "topic"]);
    t.both("repo", &["rebase", "-q", "--rebase-merges", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn rebase_no_ff_rewrites_a_fully_up_to_date_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/topic", b"topic\n")
        .fixture("repo", &["add", "topic"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["merge", "--ff-only", "topic"])
        .fixture("repo", &["switch", "topic"]);
    let old_head = t
        .both("repo", &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    let reflog_before = t
        .both("repo", &["reflog", "--format=%H", "HEAD"])
        .stdout
        .lines()
        .count();
    t.both("repo", &["rebase", "-q", "--no-ff", "main"]);
    assert_eq!(
        t.both("repo", &["rev-parse", "HEAD@{1}"]).stdout.trim(),
        old_head
    );
    assert_eq!(
        t.both("repo", &["rev-parse", "HEAD"]).stdout.trim(),
        old_head
    );
    assert!(
        t.both("repo", &["reflog", "--format=%H", "HEAD"])
            .stdout
            .lines()
            .count()
            > reflog_before
    );
    t.assert_same_state("repo");
}
