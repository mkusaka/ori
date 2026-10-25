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
fn rev_parse_parseopt_normalizes_options() {
    let t = repo_with_commit();
    let spec = "test [<options>] <args>...\n--\nh,help! show help\nq,quiet! quiet mode\no,output=arg output path\n";
    t.both_stdin(
        "repo",
        &[
            "rev-parse",
            "--parseopt",
            "--",
            "--quiet",
            "--output=path",
            "file",
        ],
        spec.as_bytes(),
    );
}

#[test]
fn rev_parse_resolves_head() {
    let t = repo_with_commit();
    t.both("repo", &["rev-parse", "HEAD", "HEAD^{tree}"]);
    t.both("repo", &["rev-parse", "--verify", "--short", "HEAD"]);
    t.both("repo", &["rev-parse", "--symbolic", "HEAD"]);
    t.both("repo", &["rev-parse", "--symbolic-full-name", "main"]);
    t.both("repo", &["rev-parse", "--abbrev-ref", "HEAD"]);
    t.both("repo", &["rev-parse", "--default", "HEAD", "--verify"]);
    t.both("repo", &["rev-parse", "--not", "HEAD"]);
    t.both(
        "repo",
        &["rev-parse", "--revs-only", "--max-count=1", "HEAD"],
    );
    t.both("repo", &["rev-parse", "--flags", "--max-count=1", "HEAD"]);
    t.both("repo", &["rev-parse", "--all"]);
    t.fixture("repo", &["tag", "v1"]);
    t.both("repo", &["rev-parse", "--tags"]);
}
