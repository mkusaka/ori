#![forbid(unsafe_code)]
use fori_repo::{Config, Scope, Source};
use std::{env, fs, path::Path, process::Command};
#[test]
fn identities() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    if env::var_os("FORI_IDENT_CHILD").is_some() {
        let mut config = Config::default();
        if env::var_os("FORI_ACCOUNT").is_some() {
            let result = Command::new(&git).args(["var", "GIT_AUTHOR_IDENT"]).output().unwrap();
            let actual = config.author();
            assert_eq!(actual.is_ok(), result.status.success());
            if let Ok(id) = actual {
                assert_eq!(id, result.stdout.strip_suffix(b"\n").unwrap())
            }
            return;
        }
        config
            .parse(
                Source { scope: Scope::Global, file: None },
                b"[user]\nname = Fallback\nemail = config@example.org\n[committer]\nname = Committer\n",
            )
            .unwrap();
        for (key, actual) in [("GIT_AUTHOR_IDENT", config.author()), ("GIT_COMMITTER_IDENT", config.committer())] {
            let out = Command::new(&git)
                .args([
                    "-c",
                    "user.name=Fallback",
                    "-c",
                    "user.email=config@example.org",
                    "-c",
                    "committer.name=Committer",
                    "var",
                    key,
                ])
                .output()
                .expect("set FORI_GIT to upstream git");
            if out.status.success() {
                assert_eq!(actual.unwrap(), out.stdout.strip_suffix(b"\n").unwrap())
            } else {
                assert!(actual.is_err())
            }
        }
        return;
    }
    let root = env::temp_dir().join(format!("fori-ident-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for date in [
        "@1 +0530",
        "1700000000 -0700",
        "Fri, 7 Apr 2023 08:30:05 +0200",
        "2023-04-07T08:30:05.123Z",
        "2023-04-07 08:30:05 -05:00",
        "Sat Feb 3 12:13:14 2024 +0300",
        "04/07/2023 08:30 PST",
        "07.04.2023 08:30",
        "2023-04-07",
        "20230407T083005Z",
        "20230407T0830+0200",
        "20080214T203045-04:00",
        "20080214T2030-0400",
        "20080214T20-04",
        "2023-04-07T08Z",
        "20230407T083005.12+0100",
        "2024-03-02 10:11:12 0530",
        "2023-02-31 10:11",
        "7 Apr 23 12:34",
        "Apr 7 05 12:34",
        "2024 03 05 12:34",
        "2024-03-05 12:34.4",
        "7-Apr 2024 12:34",
        "2024-05-07 12:34 +0200 PST",
        "2024-05-07 12:34 PST +0200",
        "1/2/69 12:34",
        "1/2/71 12:34",
        "2023-01-01 12:34:56 -0001",
        "2024-02-04T12:34-0330",
        "2020-01-01T23:59:60Z",
        "2020-01-01T24:00:00Z",
        "2020-01-01 12:13:14 +2500",
        "2020-01-01 12:13:14 +2361",
        "1700000000 PST",
        "unix 1700000000 +0200",
        "1700000000.0 +0100",
        "1700000000+0530",
        "1700000000 0530",
        "@1700000000 +0100 extra",
        "@123 +0100 ",
        " @123 +0100",
        "1970-01-01 00:00:00 +0100",
        "2099-12-31 23:59:59 -0800",
        "@123 +9999",
        "@123 +0100 extra",
        "@0 +0000",
        "99999999 +0000",
        "100000000 +0000",
        "2100-01-01 00:00:00 UTC",
        "2024-05-05 1:00 PM",
        "2024-05-05 12:00 AM",
        "2024-01-30T03:04:05.000-0600",
        "2024-W01-1",
        "20240401",
        "2024-05-05 noon",
        "now",
        "2 days ago",
        "yesterday",
    ] {
        let status = Command::new(env::current_exe().unwrap())
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("TZ", "UTC")
            .env("FORI_IDENT_CHILD", "1")
            .env("FORI_GIT", &git)
            .env("GIT_AUTHOR_NAME", "  ; A<b>c\n Test, ")
            .env("GIT_AUTHOR_EMAIL", "  <addr@ex> ")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .args(["--exact", "identities"])
            .output()
            .unwrap();
        assert!(status.status.success(), "{date}: {}", String::from_utf8_lossy(&status.stdout));
        eprintln!("git var author/committer matched: {date}");
    }
    for only in [false, true] {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("FORI_IDENT_CHILD", "1")
            .env("FORI_ACCOUNT", "1")
            .env("FORI_GIT", &git)
            .env("GIT_AUTHOR_DATE", "@1234567890 +0900");
        if only {
            child.env("EMAIL", "account@example.org");
        }
        assert!(child.args(["--exact", "identities"]).status().unwrap().success())
    }
    fs::remove_dir_all(root).unwrap();
}
