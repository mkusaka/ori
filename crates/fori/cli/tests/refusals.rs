#![forbid(unsafe_code)]

use std::{fs, io, process::Command};

#[test]
fn preflight_names_the_setting_without_printing_values_or_starting_tools() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("fori-refusals-{}", std::process::id()));
    fs::create_dir(&root)?;
    for (args, reason) in [
        (&["help", "--unknown=private"][..], "help --unknown"),
        (&["help", "-w", "status"], "help --web: help.htmlPath is not configured"),
        (&["difftool", "--dir-diff"], "difftool --dir-diff"),
        (&["bugreport", "--suffix=../outside"], "--suffix: directory component"),
        (&["web--browse", "--browser=firefox", "private"], "web--browse --browser=firefox"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fori"))
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "echo started > marker")
            .args(args)
            .output()?;
        assert_eq!(result.status.code(), Some(128));
        assert!(result.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&result.stderr),
            format!("fatal: not supported by fori yet: {reason}; nothing was changed\n")
        );
        assert!(fs::read_dir(&root)?.next().is_none());
    }
    fs::remove_dir(root)
}
