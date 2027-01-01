#![forbid(unsafe_code)]
use fori_core::{FileMode, Lock, Reason, TempFile};
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM};
use std::{fs, io::Write, os::unix::process::ExitStatusExt, process::Command};

type Test = Result<(), Box<dyn std::error::Error>>;

#[test]
fn replacement_hides_the_draft_from_a_second_writer() -> Test {
    const CHILD: &str = "TEST_REPLACEMENT_TARGET";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = std::path::Path::new(&path);
        match Lock::take(path, FileMode::Private) {
            Err(error) => {
                assert!(matches!(error.reason(), Reason::Locked(_)));
                assert_eq!(fs::read(path)?, b"old");
            }
            Ok(mut lock) => {
                let current = fs::read(path)?;
                assert_eq!(current, b"complete");
                lock.write_all(&current)?;
                lock.write_all(b" + peer")?;
                lock.commit()?;
            }
        }
        return Ok(());
    }
    let target = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    fs::write(target.path(), b"old")?;
    let peer = || {
        Command::new(std::env::current_exe()?)
            .args(["--exact", "replacement_hides_the_draft_from_a_second_writer", "--nocapture"])
            .env(CHILD, target.path())
            .status()
    };
    let mut lock = Lock::take(target.path(), FileMode::Private)?;
    lock.write_all(b"com")?;
    assert!(peer()?.success());
    assert_eq!(fs::read(target.path())?, b"old");
    lock.write_all(b"plete")?;
    lock.commit()?;
    assert!(peer()?.success());
    assert_eq!(fs::read(target.path())?, b"complete + peer");
    fs::remove_file(target.path())?;
    Ok(())
}

#[test]
fn directory_visits_preserve_raw_names_across_buffer_refills() -> Test {
    use fori_core::{Directory, directory_names};
    use std::borrow::Cow;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("entries");
    fs::create_dir(&dir)?;
    let raw = if cfg!(target_os = "macos") { b"raw-\n.idx" } else { b"raw-\xff.idx" };
    let mut expected = vec![OsString::from(".hidden"), OsString::from_vec(raw.to_vec())];
    for i in 0..48 {
        expected.push(format!("pack-{i}-{}.idx", "a".repeat(180)).into());
    }
    for name in &expected {
        fs::write(dir.join(name), [])?;
    }
    let mut visited = Vec::new();
    Directory::open(&dir)?.visit(|name| {
        assert_eq!(matches!(name, Cow::Borrowed(_)), cfg!(target_os = "linux"));
        visited.push(name.into_owned());
    })?;
    let mut collected = directory_names(&dir)?;
    expected.sort();
    visited.sort();
    collected.sort();
    assert_eq!(visited, expected);
    assert_eq!(collected, expected);
    assert!(Directory::open(&dir.join(".hidden")).is_err());
    fs::remove_dir_all(&dir)?;
    assert!(matches!(Directory::open(&dir), Err(e) if e.kind() == std::io::ErrorKind::NotFound));
    Ok(())
}

#[test]
fn directory_visit_reads_the_opened_generation_after_replacement() -> Test {
    use fori_core::{Directory, directory_names};
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("original");
    let moved = guard.path().with_extension("moved");
    fs::create_dir(&dir)?;
    fs::write(dir.join("before"), [])?;
    // A symlinked pack directory is followed on open, not on each name.
    let alias = guard.path().with_extension("alias");
    std::os::unix::fs::symlink(&dir, &alias)?;
    let opened = Directory::open(&alias)?;
    fs::rename(&dir, &moved)?;
    fs::create_dir(&dir)?;
    fs::write(dir.join("after"), [])?;
    let mut names = Vec::new();
    opened.visit(|name| names.push(name.into_owned()))?;
    assert_eq!(names, ["before"]);
    assert_eq!(directory_names(&alias)?, ["after"]);
    fs::remove_file(alias)?;
    fs::remove_dir_all(dir)?;
    fs::remove_dir_all(moved)?;
    Ok(())
}

