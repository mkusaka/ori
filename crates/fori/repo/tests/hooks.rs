#![forbid(unsafe_code)]
use fori_repo::{Hooks, Repository};
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
#[test]
fn opaque_event_bytes_do_not_hide_path_components() {
    for name in [b"\xff".as_slice(), b"lint-\xc3", b"\x80@\xce\xb2", b"\xfe.\xff"] {
        assert!(Hooks::valid_name(name));
    }
    for name in [
        b"\xff/escape".as_slice(),
        b"../\xff",
        b"\xe2\x82/dir",
        b"\x80\\file",
        b"\xff\0end",
        b"\xff\nline",
        b"\xff space",
        b"\xff\xe2\x80\x8b",
        b"\xef\xbc\x8f\xff",
        b"\xff\xef\xbf\xbd",
    ] {
        assert!(!Hooks::valid_name(name));
    }
}

#[test]
fn custom_events_are_single_components() {
    for name in ["pre-push", "lint.check", "build_1", "qa.dry_run", "ci:lint", "a+b", "deploy@v2", "stage-\u{3b2}"] {
        assert!(Hooks::valid_name(name));
    }
    for name in [
        "",
        ".",
        "..",
        "../escape",
        "./hook",
        "a/b",
        "/hook",
        "a\\b",
        "a\nb",
        "a\0b",
        "a b",
        "a\tb",
        "a\u{2028}b",
        "a\u{ff0f}b",
        "a\u{200b}b",
        "ci:../lint",
        "build+dir/file",
        "team@a\\b",
    ] {
        assert!(!Hooks::valid_name(name));
    }
}

#[test]
fn standalone_job_precedence() -> fori_core::Result<()> {
    use fori_repo::{Config, Scope, Source};

    for (global, event, parallel, expected) in
        [("3", "2", true, 2), ("3", "0", true, 3), ("0", "-2", true, 1), ("3", "2", false, 1)]
    {
        let mut config = Config::default();
        let values = format!(
            "[hook]\njobs = 5\njobs = {global}\n[hook \"pre-push\"]\njobs = 4\njobs = {event}\n\
             [hook \"check\"]\nevent = pre-push\ncommand = check\nparallel = {parallel}\n"
        );
        config.parse(Source { scope: Scope::Global, file: None }, values.as_bytes())?;
        let hooks = Hooks::standalone_run(&config, "pre-push", 0)?;
        assert_eq!(hooks.explicit_jobs("pre-push", 0), expected);
        assert_eq!(hooks.explicit_commands("pre-push").count(), 1);
    }
    Ok(())
}

#[test]
fn order() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_HOOK_CHILD").is_none() {
        let root = env::temp_dir().join(format!("fori-hooks-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .env_clear()
            .current_dir(&root)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_GIT", git)
            .env("FORI_HOOK_CHILD", "1")
            .args(["--exact", "order"])
            .status()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(status.success());
        return;
    }
    assert!(Command::new(&git).args(["init", "-q"]).status().expect("set FORI_GIT to upstream Git").success());
    fs::create_dir("hooks").unwrap();
    fs::write("hooks/pre-commit", b"#!/bin/sh\necho file\n").unwrap();
    fs::set_permissions("hooks/pre-commit", fs::Permissions::from_mode(0o755)).unwrap();
    for tail in ["hook.a.event=pre-commit", "hook.a.event=", "hook.a.enabled=false", "hook.pre-commit.enabled=false"] {
        let settings = [
            "core.hooksPath=hooks",
            "hook.a.command=echo a",
            "hook.a.event=pre-commit",
            "hook.b.command=echo b",
            "hook.b.event=pre-commit",
            tail,
        ];
        let mut cmd = Command::new(&git);
        for s in settings {
            cmd.args(["-c", s]);
        }
        let out = cmd.args(["hook", "run", "pre-commit"]).output().unwrap();
        assert!(out.status.success());
        let repo = Repository::discover(Path::new("."), &settings.map(Into::into)).unwrap();
        let hooks = Hooks::new(&repo).unwrap();
        let mut expected = String::new();
        for c in hooks.configured("pre-commit").unwrap() {
            expected.push_str(c.to_str().unwrap().strip_prefix("echo ").unwrap());
            expected.push('\n')
        }
        if hooks.find("pre-commit").is_some() {
            expected.push_str("file\n")
        }
        assert_eq!(String::from_utf8(out.stderr).unwrap(), expected, "{tail}")
    }
    byte_event_lookup().unwrap();
    tracking_job_limit().unwrap();
    reset_moved_registrations().unwrap();
    commands_for_each_event().unwrap();
    tracking_checks_missing_values().unwrap();
    tracking_checks_final_registrations().unwrap();
}

fn byte_event_lookup() -> Result<(), Box<dyn std::error::Error>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let settings = [
        b"core.hooksPath=hooks".as_slice(),
        b"hook.first.event=task-\xff",
        b"hook.first.command=false",
        b"hook.task-\xfe.enabled=false",
    ];
    let repo = Repository::discover(Path::new("."), &settings.map(|s| OsStr::from_bytes(s).to_owned()))?;
    let hooks = Hooks::new(&repo)?;
    assert_eq!(hooks.names(b"task-\xff").next().ok_or("missing byte event")?.0, b"first");
    assert!(!hooks.event_disabled(b"task-\xff"));
    assert!(hooks.event_disabled(b"task-\xfe"));
    assert_eq!(hooks.names(b"task-\xfe").count(), 0);
    assert!(!hooks.listed(b"../hooks/pre-commit")?);
    assert!(!hooks.listed(b"task-\xff")?);
    #[cfg(target_os = "linux")]
    {
        let file = OsStr::from_bytes(b"hooks/task-\xff");
        fs::write(file, b"#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
        assert!(hooks.listed(b"task-\xff")?);
        assert!(!hooks.listed(b"task-\xfe")?);
        assert!(!hooks.listed(b"../hooks/task-\xff")?);
        fs::remove_file(file)?;
        assert!(!hooks.listed(b"task-\xff")?);
    }
    Ok(())
}

