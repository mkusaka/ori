use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub fn git() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
}

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ori-packfile-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn run_git(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Output {
    let mut command = Command::new(git());
    command
        .current_dir(cwd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if input.is_some() {
        command.stdin(std::process::Stdio::piped());
    }
    let mut child = command.spawn().unwrap();
    if let Some(input) = input {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed ({}):\n{}",
        args,
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

pub fn init_repo(path: &Path, object_format: &str) {
    let mut args = vec!["init", "-q"];
    if object_format != "sha1" {
        args.push("--object-format=sha256");
    }
    run_git(path, &args, None);
    run_git(path, &["config", "user.name", "Pack Test"], None);
    run_git(
        path,
        &["config", "user.email", "pack@example.invalid"],
        None,
    );
}

pub fn add_commit(path: &Path, name: &str, content: &[u8], message: &str) {
    std::fs::write(path.join(name), content).unwrap();
    run_git(path, &["add", name], None);
    run_git(path, &["commit", "-q", "-m", message], None);
}

pub fn all_objects(path: &Path) -> Vec<(String, String, Vec<u8>)> {
    let output = run_git(path, &["cat-file", "--batch-all-objects", "--batch"], None);
    parse_batch(&output.stdout)
}

pub fn parse_batch(bytes: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    let mut result = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let line_end = bytes[pos..].iter().position(|&b| b == b'\n').unwrap() + pos;
        let header = std::str::from_utf8(&bytes[pos..line_end]).unwrap();
        let mut fields = header.split(' ');
        let oid = fields.next().unwrap().to_owned();
        let kind = fields.next().unwrap().to_owned();
        let size: usize = fields.next().unwrap().parse().unwrap();
        pos = line_end + 1;
        let end = pos + size;
        result.push((oid, kind, bytes[pos..end].to_vec()));
        assert_eq!(bytes[end], b'\n');
        pos = end + 1;
    }
    result
}
