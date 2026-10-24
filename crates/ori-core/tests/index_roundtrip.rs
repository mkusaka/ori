use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::ObjectId;
use ori_core::hash::HashKind;
use ori_core::index::Index;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Repo {
    root: PathBuf,
    work: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ori-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        let repo = Self { root, work };
        repo.git(&["init", "-q"]);
        repo
    }

    fn new_sha256() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ori-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        let repo = Self { root, work };
        repo.git(&["init", "-q", "--object-format=sha256"]);
        repo
    }

    fn git(&self, args: &[&str]) -> Output {
        self.git_input(args, b"")
    }

    fn git_input(&self, args: &[&str], input: &[u8]) -> Output {
        use std::io::Write;
        let reference = std::env::var_os("ORI_REFERENCE_GIT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
            });
        let mut command = Command::new(reference);
        command
            .args(args)
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_AUTHOR_DATE", "1112911993 -0700")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_COMMITTER_DATE", "1112911993 -0700");
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn run(&self, args: &[&str]) {
        let out = self.git(args);
        assert!(
            out.status.success(),
            "reference git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(&self, path: &str, contents: &[u8]) {
        let full = self.work.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, contents).unwrap();
    }

    fn add_commit(&self, paths: &[&str], message: &str) {
        let mut add = vec!["add"];
        add.extend_from_slice(paths);
        self.run(&add);
        self.run(&["commit", "-qm", message]);
    }

    fn index_path(&self) -> PathBuf {
        self.work.join(".git/index")
    }

    fn assert_matches_ls_files_and_roundtrips(&self, expected_kind: HashKind) -> Index {
        let path = self.index_path();
        let original = fs::read(&path).unwrap();
        let index = Index::read(&path).unwrap();
        assert_eq!(
            index
                .entries
                .iter()
                .map(|e| e.oid.kind())
                .collect::<Vec<_>>(),
            vec![expected_kind; index.entries.len()]
        );
        let listing = if index.extensions.iter().any(|e| e.signature() == *b"sdir") {
            self.git(&["ls-files", "--sparse", "--stage", "-z"])
        } else {
            self.git(&["ls-files", "--stage", "-z"])
        };
        let expected = parse_ls_files(&listing.stdout, expected_kind);
        let actual = index
            .entries
            .iter()
            .map(|e| (e.mode, e.oid, e.stage(), e.path.clone()))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert_eq!(
            index.encode().unwrap(),
            original,
            "index encoding was not byte exact"
        );
        let is_split = index.extensions.iter().any(|e| e.signature() == *b"link");
        let has_zero_trailer = original[original.len() - expected_kind.size()..]
            .iter()
            .all(|byte| *byte == 0);
        if !is_split && !has_zero_trailer {
            let mut canonical = Index::new(index.version, expected_kind).unwrap();
            canonical.entries = index.entries.clone();
            canonical.extensions = index.extensions.clone();
            assert_eq!(
                canonical.encode().unwrap(),
                original,
                "canonical writer differed from Git"
            );
        }
        index
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn parse_ls_files(output: &[u8], kind: HashKind) -> Vec<(u32, ObjectId, u8, Vec<u8>)> {
    let mut entries = Vec::new();
    for record in output.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = record.iter().position(|&b| b == b'\t').unwrap();
        let fields = record[..tab].split(|&b| b == b' ').collect::<Vec<_>>();
        let mode = u32::from_str_radix(std::str::from_utf8(fields[0]).unwrap(), 8).unwrap();
        let oid = ObjectId::from_hex(kind, std::str::from_utf8(fields[1]).unwrap()).unwrap();
        let stage = std::str::from_utf8(fields[2]).unwrap().parse().unwrap();
        entries.push((mode, oid, stage, record[tab + 1..].to_vec()));
    }
    entries
}

#[test]
fn reads_and_rewrites_plain_v2_index() {
    let repo = Repo::new();
    repo.write("alpha", b"one\n");
    repo.write("dir/beta", b"two\n");
    repo.add_commit(&["."], "files");
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert_eq!(index.version, 2);
}

