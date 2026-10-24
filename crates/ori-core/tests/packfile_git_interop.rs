mod packfile_support;

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};

use ori_core::hash::HashKind;
use ori_core::object::ObjectKind;
use ori_core::oid::ObjectId;
use ori_core::packfile::{
    BaseObject, MultiPackIndex, PackIndex, PackInputObject, PackParser, PackWriteOptions,
    PackWriter, write_reverse_index,
};
use packfile_support::{TempDir, add_commit, all_objects, init_repo, run_git};

struct ChunkedReader<R> {
    inner: R,
    max_chunk: usize,
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let length = bytes.len().min(self.max_chunk);
        self.inner.read(&mut bytes[..length])
    }
}

fn hash_kind(format: &str) -> HashKind {
    match format {
        "sha1" => HashKind::Sha1,
        "sha256" => HashKind::Sha256,
        _ => unreachable!(),
    }
}

fn parse_git_pack(format: &str) {
    let temp = TempDir::new();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo, format);

    for revision in 0..12 {
        let mut data = format!("header {revision}\n").into_bytes();
        data.extend(std::iter::repeat_n(b'x', 8192));
        data.extend_from_slice(format!("\nfooter {revision}\n").as_bytes());
        add_commit(&repo, "history.txt", &data, &format!("revision {revision}"));
    }
    run_git(
        &repo,
        &[
            "-c",
            "pack.writeReverseIndex=true",
            "repack",
            "-adf",
            "--window=10",
            "--depth=50",
        ],
        None,
    );
    let pack_dir = repo.join(".git/objects/pack");
    let pack_path = std::fs::read_dir(&pack_dir)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .unwrap();
    let pack_bytes = std::fs::read(&pack_path).unwrap();
    let kind = hash_kind(format);
    let parsed = PackParser::new(kind)
        .parse(Cursor::new(&pack_bytes), |_| Ok(None))
        .unwrap();

    let expected = all_objects(&repo);
    let expected_by_id: BTreeMap<_, _> = expected
        .into_iter()
        .map(|(oid, object_kind, data)| (oid, (object_kind, data)))
        .collect();
    let actual_by_id: BTreeMap<_, _> = parsed
        .objects
        .iter()
        .map(|object| {
            (
                object.oid.to_hex(),
                (object.kind.as_str().to_owned(), object.data.clone()),
            )
        })
        .collect();
    assert_eq!(actual_by_id, expected_by_id);
    assert!(parsed.objects.iter().any(|object| object.is_delta));

    let index = PackIndex::from_pack(&parsed, kind).unwrap();
    assert_eq!(
        index.write_v2().unwrap(),
        std::fs::read(pack_path.with_extension("idx")).unwrap()
    );
    let v1_path = temp.path().join("git-v1.idx");
    run_git(
        &repo,
        &[
            "index-pack",
            "--index-version=1",
            "-o",
            v1_path.to_str().unwrap(),
            pack_path.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(index.write_v1().unwrap(), std::fs::read(v1_path).unwrap());
    assert_eq!(
        write_reverse_index(&index).unwrap(),
        std::fs::read(pack_path.with_extension("rev")).unwrap()
    );

    run_git(&repo, &["multi-pack-index", "write"], None);
    let midx_bytes = std::fs::read(pack_dir.join("multi-pack-index")).unwrap();
    let midx = MultiPackIndex::parse(&midx_bytes, kind).unwrap();
    for object in &parsed.objects {
        let location = midx
            .lookup(&object.oid)
            .unwrap_or_else(|| panic!("missing {} in MIDX", object.oid));
        assert_eq!(location.offset, object.offset);
    }

    let pack_name = pack_path
        .with_extension("idx")
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .as_bytes()
        .to_vec();
    let generated_midx = MultiPackIndex::write(
        kind,
        &[ori_core::packfile::MidxPack::new(pack_name, index.clone())],
    )
    .unwrap();
    let generated = MultiPackIndex::parse(&generated_midx, kind).unwrap();
    for object in &parsed.objects {
        assert_eq!(generated.lookup(&object.oid).unwrap().offset, object.offset);
    }
    std::fs::write(pack_dir.join("multi-pack-index"), generated_midx).unwrap();
    run_git(&repo, &["multi-pack-index", "verify"], None);
}

#[test]
fn parses_sha1_and_sha256_git_packs_and_reproduces_indexes() {
    parse_git_pack("sha1");
    parse_git_pack("sha256");
}

#[test]
fn ori_pack_is_accepted_by_git_and_round_trips_contents() {
    let temp = TempDir::new();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo, "sha1");

    let base = b"common content line\n".repeat(1024);
    let mut changed = base.clone();
    changed.splice(7000..7010, b"changed!!!".iter().copied());
    let base_object = PackInputObject::new(ObjectKind::Blob, base.clone()).with_name_hash(77);
    let base_oid = base_object.oid(HashKind::Sha1).unwrap();
    let changed_object = PackInputObject::new(ObjectKind::Blob, changed.clone())
        .with_name_hash(77)
        .with_preferred_base(base_oid);
    let written = PackWriter::new(HashKind::Sha1, PackWriteOptions::default())
        .write(&[base_object, changed_object])
        .unwrap();
    let parsed = PackParser::new(HashKind::Sha1)
        .parse(Cursor::new(&written.bytes), |_| Ok(None))
        .unwrap();
    assert!(parsed.objects.iter().any(|object| object.is_delta));
    assert_eq!(parsed.objects.len(), 2);

    let ref_objects = [
        PackInputObject::new(ObjectKind::Blob, base.clone()).with_name_hash(77),
        PackInputObject::new(ObjectKind::Blob, changed.clone())
            .with_name_hash(77)
            .with_preferred_base(base_oid),
    ];
    let ref_options = PackWriteOptions {
        delta_base_offset: false,
        ..PackWriteOptions::default()
    };
    let ref_written = PackWriter::new(HashKind::Sha1, ref_options)
        .write(&ref_objects)
        .unwrap();
    let ref_parsed = PackParser::new(HashKind::Sha1)
        .parse(Cursor::new(&ref_written.bytes), |_| Ok(None))
        .unwrap();
    assert!(ref_parsed.objects.iter().any(|object| object.is_delta));
    let ref_path = temp.path().join("ori-ref.pack");
    std::fs::write(&ref_path, ref_written.bytes).unwrap();
    run_git(
        &repo,
        &["index-pack", "--strict", ref_path.to_str().unwrap()],
        None,
    );
    run_git(
        &repo,
        &[
            "verify-pack",
            "-v",
            ref_path.with_extension("idx").to_str().unwrap(),
        ],
        None,
    );

    let standalone_pack = temp.path().join("ori.pack");
    std::fs::write(&standalone_pack, &written.bytes).unwrap();
    run_git(
        &repo,
        &["index-pack", "--strict", standalone_pack.to_str().unwrap()],
        None,
    );
    run_git(
        &repo,
        &[
            "verify-pack",
            "-v",
            standalone_pack.with_extension("idx").to_str().unwrap(),
        ],
        None,
    );

    let index = PackIndex::from_pack(&parsed, HashKind::Sha1).unwrap();
    let object_dir = repo.join(".git/objects/pack");
    std::fs::create_dir_all(&object_dir).unwrap();
    let pack_name = format!("pack-{}", parsed.checksum.to_hex());
    std::fs::copy(
        &standalone_pack,
        object_dir.join(format!("{pack_name}.pack")),
    )
    .unwrap();
    std::fs::write(
        object_dir.join(format!("{pack_name}.idx")),
        index.write_v2().unwrap(),
    )
    .unwrap();
    run_git(&repo, &["fsck", "--full"], None);
    for object in &parsed.objects {
        let output = run_git(&repo, &["cat-file", "blob", &object.oid.to_hex()], None);
        assert_eq!(output.stdout, object.data);
    }
}

