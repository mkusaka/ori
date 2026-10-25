use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::ObjectId;
use ori_core::hash::HashKind;
use ori_core::merge::{self, DirectoryRenames, MergeOptions};
use ori_core::repo::Repository;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct CaseDir(PathBuf);

impl CaseDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-merge-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    fn git(&self, args: &[&str]) -> Output {
        let output = Command::new(reference_git())
            .current_dir(&self.0)
            .env_clear()
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("HOME", self.0.join("home"))
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "C")
            .env("GIT_COMMITTER_EMAIL", "c@example.com")
            .env("GIT_AUTHOR_DATE", "@1000000000 +0000")
            .env("GIT_COMMITTER_DATE", "@1000000000 +0000")
            .output()
            .expect("run reference Git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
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

fn oid(output: Output) -> ObjectId {
    ObjectId::from_hex(
        HashKind::Sha1,
        String::from_utf8(output.stdout).unwrap().trim(),
    )
    .unwrap()
}

#[test]
fn conflicted_text_merge_tree_stages_messages_and_tree_match_git() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    fs::write(dir.0.join("file"), b"before\nbase\nafter\n").unwrap();
    dir.git(&["add", "file"]);
    dir.git(&["commit", "-qm", "base"]);
    dir.git(&["checkout", "-qb", "side"]);
    fs::write(dir.0.join("file"), b"before\nside\nafter\n").unwrap();
    dir.git(&["commit", "-qam", "side"]);
    let theirs = oid(dir.git(&["rev-parse", "HEAD"]));

    dir.git(&["checkout", "-q", "main"]);
    fs::write(dir.0.join("file"), b"before\nmain\nafter\n").unwrap();
    dir.git(&["commit", "-qam", "main"]);
    let ours = oid(dir.git(&["rev-parse", "HEAD"]));

    let expected = Command::new(reference_git())
        .current_dir(&dir.0)
        .env_clear()
        .args(["merge-tree", "--write-tree", "--messages", "main", "side"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", dir.0.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert_eq!(expected.status.code(), Some(1));
    let expected_tree_name = String::from_utf8_lossy(&expected.stdout)
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let expected_tree = ObjectId::from_hex(HashKind::Sha1, &expected_tree_name).unwrap();

    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let options = MergeOptions {
        labels: [b"main".to_vec(), b"base".to_vec(), b"side".to_vec()],
        ..MergeOptions::default()
    };
    let result = merge::merge_commits(&repo, ours, theirs, &options).unwrap();
    assert!(!result.is_clean());
    assert_eq!(result.tree, expected_tree);
    assert_eq!(
        result.index.find(b"file", 1).unwrap().oid,
        oid(dir.git(&["rev-parse", "main^:file"]))
    );
    assert_eq!(
        result.index.find(b"file", 2).unwrap().oid,
        oid(dir.git(&["rev-parse", "main:file"]))
    );
    assert_eq!(
        result.index.find(b"file", 3).unwrap().oid,
        oid(dir.git(&["rev-parse", "side:file"]))
    );
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.message.starts_with(b"Auto-merging file"))
    );
    assert!(
        result
            .messages
            .iter()
            .any(|message| message.message.starts_with(b"CONFLICT (content):"))
    );
}

#[test]
fn sequenced_pick_and_revert_are_three_tree_merges() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    fs::write(dir.0.join("base"), b"base\n").unwrap();
    dir.git(&["add", "base"]);
    dir.git(&["commit", "-qm", "base"]);
    let base = oid(dir.git(&["rev-parse", "HEAD"]));
    fs::write(dir.0.join("picked"), b"picked\n").unwrap();
    dir.git(&["add", "picked"]);
    dir.git(&["commit", "-qm", "picked"]);
    let picked = oid(dir.git(&["rev-parse", "HEAD"]));
    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();

    let pick = merge::pick_commit(&repo, base, picked, None, &MergeOptions::default()).unwrap();
    assert!(pick.is_clean());
    assert_eq!(
        pick.tree,
        ori_core::revision::read_commit(&repo, picked).unwrap().tree
    );
    dir.git(&["checkout", "-q", "--detach", &base.to_hex()]);
    dir.git(&["cherry-pick", &picked.to_hex()]);
    assert_eq!(oid(dir.git(&["write-tree"])), pick.tree);

    let revert =
        merge::revert_commit(&repo, picked, picked, None, &MergeOptions::default()).unwrap();
    assert!(revert.is_clean());
    assert_eq!(
        revert.tree,
        ori_core::revision::read_commit(&repo, base).unwrap().tree
    );
}

