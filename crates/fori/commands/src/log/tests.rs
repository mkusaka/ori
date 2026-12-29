#![forbid(unsafe_code)]
use std::{
    cell::Cell,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
thread_local! {pub(super) static READS:Cell<usize>=const{Cell::new(0)};}
#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    first: usize,
}
impl Write for Output {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if self.first == 0 {
            self.first = self.bytes.len();
        }
        Ok(())
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn mailmap_only_for_mapped_fields() {
    let mut fmt = super::Format { use_map: true, ..Default::default() };
    for (style, mapped) in [
        ("medium", true),
        ("raw", false),
        ("format:%H %an %ce %%aN", false),
        ("tformat:%+aN", true),
        ("format:% cL", true),
        ("format:%%%cE", true),
    ] {
        fmt.style = style.into();
        assert_eq!(fmt.mapped_identities(), mapped, "{style}");
    }
    fmt.use_map = false;
    assert!(fmt.mapped_identities());
}

#[test]
fn ten_of_twenty_thousand() -> Result<(), Box<dyn std::error::Error>> {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let path = std::env::temp_dir().join(format!("fori-log-test-{}", std::process::id()));
    std::fs::create_dir(&path)?;
    let root = Temp(path);
    let run = |args: &[&str], input: &[u8]| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut child = Command::new(&git)
            .current_dir(&root.0)
            .env("HOME", &root.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("missing stdin")?.write_all(input)?;
        let result = child.wait_with_output()?;
        assert!(result.status.success());
        Ok(result.stdout)
    };
    run(&["init", "-q", "-b", "main", "--object-format=sha1"], b"")?;
    let mut input = Vec::new();
    for i in 0..20_000 {
        writeln!(input, "commit refs/heads/main\ncommitter A <a@b> {} +0000\ndata 1\nx\n", 1_700_000_000 + i)?;
    }
    run(&["fast-import", "--quiet"], &input)?;
    let mut out = Output::default();
    let status = crate::options::dispatch(
        &["-C".into(), root.0.clone().into_os_string(), "log".into(), "-10".into()],
        &mut out,
    )?;
    assert!(matches!(status, crate::ExitStatus::Success));
    assert_eq!(out.bytes, run(&["log", "-10"], b"")?);
    assert_eq!(out.first, run(&["log", "-1"], b"")?.len());
    println!(
        "log -10 / 20,000: {} history object reads; first flush {} bytes, total {} bytes",
        READS.get(),
        out.first,
        out.bytes.len()
    );
    assert!((10..=12).contains(&READS.get()));
    let mut out = Output::default();
    let status = crate::options::dispatch(&["-C".into(), root.0.clone().into_os_string(), "show".into()], &mut out)?;
    assert!(matches!(status, crate::ExitStatus::Success));
    assert_eq!(out.bytes, run(&["show"], b"")?);
    println!("show / 20,000: {} additional history object reads after classifying the tip", READS.get());
    assert_eq!(READS.get(), 0);
    let mut graph = Output::default();
    let result = crate::options::dispatch(
        &["-C".into(), root.0.clone().into_os_string(), "log".into(), "--graph".into(), "-35".into()],
        &mut graph,
    )?;
    assert!(matches!(result, crate::ExitStatus::Success));
    assert_eq!(graph.bytes, run(&["log", "--graph", "-35"], b"")?);
    assert_eq!(graph.first, run(&["log", "--graph", "-1"], b"")?.len());
    println!("log --graph -35 / 20,000: {} history reads, first flush {} bytes", READS.get(), graph.first);
    assert!((35..=37).contains(&READS.get()));
    run(&["commit-graph", "write", "--reachable"], b"")?;
    for format in ["--format=%H", "--pretty=format:%H"] {
        let mut out = Output::default();
        let args = ["log", "-35", "-z", format];
        let mut cmd = vec!["-C".into(), root.0.clone().into_os_string()];
        cmd.extend(args.map(std::ffi::OsString::from));
        assert!(matches!(crate::options::dispatch(&cmd, &mut out)?, crate::ExitStatus::Success));
        assert_eq!(out.bytes, run(&args, b"")?);
        assert_eq!(READS.get(), 0, "graph-covered IDs need no bodies");
    }
    Ok(())
}
