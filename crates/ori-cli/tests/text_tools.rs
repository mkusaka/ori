mod support;
use support::Twin;

fn repo() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/readme.txt", b"alpha\nBeta needle\nomega\n");
    t.fixture("repo", &["add", "readme.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "first"]);
    t
}

#[test]
fn grep_searches_worktree_index_and_commit_trees() {
    let t = repo();
    t.both("repo", &["grep", "needle"]);
    t.both("repo", &["grep", "-n", "-i", "BETA"]);
    t.both("repo", &["grep", "--cached", "needle"]);
    t.both("repo", &["grep", "needle", "HEAD"]);
    t.write("repo/readme.txt", b"alpha\nchanged\nomega\n");
    t.both("repo", &["grep", "--no-index", "needle"]);
}

#[test]
fn blame_and_annotate_support_default_porcelain_and_ranges() {
    let t = repo();
    t.write("repo/readme.txt", b"alpha\nBeta needle\nomega\nlast\n");
    t.fixture("repo", &["add", "readme.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "second"]);
    t.both("repo", &["blame", "readme.txt"]);
    t.both("repo", &["blame", "--porcelain", "readme.txt"]);
    t.both(
        "repo",
        &["blame", "--line-porcelain", "-L", "2,3", "readme.txt"],
    );
    t.both("repo", &["annotate", "-s", "readme.txt"]);
    t.both(
        "repo",
        &["blame", "--reverse", "HEAD~1..HEAD", "readme.txt"],
    );
}

#[test]
fn notes_add_show_list_and_log_display() {
    let t = repo();
    t.both("repo", &["notes", "add", "-m", "review note", "HEAD"]);
    t.both("repo", &["notes", "show", "HEAD"]);
    t.both("repo", &["notes", "list"]);
    t.both("repo", &["show", "-s", "--format=%N", "HEAD"]);
    t.both("repo", &["notes", "remove", "HEAD"]);
    t.assert_same_state("repo");
}

#[test]
fn shortlog_formats_history_and_stdin() {
    let t = repo();
    t.both("repo", &["shortlog", "-sne", "HEAD"]);
    t.both_stdin(
        "repo",
        &["shortlog", "-sne"],
        b"commit\nAuthor: A U Thor <author@example.com>\n\n    stdin subject\n",
    );
}

#[test]
fn am_does_not_stage_unrelated_patch_files() {
    let t = Twin::new();
    t.both("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n")
        .write("repo/elif", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
    t.both("repo", &["add", "file", "elif"]);
    t.both("repo", &["commit", "-q", "-m", "Initial"]);
    t.both("repo", &["checkout", "-q", "-b", "side"]);
    t.write("repo/file", b"1\n2\n5\n6\nA\nB\nC\n7\n8\n9\n10\n")
        .chmod("repo/elif", 0o755);
    t.both("repo", &["update-index", "--add", "--chmod=+x", "elif"]);
    t.both("repo", &["commit", "-q", "-m", "Side changes #1"]);
    t.write("repo/file", b"1\n2\n5\n6\nA\nB\nC\n7\n8\n9\n10\nD\nE\nF\n");
    t.both("repo", &["update-index", "file"]);
    t.both("repo", &["commit", "-q", "-m", "Side changes #2"]);
    t.both("repo", &["tag", "C2"]);
    t.write(
        "repo/file",
        b"5\n6\n1\n2\n3\nA\n4\nB\nC\n7\n8\n9\n10\nD\nE\nF\n",
    );
    t.both("repo", &["update-index", "file"]);
    t.both("repo", &["commit", "-q", "-m", "Side changes #3"]);
    t.fixture("repo", &["checkout", "-q", "-b", "patchid"])
        .write(
            "repo/file2",
            b"5\n6\n1\n2\n3\nA\n4\nB\nC\n7\n8\n9\n10\nD\nE\nF\n",
        )
        .write(
            "repo/file3",
            b"1\n2\n3\nA\nB\nC\n7\n8\n9\n10\nD\nE\nF\n5\n6\n",
        )
        .write("repo/file", b"8\n9\n10\n")
        .fixture("repo", &["add", "file", "file2", "file3"])
        .fixture("repo", &["commit", "-q", "-m", "patchid 1"])
        .write("repo/file2", b"4\nA\nB\n7\n8\n9\n10\n")
        .write("repo/file3", b"8\n9\n10\n5\n6\n")
        .fixture("repo", &["add", "file2", "file3"])
        .fixture("repo", &["commit", "-q", "-m", "patchid 2"])
        .write("repo/file", b"10\n5\n6\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "patchid 3"])
        .fixture("repo", &["checkout", "-q", "-b", "empty", "main"])
        .fixture(
            "repo",
            &["commit", "-q", "--allow-empty", "-m", "empty commit"],
        )
        .fixture("repo", &["checkout", "-q", "main"]);

    let equivalent_patch = b"diff --git a/file b/file\nindex f00c965d8307308469e537302baa73048488f162 e5895ff3e87adc1a31a3d61547a0055da519bbfb 100644\n--- a/file\n+++ b/file\n@@ -1,10 +1,14 @@\n 1\n 2\n-3\n-4\n 5\n 6\n+A\n+B\n+C\n 7\n 8\n 9\n 10\n+D\n+E\n+F\n";
    t.both_stdin("repo", &["apply", "--index"], equivalent_patch);
    t.both(
        "repo",
        &["commit", "-q", "-m", "Main accepts moral equivalent of #2"],
    );
    let patch0 = t.both("repo", &["format-patch", "--stdout", "main..side"]);
    let patch1 = t.both(
        "repo",
        &[
            "format-patch",
            "--stdout",
            "--ignore-if-in-upstream",
            "main..side",
        ],
    );
    t.write("repo/patch0", patch0.stdout.as_bytes())
        .write("repo/patch1", patch1.stdout.as_bytes());
    t.both("repo", &["tag", "-a", "v1", "-m", "tag", "side"]);
    t.both("repo", &["tag", "-a", "v2", "-m", "tag", "main"]);
    let tagged_patch = t.both(
        "repo",
        &[
            "format-patch",
            "--stdout",
            "--ignore-if-in-upstream",
            "v2..v1",
        ],
    );
    t.write("repo/patch1", tagged_patch.stdout.as_bytes());
    t.both("repo", &["checkout", "-q", "-b", "rebuild-0", "main"]);
    t.both("repo", &["am", "-q", "-3", "patch0"]);
    let status = t.both("repo", &["status", "--short"]);
    assert!(status.stdout.lines().any(|line| line.ends_with("patch1")));
    let replayed = t.both("repo", &["rev-list", "--count", "main..rebuild-0"]);
    assert_eq!(replayed.stdout.trim(), "2");
    t.both("repo", &["checkout", "-q", "-b", "rebuild-1", "main"]);
    t.both("repo", &["am", "-3", "patch1"]);
    let replayed = t.both("repo", &["rev-list", "--count", "main..rebuild-1"]);
    assert_eq!(replayed.stdout.trim(), "2");
}

#[test]
fn format_patch_stdout_is_git_compatible() {
    let t = repo();
    t.write("repo/readme.txt", b"alpha\nBeta needle\nomega\nupdated\n");
    t.fixture("repo", &["add", "readme.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "second"]);
    t.both("repo", &["format-patch", "--stdout", "-1", "HEAD"]);
    t.both(
        "repo",
        &["format-patch", "--stdout", "--cover-letter", "-2", "HEAD"],
    );
    t.fixture(
        "repo",
        &[
            "config",
            "format.headers",
            "To: R E Cipient <recipient@example.com>",
        ],
    );
    t.fixture(
        "repo",
        &[
            "config",
            "--add",
            "format.headers",
            "Cc: S E Cipient <cc@example.com>",
        ],
    );
    t.both(
        "repo",
        &[
            "format-patch",
            "--stdout",
            "--add-header=Cc: T E Cipient <extra@example.com>",
            "-1",
            "HEAD",
        ],
    );
}

#[test]
fn format_patch_rejects_multiple_output_destinations() {
    let t = repo();
    t.both(
        "repo",
        &["format-patch", "--stdout", "--output-directory=outdir"],
    );
    t.both("repo", &["format-patch", "--stdout", "--output=outfile"]);
    t.both(
        "repo",
        &[
            "format-patch",
            "--output=outfile",
            "--output-directory=outdir",
        ],
    );
}

#[test]
fn format_patch_mboxrd_quotes_from_lines_in_the_message() {
    let t = repo();
    t.write("repo/readme.txt", b"updated\n").write(
        "repo/message",
        b"mboxrd should escape the body\n\nFrom could trip up a loose mbox parser\n>From extra escape for reversibility\n>>From extra escape for reversibility 2\nfrom lower case not escaped\n",
    );
    t.fixture("repo", &["add", "readme.txt"])
        .fixture("repo", &["commit", "-q", "-F", "message"])
        .fixture("repo", &["config", "format.mboxrd", "true"]);

    let configured = t.both("repo", &["format-patch", "--stdout", "-1", "HEAD"]);
    let explicit = t.both(
        "repo",
        &["format-patch", "--pretty=mboxrd", "--stdout", "-1", "HEAD"],
    );
    assert_eq!(configured.stdout, explicit.stdout);
    assert!(configured
        .stdout
        .contains(">From could trip up a loose mbox parser\n>>From extra escape for reversibility\n>>>From extra escape for reversibility 2\n"));
    assert!(configured.stdout.contains("from lower case not escaped\n"));
}

#[test]
fn apply_check_stat_and_reverse_patch() {
    let t = repo();
    t.write("repo/readme.txt", b"alpha\nBeta changed\nomega\n");
    let patch = t.both("repo", &["diff", "--no-ext-diff"]);
    assert!(!patch.stdout.is_empty());
    t.write("repo/readme.txt", b"alpha\nBeta needle\nomega\n");
    t.both_stdin("repo", &["apply", "--stat"], patch.stdout.as_bytes());
    t.both_stdin("repo", &["apply", "--check"], patch.stdout.as_bytes());
    t.both_stdin("repo", &["apply"], patch.stdout.as_bytes());
    t.assert_same_state("repo");
    t.both_stdin("repo", &["apply", "-R"], patch.stdout.as_bytes());
    t.assert_same_state("repo");
}

#[test]
fn am_applies_a_single_format_patch_and_creates_the_commit() {
    let t = repo();
    t.write(
        "repo/readme.txt",
        b"alpha\nBeta needle\nomega\npatch line\n",
    );
    t.fixture("repo", &["add", "readme.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "patch subject"]);
    let patch = t.both("repo", &["format-patch", "--stdout", "-1", "HEAD"]);
    t.fixture("repo", &["reset", "--hard", "HEAD~1"]);
    t.both_stdin("repo", &["apply", "--check"], patch.stdout.as_bytes());
    t.both_stdin("repo", &["am"], patch.stdout.as_bytes());
    t.assert_same_state("repo");
}

#[test]
fn am_preserves_executable_mode_changes() {
    let t = repo();
    t.fixture("repo", &["update-index", "--chmod=+x", "readme.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "executable"]);
    let patch = t.both("repo", &["format-patch", "--stdout", "-1", "HEAD"]);
    t.fixture("repo", &["reset", "--hard", "HEAD~1"]);
    t.both_stdin("repo", &["am", "-3"], patch.stdout.as_bytes());
    t.assert_same_state("repo");
}

#[test]
fn archive_tar_and_zip_are_reproducible() {
    let t = repo();
    t.both(
        "repo",
        &["archive", "--format=tar", "--prefix=src/", "HEAD"],
    );
    t.both(
        "repo",
        &["archive", "--format=zip", "--prefix=src/", "HEAD"],
    );
}

#[test]
fn mailinfo_reads_stdin_and_writes_message_and_patch() {
    let t = repo();
    let mail = b"From 0123456789012345678901234567890123456789 Mon Sep 17 00:00:00 2001\nFrom: A U Thor <author@example.com>\nSubject: [PATCH] subject\n\nmail body\n";
    t.both_stdin("repo", &["mailinfo", "message", "patch"], mail);
}
