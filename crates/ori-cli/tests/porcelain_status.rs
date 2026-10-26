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
