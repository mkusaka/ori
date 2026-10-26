mod support;

use support::Twin;

#[test]
fn status_porcelain_v2_zero_terminated_branch_headers_match_git() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);
    t.both("repo", &["status", "--porcelain=v2", "-z", "--branch"]);
}

#[test]
fn status_does_not_report_apply_rebase_as_interactive() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "topic"])
        .fixture("repo", &["checkout", "topic"])
        .write("repo/file", b"topic\n")
        .fixture("repo", &["commit", "-qam", "topic"])
        .fixture("repo", &["checkout", "main"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-qam", "main"])
        .fixture("repo", &["checkout", "topic"]);

    let git_rebase = t.reference("repo", &["rebase", "--apply", "main"]);
    let ori_rebase = t.candidate("repo", &["rebase", "--apply", "main"]);
    assert_ne!(git_rebase.code, Some(0));
    assert_ne!(ori_rebase.code, Some(0));
    let git_status = t.reference("repo", &["status", "--untracked-files=no"]);
    let ori_status = t.candidate("repo", &["status", "--untracked-files=no"]);
    assert_eq!(
        git_status.stdout.lines().next(),
        ori_status.stdout.lines().next()
    );
    assert!(
        ori_status.stdout.starts_with("rebase in progress; onto "),
        "{ori_status:?}"
    );
}

#[test]
fn mv_renames_a_tracked_file_into_an_existing_directory() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/source", b"content\n")
        .fixture("repo", &["add", "source"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .write("repo/destination/.keep", b"");
    t.both("repo", &["mv", "source", "destination"]);
    t.assert_same_state("repo");
}
