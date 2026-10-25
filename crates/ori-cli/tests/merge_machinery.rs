mod support;

use support::Twin;

fn initialize(t: &Twin) {
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .fixture("repo", &["config", "user.name", "A U Thor"])
        .fixture("repo", &["config", "user.email", "author@example.com"]);
}

#[test]
fn merge_does_not_reapply_an_unchanged_nested_gitlink_after_symlink_checkout() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/outer-base", b"outer repository\n")
        .fixture("repo", &["add", "outer-base"])
        .fixture("repo", &["commit", "-q", "-m", "outer base"])
        .fixture("repo", &["init", "-q", "-b", "main", "sym"])
        .symlink(".", "repo/sym/foo")
        .mkdir("repo/sym/bar")
        .write("repo/sym/bar/file", b"tracked through symlink ancestor\n")
        .fixture("repo/sym", &["add", "foo", "bar/file"])
        .fixture("repo/sym", &["commit", "-q", "-m", "initial"])
        .fixture("repo/sym", &["switch", "-c", "branch1"])
        .fixture(
            "repo/sym",
            &["commit", "--allow-empty", "-q", "-m", "empty"],
        )
        .fixture("repo/sym", &["switch", "main"])
        .fixture("repo/sym", &["rm", "foo"])
        .mkdir("repo/sym/foo")
        .write("repo/sym/foo/bar", b"replacement file\n")
        .fixture("repo/sym", &["add", "foo/bar"])
        .fixture(
            "repo/sym",
            &["commit", "-q", "-m", "replace symlink with directory"],
        );

    let checkout = t.both("repo/sym", &["checkout", "branch1"]);
    assert_eq!(checkout.code, Some(0));
    let reference = t.reference("repo/sym", &["cherry-pick", "main"]);
    let candidate = t.candidate("repo/sym", &["cherry-pick", "main"]);
    assert_eq!(candidate.code, reference.code, "{candidate:?}");
    assert_eq!(candidate.code, Some(0));
    t.both("repo/sym", &["ls-files", "-s"]);
    assert_eq!(t.both("repo/sym", &["status", "--short"]).stdout, "");

    t.fixture("repo", &["switch", "-c", "topic"])
        .fixture("repo", &["rm", "-rf", "."])
        .write("repo/sub1", b"just a file\n")
        .write("repo/sub2/file1", b"content1\n")
        .write("repo/sub2/file2", b"content2\n")
        .write("repo/sub2/file3", b"content3\n")
        .write("repo/simple/bar", b"base\n")
        .fixture("repo", &["add", "-A"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "other"])
        .write("repo/simple/bar", b"base\nmore\n")
        .fixture("repo", &["commit", "-a", "-q", "-m", "changesimplefile"])
        .fixture("repo", &["switch", "topic"])
        .fixture("repo", &["rm", "sub1"])
        .fixture("repo", &["mv", "sub2", "sub1"])
        .fixture("repo", &["commit", "-q", "-m", "changefiletodir"]);
    assert_eq!(t.both("repo", &["status", "--short"]).stdout, "");
    t.both("repo", &["merge", "--quiet", "other"]);
    assert_eq!(t.both("repo", &["status", "--short"]).stdout, "");
}

fn rename_fixture(id: usize, first: &str, last: &str) -> Vec<u8> {
    let mut text = format!("{id}: {first}\n");
    for line in 1..=20 {
        text.push_str(&format!("{id}: {line}\n"));
    }
    text.push_str(&format!("{id}: {last}\n"));
    text.into_bytes()
}

#[test]
fn apply_threeway_creates_conflict_stages_from_patch_blob_ids() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"before\nbase\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"before\ntheirs\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"before\nours\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "main"]);
    let base = t
        .both("repo", &["rev-parse", "topic^:file"])
        .stdout
        .trim()
        .to_owned();
    let theirs = t
        .both("repo", &["rev-parse", "topic:file"])
        .stdout
        .trim()
        .to_owned();
    let patch = format!(
        "diff --git a/file b/file\nindex {base}..{theirs} 100644\n--- a/file\n+++ b/file\n@@ -1,3 +1,3 @@\n before\n-base\n+theirs\n after\n"
    );
    t.write("repo/change.patch", patch.as_bytes());

    let result = t.both("repo", &["apply", "--index", "--3way", "change.patch"]);
    assert_eq!(result.code, Some(1));
    t.assert_same_state("repo");
}