#[test]
fn parses_ref_deltas_and_thin_packs_with_external_bases() {
    let temp = TempDir::new();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo, "sha1");

    let mut base = vec![0_u8; 64 * 1024];
    let mut state = 0x1234_5678_u64;
    for byte in &mut base {
        state = state
            .wrapping_mul(2862933555777941757)
            .wrapping_add(3037000493);
        *byte = (state >> 33) as u8;
    }
    add_commit(&repo, "large.bin", &base, "base");
    let mut changed = base.clone();
    changed[30_000..30_013].copy_from_slice(b"changed-bytes");
    add_commit(&repo, "large.bin", &changed, "changed");

    let full_ref_pack = run_git(
        &repo,
        &[
            "pack-objects",
            "--stdout",
            "--window=10",
            "--depth=50",
            "--no-reuse-delta",
            "--revs",
        ],
        Some(b"HEAD\n"),
    )
    .stdout;
    let parsed_ref = PackParser::new(HashKind::Sha1)
        .parse(Cursor::new(full_ref_pack), |_| Ok(None))
        .unwrap();
    assert!(parsed_ref.objects.iter().any(|object| object.is_delta));

    let all = all_objects(&repo);
    let external: HashMap<_, _> = all
        .iter()
        .map(|(oid, kind, data)| {
            let oid = ObjectId::from_hex(HashKind::Sha1, oid).unwrap();
            let kind = ObjectKind::parse(kind.as_bytes()).unwrap();
            (
                oid,
                BaseObject {
                    kind,
                    data: data.clone(),
                },
            )
        })
        .collect();
    let thin_bytes = run_git(
        &repo,
        &[
            "pack-objects",
            "--stdout",
            "--thin",
            "--window=10",
            "--depth=50",
            "--no-reuse-delta",
            "--revs",
        ],
        Some(b"HEAD\n^HEAD~1\n"),
    )
    .stdout;
    let mut used_external_base = false;
    let parsed_thin = PackParser::new(HashKind::Sha1)
        .parse(Cursor::new(thin_bytes), |oid| {
            let found = external.get(oid).cloned();
            used_external_base |= found.is_some();
            Ok(found)
        })
        .unwrap();
    assert!(
        used_external_base,
        "thin pack should resolve an external delta base"
    );
    assert!(parsed_thin.objects.iter().any(|object| object.is_delta));
    for object in &parsed_thin.objects {
        let expected = external.get(&object.oid).unwrap();
        assert_eq!(object.kind, expected.kind);
        assert_eq!(object.data, expected.data);
    }
}

#[test]
fn sha256_writer_uses_repository_hash_kind() {
    let object = PackInputObject::new(ObjectKind::Blob, b"sha256 pack".to_vec());
    let written = PackWriter::new(HashKind::Sha256, PackWriteOptions::default())
        .write(&[object])
        .unwrap();
    let parsed = PackParser::new(HashKind::Sha256)
        .parse(
            ChunkedReader {
                inner: Cursor::new(&written.bytes),
                max_chunk: 3,
            },
            |_| Ok(None),
        )
        .unwrap();
    assert_eq!(parsed.objects[0].oid.kind(), HashKind::Sha256);
    assert_eq!(parsed.objects[0].data, b"sha256 pack");
    assert_eq!(parsed.checksum.kind(), HashKind::Sha256);
}
