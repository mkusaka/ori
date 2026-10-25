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
fn quiet_commit_updates_head_from_the_index() {
    let t = repo();
    t.write("repo/file", b"updated\n");
    t.both("repo", &["add", "file"]);
    t.both("repo", &["commit", "-qam", "second"]);
    t.both("repo", &["rev-parse", "HEAD^", "HEAD"]);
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

#[test]
fn cat_file_batch_reports_empty_input_lines_as_missing() {
    let t = repo();
    t.both_stdin("repo", &["cat-file", "--batch-check"], b"\n");
}

#[test]
fn cat_file_batch_with_multiple_oids_preserves_empty_line_output() {
    let t = repo();
    let blob = t.both("repo", &["rev-parse", "HEAD:file"]);
    let tree = t.both("repo", &["write-tree"]);
    let commit = t.both_stdin(
        "repo",
        &["commit-tree", tree.stdout.trim()],
        b"batch commit",
    );
    t.both_stdin(
        "repo",
        &["cat-file", "--batch"],
        format!("{}\n{}\n\n", blob.stdout.trim(), commit.stdout.trim()).as_bytes(),
    );
}

#[test]
fn cat_file_type_reports_exact_error_for_bogus_full_oid() {
    let t = repo();
    // A zlib-compressed loose object with an overlong object type header.
    t.write(
        "repo/.git/objects/1f/4b5e1dd7465be1fd57405408c76b75f27f40e6",
        hex_bytes("789c4b4c4a4e494d4bcfc8cccacec9cdcb2f282c2a2e292d2bafa8ac323432363133b754306548ca4f2f2d0600513b0f05"),
    );
    t.both(
        "repo",
        &["cat-file", "-t", "1f4b5e1dd7465be1fd57405408c76b75f27f40e6"],
    );
}

#[test]
fn cat_file_follow_symlinks_resolves_links_to_directories() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/dir/ind1", b"hello\n");
    t.fixture("repo", &["add", "dir/ind1"]);
    let target = t.both_stdin("repo", &["hash-object", "-w", "--stdin"], b"dir");
    t.fixture(
        "repo",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "120000",
            target.stdout.trim(),
            "link-to-dir",
        ],
    );
    t.fixture("repo", &["commit", "-q", "-m", "symlink tree"]);
    t.both_stdin(
        "repo",
        &["cat-file", "--batch-check", "--follow-symlinks"],
        b"HEAD:link-to-dir/ind1\n",
    );
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    assert!(remainder.is_empty());
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