#[test]
fn verify_closed_generation_and_contents() -> Test {
    use fori_core::verify_file;
    use std::fs::FileTimes;
    let dir = std::env::temp_dir().join(format!("fori-verify-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("draft");
    let bytes = vec![42; 16385];
    fs::write(&path, &bytes)?;
    let stamp = path.metadata()?;
    let times = FileTimes::new().set_modified(stamp.modified()?);
    verify_file(&path, &stamp, &bytes)?;
    let mut changed = bytes.clone();
    changed[16384] ^= 1;
    fs::write(&path, changed)?;
    fs::File::options().write(true).open(&path)?.set_times(times)?;
    assert!(verify_file(&path, &stamp, &bytes).is_err());
    fs::rename(&path, dir.join("saved"))?;
    fs::write(&path, &bytes)?;
    fs::File::options().write(true).open(&path)?.set_times(times)?;
    assert!(verify_file(&path, &stamp, &bytes).is_err());
    let alias = dir.join("alias");
    std::os::unix::fs::symlink(&path, &alias)?;
    assert!(verify_file(&alias, &path.metadata()?, &bytes).is_err());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn publication() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-lock-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("index");
    let mut first = Lock::take(&target, FileMode::Normal)?;
    first.write_all(b"candidate")?;
    let closed = first.close()?;
    assert!(!target.exists());
    assert_eq!(fs::read(closed.path())?, b"candidate");
    assert!(matches!(Lock::take(&target,0o666),Err(e) if matches!(e.reason(),Reason::Locked(_))));
    closed.commit()?;
    let mut temp = TempFile::new(&dir, FileMode::ReadOnly)?;
    temp.write_all(b"new")?;
    assert!(temp.persist_new(&target).is_err());
    assert_eq!(fs::read(&target)?, b"candidate");
    let own = Lock::take(&target, FileMode::Private)?.close()?;
    let mut hook = Command::new("sh");
    hook.env("GIT_INDEX_FILE", own.editable_path())
        .args(["-c", r#"printf hook > "$GIT_INDEX_FILE.lock" && mv "$GIT_INDEX_FILE.lock" "$GIT_INDEX_FILE""#]);
    assert_eq!(fori_core::child::hook(hook, None)?, 0);
    own.commit()?;
    assert_eq!(fs::read(&target)?, b"hook");
    drop(Lock::take(&target, FileMode::Normal)?);
    TempFile::new(&dir, FileMode::Private)?.persist_new(&dir.join("new"))?;
    TempFile::new(&dir, FileMode::Normal)?.persist(&target)?;
    assert_eq!(fs::read_dir(&dir)?.count(), 2);
    let alias = dir.join("alias");
    std::os::unix::fs::symlink("index", &alias)?;
    let held = Lock::take(&target, FileMode::Normal)?;
    let actual = Lock::take_index(&alias, FileMode::Normal).err().ok_or("expected held index lock")?;
    let early = Lock::index_lock_conflict(&alias).ok_or("expected early index lock conflict")?;
    assert_eq!(early.to_string(), actual.to_string());
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "exec 0<&-; echo ok"]);
    let output = fori_core::child::capture(cmd, &vec![1; 1 << 20])?;
    assert_eq!(output.stdout, b"ok\n");
    drop(held);
    assert!(Lock::index_lock_conflict(&alias).is_none());
    Lock::take_index(&alias, FileMode::Normal)?.commit()?;
    assert!(alias.is_symlink());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn closed_private_name_is_retained_without_rename() -> Test {
    let mut temp = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    temp.write_all(b"staged")?;
    let path = temp.path().to_owned();
    assert_eq!(temp.into_closed_path()?, path);
    assert_eq!(fs::read(&path)?, b"staged");
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn direct_lock_commit_does_not_adopt_an_alias_or_reseal_a_reservation() -> Test {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = std::env::temp_dir().join(format!("fori-direct-lock-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("output");
    fs::write(&target, b"previous")?;
    let previous = target.metadata()?.ino();
    let alias = dir.join("alias");
    for change in ["alias", "edit", "mode", "replace"] {
        let mut lock = Lock::take(&target, FileMode::Private)?;
        let path = lock.path().to_owned();
        if change == "alias" {
            lock.write_all(b"candidate")?;
            fs::hard_link(&path, &alias)?;
        } else {
            lock.protect_empty()?;
            match change {
                "edit" => fs::write(&path, b"peer")?,
                "mode" => fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?,
                _ => {
                    fs::rename(&path, &alias)?;
                    fs::write(&path, b"replacement")?;
                }
            }
        }
        let stamp = path.metadata()?;
        let contents = fs::read(&path)?;
        assert!(lock.commit().is_err(), "{change}");
        assert_eq!(target.metadata()?.ino(), previous);
        assert_eq!(fs::read(&target)?, b"previous");
        let after = path.metadata()?;
        assert_eq!((after.ino(), after.mode(), after.nlink()), (stamp.ino(), stamp.mode(), stamp.nlink()));
        assert_eq!(fs::read(&path)?, contents);
        if alias.exists() {
            fs::remove_file(&alias)?;
        }
        fs::remove_file(path)?;
    }
    let empty = Lock::take(&target, FileMode::Private)?;
    empty.protect_empty()?;
    empty.commit()?;
    assert!(fs::read(&target)?.is_empty());
    let mut resumed = Lock::take(&target, FileMode::Private)?;
    resumed.protect_empty()?;
    resumed.resume_empty()?;
    resumed.write_all(b"ready")?;
    resumed.commit()?;
    assert_eq!(fs::read(&target)?, b"ready");
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn direct_publication_requires_a_private_writer_at_close() -> Test {
    use std::os::unix::fs::MetadataExt;
    let dir = std::env::temp_dir().join(format!("fori-private-publish-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("target");
    let peer = dir.join("peer");
    for replace in [false, true] {
        if replace {
            fs::write(&target, b"original")?;
        }
        let mut temp = TempFile::new(&dir, FileMode::Normal)?;
        temp.write_all(b"draft")?;
        let path = temp.path().to_owned();
        fs::hard_link(&path, &peer)?;
        let result = if replace { temp.persist(&target) } else { temp.persist_new(&target) };
        assert!(result.is_err());
        assert_eq!(path.metadata()?.ino(), peer.metadata()?.ino());
        assert_eq!(path.metadata()?.nlink(), 2);
        assert_eq!(fs::read(&peer)?, b"draft");
        if replace {
            assert_eq!(fs::read(&target)?, b"original");
        } else {
            assert!(!target.exists());
        }
        fs::remove_file(path)?;
        fs::remove_file(&peer)?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn closed_draft_rechecks_source_and_never_clobbers_destination() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-closed-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let mut temp = TempFile::new(&dir, FileMode::Private)?;
    temp.write_all(b"draft")?;
    let closed = temp.close()?;
    let original = closed.path().to_owned();
    let target = dir.join("new");
    fs::rename(&original, dir.join("saved"))?;
    fs::write(&original, b"peer")?;
    assert!(closed.persist_new(&target).is_err());
    assert!(!target.exists());
    assert_eq!(fs::read(&original)?, b"peer");
    let pending = TempFile::new(&dir, FileMode::Private)?.close()?;
    fs::write(&target, b"winner")?;
    assert!(pending.persist_new(&target).is_err());
    assert!(Lock::take(&target, FileMode::Private)?.close()?.commit_new().is_err());
    assert_eq!(fs::read(&target)?, b"winner");
    let fresh = dir.join("fresh");
    let mut lock = Lock::take(&fresh, FileMode::Private)?;
    lock.write_all(b"ready")?;
    lock.close()?.commit_new()?;
    assert_eq!(fs::read(&fresh)?, b"ready");
    assert!(!dir.join("fresh.lock").exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn replaced_lock_is_not_published_or_used_for_rollback() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-publish-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("tables.list");
    fs::write(&target, b"original")?;
    let mut lock = Lock::take(&target, FileMode::Normal)?;
    lock.write_all(b"ours")?;
    let closed = lock.close()?;
    let path = closed.path().to_owned();
    let stamp = path.metadata()?.modified()?;
    fs::rename(&path, dir.join("ours"))?;
    fs::write(&path, b"peer")?;
    fs::File::open(&path)?.set_modified(stamp)?;
    let mut rolled_back = false;
    let result = closed.commit_or_rollback(|| {
        rolled_back = true;
        Ok(())
    });
    assert!(result.is_err());
    assert!(!rolled_back);
    assert_eq!(fs::read(&target)?, b"original");
    assert_eq!(fs::read(&path)?, b"peer");
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn sealed_publication_and_cleanup_refuse_late_edits() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-sealed-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for action in ["drop", "publish", "new"] {
        let target = dir.join(action);
        let mut lock = Lock::take(&target, FileMode::Private)?;
        lock.write_all(b"draft")?;
        let (lock, stamp) = lock.close_sealed()?;
        let path = lock.path().to_owned();
        fori_core::verify_file(&path, &stamp, b"draft")?;
        fs::write(&path, b"later edit")?;
        match action {
            "publish" => assert!(lock.commit().is_err()),
            "new" => assert!(lock.commit_new().is_err()),
            _ => drop(lock),
        }
        assert!(!target.exists());
        assert_eq!(fs::read(&path)?, b"later edit");
    }
    let lock = Lock::take(&dir.join("shared"), FileMode::Private)?;
    fs::hard_link(lock.path(), dir.join("other"))?;
    assert!(lock.close_sealed().is_err());
    assert!(dir.join("shared.lock").exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn disputed_close_preserves_the_name_and_writer_contents() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-disputed-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("diagnostic");
    let mut lock = Lock::take(&target, FileMode::Private)?;
    let path = lock.path().to_owned();
    lock.write_all(b"draft")?;
    fs::write(&path, b"later")?;
    lock.close_disputed()?;
    assert_eq!(fs::read(&path)?, b"later");
    assert!(!target.exists());
    assert!(Lock::take(&target, FileMode::Private).is_err());

    let mut late = Lock::take(&dir.join("late"), FileMode::Private)?;
    late.protect_empty()?;
    late.write_all(b"draft")?;
    let checked = late.file().metadata()?;
    let path = late.path().to_owned();
    fs::write(&path, b"peer bytes")?;
    assert!(late.close_sealed_if(|meta| meta.len() == checked.len()).is_err());
    assert_eq!(fs::read(path)?, b"peer bytes");

    let mut shared = Lock::take(&dir.join("shared"), FileMode::Private)?;
    shared.write_all(b"written")?;
    fs::hard_link(shared.path(), dir.join("alias"))?;
    assert!(shared.close_sealed().is_err());
    assert_eq!(fs::read(dir.join("shared.lock"))?, b"written");
    assert_eq!(fs::read(dir.join("alias"))?, b"written");
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn protected_reservations_keep_the_first_generation_until_resealed() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-protected-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for case in ["early", "late", "retime", "link", "clean", "publish"] {
        let target = dir.join(case);
        let mut lock = Lock::take(&target, FileMode::Private)?;
        let path = lock.path().to_owned();
        if case != "early" {
            lock.protect_empty()?;
        }
        match case {
            "early" | "late" => fs::write(&path, b"peer")?,
            "retime" => lock.file().set_modified(std::time::UNIX_EPOCH)?,
            "link" => fs::hard_link(&path, dir.join("alias"))?,
            "clean" => {
                drop(lock.close()?);
                assert!(!path.exists());
                continue;
            }
            _ => {
                lock.protect_empty()?;
                lock.write_all(b"owner")?;
                lock.close_sealed()?.0.commit_new()?;
                assert_eq!(fs::read(target)?, b"owner");
                continue;
            }
        }
        let before = fs::read(&path)?;
        assert!(lock.protect_empty().is_err());
        drop(lock.close()?);
        assert_eq!(fs::read(path)?, before);
        assert!(!target.exists());
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn resume_only_the_protected_empty_generation() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-resume-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for case in ["unsealed", "edited", "retimed", "replaced", "linked", "partial"] {
        let mut lock = Lock::take(&dir.join(case), FileMode::Private)?;
        let path = lock.path().to_owned();
        if case != "unsealed" {
            lock.protect_empty()?;
        }
        match case {
            "unsealed" => {}
            "edited" => fs::write(&path, b"peer")?,
            "retimed" => lock.file().set_modified(std::time::UNIX_EPOCH)?,
            "replaced" => {
                fs::rename(&path, dir.join("original"))?;
                fs::write(&path, b"")?;
            }
            "linked" => fs::hard_link(&path, dir.join("alias"))?,
            _ => {
                lock.resume_empty()?;
                lock.write_all(b"partial")?;
                drop(lock);
                assert!(!path.exists());
                continue;
            }
        }
        let before = fs::read(&path)?;
        assert!(lock.resume_empty().is_err());
        drop(lock);
        assert_eq!(fs::read(path)?, before);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn empty_reservations_preserve_edits_before_and_after_seal() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-empty-lock-{}", std::process::id()));
    fs::create_dir(&dir)?;
    for action in ["early", "late", "linked", "normal"] {
        let lock = Lock::take(&dir.join(action), FileMode::Private)?;
        let path = lock.path().to_owned();
        match action {
            "early" => fs::write(&path, b"peer")?,
            "linked" => fs::hard_link(&path, dir.join("alias"))?,
            _ => (),
        }
        let closed = lock.close_empty_sealed();
        if matches!(action, "early" | "linked") {
            assert!(closed.is_err());
        } else {
            let (held, stamp) = closed?;
            assert_eq!(stamp.len(), 0);
            if action == "late" {
                fs::write(&path, b"peer")?;
            }
            drop(held);
        }
        match action {
            "normal" => assert!(!path.exists()),
            "linked" => assert!(path.exists()),
            _ => assert_eq!(fs::read(path)?, b"peer"),
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn private_index_cleanup_stops_following_edits_after_seal() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-private-index-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("index");
    let lock = Lock::take(&target, FileMode::Private)?.close()?;
    let path = lock.editable_path().to_owned();
    fs::write(dir.join("edit"), b"hook")?;
    fs::rename(dir.join("edit"), &path)?;
    lock.seal_edit()?;
    lock.unlock()?;
    assert!(!path.exists());

    let lock = Lock::take(&target, FileMode::Private)?.close()?;
    fs::write(lock.editable_path(), b"hook")?;
    lock.seal_edit()?;
    fs::rename(lock.editable_path(), dir.join("saved"))?;
    fs::write(&path, b"peer")?;
    assert!(lock.seal_edit().is_err());
    drop(lock);
    assert_eq!(fs::read(&path)?, b"peer");
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn disputed_hook_indexes_are_neither_published_nor_reclaimed() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-disputed-index-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("index");
    let peer = dir.join("peer");
    fs::write(&target, b"original")?;
    let lock = Lock::take(&target, FileMode::Private)?.close()?;
    let path = lock.editable_path().to_owned();
    fs::rename(&path, &peer)?;
    assert!(lock.seal_edit().is_err());
    fs::rename(&peer, &path)?;
    assert!(lock.commit().is_err());
    fs::remove_file(&path)?;

    for change in ["link", "symlink"] {
        for action in ["drop", "unlock", "commit", "rollback", "seal"] {
            let lock = Lock::take(&target, FileMode::Private)?.close()?;
            let path = lock.editable_path().to_owned();
            fs::write(&path, b"draft")?;
            if change == "link" {
                fs::hard_link(&path, &peer)?;
            } else {
                fs::rename(&path, &peer)?;
                std::os::unix::fs::symlink(&peer, &path)?;
            }
            match action {
                "drop" => drop(lock),
                "unlock" => assert!(lock.unlock().is_err()),
                "commit" => assert!(lock.commit().is_err()),
                "rollback" => assert!(lock.commit_or_rollback(|| panic!("unowned rollback")).is_err()),
                _ => {
                    assert!(lock.seal_if_edited().is_err());
                    // Even if the alias goes away, a failed seal cannot be retried as unedited.
                    fs::remove_file(&peer)?;
                    assert!(lock.seal_if_edited().is_err());
                    assert!(lock.commit().is_err());
                }
            }
            assert_eq!(fs::read(&target)?, b"original");
            if change == "link" {
                assert_eq!(fs::read(&path)?, b"draft");
            } else {
                assert_eq!(fs::read_link(&path)?, peer);
            }
            if action != "seal" {
                assert_eq!(fs::read(&peer)?, b"draft");
                fs::remove_file(&peer)?;
            }
            fs::remove_file(&path)?;
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn editable_link_publication_distinguishes_a_peer_alias_from_its_own_link() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-index-link-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("index");
    let alias = dir.join("alias");
    for sealed in [false, true] {
        let lock = Lock::take(&target, FileMode::Private)?.close()?;
        let path = lock.editable_path().to_owned();
        fs::write(&path, b"draft")?;
        if sealed {
            lock.seal_edit()?;
        }
        fs::hard_link(&path, &alias)?;
        assert!(lock.persist_new().is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(&path)?, b"draft");
        fs::remove_file(&path)?;
        fs::remove_file(&alias)?;
    }
    for sealed in [false, true] {
        let lock = Lock::take(&target, FileMode::Private)?.close()?;
        fs::write(lock.editable_path(), b"clean")?;
        if sealed {
            lock.seal_edit()?;
        }
        lock.persist_new()?;
        let loser = Lock::take(&target, FileMode::Private)?.close()?;
        fs::write(loser.editable_path(), b"later")?;
        if sealed {
            loser.seal_edit()?;
        }
        assert!(loser.persist_new().is_err());
        assert_eq!(fs::read(&target)?, b"clean");
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        fs::remove_file(&target)?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn failed_rename_keeps_ownership_during_rollback() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-rollback-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let target = dir.join("directory");
    fs::create_dir(&target)?;
    let closed = Lock::take(&target, FileMode::Normal)?.close()?;
    let mut rolled_back = false;
    let result = closed.commit_or_rollback(|| {
        assert!(matches!(Lock::take(&target,0o666),Err(e) if matches!(e.reason(),Reason::Locked(_))));
        rolled_back = true;
        Ok(())
    });
    assert!(result.is_err());
    assert!(rolled_back);
    assert!(!dir.join("directory.lock").exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn replaced_lock_is_not_cleaned_up() -> Test {
    let target = std::env::temp_dir().join(format!("fori-replaced-{}", std::process::id()));
    let old = Lock::take(&target, FileMode::Normal)?.close()?;
    fs::rename(old.path(), &target)?;
    let mut peer = Lock::take(&target, FileMode::Normal)?;
    peer.write_all(b"peer")?;
    drop(old);
    assert_eq!(fs::read(peer.path())?, b"peer");
    fs::remove_file(target)?;
    Ok(())
}

#[test]
fn removed_registration_does_not_unlink_a_new_lock() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-registration-{}", std::process::id()));
    let target = dir.join("gitdir");
    fs::create_dir(&dir)?;
    let old = Lock::take(&target, FileMode::Normal)?.close()?;
    fs::remove_dir_all(&dir)?;
    fs::create_dir(&dir)?;
    let peer = Lock::take(&target, FileMode::Normal)?;
    old.parent_removed();
    assert!(peer.path().exists());
    drop(peer);
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn an_editable_lock_cannot_claim_a_replacement_after_the_parent_moves() -> Test {
    let root = std::env::temp_dir().join(format!("fori-editable-move-{}", std::process::id()));
    let old = root.join("old");
    let moved = root.join("moved");
    fs::create_dir(&root)?;
    fs::create_dir(&old)?;
    let lock = Lock::take(&old.join("index"), FileMode::Normal)?.close()?;
    fs::rename(lock.editable_path(), old.join("saved"))?;
    fs::write(lock.path(), b"replacement")?;
    fs::rename(&old, &moved)?;
    fs::create_dir(&old)?;
    fs::write(lock.path(), b"peer")?;
    assert!(lock.unlock().is_err());
    assert_eq!(fs::read(moved.join("index.lock"))?, b"replacement");
    assert_eq!(fs::read(old.join("index.lock"))?, b"peer");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn draft_release_and_relocation_require_the_original_directory() -> Test {
    let root = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = root.path().with_extension("dir");
    let saved = root.path().with_extension("saved");
    let destination = root.path().with_extension("destination");
    fs::create_dir(&dir)?;
    let draft = TempFile::create(dir.join("draft.lock"), FileMode::Private)?;
    let mut lock = Lock::take(&dir.join("ref"), FileMode::Private)?.close()?;
    fs::rename(&dir, &saved)?;
    fs::create_dir(&dir)?;
    // Even the same inode at the same name does not restore the reservation.
    fs::rename(saved.join("draft.lock"), draft.path())?;
    fs::rename(saved.join("ref.lock"), lock.path())?;
    assert!(draft.release_private().is_err());
    assert!(dir.join("draft.lock").exists());
    assert!(lock.move_parent(&destination).is_err());
    assert!(!destination.exists());
    drop(lock);
    fs::remove_dir_all(&dir)?;
    fs::remove_dir(saved)?;
    Ok(())
}

#[test]
fn an_unsealed_editable_lock_cannot_relocate_its_directory() -> Test {
    let root = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = root.path().with_extension("dir");
    let destination = root.path().with_extension("destination");
    fs::create_dir(&dir)?;
    let mut lock = Lock::take(&dir.join("index"), FileMode::Private)?.close()?;
    let _ = lock.editable_path();
    assert!(lock.move_parent(&destination).is_err());
    assert!(!destination.exists());
    lock.seal_edit()?;
    lock.move_parent(&destination)?;
    lock.unlock()?;
    fs::remove_dir(destination)?;
    Ok(())
}

#[test]
fn moved_locks_follow_the_open_directory_and_inode() -> Test {
    // Parallel tests can exhaust the process-wide parent pin budget before the first lock.
    if std::env::var_os("FORI_TEST_PIN_CHILD").is_none() {
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "moved_locks_follow_the_open_directory_and_inode"])
            .env("FORI_TEST_PIN_CHILD", "1")
            .status()?;
        assert!(status.success(), "{status}");
        return Ok(());
    }
    let root = std::env::temp_dir().join(format!("fori-moved-locks-{}", std::process::id()));
    let old = root.join("old");
    let new = root.join("new");
    fs::create_dir_all(&old)?;
    let index = Lock::take(&old.join("index"), FileMode::Normal)?.close()?;
    let head = Lock::take(&old.join("HEAD"), FileMode::Normal)?;
    let hook = Lock::take(&old.join("next-index"), FileMode::Normal)?.close()?;
    fs::write(old.join("edited"), b"hook")?;
    fs::rename(old.join("edited"), hook.editable_path())?;
    drop(hook);
    assert!(!old.join("next-index.lock").exists());
    fs::rename(&old, &new)?;
    fs::create_dir(&old)?;
    fs::write(old.join("index.lock"), b"new owner")?;
    fs::rename(new.join("HEAD.lock"), new.join("saved"))?;
    fs::write(new.join("HEAD.lock"), b"foreign")?;
    assert!(index.commit().is_err());
    drop(head);
    assert!(!new.join("index.lock").exists());
    assert_eq!(fs::read(old.join("index.lock"))?, b"new owner");
    assert_eq!(fs::read(new.join("HEAD.lock"))?, b"foreign");
    fs::remove_dir_all(root)?;
    // Exhaust the shared pin budget only after testing the pinned case.
    search_only_and_reopened_lock_directories()
}

fn search_only_and_reopened_lock_directories() -> Test {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("fori-search-locks-{}", std::process::id()));
    let dir = root.join("dir");
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300))?;
    let mut held = Vec::new();
    for n in 0..16 {
        held.push(Lock::take(&dir.join(n.to_string()), FileMode::Normal)?.close()?);
    }
    let last = held.pop().ok_or("missing lock")?;
    fs::rename(last.path(), dir.join("saved"))?;
    fs::write(last.path(), b"foreign")?;
    assert!(last.unlock().is_err());
    assert_eq!(fs::read(dir.join("15.lock"))?, b"foreign");
    held.pop().ok_or("missing lock")?.unlock()?;
    assert!(!dir.join("14.lock").exists());
    let moved = held.pop().ok_or("missing lock")?;
    drop(held);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let new = root.join("moved");
    fs::rename(&dir, &new)?;
    fs::create_dir(&dir)?;
    fs::hard_link(new.join("13.lock"), moved.path())?;
    drop(moved);
    assert!(dir.join("13.lock").exists() && new.join("13.lock").exists());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn signal_cleanup() -> Test {
    if let Some(dir) = std::env::var_os("FORI_TEST_SIGNAL_DIR") {
        let dir = std::path::Path::new(&dir);
        let _closed = Lock::take(&dir.join("index"), FileMode::Normal)?.close()?;
        let edited = Lock::take(&dir.join("edited"), FileMode::Private)?.close()?;
        fs::hard_link(edited.editable_path(), dir.join("alias"))?;
        let _temp = TempFile::new(dir, FileMode::Private)?;
        let _open = Lock::take(&dir.join("ref"), FileMode::Normal)?;
        let mut batch = Vec::new();
        for n in 0..16 {
            batch.push(Lock::take(&dir.join(n.to_string()), FileMode::Normal)?.close()?);
        }
        signal_hook::low_level::raise(std::env::var("FORI_TEST_SIGNAL")?.parse()?)?;
        std::thread::sleep(std::time::Duration::from_secs(5));
        return Err("signal ignored".into());
    }
    let dir = std::env::temp_dir().join(format!("fori-interrupt-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("foreign.lock"), b"other")?;
    for sig in [SIGINT, SIGTERM, SIGHUP, SIGPIPE, SIGQUIT] {
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "signal_cleanup"])
            .env("FORI_TEST_SIGNAL_DIR", &dir)
            .env("FORI_TEST_SIGNAL", sig.to_string())
            .current_dir(&dir)
            .output()?
            .status;
        assert_eq!(status.signal(), Some(sig), "{status}");
        assert_eq!(fs::read(dir.join("foreign.lock"))?, b"other");
        fs::remove_file(dir.join("edited.lock"))?;
        fs::remove_file(dir.join("alias"))?;
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
