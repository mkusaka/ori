//! Conditions that keep data when a peer acts between a check and the change
//! it allows. Each test fails without its condition.
use crate::prune::PEERS;
use crate::repack::tests::{command, git};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn run(root: &Path, args: &[&str], out: &mut Vec<u8>) -> fori_core::Result<crate::ExitStatus> {
    let identity = ["-c", "user.name=Test", "-c", "user.email=t@example.org"];
    let mut words: Vec<OsString> = vec!["-C".into(), root.as_os_str().to_owned()];
    words.extend(identity.iter().chain(args).map(OsString::from));
    crate::options::dispatch(&words, out)
}

fn succeeds(root: &Path, args: &[&str]) -> bool {
    run(root, args, &mut Vec::new()).is_ok_and(|status| status == crate::ExitStatus::Success)
}

fn on(point: &'static str, peer: impl FnOnce() + 'static) {
    PEERS.with_borrow_mut(|peers| peers.push((point, Box::new(peer))));
}

fn reached() -> bool {
    PEERS.with_borrow_mut(|peers| std::mem::take(peers).is_empty())
}

fn writable(dir: &Path, allowed: bool) {
    let mode = if allowed { 0o755 } else { 0o555 };
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("permissions");
}

fn line(root: &Path, args: &[&str]) -> std::result::Result<String, std::string::FromUtf8Error> {
    Ok(String::from_utf8(git(root, args))?.trim_end().to_owned())
}

fn repository(format: &str) -> std::result::Result<crate::effects::claim::Claimed, Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let format = format!("--ref-format={format}");
    git(fixture.path(), &["init", "-q", "-b", "main", "--object-format=sha1", &format]);
    Ok(fixture)
}

fn commit(root: &Path, file: &str, text: &str) -> std::io::Result<()> {
    std::fs::write(root.join(file), text)?;
    git(root, &["add", file]);
    git(root, &["commit", "-qm", text.trim_end()]);
    Ok(())
}

// A drop that failed is repeated only against the log it was planned on: by
// position it would otherwise take the next stash.
#[test]
fn a_repeated_stash_drop_takes_only_the_popped_entry() -> Test {
    for peer in [false, true] {
        let fixture = repository("files")?;
        let root = fixture.path().to_owned();
        commit(&root, "file", "base\n")?;
        for text in ["first\n", "second\n"] {
            std::fs::write(root.join("file"), text)?;
            git(&root, &["stash", "push", "-q"]);
        }
        let first = line(&root, &["rev-parse", "stash@{1}"])?;
        let logs = root.join(".git/logs/refs");
        let blocked = logs.clone();
        on("stash-drop", move || writable(&blocked, false));
        let again = root.clone();
        on("stash-retry", move || {
            writable(&logs, true);
            if peer {
                git(&again, &["stash", "drop", "-q"]);
            }
        });
        let popped = succeeds(&root, &["stash", "pop", "-q"]);
        assert!(reached() && popped != peer);
        assert_eq!(line(&root, &["stash", "list", "--format=%H"])?, first);
    }
    Ok(())
}

// After a failed journal write the merge state is saved once more, but only
// for the checkout that was merged and never over what a peer wrote.
#[test]
fn a_merge_journal_is_saved_again_only_for_its_own_checkout() -> Test {
    for peer in ["none", "switched", "message"] {
        let fixture = repository("files")?;
        let root = fixture.path().to_owned();
        commit(&root, "file", "base\n")?;
        git(&root, &["branch", "topic"]);
        commit(&root, "ours", "ours\n")?;
        git(&root, &["checkout", "-q", "topic"]);
        commit(&root, "theirs", "theirs\n")?;
        git(&root, &["checkout", "-q", "main"]);
        let dir = root.join(".git");
        std::fs::write(dir.join("MERGE_MSG"), "earlier\n")?;
        let blocked = dir.clone();
        on("merge-journal", move || writable(&blocked, false));
        let (again, admin) = (root.clone(), dir.clone());
        on("merge-recover", move || {
            writable(&admin, true);
            match peer {
                "switched" => drop(git(&again, &["symbolic-ref", "HEAD", "refs/heads/topic"])),
                "message" => std::fs::write(admin.join("MERGE_MSG"), "peer\n").expect("peer message"),
                _ => (),
            }
        });
        assert!(!succeeds(&root, &["merge", "--no-commit", "--no-ff", "topic"]));
        assert!(reached());
        assert_eq!(dir.join("MERGE_HEAD").exists(), peer == "none", "{peer}");
        if peer == "message" {
            assert_eq!(std::fs::read(dir.join("MERGE_MSG"))?, b"peer\n");
        }
    }
    Ok(())
}

