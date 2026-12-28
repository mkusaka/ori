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
        let original = fs::read(&file)?;
        edits::<H>(&repo, &file)?;
        fs::write(&file, original)?;
    }
    Ok(())
}
fn edits<H: HashKind>(repo: &Repo, file: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use fori_index::{Edit, Entry};
    let mut candidate = fs::read(file)?;
    let mut seed = 13u32;
    let id = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, b"data")?;
    for name in [
        "prefix-0003/sub",
        "prefix-0003",
        "prefix-0020",
        "prefix-0000",
        "prefix-0200",
        "new/sub",
        "new/another",
        "prefix-0030",
    ] {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let index = Index::<H>::parse(candidate)?;
        candidate = Vec::new();
        let edit = if seed % 4 == 1 {
            repo.git(&["update-index", "--force-remove", "--", name]);
            Edit::Remove(name.as_bytes())
        } else {
            let mode = if seed & 0x100 == 0 { 0o100644 } else { 0o100755 };
            repo.git(&[
                "update-index",
                "--add",
                "--replace",
                "--cacheinfo",
                &format!("{mode:o},{},{name}", id.hex().as_str()),
            ]);
            Edit::Put(Entry {
                path: name.as_bytes(),
                stage: 0,
                id,
                mode,
                flags: Default::default(),
                stat: Default::default(),
            })
        };
        index.write(&[edit], &Default::default(), &mut candidate)?;
        let upstream = Index::<H>::parse(fs::read(file)?)?;
        let result = Index::<H>::parse(candidate.clone())?;
        assert_eq!(result.extension(b"TREE"), upstream.extension(b"TREE"), "{name}");
    }
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let expected = repo.git(&list);
    let tree = repo.git(&["write-tree"]);
    fs::write(file, candidate)?;
    assert_eq!(repo.git(&list), expected);
    assert_eq!(repo.git(&["write-tree"]), tree);
    repo.git(&["fsck"]);
    Ok(())
}
#[test]
fn versions() -> Result<(), Box<dyn std::error::Error>> {
    check::<Sha1>()?;
    check::<Sha256>()
}