fn tracking_checks_final_registrations() -> Result<(), Box<dyn std::error::Error>> {
    for (settings, valid) in [
        (vec!["hook.pre-push.event=other", "hook.pre-push.command=true"], false),
        (vec!["hook.reader.event=pre-push"], false),
        (vec!["hook.reader.event=pre-push", "hook.reader.event="], true),
        (vec!["hook.reader.event=pre-push", "hook.reader.enabled=false"], true),
        (vec!["hook.reader.event=other", "hook.reader.command=true"], true),
    ] {
        let args: Vec<_> = settings.iter().map(Into::into).collect();
        let repo = Repository::discover(Path::new("."), &args)?;
        let check = Hooks::check_tracking_config(&repo);
        assert_eq!(check.is_ok(), valid, "{settings:?}");
        assert_eq!(check.err().map(|e| e.to_string()), Hooks::new(&repo).err().map(|e| e.to_string()));
    }
    Ok(())
}

fn tracking_checks_missing_values() -> Result<(), Box<dyn std::error::Error>> {
    for field in ["event", "command", "jobs", "other"] {
        let key = format!("hook.nested.name.{field}");
        let settings = [key.clone().into(), format!("{key}=2").into()];
        let repo = Repository::discover(Path::new("."), &settings)?;
        let error = Hooks::check_tracking_jobs(&repo).expect_err("missing hook value must stop preflight");
        assert_eq!(error.to_string(), format!("unable to parse '{key}' from command-line config"));
    }
    let settings = ["hook.jobs=2", "hook.jobs", "hook.test.enabled", "hook.test.parallel", "hook.unknown"];
    let repo = Repository::discover(Path::new("."), &settings.map(Into::into))?;
    Hooks::check_tracking_jobs(&repo)?;
    assert_eq!(Hooks::new(&repo)?.jobs("pre-push"), 2);
    Ok(())
}

fn commands_for_each_event() -> Result<(), Box<dyn std::error::Error>> {
    let settings = [
        "hook.one.event=ci:lint",
        "hook.one.event=ci:build",
        "hook.one.command=original",
        "hook.one.parallel=true",
        "hook.off.event=ci:lint",
        "hook.off.enabled=false",
        "hook.two.event=ci:build",
        "hook.two.command=second",
        "hook.two.parallel=true",
        "hook.one.command=replaced",
        "hook.ci:lint.enabled=false",
        "hook.jobs=3",
    ];
    let repo = Repository::discover(Path::new("."), &settings.map(Into::into))?;
    let hooks = Hooks::new(&repo)?;
    let names: Vec<_> = hooks.names("ci:lint").map(|(name, _)| name).collect();
    assert_eq!(names, [b"one", b"off"]);
    assert_eq!(hooks.explicit_commands("ci:lint").count(), 0);
    assert_eq!(hooks.parallel_plan("ci:lint", 3)?.1, 0);
    assert_eq!(hooks.configured("ci:lint")?.count(), 0);
    assert_eq!(hooks.jobs("ci:build"), 3);
    assert!(hooks.configured("ci:build").is_err());
    assert_eq!(hooks.parallel_plan("ci:build", 3)?.1, 2);
    assert_eq!(hooks.explicit_commands("ci:build").collect::<Vec<_>>(), ["replaced", "second"]);
    assert_eq!(hooks.names("ci:missing").count(), 0);
    assert_eq!(hooks.configured("ci:missing")?.count(), 0);
    Ok(())
}

fn reset_moved_registrations() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = Vec::new();
    for name in ["a", "b", "c", "d"] {
        settings.push(format!("hook.{name}.command={name}").into());
        settings.push(format!("hook.{name}.event=pre-push").into());
        settings.push(format!("hook.{name}.event=pre-commit").into());
    }
    settings.push("hook.a.event=pre-push".into());
    // The first override moved d into a's old slot for just one event.
    settings.push("hook.d.event=".into());
    settings.push("hook.a.event=".into());
    let repo = Repository::discover(Path::new("."), &settings)?;
    let hooks = Hooks::new(&repo)?;
    for event in ["pre-push", "pre-commit"] {
        let names: Vec<_> = hooks.names(event).map(|(name, _)| name).collect();
        assert_eq!(names, [b"c", b"b"]);
        let commands: Vec<_> = hooks.explicit_commands(event).collect();
        assert_eq!(commands, ["c", "b"]);
    }
    Ok(())
}

// Reuse the isolated repository; no child processes need to run these hooks.
fn tracking_job_limit() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = vec!["core.hooksPath=hooks".into(), "hook.reference-transaction.jobs=33".into()];
    for i in 0..32 {
        settings.push(format!("hook.reader{i}.event=reference-transaction").into());
        settings.push(format!("hook.reader{i}.command=true").into());
        settings.push(format!("hook.reader{i}.parallel=true").into());
    }
    let repo = Repository::discover(Path::new("."), &settings)?;
    Hooks::check_tracking_jobs(&repo)?;
    fs::copy("hooks/pre-commit", "hooks/reference-transaction")?;
    assert!(Hooks::check_tracking_jobs(&repo).is_err());
    settings.push("hook.reader0.enabled=false".into());
    let repo = Repository::discover(Path::new("."), &settings)?;
    Hooks::check_tracking_jobs(&repo)?;
    let hooks = Hooks::new(&repo)?;
    assert_eq!(hooks.parallel_plan("reference-transaction", 33)?.1, 32);
    Ok(())
}
