use super::*;
use nix::libc::{EACCES, EINTR, EIO, ENOSPC, EPERM};

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn fixture(case: &str) -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("fori-release-{}-{case}", std::process::id()));
    fs::create_dir(&dir)?;
    Ok(dir)
}

fn first_error(error: &Error, expected: i32) {
    assert!(matches!(error.reason(), Reason::Io { source, .. } if source.raw_os_error() == Some(expected)));
}

#[test]
fn failed_creation_only_reclaims_its_empty_private_draft() -> Test {
    let dir = fixture("failed-creation")?;
    for name in ["draft", "ref.lock"] {
        for change in ["none", "edit", "link", "replace"] {
            let path = dir.join(name);
            let other = dir.join("peer");
            let TempFile { guard, file } = TempFile::create(path.clone(), FileMode::Private)?;
            let owner = live().remove(&guard.1).unwrap();
            match change {
                "edit" => fs::write(&path, b"peer")?,
                "link" => fs::hard_link(&path, &other)?,
                "replace" => {
                    fs::rename(&path, &other)?;
                    fs::write(&path, b"peer")?;
                }
                _ => (),
            }
            OwnedFile::cleanup_failed_creation(&path, owner.parent, &file);
            crate::close(file)?;
            match change {
                "none" => assert!(!path.exists()),
                "link" => assert_eq!(identity(path.metadata()?), identity(other.metadata()?)),
                _ => assert_eq!(fs::read(&path)?, b"peer"),
            }
            if path.exists() {
                fs::remove_file(&path)?;
            }
            if other.exists() {
                fs::remove_file(&other)?;
            }
        }
    }
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn only_clean_install_failures_are_recoverable_collisions() -> Test {
    let dir = fixture("install-collision")?;
    let target = dir.join("winner");
    fs::write(&target, b"peer")?;
    let winner = identity(target.metadata()?);
    for name in ["draft", "ref.lock"] {
        let path = dir.join(name);
        for change in ["none", "edit", "alias", "replace", "missing"] {
            let mut temp = TempFile::create(path.clone(), FileMode::Private)?;
            temp.write_all(b"candidate")?;
            let closed = temp.close()?;
            let owner = live().remove(&closed.1).unwrap();
            let before = owner.check_identity()?;
            let saved = dir.join("saved");
            match change {
                "edit" => fs::write(&path, b"changed")?,
                "alias" => fs::hard_link(&path, &saved)?,
                "replace" => {
                    fs::rename(&path, &saved)?;
                    fs::write(&path, b"peer")?;
                }
                "missing" => fs::rename(&path, &saved)?,
                _ => (),
            }
            let collision = Error::io("link", &target, io::Error::from_raw_os_error(nix::libc::EEXIST));
            let error = owner.failed_install(before, collision);
            drop(closed);
            if change == "none" {
                first_error(&error, nix::libc::EEXIST);
                assert!(!path.exists());
            } else {
                assert!(
                    matches!(error.reason(), Reason::Io { action: "unlink", path: failed, source } if failed == &path && source.kind() == io::ErrorKind::Other)
                );
                let message = error.to_string();
                assert!(message.contains("cannot link") && message.contains("cannot unlink"));
                match change {
                    "edit" => assert_eq!(fs::read(&path)?, b"changed"),
                    "alias" => assert_eq!(identity(path.metadata()?), identity(saved.metadata()?)),
                    "replace" => assert_eq!(fs::read(&path)?, b"peer"),
                    _ => assert!(!path.exists()),
                }
            }
            if saved.exists() {
                assert_eq!(fs::read(&saved)?, b"candidate");
                fs::remove_file(&saved)?;
            }
            if path.exists() {
                fs::remove_file(&path)?;
            }
            assert_eq!(identity(target.metadata()?), winner);
            assert_eq!(fs::read(&target)?, b"peer");
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn release_only_the_private_name() -> Test {
    let dir = fixture("linked")?;
    let published = dir.join("published");
    let mut temp = TempFile::new(&dir, FileMode::Private)?;
    temp.write_all(b"complete")?;
    let path = temp.path().to_owned();
    // Pack publication checks the writable close and keeps a reader in the TempFile.
    let reader = File::open(&path)?;
    crate::close(std::mem::replace(temp.file_mut(), reader))?;
    fs::hard_link(&path, &published)?;
    temp.release_private()?;
    assert!(!path.exists());
    assert_eq!(fs::read(&published)?, b"complete");
    assert_eq!(published.metadata()?.nlink(), 1);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn release_rechecks_and_returns_the_first_failure() -> Test {
    let dir = fixture("retry")?;
    for errno in [EIO, ENOSPC, EACCES, EINTR, EPERM] {
        for linked in [false, true] {
            let temp = TempFile::new(&dir, FileMode::Private)?;
            let path = temp.path().to_owned();
            let published = dir.join(format!("published-{errno}"));
            if linked {
                fs::hard_link(&path, &published)?;
            }
            let mut attempts = 0;
            let error = temp
                .release_with(|dir, leaf| {
                    attempts += 1;
                    if attempts == 1 {
                        Err(io::Error::from_raw_os_error(errno))
                    } else {
                        OwnedFile::remove_at(dir, leaf)
                    }
                })
                .unwrap_err();
            first_error(&error, errno);
            assert_eq!(attempts, if errno == EPERM { 1 } else { 2 });
            assert_eq!(path.exists(), errno == EPERM);
            assert_eq!(published.exists(), linked);
        }
    }
    let temp = TempFile::new(&dir, FileMode::Private)?;
    let path = temp.path().to_owned();
    let mut attempts = 0;
    let error = temp
        .release_with(|_, _| {
            attempts += 1;
            Err(io::Error::from_raw_os_error(if attempts == 1 { EIO } else { EACCES }))
        })
        .unwrap_err();
    first_error(&error, EIO);
    assert_eq!(attempts, 2);
    assert!(path.exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn release_requires_the_registered_descriptor() -> Test {
    let dir = fixture("descriptor")?;
    let mut temp = TempFile::new(&dir, FileMode::Private)?;
    let draft = temp.path().to_owned();
    let other = TempFile::new(&dir, FileMode::Private)?;
    let original = std::mem::replace(temp.file_mut(), File::open(other.path())?);
    assert!(temp.release_with(|_, _| panic!("wrong descriptor")).is_err());
    assert!(draft.exists() && other.path().exists());
    crate::close(original)?;
    other.release_private()?;
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn release_preserves_replacements_and_in_place_edits() -> Test {
    for change in ["replace", "edit", "parent", "symlink"] {
        let dir = fixture(change)?;
        let draft = dir.join("draft");
        let saved = dir.join("saved");
        let moved = dir.with_extension("moved");
        let temp = TempFile::create(draft.clone(), FileMode::Private)?;
        let mut attempts = 0;
        let error = temp
            .release_with(|_, _| {
                attempts += 1;
                assert_eq!(attempts, 1, "retried unlink after {change}");
                match change {
                    "replace" => fs::rename(&draft, &saved)?,
                    "symlink" => {
                        fs::rename(&draft, &saved)?;
                        std::os::unix::fs::symlink(&saved, &draft)?;
                        return Err(io::Error::from_raw_os_error(EIO));
                    }
                    "parent" => {
                        fs::rename(&dir, &moved)?;
                        fs::create_dir(&dir)?;
                    }
                    _ => (),
                }
                fs::write(&draft, b"peer")?;
                Err(io::Error::from_raw_os_error(EIO))
            })
            .unwrap_err();
        first_error(&error, EIO);
        if change == "symlink" {
            assert_eq!(draft.read_link()?, saved);
        } else {
            assert_eq!(fs::read(&draft)?, b"peer");
        }
        if change == "parent" {
            assert!(moved.join("draft").exists());
            fs::remove_dir_all(moved)?;
        }
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}