#[test]
fn clean_nonoverlapping_merge_matches_reference_tree() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    fs::write(dir.0.join("file"), b"one\ntwo\nthree\n").unwrap();
    dir.git(&["add", "file"]);
    dir.git(&["commit", "-qm", "base"]);

    dir.git(&["checkout", "-qb", "side"]);
    fs::write(dir.0.join("file"), b"one\ntwo\nTHEIRS\n").unwrap();
    dir.git(&["commit", "-qam", "side"]);
    let theirs = oid(dir.git(&["rev-parse", "HEAD"]));

    dir.git(&["checkout", "-q", "main"]);
    fs::write(dir.0.join("file"), b"OURS\ntwo\nthree\n").unwrap();
    dir.git(&["commit", "-qam", "main"]);
    let ours = oid(dir.git(&["rev-parse", "HEAD"]));
    let expected = oid(dir.git(&["merge-tree", "--write-tree", "main", "side"]));

    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let result = merge::merge_commits(&repo, ours, theirs, &MergeOptions::default()).unwrap();
    assert!(result.is_clean());
    assert_eq!(result.tree, expected);
    dir.git(&["merge", "--no-commit", "--no-ff", "side"]);
    assert_eq!(oid(dir.git(&["write-tree"])), result.tree);
}

fn assert_scenario<T, O>(
    base_files: &[(&str, &[u8])],
    change_theirs: T,
    change_ours: O,
    mut options: MergeOptions,
    git_options: &[&str],
) where
    T: FnOnce(&CaseDir),
    O: FnOnce(&CaseDir),
{
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    for (path, data) in base_files {
        let full = dir.0.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, data).unwrap();
    }
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "--allow-empty", "-qm", "base"]);
    dir.git(&["checkout", "-qb", "theirs"]);
    change_theirs(&dir);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "theirs"]);
    let theirs = oid(dir.git(&["rev-parse", "HEAD"]));
    dir.git(&["checkout", "-qb", "ours", "main"]);
    change_ours(&dir);
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "ours"]);
    let ours = oid(dir.git(&["rev-parse", "HEAD"]));

    let expected = Command::new(reference_git())
        .current_dir(&dir.0)
        .env_clear()
        .args(["merge-tree", "--write-tree", "--messages"])
        .args(git_options)
        .args(["ours", "theirs"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", dir.0.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "merge.directoryRenames")
        .env(
            "GIT_CONFIG_VALUE_0",
            match options.directory_renames {
                DirectoryRenames::Enabled => "true",
                DirectoryRenames::Disabled => "false",
                DirectoryRenames::Conflicts => "conflict",
            },
        )
        .env("GIT_CONFIG_KEY_1", "merge.conflictStyle")
        .env(
            "GIT_CONFIG_VALUE_1",
            match options.conflict_style {
                ori_core::merge_file::ConflictStyle::Merge => "merge",
                ori_core::merge_file::ConflictStyle::Diff3 => "diff3",
                ori_core::merge_file::ConflictStyle::ZDiff3 => "zdiff3",
            },
        )
        .output()
        .unwrap();
    assert!(
        expected.status.success() || expected.status.code() == Some(1),
        "merge-tree failed: {}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let output = String::from_utf8_lossy(&expected.stdout);
    let tree_name = output.lines().next().unwrap();
    let expected_tree = ObjectId::from_hex(HashKind::Sha1, tree_name).unwrap();
    options.labels = [b"ours".to_vec(), b"base".to_vec(), b"theirs".to_vec()];
    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let actual = merge::merge_commits(&repo, ours, theirs, &options).unwrap();
    assert_eq!(
        actual.tree, expected_tree,
        "tree mismatch for output:\n{output}"
    );

    let expected_stages = output
        .lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let (metadata, path) = line.split_once('\t')?;
            let fields = metadata.split_whitespace().collect::<Vec<_>>();
            Some((
                path.as_bytes().to_vec(),
                fields[2].parse::<u8>().ok()?,
                fields[1].to_owned(),
            ))
        })
        .collect::<Vec<_>>();
    let actual_stages = actual
        .conflicted_index_stages
        .iter()
        .map(|entry| (entry.path.clone(), entry.stage(), entry.oid.to_hex()))
        .collect::<Vec<_>>();
    assert_eq!(
        actual_stages, expected_stages,
        "index stage mismatch for output:\n{output}"
    );
    let expected_messages = output
        .lines()
        .skip(1)
        .skip_while(|line| !line.is_empty())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let actual_messages = actual
        .messages
        .iter()
        .map(|message| String::from_utf8_lossy(&message.message).into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        actual_messages, expected_messages,
        "message mismatch for output:\n{output}"
    );
    if actual.is_clean() {
        merge::apply_worktree_updates(&repo, &actual).unwrap();
        assert_eq!(
            oid(dir.git(&["write-tree"])),
            actual.tree,
            "applied index tree mismatch"
        );
    }
}

