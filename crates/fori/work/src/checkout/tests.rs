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
        expected: Vec::new(),
        prune_only: Vec::new(),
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
            let mut probe = tree.candidates(true);
            assert!(probe(path)?.is_none());
            assert!(probe(RepoPath::new(b"parent/sibling")?)?.is_none());
            drop(probe);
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
fn deleting_missing_leaves_only_prunes_empty_parents() -> TestResult {
    use super::{Decision, Disk, Mode, PathState, Trees, plan};
    let scratch = Scratch::new("prune")?;
    let tree = Worktree::open(&scratch.0, &Config::default())?;
    let state = PathState {
        path: RepoPath::new(b"dir/sub/leaf")?,
        trees: Trees::One,
        index: Some(Item { mode: 0o100644, id: Id::<Sha256>::null() }),
        target: None,
        disk: Disk::Missing,
    };
    let Decision::Ready(plan) = plan([state], Mode::Discard)? else { return Err("unexpected refusal".into()) };
    fs::create_dir_all(scratch.0.join("dir/sub"))?;
    let leaf = scratch.0.join("dir/sub/leaf");
    fs::write(&leaf, b"concurrent")?;
    tree.execute(&plan, |_| Ok(Vec::new()))?;
    assert_eq!(fs::read(&leaf)?, b"concurrent");
    fs::remove_file(leaf)?;
    tree.execute(&plan, |_| Ok(Vec::new()))?;
    assert!(!scratch.0.join("dir").exists());
    Ok(())
}

#[test]
fn clone_preserves_a_directory_in_place_of_a_symlink() -> TestResult {
    let scratch = Scratch::new("clone-directory")?;
    let tree = Worktree::open(&scratch.0, &Config::default())?.for_clone();
    let dir = scratch.0.join("alias");
    fs::create_dir(&dir)?;
    fs::write(dir.join("child"), b"keep")?;
    let plan = Plan::<Sha256> {
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: vec![(RepoPath::new(b"alias")?, Item { mode: 0o120000, id: Id::null() })],
        edits: Vec::new(),
    };
    let stats = tree.execute(&plan, |_| Ok(vec![b"outside".to_vec()]))?;
    assert_eq!(stats, [fori_index::StatData::default()]);
    assert_eq!(fs::read(dir.join("child"))?, b"keep");
    Ok(())
}

#[test]
fn checkout_rechecks_planned_removals_before_deleting_any() -> TestResult {
    let scratch = Scratch::new("editor")?;
    let tree = Worktree::open(&scratch.0, &Config::default())?;
    let (a, b) = (RepoPath::new(b"a")?, RepoPath::new(b"b")?);
    fs::write(scratch.0.join("a"), b"original")?;
    fs::write(scratch.0.join("b"), b"original")?;
    let plan = Plan::<Sha256> {
        removals: vec![a, b],
        expected: vec![tree.stat(a)?, tree.stat(b)?],
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: Vec::new(),
        edits: Vec::new(),
    };
    fs::write(scratch.0.join("b"), b"editor change")?;
    assert!(tree.execute(&plan, |_| Ok(Vec::new())).is_err());
    assert_eq!(fs::read(scratch.0.join("a"))?, b"original");
    assert_eq!(fs::read(scratch.0.join("b"))?, b"editor change");
    Ok(())
}

