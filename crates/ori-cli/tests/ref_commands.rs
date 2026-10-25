mod support;
use support::Twin;

#[test]
fn update_ref_stdin_flushes_transaction_status_in_newline_and_nul_formats() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/file", b"transaction target\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "target"]);
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    let oid = oid.stdout.trim();
    t.both_stdin(
        "repo",
        &["update-ref", "--stdin"],
        format!("start\ncreate refs/heads/streamed-line {oid}\nprepare\ncommit\n").as_bytes(),
    );
    t.both_stdin(
        "repo",
        &["update-ref", "--stdin", "-z"],
        format!("start\0create refs/heads/streamed-nul\0{oid}\0prepare\0commit\0").as_bytes(),
    );
    t.assert_same_state("repo");
}

#[test]
fn update_ref_stdin_lock_failure_matches_git_output() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/file", b"transaction target\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "target"]);
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    t.write("repo/.git/refs/heads/locked.lock", b"");
    let oid = oid.stdout.trim();
    let direct = t.both("repo", &["update-ref", "refs/heads/locked", oid]);
    assert_eq!(direct.code, Some(128));
    let result = t.both_stdin(
        "repo",
        &["update-ref", "--stdin"],
        format!("start\ncreate refs/heads/locked {oid}\nprepare\n").as_bytes(),
    );
    assert_eq!(result.code, Some(128));
    assert_eq!(result.stdout, "start: ok\n");
}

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
