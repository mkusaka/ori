#![forbid(unsafe_code)]

use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn client(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fori"));
    cmd.current_dir(dir).env_clear().env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    cmd
}

#[test]
fn invalid_comment_prefix_names_the_setting() -> io::Result<()> {
    for (value, why) in [("\n", "cannot contain newline"), ("", "must have at least one character")] {
        let out = client(&std::env::temp_dir())
            .args(["-c", &format!("core.commentChar={value}"), "stripspace", "-s"])
            .output()?;
        assert_eq!(out.status.code(), Some(128));
        assert!(String::from_utf8_lossy(&out.stderr).contains(&format!("core.commentchar {why}")));
    }
    Ok(())
}

#[test]
fn inaccessible_search_directory_does_not_shadow_alias() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-path-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::create_dir(dir.join("closed"))?;
    fs::set_permissions(dir.join("closed"), fs::Permissions::from_mode(0o000))?;
    let out =
        client(&dir).env("PATH", "closed:/usr/bin:/bin").args(["-c", "alias.localtest=!echo ok", "localtest"]).output();
    fs::set_permissions(dir.join("closed"), fs::Permissions::from_mode(0o700))?;
    fs::remove_dir_all(dir)?;
    let out = out?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ok\n");
    Ok(())
}

#[test]
fn migration_inventory_preserves_raw_names_and_excludes_dot_entries() -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("fori-inventory-{}", std::process::id()));
    fs::create_dir(&dir)?;
    // APFS rejects invalid UTF-8 at creation; Linux must preserve arbitrary bytes.
    let name = std::ffi::OsStr::from_bytes(if cfg!(target_os = "macos") { b".hidden-\n" } else { b".hidden-\xff" });
    fs::write(dir.join(name), b"")?;
    assert_eq!(fori_core::directory_names(&dir)?, [name]);
    assert!(fori_core::directory_names(&dir.join(name)).is_err());
    fs::remove_dir_all(dir)
}

#[test]
fn existing_lock_pid_is_advisory() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-lock-pid-{}", std::process::id()));
    fs::create_dir(&dir)?;
    assert!(client(&dir).args(["init", "-q"]).status()?.success());
    let lock = dir.join(".git/index.lock");
    fs::write(&lock, b"held")?;
    for (pid, expected) in
        [(std::process::id(), "may be held"), (2147483647, "no longer running"), (0, "Another git process")]
    {
        fs::write(dir.join(".git/index~pid.lock"), format!("pid {pid}\n"))?;
        let out = client(&dir).args(["add", "."]).output()?;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(expected), "{out:?}");
        assert_eq!(fs::read(&lock)?, b"held");
    }
    fs::remove_dir_all(dir)
}
