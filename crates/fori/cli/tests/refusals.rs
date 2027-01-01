#![forbid(unsafe_code)]

use std::{fs, io, process::Command};

#[test]
fn removal_rechecks_later_targets_after_clean_filters() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("fori-rm-preflight-{}", std::process::id()));
    fs::create_dir(&root)?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fori"))
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .output()
    };
    for name in ["a", "middle", "z"] {
        fs::write(root.join(name), b"base\n")?;
    }
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100);
    fs::File::open(root.join("a"))?.set_modified(old)?;
    for args in [&["init", "-q"][..], &["add", "."], &["commit", "-qm", "base"]] {
        let result = run(args)?;
        assert!(result.status.success(), "{:?}", result.stderr);
    }
    // Force an index refresh even when setup and removal cross a second boundary.
    fs::File::open(root.join("z"))?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
    fs::write(root.join(".gitattributes"), b"z filter=sample\n")?;
    let index = fs::read(root.join(".git/index"))?;
    for missing in [false, true] {
        if missing {
            fs::remove_file(root.join("middle"))?;
        }
        let result =
            run(&["-c", "filter.sample.clean=echo peer >new && mv new middle && cat", "rm", "a", "middle", "z"])?;
        assert_eq!(result.status.code(), Some(128));
        assert_eq!(result.stderr, b"fatal: file changed before removal\n");
        assert_eq!(fs::read(root.join("middle"))?, b"peer\n");
        for name in ["a", "z"] {
            assert_eq!(fs::read(root.join(name))?, b"base\n");
        }
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        assert!(!root.join(".git/index.lock").exists());
    }
    assert!(run(&["rm", "--cached", "middle"])?.status.success());
    assert_eq!(fs::read(root.join("middle"))?, b"peer\n");

    // A coarse size/mtime hit must not authorize deletion of a replacement.
    fs::write(root.join(".gitattributes"), b"a filter=sample\n")?;
    fs::write(root.join("replacement"), b"peer\n")?;
    fs::File::open(root.join("replacement"))?.set_modified(old)?;
    fs::rename(root.join("replacement"), root.join("a"))?;
    let index = fs::read(root.join(".git/index"))?;
    let result =
        run(&["-c", "core.checkStat=minimal", "-c", "filter.sample.clean=echo ran >marker; echo base", "rm", "a"])?;
    assert_eq!(result.status.code(), Some(1));
    assert!(!root.join("marker").exists());
    assert_eq!(fs::read(root.join("a"))?, b"peer\n");
    assert_eq!(fs::read(root.join(".git/index"))?, index);
    fs::remove_dir_all(root)
}

#[test]
fn stash_with_an_unmatched_operand_keeps_the_checkout_and_index() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("stash-unmatched-{}", std::process::id()));
    fs::create_dir(&root)?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fori"))
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .output()
    };
    fs::create_dir(root.join("nested"))?;
    fs::create_dir(root.join("ignored"))?;
    fs::write(root.join(".gitignore"), b"ignored/\n")?;
    fs::write(root.join("nested/child"), b"child\n")?;
    fs::write(root.join("ignored/tracked"), b"base\n")?;
    fs::write(root.join("tracked"), b"base\n")?;
    for args in [
        &["init", "-q"][..],
        &["-C", "nested", "init", "-q"],
        &["-C", "nested", "add", "child"],
        &["-C", "nested", "commit", "-qm", "child"],
        &["add", "-f", ".gitignore", "tracked", "nested", "ignored/tracked"],
        &["commit", "-qm", "base"],
    ] {
        let result = run(args)?;
        assert!(result.status.success(), "{:?}", result.stderr);
    }
    fs::write(root.join("tracked"), b"edit\n")?;
    fs::write(root.join("untracked"), b"new\n")?;
    let index = fs::read(root.join(".git/index"))?;
    for (arg, diagnostic) in [
        ("absent", "did not match any files"),
        ("nested/child", "is in submodule 'nested'"),
        ("ignored/tracked", "ignored by one of your .gitignore files"),
    ] {
        let result = run(&["stash", "push", "-qu", "--", "tracked", "untracked", arg])?;
        assert_eq!(result.status.code(), Some(128));
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
        assert_eq!(fs::read(root.join("tracked"))?, b"edit\n");
        assert_eq!(fs::read(root.join("untracked"))?, b"new\n");
        assert_eq!(fs::read(root.join(".git/index"))?, index);
        assert!(!run(&["rev-parse", "--verify", "refs/stash"])?.status.success());
    }
    fs::remove_dir_all(root)
}

