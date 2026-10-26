mod support;
use support::Twin;

const STREAM: &[u8] = b"blob\nmark :1\ndata 5\nhello\n\ncommit refs/heads/main\nmark :2\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata <<MSG\nfirst import\nMSG\nM 100644 :1 file\n\ndone\n";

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
    t.assert_same_state("repo");
}

#[test]
fn fast_import_applies_from_delete_copy_rename_and_inline_file_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let stream = b"blob\nmark :1\ndata <<EOF\ncontents\nEOF\n\ncommit refs/heads/main\nmark :2\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 5\nfirst\nM 100644 :1 original\n\ncommit refs/heads/main\nmark :3\ncommitter C O Mitter <committer@example.com> 1112911993 -0700\ndata 6\nsecond\nfrom :2\nC original copied\nR copied renamed\nM 100755 inline executable\ndata 4\nexec\nD original\n\ndone\n";
    t.both_stdin("repo", &["fast-import", "--quiet", "--done"], stream);
    t.both("repo", &["ls-tree", "-r", "main"]);
    t.both("repo", &["cat-file", "blob", "main:renamed"]);
    t.assert_same_state("repo");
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
    t.both("repo", &["fast-export", "--all", "--show-original-ids"]);
    t.both("repo", &["fast-export", "--all", "--no-data"]);
    t.assert_same_state("repo");
}