#[test]
fn checkout_discards_only_the_observed_preimage() -> TestResult {
    let scratch = Scratch::new("discard-preimage")?;
    let path = RepoPath::new(b"file")?;
    for (case, blocked, edit) in [("discard", false, false), ("blocked", true, false), ("peer", false, true)] {
        let root = scratch.0.join(case);
        let dir = root.join("kept");
        fs::create_dir_all(&dir)?;
        let mut tree = Worktree::open(&root, &Config::default())?;
        let leaf = root.join("file");
        fs::write(&leaf, b"original")?;
        let item = Item { mode: 0o100644, id: Id::<Sha256>::null() };
        let plan = Plan {
            removals: vec![path],
            expected: vec![tree.stat(path)?],
            prune_only: Vec::new(),
            directories: Vec::new(),
            files: vec![(path, item)],
            edits: vec![(path, super::Change::Replace(Some(item)))],
        };
        let kept = dir.join("0");
        tree.save_local_inputs(fs::File::open(&dir)?, &dir, &plan, &[true]);
        let result = tree.execute(&plan, |_| {
            if blocked {
                fs::write(&leaf, b"peer replacement")
                    .map_err(|e| fori_core::Error::io("test replacement", &leaf, e))?;
            }
            Ok(vec![b"new".to_vec()])
        });
        assert_eq!(result.is_err(), blocked);
        if edit {
            fs::write(&kept, b"peer bytes")?;
        }
        assert_eq!(tree.release_inputs(result.is_ok()).is_err(), blocked || edit);
        let expected = if blocked { b"peer replacement".as_slice() } else { b"new".as_slice() };
        assert_eq!(fs::read(leaf)?, expected);
        if blocked {
            assert_eq!(fs::read(kept)?, b"original");
        } else if edit {
            assert_eq!(fs::read(kept)?, b"peer bytes");
        } else {
            assert!(!dir.exists());
        }
    }
    Ok(())
}

#[test]
fn retired_blobs_restore_only_free_paths_in_the_original_parent() -> TestResult {
    let scratch = Scratch::new("blob-rollback")?;
    let root = &scratch.0;
    let mut config = Config::default();
    config.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, b"[core]\nignorecase=false\n")?;
    let mut tree = Worktree::open(root, &config)?;
    let (peer, link, tool) = (RepoPath::new(b"peer")?, RepoPath::new(b"out/link")?, RepoPath::new(b"out/tool")?);
    fs::create_dir(root.join("out"))?;
    fs::write(root.join("peer"), b"original")?;
    fs::write(root.join("out/tool"), b"original")?;
    symlink("tool", root.join("out/link"))?;
    let item = Item { mode: 0o100644, id: Id::<Sha256>::null() };
    let plan = Plan {
        removals: vec![link, tool, peer],
        expected: vec![tree.stat(link)?, tree.stat(tool)?, tree.stat(peer)?],
        prune_only: vec![],
        directories: vec![],
        files: vec![(peer, item)],
        edits: vec![],
    };
    tree.save_checkout_inputs(None, &plan, &[], &[true; 3]);
    assert!(
        tree.execute(&plan, |_| {
            fs::write(root.join("peer"), b"new peer").map_err(|e| fori_core::Error::io("write peer", root, e))?;
            Ok(vec![b"destination".to_vec()])
        })
        .is_err()
    );
    assert!(!root.join("out").exists());
    assert!(tree.restore_retired_blob(2, peer, || Ok((0o100644, b"original".to_vec()))).is_err());
    tree.restore_retired_blob(0, link, || Ok((0o120000, b"tool".to_vec())))?;
    tree.restore_retired_blob(1, tool, || Ok((0o100755, b"original".to_vec())))?;
    assert_eq!(fs::read(root.join("peer"))?, b"new peer");
    assert_eq!(fs::read_link(root.join("out/link"))?, PathBuf::from("tool"));
    assert_ne!(fs::metadata(root.join("out/tool"))?.mode() & 0o100, 0);
    tree.release_inputs(false)?;
    Ok(())
}

#[test]
fn modes_and_stats_follow_the_written_file() -> TestResult {
    let scratch = Scratch::new("stats")?;
    let tree = Worktree::open(&scratch.0, &Config::default())?;
    let plan = Plan::<Sha256> {
        removals: Vec::new(),
        expected: Vec::new(),
        prune_only: Vec::new(),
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
    let (script, link) = (RepoPath::new(b"dir/script")?, RepoPath::new(b"link")?);
    assert!(!tree.discard_written(script, stats[0], b"same size!"));
    // A file with more than the written bytes is not the written file.
    assert!(!tree.discard_written(script, stats[0], b"#!/bin/"));
    assert!(!tree.discard_written(script, stats[1], b"#!/bin/sh\n"));
    assert!(!tree.discard_written(link, stats[1], b"elsewhere"));
    assert!(tree.discard_written(link, stats[1], b"dir/script"));
    assert!(tree.discard_written(script, stats[0], b"#!/bin/sh\n"));
    Ok(())
}
