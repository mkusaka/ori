//! Exchanges loose objects with upstream git, which is a test observer only.
//! One test per process, since the repository is found from the current
//! directory.
//!
//! Upstream is looked for in `$ORI_WORK/upstream`, and otherwise in
//! `.work/upstream` below any parent directory. The tests are skipped with a
//! message when it has not been built.

use gitcore::hex::get_oid_hex;
use gitcore::object::ObjectType;
use gitcore::repository::the_repository;
use gitcore::setup::setup_git_directory;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
    }
    found
}

struct Repo {
    upstream: PathBuf,
    dir: PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Repo {
    fn new(format: &str) -> Option<Repo> {
        let upstream = upstream()?;
        let dir = std::env::temp_dir().join(format!("loose-objects-test-{format}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let repo = Repo { upstream, dir };
        repo.git(&["init", "-q", "--object-format", format, "."], b"");
        repo.git(&["init", "-q", "--bare", "--object-format", format, "alt.git"], b"");
        Some(repo)
    }

    fn git(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new(self.upstream.join("git"))
            .arg(format!("--exec-path={}", self.upstream.display()))
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TEMPLATE_DIR", "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        out.stdout
    }

    fn hash_object(&self, repo: &str, ty: &str, data: &[u8]) -> String {
        let out = self.git(&["-C", repo, "hash-object", "-w", "-t", ty, "--stdin"], data);
        String::from_utf8(out).unwrap().trim_end().to_owned()
    }
}

/// Contents with sizes around the buffers of the implementation.
fn samples() -> Vec<Vec<u8>> {
    let mut x = 1u32;
    let mut noise = |n: usize| -> Vec<u8> {
        std::iter::repeat_with(|| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .take(n)
        .collect()
    };
    let mut all: Vec<Vec<u8>> =
        [0, 1, 20, 22, 23, 24, 25, 31, 32, 33, 4086, 4096, 4097, 70_000].into_iter().map(&mut noise).collect();
    all.push(b"hello\n".to_vec());
    all.push(vec![b'a'; 1_000_000]);
    all
}

fn exchange(format: &str) {
    let Some(up) = Repo::new(format) else { return };
    std::env::set_current_dir(&up.dir).unwrap();
    let repo = the_repository();
    repo.initialize();
    setup_git_directory(repo);
    let odb = repo.objects();
    let algo = repo.hash_algo();

    // Upstream to ori, from the repository itself and from an alternate that is
    // only added once the object database is in use.
    let missing = get_oid_hex(&vec![b'1'; algo.hexsz()], algo).unwrap();
    assert!(odb.read_object(&missing).is_none());
    std::fs::write(up.dir.join(".git/objects/info/alternates"), "../../alt.git/objects\n").unwrap();
    for (i, data) in samples().into_iter().enumerate() {
        let hex = up.hash_object(if i % 2 == 0 { "." } else { "alt.git" }, "blob", &data);
        let oid = get_oid_hex(hex.as_bytes(), algo).unwrap();
        let (ty, content) = odb.read_object(&oid).unwrap_or_else(|| panic!("{hex} not found"));
        assert_eq!(ty, ObjectType::Blob);
        assert!(content == data, "{hex} of {} bytes differs", data.len());
    }

    // ori to upstream
    for mut data in samples() {
        data.extend_from_slice(b"written by ori");
        let oid = odb.write_object(&data, ObjectType::Blob).unwrap();
        let hex = oid.to_string();
        assert!(up.git(&["cat-file", "blob", &hex], b"") == data, "{hex}");
        let path = up.dir.join(".git/objects").join(&hex[..2]).join(&hex[2..]);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o444);
        // The same bytes on disk as upstream writes
        let ours = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(up.hash_object(".", "blob", &data), hex);
        assert!(std::fs::read(&path).unwrap() == ours, "{hex} is stored differently");
    }
    up.git(&["fsck", "--strict"], b"");

    // Corruption is noticed.
    let oid = odb.write_object(b"to be damaged", ObjectType::Blob).unwrap();
    let hex = oid.to_string();
    let path = up.dir.join(".git/objects").join(&hex[..2]).join(&hex[2..]);
    let mut raw = std::fs::read(&path).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 1;
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, raw).unwrap();
    let found = gitcore::object_file::read_loose_object(repo, path.as_os_str().as_bytes(), &oid);
    assert!(found.is_err());

    // No temporary files are left behind.
    for entry in std::fs::read_dir(up.dir.join(".git/objects")).unwrap() {
        let dir = entry.unwrap().path();
        for file in std::fs::read_dir(dir).unwrap() {
            assert!(!file.unwrap().file_name().as_bytes().starts_with(b"tmp_obj"));
        }
    }
    std::env::set_current_dir("/").unwrap();
}

#[test]
fn sha1() {
    exchange("sha1");
}

#[test]
fn sha256() {
    exchange("sha256");
}
