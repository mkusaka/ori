mod support;
use support::Twin;

#[test]
fn update_ref_creates_and_deletes_direct_refs() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"content\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "ref target"]);
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    t.both(
        "repo",
        &["update-ref", "refs/heads/copied", oid.stdout.trim()],
    );
    t.both("repo", &["rev-parse", "copied"]);
    t.both("repo", &["update-ref", "-d", "refs/heads/copied"]);
}