#[test]
fn file_directory_merge_keeps_unmerged_index_entries() {
    let t = Twin::new();
    initialize(&t);
    t.fixture("repo", &["commit", "--allow-empty", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "directory"])
        .mkdir("repo/name")
        .write("repo/name/child", b"directory side\n")
        .fixture("repo", &["add", "name/child"])
        .fixture("repo", &["commit", "-q", "-m", "directory"])
        .fixture("repo", &["switch", "main"])
        .write("repo/name", b"file side\n")
        .fixture("repo", &["add", "name"])
        .fixture("repo", &["commit", "-q", "-m", "file"]);

    let result = t.both("repo", &["merge", "--no-commit", "directory"]);
    assert_eq!(result.code, Some(1));
    t.assert_same_state("repo");
}

#[test]
fn merge_rename_detection_obeys_diff_renamelimit() {
    let t = Twin::new();
    initialize(&t);
    for i in 1..=5 {
        t.write(
            &format!("repo/{i}"),
            rename_fixture(i, "initial", "initial"),
        );
    }
    t.fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "renames"]);
    for i in 1..=5 {
        t.fixture("repo", &["mv", &i.to_string(), &format!("{i}.new")]);
        t.write(
            &format!("repo/{i}.new"),
            rename_fixture(i, "initial", "changed"),
        );
    }
    t.fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "renamed"])
        .fixture("repo", &["switch", "main"]);
    for i in 1..=5 {
        t.write(
            &format!("repo/{i}"),
            rename_fixture(i, "changed", "initial"),
        );
    }
    t.fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "modified"])
        .fixture("repo", &["config", "diff.renamelimit", "1"]);

    let result = t.both("repo", &["merge", "--no-commit", "renames"]);
    assert_eq!(result.code, Some(1));
    t.assert_same_state("repo");
}

#[test]
fn recursive_strategy_records_delete_mode_conflicts() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "mode"])
        .chmod("repo/file", 0o755)
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "mode"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["rm", "file"])
        .fixture("repo", &["commit", "-q", "-m", "delete"]);

    let result = t.both("repo", &["merge", "--quiet", "-s", "recursive", "mode"]);
    assert_eq!(result.code, Some(1));
    t.assert_same_state("repo");
}

#[test]
fn rebase_abort_restores_the_original_branch_after_conflict() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"topic\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "main"])
        .fixture("repo", &["switch", "topic"])
        .write("repo/untracked", b"unrelated\n");

    let rebase = t.candidate("repo", &["rebase", "main"]);
    assert_eq!(rebase.code, Some(1), "{rebase:?}");
    assert_eq!(t.reference("repo", &["rebase", "main"]).code, Some(1));
    let abort = t.candidate("repo", &["rebase", "--abort"]);
    assert_eq!(abort.code, Some(0), "{abort:?}");
    assert_eq!(t.reference("repo", &["rebase", "--abort"]).code, Some(0));
    assert_eq!(
        t.both("repo", &["symbolic-ref", "--short", "HEAD"]).stdout,
        "topic\n"
    );
    assert_eq!(
        t.both("repo", &["status", "--short"]).stdout,
        "?? untracked\n"
    );
}

