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