#[test]
fn browser_path_does_not_feed_operands_to_shell_builtins() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("fori-browser-path-{}", std::process::id()));
    fs::create_dir(&root)?;
    for (name, operands) in [("eval", &[": >marker"][..]), ("exec", &["/bin/sh", "-c", ": >marker"])] {
        let result = Command::new(env!("CARGO_BIN_EXE_fori"))
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("PATH", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", &format!("browser.lynx.path={name}"), "web--browse", "-t", "lynx"])
            .args(operands)
            .output()?;
        assert!(!result.status.success());
        assert!(!root.join("marker").exists());
    }
    fs::remove_dir(root)
}

#[test]
fn preflight_names_the_setting_without_printing_values_or_starting_tools() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("fori-refusals-{}", std::process::id()));
    fs::create_dir(&root)?;
    let unsupported = |reason: &str| format!("fatal: not supported by fori yet: {reason}; nothing was changed\n");
    for (args, expected) in [
        (&["help", "--unknown=private"][..], unsupported("help --unknown")),
        (&["help", "-w", "status"], unsupported("help --web: help.htmlPath is not configured")),
        (&["help", "-m", "status"], unsupported("help --man, --info or help.format: manual viewer")),
        (
            &["--exec-path=first:second", "-c", "alias.probe=!: >marker", "probe"],
            unsupported("path separator in executable directory"),
        ),
        (
            &["--exec-path=bin", "add", "file"],
            "fatal: not supported by fori yet: exec-path override for builtin children\n".to_owned(),
        ),
        (
            &["--exec-path=bin", "help", "--web", "status"],
            "fatal: not supported by fori yet: exec-path override for web help\n".to_owned(),
        ),
        (
            &["-c", "man.viewer=probe", "-c", "man.probe.cmd=: >marker", "help", "status;private"],
            unsupported("unsafe help topic"),
        ),
        (
            &["-c", "man.viewer=ma", "-c", "man.ma.path=: >marker", "help", "status"],
            unsupported("custom manual viewer"),
        ),
        (
            &["-c", "man.viewer=woman", "-c", "man.woman.path=: >marker", "help", "status"],
            unsupported("graphical manual viewer"),
        ),
        (&["difftool", "--dir-diff"], "fatal: difftool requires worktree or --no-index\n".to_owned()),
        (&["bugreport", "--suffix=../outside"], unsupported("--suffix: directory component")),
        (&["web--browse", "--browser=firefox", "private"], unsupported("web--browse --browser=firefox")),
        (
            &["-c", "browser.capture.cmd=echo ok\n  ", "web--browse", "-b", "capture", "private"],
            unsupported("web--browse: invalid browser command"),
        ),
        (
            &[
                "-c",
                "web.browser=capture",
                "-c",
                "browser.capture.cmd=: >marker",
                "web--browse",
                "-c",
                "a b",
                "private",
            ],
            unsupported("web--browse --config"),
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fori"))
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "echo started > marker")
            .env("GIT_DIFFTOOL_EXTCMD", "echo started > marker")
            .args(args)
            .output()?;
        assert_eq!(result.status.code(), Some(128));
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, expected.as_bytes());
        assert!(fs::read_dir(&root)?.next().is_none());
    }
    fs::remove_dir(root)
}
