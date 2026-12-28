use super::{Plan, Worktree};
use fori_core::{Id, RepoPath, Sha256};
use fori_diff::Item;
use fori_repo::Config;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::PathBuf,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Scratch(PathBuf);
impl Scratch {
    fn new(label: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("fori-checkout-{}-{label}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn replacement_link_cannot_redirect_unlink_or_create() -> TestResult {
    let scratch = Scratch::new("link")?;
    let root = scratch.0.join("root");
    fs::create_dir(&root)?;
    let tree = Worktree::open(&root, &Config::default())?;
    let path = RepoPath::new(b"parent/leaf")?;
    let plan = Plan::<Sha256> {
        removals: vec![path],
        directories: vec![RepoPath::new(b"parent")?],
        files: vec![(path, Item { mode: 0o100644, id: Id::null() })],
        edits: Vec::new(),
    };
    let victim = scratch.0.join("leaf");
    fs::write(&victim, b"keep")?;
    symlink("..", root.join("parent"))?;
    assert!(tree.execute(&plan, |_| Ok(vec![b"replacement".to_vec()])).is_err());
    assert_eq!(fs::read(&victim)?, b"keep");
    fs::remove_file(root.join("parent"))?;
    fs::remove_file(&victim)?;
    assert!(
        tree.execute(&plan, |_| {
            fs::remove_dir(root.join("parent")).unwrap();
            symlink("..", root.join("parent")).unwrap();
            Ok(vec![b"redirected".to_vec()])
        })
        .is_err()
    );
    assert!(!victim.exists());
    Ok(())
}

#[test]
fn modes_and_stats_follow_the_written_file() -> TestResult {
    let scratch = Scratch::new("stats")?;
    let tree = Worktree::open(&scratch.0, &Config::default())?;
    let plan = Plan::<Sha256> {
        removals: Vec::new(),
        directories: vec![RepoPath::new(b"dir")?],
        files: vec![
            (RepoPath::new(b"dir/script")?, Item { mode: 0o100755, id: Id::null() }),
            (RepoPath::new(b"link")?, Item { mode: 0o120000, id: Id::null() }),
        ],
        edits: Vec::new(),
    };
    let stats = tree.execute(&plan, |_| Ok(vec![b"#!/bin/sh\n".to_vec(), b"dir/script".to_vec()]))?;
    let script = fs::metadata(scratch.0.join("dir/script"))?;
    assert_ne!(script.mode() & 0o100, 0);
    assert_eq!(stats.first(), Some(&fori_index::StatData::from(&script)));
    assert_eq!(fs::read_link(scratch.0.join("link"))?, PathBuf::from("dir/script"));
    assert!(tree.execute(&plan, |_| Ok(vec![vec![], vec![]])).is_err());
    assert_eq!(fs::read(scratch.0.join("dir/script"))?, b"#!/bin/sh\n");
    Ok(())
}
