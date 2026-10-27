mod support;
use support::Twin;

const STREAM: &[u8] = b"blob\nmark :1\ndata 5\nhello\ncommit refs/heads/main\nmark :2\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata <<MSG\nfirst import\nMSG\nM 100644 :1 file\n\ndone\n";

#[test]
fn fast_import_writes_marked_objects_and_commits_from_exact_and_delimited_data() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.both_stdin(
        "repo",
        &["fast-import", "--quiet", "--done", "--export-marks=marks"],
        STREAM,
    );
    t.both("repo", &["cat-file", "-p", "main"]);
    t.both("repo", &["cat-file", "blob", "main:file"]);
}

#[test]
fn fast_import_reads_objects_from_its_checkpoint_pack_in_a_packed_repository() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", "base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["repack", "-adq"]);
    let stream = b"commit refs/heads/main\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 6\nfirst\nfrom refs/heads/main^0\nM 100644 inline first\ndata 6\nfirst\n\nblob\nmark :1\ndata 7\nmarked\n\ncommit refs/heads/main\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 7\nsecond\nM 100644 :1 second\n\ncheckpoint\n\ncommit refs/heads/main\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 6\nthird\nM 100644 :1 other\n\ndone\n";
    t.both_stdin("repo", &["fast-import", "--quiet", "--done"], stream);
    t.both("repo", &["ls-tree", "-r", "main"]);
}

#[test]
fn fast_import_applies_from_delete_copy_rename_and_inline_file_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let stream = b"blob\nmark :1\ndata <<EOF\ncontents\nEOF\n\ncommit refs/heads/main\nmark :2\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 5\nfirst\nM 100644 :1 original\n\ncommit refs/heads/main\nmark :3\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 6\nsecond\nfrom :2\nC original copied\nR copied renamed\nM 100755 inline executable\ndata 4\nexec\nD original\n\ndone\n";
    t.both_stdin("repo", &["fast-import", "--quiet", "--done"], stream);
    t.both("repo", &["ls-tree", "-r", "main"]);
    t.both("repo", &["cat-file", "blob", "main:renamed"]);
}

#[test]
fn fast_import_can_copy_a_root_tree_and_then_modify_it() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let first = b"commit refs/heads/source\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 4\nroot\nM 100644 inline foo/bar\ndata 5\nhello\n";
    t.both_stdin("repo", &["fast-import", "--quiet"], first);
    let tree = t
        .both("repo", &["rev-parse", "source^{tree}"])
        .stdout
        .trim()
        .to_owned();
    let second = format!(
        "commit refs/heads/copied\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 6\ncopyit\nM 040000 {tree} \"\"\nM 100644 inline foo/foo\ndata 5\nworld\n"
    );
    t.both_stdin("repo", &["fast-import", "--quiet"], second.as_bytes());
    t.both("repo", &["ls-tree", "-r", "copied"]);
    t.both("repo", &["cat-file", "blob", "copied:foo/bar"]);
    t.both("repo", &["cat-file", "blob", "copied:foo/foo"]);
}

#[test]
fn fast_import_preserves_quoted_paths_at_end_of_line_and_ls_replies() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let stream = b"blob\nmark :1\ndata <<BLOB\nhello\nBLOB\n\ncommit refs/heads/eol\nmark :2\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata <<COMMIT\neol\nCOMMIT\nM 100644 :1 \" hello world.c \"\n\nls :2 \" hello world.c \"\n";
    let result = t.both_stdin("repo", &["fast-import", "--quiet"], stream);
    assert!(result.stdout.contains("100644 blob "));
    t.both("repo", &["cat-file", "blob", "eol: hello world.c "]);
}

#[test]
fn fast_import_exports_marks_and_fast_export_stream_round_trips() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.both_stdin(
        "repo",
        &["fast-import", "--quiet", "--export-marks=marks"],
        STREAM,
    );
    let exported = t.candidate("repo", &["fast-export", "--all", "--show-original-ids"]);
    assert_eq!(exported.code, Some(0), "{}", exported.stderr);
    assert!(exported.stdout.contains("original-oid "));
    assert!(exported.stdout.contains("commit refs/heads/main"));
    t.fixture("", &["init", "-q", "-b", "main", "round"]);
    t.both_stdin(
        "round",
        &["fast-import", "--quiet"],
        exported.stdout.as_bytes(),
    );
    let original = t.both("repo", &["rev-parse", "main"]);
    let roundtrip = t.both("round", &["rev-parse", "main"]);
    assert_eq!(roundtrip.stdout, original.stdout);
    let no_data = t.candidate("repo", &["fast-export", "--all", "--no-data"]);
    assert_eq!(no_data.code, Some(0), "{}", no_data.stderr);
    assert!(no_data.stdout.contains("M 100644 "));
}