#[test]
fn rename_delete_add_add_binary_and_directory_rename_match_ort_trees_and_stages() {
    assert_scenario(
        &[("old", b"same content\n")],
        |dir| fs::rename(dir.0.join("old"), dir.0.join("theirs-name")).unwrap(),
        |dir| fs::rename(dir.0.join("old"), dir.0.join("ours-name")).unwrap(),
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[("old", b"original\n")],
        |dir| fs::remove_file(dir.0.join("old")).unwrap(),
        |dir| fs::rename(dir.0.join("old"), dir.0.join("new")).unwrap(),
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[("file", b"base\n")],
        |dir| fs::remove_file(dir.0.join("file")).unwrap(),
        |dir| fs::write(dir.0.join("file"), b"modified\n").unwrap(),
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[],
        |dir| fs::write(dir.0.join("added"), b"theirs\n").unwrap(),
        |dir| fs::write(dir.0.join("added"), b"ours\n").unwrap(),
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[("binary", b"base\0data")],
        |dir| fs::write(dir.0.join("binary"), b"theirs\0data").unwrap(),
        |dir| fs::write(dir.0.join("binary"), b"ours\0data").unwrap(),
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[("old/a", b"a\n"), ("old/b", b"b\n")],
        |dir| fs::write(dir.0.join("old/new-file"), b"added\n").unwrap(),
        |dir| {
            fs::create_dir_all(dir.0.join("new")).unwrap();
            fs::rename(dir.0.join("old/a"), dir.0.join("new/a")).unwrap();
            fs::rename(dir.0.join("old/b"), dir.0.join("new/b")).unwrap();
            fs::remove_dir(dir.0.join("old")).unwrap();
        },
        MergeOptions {
            directory_renames: DirectoryRenames::Enabled,
            ..MergeOptions::default()
        },
        &[],
    );
    assert_scenario(
        &[("old/a", b"a\n"), ("old/b", b"b\n")],
        |dir| fs::write(dir.0.join("old/new-file"), b"added\n").unwrap(),
        |dir| {
            fs::create_dir_all(dir.0.join("new")).unwrap();
            fs::rename(dir.0.join("old/a"), dir.0.join("new/a")).unwrap();
            fs::rename(dir.0.join("old/b"), dir.0.join("new/b")).unwrap();
            fs::remove_dir(dir.0.join("old")).unwrap();
        },
        MergeOptions::default(),
        &[],
    );
    assert_scenario(
        &[],
        |dir| {
            fs::create_dir(dir.0.join("a")).unwrap();
            fs::write(dir.0.join("a/b"), b"child\n").unwrap();
        },
        |dir| fs::write(dir.0.join("a"), b"file\n").unwrap(),
        MergeOptions::default(),
        &[],
    );
    #[cfg(unix)]
    assert_scenario(
        &[("file", b"base\n")],
        |dir| {
            fs::write(dir.0.join("file"), b"theirs\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.0.join("file"), fs::Permissions::from_mode(0o755)).unwrap();
        },
        |dir| {
            fs::remove_file(dir.0.join("file")).unwrap();
            std::os::unix::fs::symlink("target", dir.0.join("file")).unwrap();
        },
        MergeOptions::default(),
        &[],
    );
    let mut ignore_space = MergeOptions::default();
    ignore_space
        .apply_strategy_option("ignore-space-change")
        .unwrap();
    assert_scenario(
        &[("file", b"value = 1\n")],
        |dir| fs::write(dir.0.join("file"), b"value = 2\n").unwrap(),
        |dir| fs::write(dir.0.join("file"), b"value  = 1\n").unwrap(),
        ignore_space,
        &["-Xignore-space-change"],
    );
    let mut renormalize = MergeOptions::default();
    renormalize.apply_strategy_option("renormalize").unwrap();
    renormalize
        .apply_strategy_option("diff-algorithm=minimal")
        .unwrap();
    assert_scenario(
        &[("file", b"one\ntwo\nthree\n")],
        |dir| fs::write(dir.0.join("file"), b"one\nTWO\nthree\n").unwrap(),
        |dir| fs::write(dir.0.join("file"), b"ONE\ntwo\nthree\n").unwrap(),
        renormalize,
        &["-Xrenormalize", "-Xdiff-algorithm=minimal"],
    );
    let diff3 = MergeOptions {
        conflict_style: ori_core::merge_file::ConflictStyle::Diff3,
        ..MergeOptions::default()
    };
    assert_scenario(
        &[("file", b"before\nbase\nafter\n")],
        |dir| fs::write(dir.0.join("file"), b"before\ntheirs\nafter\n").unwrap(),
        |dir| fs::write(dir.0.join("file"), b"before\nours\nafter\n").unwrap(),
        diff3,
        &[],
    );
    let favor_ours = MergeOptions {
        favor: ori_core::merge_file::Favor::Ours,
        ..MergeOptions::default()
    };
    assert_scenario(
        &[("file", b"before\nbase\nafter\n")],
        |dir| fs::write(dir.0.join("file"), b"before\ntheirs\nafter\n").unwrap(),
        |dir| fs::write(dir.0.join("file"), b"before\nours\nafter\n").unwrap(),
        favor_ours,
        &["-Xours"],
    );
    assert_scenario(
        &[],
        |dir| fs::write(dir.0.join("added"), b"theirs\n").unwrap(),
        |dir| fs::write(dir.0.join("added"), b"ours\n").unwrap(),
        MergeOptions {
            favor: ori_core::merge_file::Favor::Ours,
            ..MergeOptions::default()
        },
        &["-Xours"],
    );
    assert_scenario(
        &[("file", b"before\nbase\nafter\n")],
        |dir| fs::write(dir.0.join("file"), b"before\ntheirs\nafter\n").unwrap(),
        |dir| fs::write(dir.0.join("file"), b"before\nours\nafter\n").unwrap(),
        MergeOptions {
            favor: ori_core::merge_file::Favor::Theirs,
            ..MergeOptions::default()
        },
        &["-Xtheirs"],
    );
}

#[test]
fn divergent_gitlinks_match_reference_submodule_conflicts() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    dir.git(&["commit", "--allow-empty", "-qm", "root"]);
    let empty_tree = oid(dir.git(&["write-tree"]));
    let sub_a = oid(dir.git(&["commit-tree", &empty_tree.to_hex(), "-m", "sub A"]));
    let sub_b = oid(dir.git(&["commit-tree", &empty_tree.to_hex(), "-m", "sub B"]));
    let base_submodule = oid(dir.git(&["rev-parse", "HEAD"]));
    let base_spec = format!("160000,{base_submodule},sub");
    dir.git(&["update-index", "--add", "--cacheinfo", &base_spec]);
    dir.git(&["commit", "-qm", "base submodule"]);
    dir.git(&["checkout", "-qb", "theirs"]);
    let theirs_spec = format!("160000,{sub_a},sub");
    dir.git(&["update-index", "--cacheinfo", &theirs_spec]);
    dir.git(&["commit", "-qm", "theirs"]);
    let theirs = oid(dir.git(&["rev-parse", "HEAD"]));
    dir.git(&["checkout", "-qb", "ours", "main"]);
    let ours_spec = format!("160000,{sub_b},sub");
    dir.git(&["update-index", "--cacheinfo", &ours_spec]);
    dir.git(&["commit", "-qm", "ours"]);
    let ours = oid(dir.git(&["rev-parse", "HEAD"]));

    let expected = Command::new(reference_git())
        .current_dir(&dir.0)
        .env_clear()
        .args(["merge-tree", "--write-tree", "--messages", "ours", "theirs"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", dir.0.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert_eq!(expected.status.code(), Some(1));
    let output = String::from_utf8_lossy(&expected.stdout);
    let expected_tree = ObjectId::from_hex(HashKind::Sha1, output.lines().next().unwrap()).unwrap();
    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let options = MergeOptions {
        labels: [b"ours".to_vec(), b"base".to_vec(), b"theirs".to_vec()],
        ..MergeOptions::default()
    };
    let actual = merge::merge_commits(&repo, ours, theirs, &options).unwrap();
    assert_eq!(actual.tree, expected_tree);
    assert_eq!(actual.index.find(b"sub", 1).unwrap().oid, base_submodule);
    assert_eq!(actual.index.find(b"sub", 2).unwrap().oid, sub_b);
    assert_eq!(actual.index.find(b"sub", 3).unwrap().oid, sub_a);
    let expected_messages = output
        .lines()
        .skip(1)
        .skip_while(|line| !line.is_empty())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let actual_messages = actual
        .messages
        .iter()
        .map(|message| String::from_utf8_lossy(&message.message))
        .collect::<Vec<_>>();
    assert_eq!(actual_messages, expected_messages);
}

#[test]
fn worktree_applier_refuses_dirty_tracked_and_untracked_obstructions_atomically() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    fs::write(dir.0.join("tracked"), b"base\n").unwrap();
    dir.git(&["add", "tracked"]);
    dir.git(&["commit", "-qm", "base"]);
    dir.git(&["checkout", "-qb", "side"]);
    fs::write(dir.0.join("tracked"), b"upstream\n").unwrap();
    fs::write(dir.0.join("new-file"), b"new\n").unwrap();
    fs::create_dir_all(dir.0.join("nested")).unwrap();
    fs::write(dir.0.join("nested/new-file"), b"nested new\n").unwrap();
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-qm", "side"]);
    let theirs = oid(dir.git(&["rev-parse", "HEAD"]));
    dir.git(&["checkout", "-q", "main"]);
    let ours = oid(dir.git(&["rev-parse", "HEAD"]));
    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let result = merge::merge_commits(&repo, ours, theirs, &MergeOptions::default()).unwrap();

    fs::write(dir.0.join("tracked"), b"local edit\n").unwrap();
    let error = merge::apply_worktree_updates(&repo, &result).unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert!(
        error
            .to_string()
            .contains("Your local changes to the following files would be overwritten by merge")
    );
    assert_eq!(fs::read(dir.0.join("tracked")).unwrap(), b"local edit\n");
    assert!(!dir.0.join("new-file").exists());

    fs::write(dir.0.join("tracked"), b"base\n").unwrap();
    fs::write(dir.0.join("new-file"), b"untracked\n").unwrap();
    let error = merge::apply_worktree_updates(&repo, &result).unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert_eq!(fs::read(dir.0.join("tracked")).unwrap(), b"base\n");
    assert_eq!(fs::read(dir.0.join("new-file")).unwrap(), b"untracked\n");
    fs::remove_file(dir.0.join("new-file")).unwrap();
    fs::write(dir.0.join("nested"), b"parent obstruction\n").unwrap();
    let error = merge::apply_worktree_updates(&repo, &result).unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert_eq!(
        fs::read(dir.0.join("nested")).unwrap(),
        b"parent obstruction\n"
    );
    assert!(!dir.0.join("new-file").exists());
    assert_eq!(oid(dir.git(&["write-tree"])), ours_tree(&repo, ours));
}

fn ours_tree(repo: &Repository, commit: ObjectId) -> ObjectId {
    ori_core::revision::read_commit(repo, commit).unwrap().tree
}

#[test]
fn criss_cross_merge_bases_are_consolidated_recursively() {
    let dir = CaseDir::new();
    dir.git(&["init", "-q", "-b", "main"]);
    fs::write(dir.0.join("root"), b"root\n").unwrap();
    dir.git(&["add", "root"]);
    dir.git(&["commit", "-qm", "root"]);
    dir.git(&["checkout", "-qb", "branch-a"]);
    fs::write(dir.0.join("a"), b"a\n").unwrap();
    dir.git(&["add", "a"]);
    dir.git(&["commit", "-qm", "A"]);
    let a = oid(dir.git(&["rev-parse", "HEAD"]));
    dir.git(&["checkout", "-qb", "branch-b", "main"]);
    fs::write(dir.0.join("b"), b"b\n").unwrap();
    dir.git(&["add", "b"]);
    dir.git(&["commit", "-qm", "B"]);
    dir.git(&["checkout", "-q", "branch-a"]);
    dir.git(&["merge", "--no-ff", "-qm", "merge B", "branch-b"]);
    dir.git(&["checkout", "-q", "branch-b"]);
    dir.git(&["merge", "--no-ff", "-qm", "merge A", &a.to_hex()]);
    let ours = oid(dir.git(&["rev-parse", "branch-a"]));
    let theirs = oid(dir.git(&["rev-parse", "branch-b"]));
    let expected = oid(dir.git(&["merge-tree", "--write-tree", "branch-a", "branch-b"]));
    let repo = Repository::open(dir.0.join(".git"), Some(dir.0.clone())).unwrap();
    let actual = merge::merge_commits(&repo, ours, theirs, &MergeOptions::default()).unwrap();
    assert!(actual.is_clean());
    assert_eq!(actual.tree, expected);
}