// Commits of now, then one entry dated long ago, as after a clock was wrong.
fn skewed(
    format: &str,
) -> std::result::Result<(crate::effects::claim::Claimed, String, String), Box<dyn std::error::Error>> {
    let fixture = repository(format)?;
    let root = fixture.path();
    commit(root, "file", "base\n")?;
    let kept = line(root, &["rev-parse", "HEAD"])?;
    let old = command(root)
        .env("GIT_COMMITTER_DATE", "1000000000 +0000")
        .args(["commit", "-qm", "old", "--allow-empty"])
        .status()?;
    assert!(old.success());
    let dropped = line(root, &["rev-parse", "HEAD"])?;
    Ok((fixture, kept, dropped))
}

// Only an expiry with no option that needs its own plan may plan under lock.
#[test]
fn expiry_options_are_not_lost_to_the_locked_plan() -> Test {
    let (fixture, _, _) = skewed("files")?;
    let mut out = Vec::new();
    run(fixture.path(), &["reflog", "expire", "--verbose", "main"], &mut out)?;
    let listed = String::from_utf8_lossy(&out);
    assert!(listed.contains("prune commit: old"), "{listed}");

    let (fixture, kept, _) = skewed("files")?;
    assert!(succeeds(fixture.path(), &["reflog", "expire", "--updateref", "main"]));
    assert_eq!(line(fixture.path(), &["rev-parse", "main"])?, kept);

    // An entry of now that names an object which is gone.
    let (fixture, kept, dropped) = skewed("files")?;
    let root = fixture.path();
    let tree = line(root, &["rev-parse", "HEAD^{tree}"])?;
    let lost = line(root, &["commit-tree", "-m", "lost", &tree])?;
    for id in [&lost, &kept, &dropped] {
        git(root, &["update-ref", "-m", "move", "refs/heads/main", id]);
    }
    let (prefix, name) = lost.split_at(2);
    std::fs::remove_file(root.join(".git/objects").join(prefix).join(name))?;
    assert!(succeeds(root, &["reflog", "expire", "--stale-fix", "main"]));
    assert!(!std::fs::read_to_string(root.join(".git/logs/refs/heads/main"))?.contains(&lost));
    Ok(())
}

// A peer's lock is ignored only when no entry is due.
#[test]
fn expiry_with_due_entries_fails_on_a_locked_table_list() -> Test {
    let (fixture, _, _) = skewed("reftable")?;
    let root = fixture.path();
    std::fs::write(root.join(".git/reftable/tables.list.lock"), "")?;
    assert!(!succeeds(root, &["reflog", "expire", "--all"]));
    Ok(())
}

// A failed unlock is tried again only while the registration is still ours.
#[test]
fn a_second_unlock_attempt_leaves_a_peers_lock() -> Test {
    let stage = crate::effects::claim::Claimed::scratch(None)?;
    let pending = crate::effects::registration::Pending::begin(stage.path(), "linked".as_ref(), b"ours")?;
    let admin = pending.dir().to_owned();
    let blocked = admin.clone();
    writable(&blocked, false);
    let dir = admin.clone();
    on("unlock-retry", move || {
        writable(&dir, true);
        std::fs::remove_file(dir.join("locked")).expect("release");
        std::fs::write(dir.join("locked"), "peer\n").expect("peer lock");
    });
    assert!(pending.finish(false).is_err());
    assert!(reached());
    assert_eq!(std::fs::read(admin.join("locked"))?, b"peer\n");
    Ok(())
}

