#![forbid(unsafe_code)]

use std::{fs, io, os::unix::net::UnixListener, process::Command};

fn client() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fori"));
    cmd.env_clear().env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    cmd
}

#[test]
fn brief_event_stream_inherits_parent_and_redacts_values() -> io::Result<()> {
    let out = client()
        .env("GIT_TRACE2_PARENT_SID", "parent")
        .env("GIT_TRACE2_PARENT_NAME", "previous")
        .env("GIT_TRACE2_EVENT", "1")
        .env("GIT_TRACE2_EVENT_BRIEF", "1")
        .env("GIT_TRACE2_ENV_VARS", "URL,UNSET")
        .env("URL", "https://a:secret@example.invalid/")
        .arg("version")
        .output()?;
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!text.contains("secret"));
    assert!(text.contains("https://a:<REDACTED>@example.invalid/"));
    assert!(text.contains("\"hierarchy\":\"previous/version\""));
    // Linux can report parent names if procfs is mounted and readable.
    let mut rows = text.lines().filter(|line| !line.starts_with("{\"event\":\"cmd_ancestry\","));
    for event in ["version", "start", "cmd_name", "def_param", "exit", "atexit"] {
        let row = rows.next().ok_or(io::ErrorKind::UnexpectedEof)?;
        assert!(row.starts_with(&format!("{{\"event\":\"{event}\",\"sid\":\"parent/")), "{row}");
        assert!(!row.contains("\"file\":"));
    }
    assert!(rows.next().is_none());
    Ok(())
}

