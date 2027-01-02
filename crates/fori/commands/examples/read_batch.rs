#![forbid(unsafe_code)]
//! Benchmark repeated read-only dispatch in a single process, without sharing a repository snapshot.
use std::ffi::OsString;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let n: usize = args.next().ok_or("expected repetition count")?.to_string_lossy().parse()?;
    let command = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("version") => "version",
        Some("config") => "rev-parse --git-dir",
        Some("head") => "rev-parse HEAD",
        Some("log") => "log -1 --format=%H",
        Some("index") => "ls-files -- missing",
        Some("status") => "status --porcelain -- missing",
        _ => return Err("expected version, config, head, log, index or status".into()),
    };
    let args: Vec<_> =
        std::iter::once("--no-optional-locks").chain(command.split_ascii_whitespace()).map(OsString::from).collect();
    for _ in 0..n {
        if fori_commands::run(&args).code() != 0 {
            return Err("query failed".into());
        }
    }
    Ok(())
}
