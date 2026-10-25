mod support;
use support::Twin;

#[test]
fn describe_and_name_rev_follow_tags_and_branch_history() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"first\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "first"]);
    t.fixture("repo", &["tag", "v1"]);
    t.write("repo/file", b"second\n");
    t.fixture("repo", &["commit", "-qam", "second"]);
    t.both("repo", &["describe", "--tags", "HEAD"]);
    t.both("repo", &["name-rev", "HEAD"]);
    t.both("repo", &["name-rev", "--name-only", "HEAD"]);
}