#[test]
fn reads_v3_extended_flags_and_preserves_them() {
    let repo = Repo::new();
    repo.write("intent", b"new\n");
    repo.write("skip", b"present\n");
    repo.run(&["add", "skip"]);
    repo.run(&["add", "-N", "intent"]);
    repo.run(&["update-index", "--skip-worktree", "skip"]);
    repo.run(&["update-index", "--index-version", "3"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert_eq!(index.version, 3);
    assert!(
        index
            .entries
            .iter()
            .any(|e| e.path == b"intent" && e.flags.intent_to_add)
    );
    assert!(
        index
            .entries
            .iter()
            .any(|e| e.path == b"skip" && e.flags.skip_worktree)
    );
}

#[test]
fn reads_and_rewrites_v4_path_compression() {
    let repo = Repo::new();
    repo.write("common/alpha", b"a");
    repo.write("common/alpine", b"b");
    repo.write("common/beta", b"c");
    repo.run(&["add", "."]);
    repo.run(&["update-index", "--index-version", "4"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert_eq!(index.version, 4);
}

#[test]
fn reads_unmerged_stages_from_a_real_conflict() {
    let repo = Repo::new();
    repo.write("conflict", b"base\n");
    repo.add_commit(&["conflict"], "base");
    repo.run(&["checkout", "-qb", "side"]);
    repo.write("conflict", b"side\n");
    repo.add_commit(&["conflict"], "side");
    repo.run(&["checkout", "-q", "master"]);
    repo.write("conflict", b"main\n");
    repo.add_commit(&["conflict"], "main");
    let merge = repo.git(&["merge", "side"]);
    assert!(!merge.status.success());
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert_eq!(
        index.entries.iter().map(|e| e.stage()).collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[test]
fn reads_resolve_undo_after_conflict_resolution() {
    let repo = Repo::new();
    repo.write("conflict", b"base\n");
    repo.add_commit(&["conflict"], "base");
    repo.run(&["checkout", "-qb", "side"]);
    repo.write("conflict", b"side\n");
    repo.add_commit(&["conflict"], "side");
    repo.run(&["checkout", "-q", "master"]);
    repo.write("conflict", b"main\n");
    repo.add_commit(&["conflict"], "main");
    assert!(!repo.git(&["merge", "side"]).status.success());
    repo.write("conflict", b"resolved\n");
    repo.run(&["add", "conflict"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.extensions.iter().any(|e| e.signature() == *b"REUC"));
}

#[test]
fn reads_cache_tree_after_write_tree() {
    let repo = Repo::new();
    repo.write("dir/file", b"content\n");
    repo.run(&["add", "."]);
    repo.run(&["write-tree"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.extensions.iter().any(|e| e.signature() == *b"TREE"));
}

#[test]
fn reads_split_index_and_shared_index() {
    let repo = Repo::new();
    repo.write("alpha", b"a");
    repo.write("beta", b"b");
    repo.run(&["add", "."]);
    repo.run(&["update-index", "--split-index"]);
    repo.write("alpha", b"updated alpha");
    repo.run(&["add", "alpha"]);
    repo.run(&["update-index", "--force-remove", "beta"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.extensions.iter().any(|e| e.signature() == *b"link"));
    let shared = fs::read_dir(repo.work.join(".git"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("sharedindex.")
        })
        .expect("shared index file");
    let bytes = fs::read(&shared).unwrap();
    assert_eq!(Index::read(&shared).unwrap().encode().unwrap(), bytes);
}

#[test]
fn reads_untracked_cache_after_status() {
    let repo = Repo::new();
    repo.write("tracked", b"tracked\n");
    repo.add_commit(&["tracked"], "tracked");
    repo.run(&["update-index", "--untracked-cache"]);
    repo.run(&["status", "--short"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.extensions.iter().any(|e| e.signature() == *b"UNTR"));
}

#[test]
fn reads_sparse_index_and_sparse_directory_entries() {
    let repo = Repo::new();
    repo.write("keep/file", b"kept\n");
    repo.write("omit/file", b"omitted\n");
    repo.add_commit(&["."], "files");
    repo.run(&["sparse-checkout", "init", "--cone", "--sparse-index"]);
    repo.run(&["sparse-checkout", "set", "keep"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.extensions.iter().any(|e| e.signature() == *b"sdir"));
    assert!(
        index
            .entries
            .iter()
            .any(|e| e.mode == 0o040000 && e.path.ends_with(b"/"))
    );
}

#[test]
fn accepts_index_skip_hash_zero_trailer() {
    let repo = Repo::new();
    repo.write("tracked", b"content\n");
    repo.run(&["add", "tracked"]);
    repo.run(&["config", "index.skipHash", "true"]);
    repo.write("tracked", b"changed\n");
    repo.run(&["add", "tracked"]);
    let bytes = fs::read(repo.index_path()).unwrap();
    assert!(
        bytes[bytes.len() - HashKind::Sha1.size()..]
            .iter()
            .all(|b| *b == 0)
    );
    repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
}

#[test]
fn handles_non_utf8_and_long_paths() {
    let repo = Repo::new();
    repo.write("invalid-name", b"non-utf8\n");
    repo.run(&["add", "invalid-name"]);
    // macOS filesystems reject non-UTF-8 filenames. Start from a real Git
    // index fixture, replace an equal-length path byte, and recompute Git's
    // checksum so both readers process a valid index encoding.
    let mut bytes = fs::read(repo.index_path()).unwrap();
    let old = b"invalid-name";
    let new = b"invalid-\xffame";
    let position = bytes
        .windows(old.len())
        .position(|window| window == old)
        .unwrap();
    bytes[position..position + old.len()].copy_from_slice(new);
    let checksum = HashKind::Sha1.digest(&bytes[..bytes.len() - HashKind::Sha1.size()]);
    let trailer = bytes.len() - HashKind::Sha1.size();
    bytes[trailer..].copy_from_slice(&checksum);
    fs::write(repo.index_path(), bytes).unwrap();

    let oid = String::from_utf8(
        repo.git_input(&["hash-object", "-w", "--stdin"], b"long path\n")
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    let long_path = format!("long/{}", "x".repeat(5000));
    let record = format!("100644 {oid}\t{long_path}\0");
    let out = repo.git_input(&["update-index", "-z", "--index-info"], record.as_bytes());
    assert!(
        out.status.success(),
        "update-index --index-info: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    repo.run(&["update-index", "--index-version", "4"]);
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha1);
    assert!(index.entries.iter().any(|e| e.path.contains(&0xff)));
    assert!(index.entries.iter().any(|e| e.path.len() > 0x0fff));
}

#[test]
fn lookup_insert_remove_and_directory_iteration_use_byte_order() {
    let repo = Repo::new();
    repo.write("dir/nested/leaf", b"leaf");
    repo.write("dir/near", b"near");
    repo.write("outside", b"outside");
    repo.run(&["add", "."]);
    let mut index = Index::read(repo.index_path()).unwrap();
    assert!(index.find(b"dir/near", 0).is_some());
    assert_eq!(index.iter_directory(b"dir").count(), 2);
    let mut inserted = index.entries[0].clone();
    inserted.path = b"aaa".to_vec();
    assert!(index.insert(inserted).unwrap().is_none());
    assert_eq!(index.entries[0].path, b"aaa");
    assert_eq!(index.remove(b"aaa", 0).unwrap().path, b"aaa");
    assert!(index.find(b"aaa", 0).is_none());
}

#[test]
fn reads_sha256_repository_index() {
    let repo = Repo::new_sha256();
    repo.write("file", b"sha256\n");
    repo.add_commit(&["file"], "sha256");
    let index = repo.assert_matches_ls_files_and_roundtrips(HashKind::Sha256);
    assert_eq!(index.entries[0].oid.as_bytes().len(), 32);
    let zero_hash = index.encode_with_skip_hash(true).unwrap();
    assert!(
        zero_hash[zero_hash.len() - HashKind::Sha256.size()..]
            .iter()
            .all(|byte| *byte == 0)
    );
    assert_eq!(Index::decode(&zero_hash).unwrap().entries, index.entries);
}

#[test]
fn preserves_every_recognized_and_optional_extension_payload() {
    use ori_core::index::IndexExtension;
    let mut index = Index::new(4, HashKind::Sha1).unwrap();
    index.extensions = vec![
        IndexExtension::CacheTree(b"cache-tree".to_vec()),
        IndexExtension::ResolveUndo(b"resolve-undo".to_vec()),
        IndexExtension::Link(b"split-index".to_vec()),
        IndexExtension::UntrackedCache(b"untracked".to_vec()),
        IndexExtension::FsMonitor(b"fsmonitor".to_vec()),
        IndexExtension::EndOfIndex(b"eoie".to_vec()),
        IndexExtension::IndexEntryOffsetTable(b"ieot".to_vec()),
        IndexExtension::SparseDirectory(b"sparse".to_vec()),
        IndexExtension::Unknown {
            signature: *b"XOPT",
            data: b"optional".to_vec(),
        },
    ];
    let bytes = index.encode().unwrap();
    let decoded = Index::decode(&bytes).unwrap();
    assert_eq!(decoded.extensions, index.extensions);
    assert_eq!(decoded.encode().unwrap(), bytes);
}

#[test]
fn rejects_corrupt_checksum() {
    let repo = Repo::new();
    repo.write("file", b"x");
    repo.run(&["add", "file"]);
    let mut bytes = fs::read(repo.index_path()).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    assert!(
        Index::decode(&bytes)
            .unwrap_err()
            .to_string()
            .contains("checksum")
    );
}

#[test]
fn rejects_unknown_mandatory_extension() {
    let repo = Repo::new();
    repo.write("file", b"x");
    repo.run(&["add", "file"]);
    let mut bytes = fs::read(repo.index_path()).unwrap();
    let body_len = bytes.len() - HashKind::Sha1.size();
    bytes.splice(body_len..body_len, b"abcd\0\0\0\0".iter().copied());
    let checksum = HashKind::Sha1.digest(&bytes[..bytes.len() - HashKind::Sha1.size()]);
    let start = bytes.len() - HashKind::Sha1.size();
    bytes[start..].copy_from_slice(&checksum);
    let err = Index::decode(&bytes).unwrap_err().to_string();
    assert_eq!(
        err,
        "error: index uses abcd extension, which we do not understand\nfatal: index file corrupt"
    );
}
