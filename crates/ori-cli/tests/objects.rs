mod support;
use support::Twin;

fn repo() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"payload\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t
}

#[test]
fn hash_object_stdin_paths_hashes_each_file() {
    let t = repo();
    t.both_stdin("repo", &["hash-object", "--stdin-paths"], b"file\n");
}

#[test]
fn hash_object_accepts_typed_tag_from_stdin() {
    let t = repo();
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    let tag = format!(
        "object {}\ntype commit\ntag example\ntagger A U Thor <author@example.com> 1112911993 -0700\n\nannotated\n",
        oid.stdout.trim()
    );
    t.both_stdin(
        "repo",
        &["hash-object", "-t", "tag", "--stdin"],
        tag.as_bytes(),
    );
}

#[test]
fn cat_file_batch_and_custom_format() {
    let t = repo();
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    let oid = oid.stdout.trim();
    t.both_stdin(
        "repo",
        &[
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ],
        format!("{oid}\n").as_bytes(),
    );
    t.both_stdin(
        "repo",
        &["cat-file", "--batch-command"],
        format!("info {oid}\ncontents {oid}\n").as_bytes(),
    );
}

#[test]
fn revision_suffixes_resolve_commits_trees_and_index_paths() {
    let t = repo();
    t.both("repo", &["rev-parse", "HEAD^0"]);
    t.both("repo", &["rev-parse", "HEAD~0"]);
    t.both("repo", &["rev-parse", "HEAD^{commit}"]);
    t.both("repo", &["rev-parse", "HEAD^{tree}"]);
    t.both("repo", &["rev-parse", "HEAD:file"]);
    t.both("repo", &["rev-parse", ":file"]);
    t.both("repo", &["rev-parse", "@"]);
}

#[test]
fn reflog_revision_ordinals_resolve_previous_values() {
    let t = repo();
    t.write("repo/file", b"second\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "second"]);
    t.both("repo", &["rev-parse", "HEAD@{0}"]);
    t.both("repo", &["rev-parse", "HEAD@{1}"]);
    t.both("repo", &["rev-parse", "@{1}"]);
}

#[test]
fn cat_file_resolves_unique_abbreviation_and_dereferenced_tag() {
    let t = repo();
    let oid = t.both("repo", &["rev-parse", "HEAD"]);
    let short = &oid.stdout.trim()[..8];
    t.both("repo", &["cat-file", "-t", short]);
    t.both("repo", &["rev-parse", "HEAD^{}"]);
}
