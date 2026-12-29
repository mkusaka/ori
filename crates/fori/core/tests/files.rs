#![forbid(unsafe_code)]
use fori_core::{FileMode, Lock, Reason, TempFile};
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM};
use std::{fs, io::Write, os::unix::process::ExitStatusExt, process::Command};

type Test = Result<(), Box<dyn std::error::Error>>;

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
    hook.env("GIT_INDEX_FILE", own.path())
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
    assert!(matches!(Lock::take_index(&alias,FileMode::Normal),Err(e) if matches!(e.reason(),Reason::Locked(_))));
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "exec 0<&-; echo ok"]);
    let output = fori_core::child::capture(cmd, &vec![1; 1 << 20])?;
    assert_eq!(output.stdout, b"ok\n");
    drop(held);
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
fn signal_cleanup() -> Test {
    if let Some(dir) = std::env::var_os("FORI_TEST_SIGNAL_DIR") {
        let dir = std::path::Path::new(&dir);
        let _closed = Lock::take(&dir.join("index"), FileMode::Normal)?.close()?;
        let _temp = TempFile::new(dir, FileMode::Private)?;
        let _open = Lock::take(&dir.join("ref"), FileMode::Normal)?;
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
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