#[test]
fn resolve_strategy_is_accepted_for_fast_forward_merges() {
    let t = Twin::new();
    initialize(&t);
    t.fixture("repo", &["commit", "--allow-empty", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .fixture("repo", &["commit", "--allow-empty", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"]);

    t.both("repo", &["merge", "-s", "resolve", "topic"]);
    t.assert_same_state("repo");
}

#[test]
fn diff_three_dot_and_threeway_apply_share_the_merge_base() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"before\nbase\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"before\ntheirs\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"before\nours\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "main"]);

    let patch = t.both("repo", &["diff", "main...topic"]);
    t.write("repo/change.patch", patch.stdout.as_bytes());
    let applied = t.both("repo", &["apply", "--index", "--3way", "change.patch"]);
    assert_eq!(applied.code, Some(1));
    t.assert_same_state("repo");
}

#[test]
fn threeway_apply_of_add_add_patch_omits_the_missing_base_stage() {
    let t = Twin::new();
    initialize(&t);
    t.fixture("repo", &["commit", "--allow-empty", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/new-file", b"theirs\n")
        .fixture("repo", &["add", "new-file"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/new-file", b"ours\n")
        .fixture("repo", &["add", "new-file"])
        .fixture("repo", &["commit", "-q", "-m", "main"]);

    let patch = t.both("repo", &["diff", "main...topic"]);
    t.write("repo/change.patch", patch.stdout.as_bytes());
    let applied = t.both("repo", &["apply", "--index", "--3way", "change.patch"]);
    assert_eq!(applied.code, Some(1));
    let stages = t.both("repo", &["ls-files", "-u"]);
    assert_eq!(stages.stdout.lines().count(), 2);
    assert!(stages.stdout.contains(" 2\tnew-file"));
    assert!(stages.stdout.contains(" 3\tnew-file"));
    t.assert_same_state("repo");
}

#[test]
fn update_index_add_tracks_symlinks_to_directories() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/target/file", b"target\n")
        .fixture("repo", &["add", "target/file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .symlink("target", "repo/link");

    t.both("repo", &["update-index", "--add", "link"]);
    t.assert_same_state("repo");
}

#[test]
fn checkout_does_not_remove_files_reached_through_a_symlink_ancestor() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/a/b/c/d", b"nested\n")
        .write("repo/a/b-2/c/d", b"sibling\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "symlink"])
        .fixture("repo", &["rm", "-r", "a/b"]);
    t.symlink("b-2", "repo/a/b");
    t.both("repo", &["update-index", "--add", "a/b"]);
    t.fixture("repo", &["commit", "-q", "-m", "directory to symlink"]);

    t.both("repo", &["switch", "main"]);
    t.assert_same_state("repo");
}

#[test]
fn checkout_prunes_directories_after_deleting_their_last_tracked_file() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/a/b/child", b"child\n")
        .fixture("repo", &["add", "a/b/child"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "empty"])
        .fixture("repo", &["rm", "-r", "a"])
        .fixture("repo", &["commit", "-q", "-m", "empty"])
        .fixture("repo", &["switch", "main"])
        .fixture("repo", &["rm", "-r", "a"])
        .write("repo/a/b", b"tracked file\n")
        .fixture("repo", &["add", "a/b"])
        .fixture("repo", &["commit", "-q", "-m", "file"]);

    t.both("repo", &["switch", "empty"]);
    // The deleted a/b file must not leave an empty a/ directory behind.
    t.write("repo/a", b"now a file\n");
    t.assert_same_state("repo");
}

#[test]
fn hard_reset_removes_unmerged_paths_absent_from_head() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "delete"])
        .fixture("repo", &["rm", "file"])
        .fixture("repo", &["commit", "-q", "-m", "delete"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"edited\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "edit"])
        .fixture("repo", &["switch", "delete"]);

    let merge = t.both("repo", &["merge", "--no-commit", "main"]);
    assert_eq!(merge.code, Some(1));
    t.both("repo", &["reset", "--hard", "HEAD"]);
    t.assert_same_state("repo");
}

#[test]
fn rerere_records_and_replays_a_resolution() {
    let t = Twin::new();
    initialize(&t);
    t.write("repo/file", b"before\nbase\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["switch", "-c", "topic"])
        .write("repo/file", b"before\ntheirs\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["switch", "main"])
        .write("repo/file", b"before\nours\nafter\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "main"])
        .fixture("repo", &["config", "rerere.enabled", "true"]);

    let merge = t.both("repo", &["merge", "--no-commit", "topic"]);
    assert_eq!(merge.code, Some(1));
    t.write("repo/file", b"before\nresolved\nafter\n");
    t.both("repo", &["rerere"]);
    let status = t.both("repo", &["rerere", "status"]);
    assert!(status.stdout.is_empty());
}