// The checkout replaces the directory it was staged beside: a peer that took
// its place meanwhile keeps it.
#[test]
fn a_checkout_is_not_published_over_a_replaced_root() -> Test {
    use std::os::unix::fs::MetadataExt;
    let stage = crate::effects::claim::Claimed::scratch(None)?;
    let mut pending = crate::effects::registration::Pending::begin(stage.path(), "linked".as_ref(), b"")?;
    let root = pending.prepare(stage.path(), &stage.path().join("checkout"), None)?;
    let admin = pending.dir().canonicalize()?;
    pending.connect(root.join(".git"), b"backlink", admin.as_os_str().as_encoded_bytes())?;
    let staged = crate::effects::claim::Claimed::create(stage.path())?;
    let (away, place) = (stage.path().join("moved"), root.clone());
    on("publish", move || {
        std::fs::rename(&place, away).expect("move root");
        std::fs::create_dir(&place).expect("peer directory");
    });
    assert!(pending.publish_checkout(staged).is_err());
    assert!(reached());
    // Still the peer's empty directory.
    assert!(std::fs::read_dir(&root)?.next().is_none());
    assert_ne!(std::fs::metadata(&root)?.ino(), std::fs::metadata(stage.path().join("moved"))?.ino());
    Ok(())
}

// A file the checkout never looked at cannot be saved, so nothing is removed.
#[test]
fn an_unobserved_removal_stops_the_checkout() -> Test {
    use fori_work::checkout::{Plan, Worktree};
    let fixture = repository("files")?;
    let root = fixture.path();
    std::fs::write(root.join("file"), "mine\n")?;
    let mut out = std::io::sink();
    let ctx = crate::Context {
        repo: fori_repo::Repository::discover(root, &[])?,
        out: &mut out,
        cwd: root.to_owned(),
        optional_locks: false,
        overrides: Vec::new(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    let mut work = Worktree::open(root, &ctx.repo.config)?;
    let name = fori_core::RepoPath::new(b"file")?;
    let plan = Plan::<fori_core::Sha1> {
        removals: vec![name],
        expected: vec![None],
        prune_only: Vec::new(),
        directories: Vec::new(),
        files: Vec::new(),
        edits: Vec::new(),
    };
    assert!(crate::restore::save_displaced_or_backed(&ctx, &mut work, &plan, [b"file".as_slice()], &[]).is_err());
    Ok(())
}

/// base: a=one; "two" changes a; "b" adds b. Dropping "two" brings back "one".
fn droppable() -> std::result::Result<(crate::effects::claim::Claimed, String), Box<dyn std::error::Error>> {
    let fixture = repository("files")?;
    let root = fixture.path();
    commit(root, "a", "one\n")?;
    commit(root, "a", "two\n")?;
    commit(root, "b", "b\n")?;
    let tip = line(root, &["rev-parse", "HEAD"])?;
    Ok((fixture, tip))
}

fn hook(root: &Path, stage: &str, action: &str) -> std::io::Result<()> {
    let path = root.join(".git/hooks/reference-transaction");
    let git = command(root).get_program().to_string_lossy().into_owned();
    let action = action.replace("GIT", &format!("'{git}'"));
    std::fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\nif [ $1 = {stage} ]; then {action}; fi\n"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

// The dry run of `history drop` is repeated inside the reference transaction,
// and the checkout after it looks at HEAD and the index once more.
#[test]
fn history_drop_keeps_changes_made_while_it_runs() -> Test {
    let (fixture, tip) = droppable()?;
    let root = fixture.path();
    assert!(succeeds(root, &["history", "drop", "HEAD~1"]));
    assert_eq!(std::fs::read(root.join("a"))?, b"one\n");
    assert_ne!(line(root, &["rev-parse", "HEAD"])?, tip);

    let (fixture, tip) = droppable()?;
    let root = fixture.path();
    hook(root, "prepared", "echo mine >a")?;
    assert!(!succeeds(root, &["history", "drop", "HEAD~1"]));
    assert_eq!(std::fs::read(root.join("a"))?, b"mine\n");
    assert_eq!(line(root, &["rev-parse", "HEAD"])?, tip, "refs moved over a local change");

    let (fixture, _) = droppable()?;
    let root = fixture.path();
    std::fs::write(root.join("peer"), "staged\n")?;
    let blob = line(root, &["hash-object", "-w", "peer"])?;
    hook(root, "committed", &format!("GIT update-index --add --cacheinfo 100644,{blob},peer"))?;
    assert!(!succeeds(root, &["history", "drop", "HEAD~1"]));
    assert_eq!(std::fs::read(root.join("a"))?, b"two\n", "checked out over a changed index");
    assert!(line(root, &["ls-files", "peer"])? == "peer");
    Ok(())
}

// A prefixed export replaces files, never a directory and what it holds.
#[test]
fn a_prefixed_export_keeps_a_directory_in_the_way() -> Test {
    let fixture = repository("files")?;
    let root = fixture.path();
    commit(root, "a", "one\n")?;
    std::fs::create_dir_all(root.join("out/a"))?;
    std::fs::write(root.join("out/a/mine"), "mine\n")?;
    assert!(!succeeds(root, &["checkout-index", "-f", "-a", "--prefix=out/"]));
    assert_eq!(std::fs::read(root.join("out/a/mine"))?, b"mine\n");
    Ok(())
}

// read-tree --prefix only adds: staged entries under or at the prefix stay.
#[test]
fn a_prefixed_read_tree_keeps_what_is_staged_there() -> Test {
    for (staged, update) in [("sub/a", false), ("sub/a", true), ("sub", false)] {
        let fixture = repository("files")?;
        let root = fixture.path();
        commit(root, "a", "one\n")?;
        if let Some((dir, _)) = staged.split_once('/') {
            std::fs::create_dir(root.join(dir))?;
        }
        std::fs::write(root.join(staged), "staged only\n")?;
        git(root, &["add", staged]);
        let before = line(root, &["ls-files", "--stage"])?;
        let mut args = vec!["read-tree", "--prefix=sub/", "HEAD"];
        if update {
            std::fs::remove_file(root.join(staged))?;
            args.insert(1, "-u");
        }
        assert!(!succeeds(root, &args), "{staged}");
        assert_eq!(line(root, &["ls-files", "--stage"])?, before);
    }
    Ok(())
}

// What the drop would overwrite: a staged change, even with the file put back,
// and an untracked file where a dropped deletion returns.
#[test]
fn history_drop_refuses_staged_and_untracked_obstructions() -> Test {
    let (fixture, tip) = droppable()?;
    let root = fixture.path();
    std::fs::write(root.join("a"), "staged\n")?;
    git(root, &["add", "a"]);
    std::fs::write(root.join("a"), "two\n")?;
    let before = line(root, &["ls-files", "--stage"])?;
    assert!(!succeeds(root, &["history", "drop", "HEAD~1"]));
    assert_eq!(line(root, &["ls-files", "--stage"])?, before);
    assert_eq!(line(root, &["rev-parse", "HEAD"])?, tip);

    let fixture = repository("files")?;
    let root = fixture.path();
    commit(root, "a", "one\n")?;
    commit(root, "b", "b\n")?;
    git(root, &["rm", "-q", "a"]);
    git(root, &["commit", "-qm", "delete"]);
    commit(root, "c", "c\n")?;
    let tip = line(root, &["rev-parse", "HEAD"])?;
    std::fs::write(root.join("a"), "mine\n")?;
    assert!(!succeeds(root, &["history", "drop", "HEAD~1"]));
    assert_eq!(std::fs::read(root.join("a"))?, b"mine\n");
    assert_eq!(line(root, &["rev-parse", "HEAD"])?, tip);
    Ok(())
}
