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
    let mut rows = text.lines();
    for event in ["version", "start", "cmd_name", "def_param", "exit", "atexit"] {
        let row = rows.next().ok_or(io::ErrorKind::UnexpectedEof)?;
        assert!(row.starts_with(&format!("{{\"event\":\"{event}\",\"sid\":\"parent/")), "{row}");
        assert!(!row.contains("\"file\":"));
    }
    assert!(rows.next().is_none());
    Ok(())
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
        .args(["version", "--build-options"])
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
