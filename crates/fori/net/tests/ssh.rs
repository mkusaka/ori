#![forbid(unsafe_code)]
use fori_net::process::{Family, Ssh};
use smol::Timer;
use std::io::Read;
use std::{ffi::OsStr, io, time::Duration};

// Isolate environment overrides from concurrent tests; never start real ssh.
#[test]
fn ssh_argv() -> io::Result<()> {
    const FLAG: &str = "FORI_TEST_SSH_MODE";
    const ECHO: &str = "printf '%s\\n'";
    smol::block_on(smol::future::or(
        async {
            let Ok(mode) = std::env::var(FLAG) else {
                for mode in [
                    "ssh",
                    "tortoiseplink",
                    "simple",
                    "auto",
                    "putty",
                    "plink",
                    "Simple",
                    "PLINK",
                    "TortoisePlink",
                    "Putty",
                ] {
                    let mut test = smol::process::Command::new(std::env::current_exe()?);
                    test.args(["--exact", "ssh_argv"])
                        .env(FLAG, mode)
                        .env_remove("GIT_SSH_COMMAND")
                        .env_remove("GIT_SSH_VARIANT")
                        .env_remove("GIT_SSH")
                        .kill_on_drop(true);
                    if matches!(mode, "ssh" | "PLINK") {
                        test.env("GIT_SSH_COMMAND", ECHO).env("GIT_SSH_VARIANT", mode);
                    }
                    assert!(test.status().await?.success());
                }
                return Ok(());
            };
            let overridden = matches!(mode.as_str(), "ssh" | "PLINK");
            let ssh = Ssh {
                command: Some(if overridden { "false" } else { ECHO }.into()),
                variant: Some(if overridden { "simple" } else { &mode }.into()),
                family: Some(Family::V6),
            };
            let run = ssh.connect(OsStr::new("user@host"), Some(2222), OsStr::new("p'! a"));
            if mode == "simple" {
                assert!(matches!(run,Err(e) if e.kind()==io::ErrorKind::Unsupported));
                return Ok(());
            }
            let mut process = run?;
            let mut output = String::new();
            process.output.read_to_string(&mut output)?;
            process.finish()?;
            let args = match mode.as_str() {
                "ssh" | "auto" | "Simple" | "PLINK" | "TortoisePlink" | "Putty" => "-o\nSendEnv=GIT_PROTOCOL\n-6\n-p",
                "tortoiseplink" => "-6\n-batch\n-P",
                _ => "-6\n-P",
            };
            assert_eq!(output, format!("{args}\n2222\nuser@host\ngit-upload-pack 'p'\\'''\\!' a'\n"));
            Ok(())
        },
        async {
            Timer::after(Duration::from_secs(10)).await;
            Err(io::ErrorKind::TimedOut.into())
        },
    ))
}
