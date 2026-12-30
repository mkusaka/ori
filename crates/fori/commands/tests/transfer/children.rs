use super::{Recursion, Task};
use crate::{revision, submodule::children::context};
use fori_core::Sha1;
use fori_repo::Repository;
use std::fs;

#[test]
fn child_preview_cannot_authorize_a_different_repository_state() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-push-child-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let child = root.join("sub");
    for dir in [&root, &child] {
        let git = dir.join(".git");
        fs::create_dir_all(git.join("objects"))?;
        fs::create_dir_all(git.join("refs/heads"))?;
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n")?;
    }
    let mut sink = std::io::sink();
    let parent = context(Repository::discover_child(&root, &[])?, root.clone(), &[], &mut sink);
    let config = child.join(".git/config");
    let original = b"[remote \"origin\"]\nurl = ../peer\n";
    fs::write(&config, original)?;
    let repo = Repository::discover_child(&child, &[])?;
    let task = Task {
        path: b"sub".to_vec(),
        head: revision::head::<Sha1>(&repo.layout)?,
        repo,
        required: Vec::new(),
        recursion: Recursion::No,
    };
    task.open(&parent)?;
    fs::write(&config, b"[remote \"origin\"]\nurl = ../other\n")?;
    assert!(task.open(&parent).is_err());
    fs::write(&config, b"[remote \"origin\"]\nurl = ../peer\n# comment\n")?;
    task.open(&parent)?;
    fs::write(child.join(".git/HEAD"), b"ref: refs/heads/other\n")?;
    assert!(task.open(&parent).is_err());
    fs::write(child.join(".git/HEAD"), b"ref: refs/heads/main\n")?;
    fs::write(child.join(".git/refs/heads/main"), format!("{}\n", "ab".repeat(20)))?;
    assert!(task.open(&parent).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