#[test]
fn browser_events_keep_the_child_status_but_not_the_configured_script() -> io::Result<()> {
    let out = client()
        .env("GIT_TRACE2_EVENT", "1")
        .env("GIT_TRACE", "1")
        .env("READER", "echo fixture-script >/dev/null; exit 17; :")
        .args(["--config-env=browser.capture.cmd=READER", "web--browse", "-b", "capture", "file"])
        .output()?;
    assert_eq!(out.status.code(), Some(17));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(!text.contains("fixture-script"));
    assert!(text.lines().any(|line| line.contains("child_start") && line.contains("<REDACTED>")));
    assert!(text.lines().any(|line| line.contains("child_exit") && line.contains(r#""code":17"#)));
    Ok(())
}

#[test]
fn index_read_reports_its_own_region_and_elapsed_time() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-index-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let init = client().current_dir(&dir).args(["init", "-q", "--template="]).output()?;
    assert!(init.status.success(), "{init:?}");
    fs::write(dir.join("a"), b"a\n")?;
    let add = client().current_dir(&dir).args(["add", "a"]).output()?;
    assert!(add.status.success(), "{add:?}");
    let out = client()
        .current_dir(&dir)
        .env("GIT_TRACE2_EVENT", "1")
        .env("GIT_TRACE_PERFORMANCE", "1")
        .env("GIT_TRACE_BARE", "1")
        .args(["status", "--short"])
        .output()?;
    fs::remove_dir_all(dir)?;
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains(" s:  read cache .git/index\n"), "{text}");
    assert!(text.contains(r#""nesting":2,"category":"index","key":"read/cache_nr","value":"1""#), "{text}");
    for kind in ["region_enter", "region_leave"] {
        assert!(
            text.lines()
                .any(|line| line.contains(kind) && line.contains(r#""label":"do_read_index","msg":".git/index""#)),
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn quiet_pack_counts_the_objects_in_the_output() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-pack-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let init = client().current_dir(&dir).args(["init", "-q", "--template="]).output()?;
    assert!(init.status.success(), "{init:?}");
    let commit = client()
        .current_dir(&dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "--allow-empty", "-qm", "root"])
        .output()?;
    assert!(commit.status.success(), "{commit:?}");
    let pack = |target| {
        client()
            .current_dir(&dir)
            .env("GIT_TRACE2_EVENT", target)
            .args(["pack-objects", "--stdout", "--revs", "--all"])
            .output()
    };
    let quiet = pack("0")?;
    let traced = pack("1")?;
    fs::remove_dir_all(dir)?;
    assert!(quiet.status.success() && traced.status.success(), "{quiet:?} {traced:?}");
    assert_eq!(quiet.stdout, traced.stdout);
    assert!(quiet.stderr.is_empty());
    assert!(traced.stdout.starts_with(b"PACK\0\0\0\x02\0\0\0\x02"));
    let text = String::from_utf8_lossy(&traced.stderr);
    assert!(text.contains(r#""category":"pack-objects","key":"written","value":"2""#), "{text}");
    assert!(text.contains(r#""key":"pack-reused","value":"0""#), "{text}");
    Ok(())
}

#[test]
fn commit_lists_loose_fanout_only_when_it_can_amortize_the_scan() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-fanout-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let run = |args: &[&str]| -> io::Result<_> {
        let out = client()
            .current_dir(&dir)
            .env("GIT_TRACE2_EVENT", "1")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "-c", "maintenance.auto=false"])
            .args(args)
            .output()?;
        assert!(out.status.success(), "{out:?}");
        Ok(out.stderr)
    };
    run(&["init", "-q", "--template="])?;
    for i in 0..40 {
        fs::write(dir.join(format!("file-{i:02}")), i.to_string())?;
        let child = dir.join(format!("dir-{i:02}"));
        fs::create_dir(&child)?;
        fs::write(child.join("file"), format!("child {i}"))?;
    }
    let listed = |trace: &[u8]| String::from_utf8_lossy(trace).contains(r#""name":"fanout-inventory""#);
    run(&["add", "-A"])?;
    let loose = run(&["commit", "-qm", "loose"])?;
    run(&["repack", "-ad"])?;
    fs::write(dir.join("file-00"), b"updated\n")?;
    run(&["add", "file-00"])?;
    let mostly_packed = run(&["commit", "-qm", "mixed"])?;
    fs::remove_dir_all(dir)?;
    assert!(listed(&loose));
    assert!(!listed(&mostly_packed));
    let mixed_trace = String::from_utf8_lossy(&mostly_packed);
    let checks = mixed_trace
        .lines()
        .find_map(|line| line.split_once(r#""name":"pack-directory-check","count":"#))
        .and_then(|(_, tail)| tail.split(['}', ',']).next())
        .and_then(|count| count.parse::<u32>().ok());
    assert!(checks.is_some_and(|n| n < 20), "pack-directory checks: {checks:?}");
    let parallel = cfg!(not(target_os = "linux")) && std::thread::available_parallelism()?.get() > 1;
    let trace = String::from_utf8_lossy(&loose);
    for name in ["parallel-stage", "parallel-publish"] {
        assert_eq!(trace.contains(&format!(r#""name":"{name}""#)), parallel, "{name}");
    }
    Ok(())
}

#[test]
fn event_directory_reports_overflow_once() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-limit-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let run = || {
        client()
            .env("GIT_TRACE2_EVENT", &dir)
            .env("GIT_TRACE2_EVENT_BRIEF", "1")
            .env("GIT_TRACE2_MAX_FILES", "1")
            .arg("version")
            .output()
    };
    let sentinel = dir.join("git-trace2-discard");
    assert!(run()?.status.success());
    let text = fs::read_to_string(&sentinel)?;
    assert!(run()?.status.success());
    assert_eq!(fs::read_to_string(&sentinel)?, text);
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    fs::remove_dir_all(dir)?;
    let mut lines = text.lines();
    for kind in ["version", "too_many_files", "start"] {
        let line = lines.next().ok_or(io::ErrorKind::UnexpectedEof)?;
        assert!(line.starts_with(&format!("{{\"event\":\"{kind}\",")), "{line}");
        if kind == "too_many_files" {
            assert!(line.ends_with(r#""thread":"main"}"#), "{line}");
        }
    }
    Ok(())
}

#[test]
fn archive_checks_later_conversions_before_running_a_filter() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-archive-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let run = |args: &[&str]| client().current_dir(&dir).args(args).output();
    assert!(run(&["init", "-q", "--template="])?.status.success());
    fs::write(dir.join(".gitattributes"), b"a filter=first\nz filter=first export-subst\n")?;
    fs::write(dir.join("a"), b"first\n")?;
    fs::write(dir.join("z"), b"last\n")?;
    assert!(run(&["add", "."])?.status.success());
    let commit = run(&["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-qm", "test"])?;
    assert!(commit.status.success(), "{commit:?}");
    let out = client()
        .current_dir(&dir)
        .env("GIT_TRACE_PACKET", dir.join("packets"))
        .args(["-c", "filter.first.smudge=echo ran >marker; cat", "archive", "--output=out.tar", "HEAD"])
        .output()?;
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not supported by fori"));
    for name in ["marker", "out.tar", "packets"] {
        assert!(!dir.join(name).try_exists()?, "{name}");
    }
    fs::remove_dir_all(dir)
}

#[test]
fn refusal_does_not_touch_destinations() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("fori-trace-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("trace");
    let socket = dir.join("socket");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let out = client()
        .env("GIT_TRACE2", &path)
        .env("GIT_TRACE2_EVENT", format!("af_unix:stream:{}", socket.display()))
        .env("GIT_TRACE", &path)
        .current_dir(&dir)
        .args(["init", "--object-storage-format=files:///external", "refused"])
        .output()?;
    let created = path.try_exists()?;
    let connected = listener.accept();
    fs::remove_dir_all(&dir)?;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not supported by fori"));
    assert!(!created);
    assert!(matches!(connected, Err(err) if err.kind() == io::ErrorKind::WouldBlock));
    Ok(())
}
