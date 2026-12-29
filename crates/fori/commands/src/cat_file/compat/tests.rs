use super::*;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn compatibility_readers() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    for (storage, compat) in [("sha1", "sha256"), ("sha256", "sha1")] {
        let path = std::env::temp_dir().join(format!("fori-compat-{storage}-{}", std::process::id()));
        fs::create_dir(&path)?;
        let root = Temp(path);
        let run = |args: &[&str], input: &[u8]| -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
            let mut command = Command::new(&git)
                .current_dir(&root.0)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=A", "-c", "user.email=a@example.org"])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            command.stdin.take().ok_or("stdin")?.write_all(input)?;
            let res = command.wait_with_output()?;
            assert!(res.status.success(), "{args:?}");
            Ok(res.stdout)
        };
        run(&["init", "-q", &format!("--object-format={storage}")], b"")?;
        run(&["config", "core.repositoryformatversion", "1"], b"")?;
        run(&["config", "extensions.compatobjectformat", compat], b"")?;
        run(&["commit", "-qm", "first", "--allow-empty"], b"")?;
        let options = DiscoverOptions::default();
        assert!(Repository::discover_with(&root.0, &options).is_err());
        let check = |args: &[&str], input: &[u8]| -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
            let mut out = Vec::new();
            let words: Vec<OsString> = args[1..].iter().map(OsString::from).collect();
            let op = Operation::parse(args[0].as_bytes(), &words).ok_or("operation")?;
            assert!(matches!(op.read(&root.0, &options, input, &mut out)?, ExitStatus::Success));
            assert_eq!(out, run(args, input)?, "{args:?}");
            Ok(out)
        };
        for mode in ["input", "output", "compat", "storage"] {
            check(&["rev-parse", &format!("--show-object-format={mode}")], b"")?;
        }
        let other = check(&["rev-parse", &format!("--output-object-format={compat}"), "HEAD"], b"")?;
        let oid = std::str::from_utf8(&other)?.trim();
        check(&["rev-parse", "--output-object-format=storage", "HEAD"], b"")?;
        for mode in ["-s", "-t", "-p", "-e", "commit"] {
            check(&["cat-file", mode, oid], b"")?;
        }
        for mode in ["--batch", "--batch-check"] {
            check(&["cat-file", mode], format!("HEAD\n{oid}\nmissing\n").as_bytes())?;
        }
        for mode in ["--filters", "--textconv", "--batch-command", "--batch"] {
            assert!(Operation::parse(b"cat-file", &[mode.into(), "HEAD".into()]).is_none());
        }
        assert!(Operation::parse(b"update-ref", &["--stdin".into()]).is_none());
        for other in [storage.to_owned(), "unknown".into(), format!("{compat}\ncompatObjectFormat = {compat}")] {
            fs::write(
                root.0.join(".git/config"),
                format!(
                    "[core]\nrepositoryformatversion = 1\n[extensions]\nobjectFormat = {storage}\ncompatObjectFormat = {other}\n"
                ),
            )?;
            assert!(Repository::discover_compat_reader(&root.0, &options).is_err());
        }
    }
    Ok(())
}
