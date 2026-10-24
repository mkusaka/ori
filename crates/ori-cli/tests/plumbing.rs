mod support;
use support::Twin;

fn repo_with_commit() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/a.txt", "hello\n");
    t.fixture("repo", &["add", "a.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "first"]);
    t
}

#[test]
fn hash_object_write_stores_blob() {
    let t = repo_with_commit();
    t.both_stdin("repo", &["hash-object", "-w", "--stdin"], b"payload\n");
    t.assert_same_state("repo");
}

#[test]
fn cat_file_pretty_prints_commit_and_tree() {
    let t = repo_with_commit();
    t.both("repo", &["cat-file", "-p", "HEAD"]);
    t.both("repo", &["cat-file", "-p", "HEAD^{tree}"]);
}

#[test]
fn rev_parse_resolves_head() {
    let t = repo_with_commit();
    t.both("repo", &["rev-parse", "HEAD", "HEAD^{tree}"]);
}
