#![forbid(unsafe_code)]
use fori_core::{HashKind, Sha1, Sha256};
use fori_index::Index;
use std::{fs, path::PathBuf, process::Command};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn git(&self, args: &[&str]) -> Vec<u8> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let output = Command::new(git)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .expect("set FORI_GIT to upstream git");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }
}
fn check<H: HashKind>() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("fori-index-{}-{}", std::process::id(), H::FORMAT.name()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())]);
    for i in 0..140 {
        fs::write(repo.0.join(format!("prefix-{i:04}")), b"data")?;
    }
    repo.git(&["add", "."]);
    let file = repo.0.join(".git/index");
    for version in [2, 3, 4] {
        if version == 3 {
            repo.git(&["update-index", "--skip-worktree", "prefix-0001"]);
        }
        repo.git(&["update-index", &format!("--index-version={version}")]);
        let index = Index::<H>::parse(fs::read(&file)?)?;
        assert_eq!(index.version(), version);
        assert_eq!(index.len(), 140);
        let mut cursor = index.cursor();
        for i in 0..140 {
            assert_eq!(cursor.advance()?.map(|e| e.path), Some(format!("prefix-{i:04}").as_bytes()));
        }
        assert_eq!(cursor.get(b"prefix-0128", 0)?.map(|e| e.mode), Some(0o100644));
        let list = ["ls-files", "--stage", "--debug", "-v"];
        let before = repo.git(&list);
        let mut bytes = Vec::new();
        index.rewrite(false, &mut bytes)?;
        assert_eq!(bytes, fs::read(&file)?);
        fs::write(&file, bytes)?;
        assert_eq!(before, repo.git(&list));
        repo.git(&["fsck"]);
        repo.git(&["write-tree"]);
    }
    Ok(())
}
#[test]
fn versions() -> Result<(), Box<dyn std::error::Error>> {
    check::<Sha1>()?;
    check::<Sha256>()
}
