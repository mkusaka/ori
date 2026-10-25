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
fn count_objects_reports_loose_object_counts() {
    let t = repo();
    t.both("repo", &["count-objects", "-v"]);
}

#[test]
fn count_objects_ignores_files_at_the_objects_directory_root() {
    let t = repo();
    t.write("repo/.git/objects/stray", b"");
    t.both("repo", &["count-objects", "-v"]);
}

#[test]
fn fsck_connectivity_check_accepts_a_valid_repository() {
    let t = repo();
    t.both(
        "repo",
        &[
            "fsck",
            "--no-reflogs",
            "--no-progress",
            "--connectivity-only",
        ],
    );
}

#[test]
fn prune_packed_dry_run_is_quiet_when_there_are_no_packed_loose_objects() {
    let t = repo();
    t.both("repo", &["prune-packed", "--dry-run"]);
}

#[test]
fn unpack_objects_writes_objects_from_a_valid_pack() {
    let t = repo();
    let (pack, _) = test_pack();
    t.both_stdin("repo", &["unpack-objects", "-q"], &pack);
    t.assert_same_state("repo");
}

#[test]
fn index_pack_indexes_and_keeps_a_pack_read_from_stdin() {
    let t = repo();
    let (pack, checksum) = test_pack();
    t.both_stdin("repo", &["index-pack", "--stdin", "--keep"], &pack);
    t.both(
        "repo",
        &[
            "index-pack",
            "--verify",
            &format!(".git/objects/pack/pack-{checksum}.pack"),
        ],
    );
    t.both(
        "repo",
        &[
            "verify-pack",
            &format!(".git/objects/pack/pack-{checksum}.idx"),
        ],
    );
    t.assert_same_state("repo");
}

fn test_pack() -> (Vec<u8>, String) {
    use ori_core::hash::HashKind;
    use ori_core::object::ObjectKind;
    use ori_core::packfile::{PackInputObject, PackWriter};
    let pack = PackWriter::new(HashKind::Sha1, Default::default())
        .write(&[PackInputObject::new(ObjectKind::Blob, b"orphan\n".to_vec())])
        .unwrap();
    (pack.bytes, pack.checksum.to_string())
}

#[test]
fn show_index_reports_version_two_offsets_and_crcs() {
    use ori_core::hash::HashKind;
    use ori_core::object::ObjectKind;
    use ori_core::packfile::{PackIndex, PackInputObject, PackParser, PackWriter};
    use std::io::Cursor;

    let t = repo();
    let pack = PackWriter::new(HashKind::Sha1, Default::default())
        .write(&[PackInputObject::new(
            ObjectKind::Blob,
            b"show-index\\n".to_vec(),
        )])
        .unwrap();
    let parsed = PackParser::new(HashKind::Sha1)
        .parse(Cursor::new(&pack.bytes), |_| Ok(None))
        .unwrap();
    let index = PackIndex::from_pack(&parsed, HashKind::Sha1)
        .unwrap()
        .write_v2()
        .unwrap();
    t.both_stdin("repo", &["show-index"], &index);
}

#[test]
fn commit_graph_write_and_verify_round_trip() {
    let t = repo();
    t.both("repo", &["commit-graph", "write", "--reachable"]);
    t.both("repo", &["commit-graph", "verify"]);
}

#[test]
fn gc_auto_and_maintenance_task_dispatch_are_quiet_on_small_repositories() {
    let t = repo();
    t.both("repo", &["gc", "--auto"]);
    t.both("repo", &["maintenance", "run", "--task=commit-graph"]);
    t.both("repo", &["commit-graph", "verify"]);
}

#[test]
fn multi_pack_index_write_and_verify_round_trip() {
    let t = repo();
    t.both("repo", &["repack", "-a", "-d", "-q"]);
    t.both("repo", &["multi-pack-index", "write"]);
    t.both("repo", &["multi-pack-index", "verify"]);
}
