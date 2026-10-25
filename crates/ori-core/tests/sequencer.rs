use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::ObjectId;
use ori_core::hash::HashKind;
use ori_core::repo::Repository;
use ori_core::sequencer::{SequencerState, StateLayout, TodoAction, TodoList};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct CaseDir(PathBuf);

impl CaseDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-sequencer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    fn git(&self, args: &[&str]) -> Output {
        Command::new(reference_git())
            .current_dir(&self.0)
            .env_clear()
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("HOME", self.0.join("home"))
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_AUTHOR_NAME", "Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "Committer")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_AUTHOR_DATE", "@1000000000 +0000")
            .env("GIT_COMMITTER_DATE", "@1000000000 +0000")
            .env("GIT_EDITOR", "true")
            .output()
            .expect("run reference Git")
    }
}

impl Drop for CaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reference_git() -> PathBuf {
    std::env::var_os("ORI_REFERENCE_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
        })
}

#[test]
fn parses_and_round_trips_git_rebase_todo_commands() {
    let input = b"pick 0123456789012345678901234567890123456789 first\nreword 1123456789012345678901234567890123456789 edit me\nfixup -C 2123456789012345678901234567890123456789 fix\nsquash 3123456789012345678901234567890123456789 squash\ndrop 4123456789012345678901234567890123456789 omit\nexec make test\nbreak\nlabel onto\nreset onto\nmerge -C 5123456789012345678901234567890123456789 onto # merge\nupdate-ref refs/heads/topic\n";
    let todo = TodoList::parse(input, HashKind::Sha1).unwrap();
    assert_eq!(todo.items.len(), 11);
    assert_eq!(todo.items[0].action, TodoAction::Pick);
    assert_eq!(todo.items[5].action, TodoAction::Exec);
    assert_eq!(todo.items[9].action, TodoAction::Merge);
    assert_eq!(todo.to_bytes(), input);
}

#[test]
fn parses_comments_empty_lines_and_sha256_object_ids() {
    let input = b"# rebase todo\n\npick 0000000000000000000000000000000000000000000000000000000000000000 title\n";
    let todo = TodoList::parse(input, HashKind::Sha256).unwrap();
    assert_eq!(todo.items.len(), 1);
    assert_eq!(todo.to_bytes(), input);
}

#[test]
fn git_continues_cherry_pick_after_ori_writes_sequencer_files() {
    let dir = CaseDir::new();
    assert!(dir.git(&["init", "-q", "-b", "main"]).status.success());
    fs::write(dir.0.join("file"), b"base\n").unwrap();
    assert!(dir.git(&["add", "file"]).status.success());
    assert!(dir.git(&["commit", "-qm", "base"]).status.success());
    assert!(dir.git(&["checkout", "-qb", "topic"]).status.success());
    fs::write(dir.0.join("file"), b"topic\n").unwrap();
    assert!(dir.git(&["commit", "-qam", "topic"]).status.success());
    let first = String::from_utf8(dir.git(&["rev-parse", "HEAD"]).stdout).unwrap();
    fs::write(dir.0.join("second"), b"second\n").unwrap();
    assert!(dir.git(&["add", "second"]).status.success());
    assert!(dir.git(&["commit", "-qm", "second"]).status.success());
    let second = String::from_utf8(dir.git(&["rev-parse", "HEAD"]).stdout).unwrap();
    assert!(
        dir.git(&["checkout", "-qb", "upstream", "main"])
            .status
            .success()
    );
    fs::write(dir.0.join("file"), b"upstream\n").unwrap();
    assert!(dir.git(&["commit", "-qam", "upstream"]).status.success());
    let failed = dir.git(&["cherry-pick", "-Xpatience", first.trim(), second.trim()]);
    assert_eq!(failed.status.code(), Some(1));

    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let todo_bytes = fs::read(dir.0.join(".git/sequencer/todo")).unwrap();
    let state = SequencerState {
        todo: TodoList::parse(&todo_bytes, HashKind::Sha1).unwrap(),
        head: Some(
            ObjectId::from_hex(
                HashKind::Sha1,
                String::from_utf8_lossy(&fs::read(dir.0.join(".git/sequencer/head")).unwrap())
                    .trim(),
            )
            .unwrap(),
        ),
        original_head: Some(
            ObjectId::from_hex(
                HashKind::Sha1,
                String::from_utf8_lossy(
                    &fs::read(dir.0.join(".git/sequencer/abort-safety")).unwrap(),
                )
                .trim(),
            )
            .unwrap(),
        ),
        strategy: Some("ort".to_owned()),
        strategy_options: vec!["patience".to_owned()],
        ..SequencerState::default()
    };
    fs::remove_dir_all(dir.0.join(".git/sequencer")).unwrap();
    state.write(&repo, StateLayout::Sequencer).unwrap();
    fs::write(dir.0.join("file"), b"resolved\n").unwrap();
    assert!(dir.git(&["add", "file"]).status.success());
    let continued = dir.git(&["cherry-pick", "--continue"]);
    assert!(
        continued.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&continued.stdout),
        String::from_utf8_lossy(&continued.stderr)
    );
    assert_eq!(fs::read(dir.0.join("second")).unwrap(), b"second\n");
    assert!(!dir.0.join(".git/sequencer").exists());
}

#[test]
fn git_continues_a_rebase_after_ori_rewrites_merge_backend_state() {
    let dir = CaseDir::new();
    let output = dir.git(&["init", "-q", "-b", "main"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(dir.0.join("file"), b"base\n").unwrap();
    assert!(dir.git(&["add", "file"]).status.success());
    assert!(dir.git(&["commit", "-qm", "base"]).status.success());
    assert!(dir.git(&["checkout", "-qb", "topic"]).status.success());
    fs::write(dir.0.join("file"), b"topic\n").unwrap();
    assert!(dir.git(&["commit", "-qam", "topic"]).status.success());
    assert!(
        dir.git(&["checkout", "-qb", "upstream", "main"])
            .status
            .success()
    );
    fs::write(dir.0.join("file"), b"upstream\n").unwrap();
    assert!(dir.git(&["commit", "-qam", "upstream"]).status.success());
    assert!(dir.git(&["checkout", "-q", "topic"]).status.success());
    let failed = dir.git(&["rebase", "-Xpatience", "upstream"]);
    assert_eq!(failed.status.code(), Some(1));

    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let state = SequencerState::read_rebase_merge(&repo).unwrap();
    assert_eq!(state.strategy.as_deref(), Some("ort"));
    assert_eq!(state.strategy_options, ["patience"]);
    fs::remove_dir_all(dir.0.join(".git/rebase-merge")).unwrap();
    state.write(&repo, StateLayout::RebaseMerge).unwrap();
    fs::write(dir.0.join("file"), b"resolved\n").unwrap();
    assert!(dir.git(&["add", "file"]).status.success());
    let continued = dir.git(&["rebase", "--continue"]);
    assert!(
        continued.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&continued.stdout),
        String::from_utf8_lossy(&continued.stderr)
    );
    assert_eq!(fs::read(dir.0.join("file")).unwrap(), b"resolved\n");
    assert!(!dir.0.join(".git/rebase-merge").exists());
}
