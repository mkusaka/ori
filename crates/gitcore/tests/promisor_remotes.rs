//! Compares partial clones and the "promisor-remote" capability with upstream.

mod upstream;

use std::process::Command;
use upstream::Repo;

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn copy(up: &Repo, from: &str, to: &str) {
    let _ = std::fs::remove_dir_all(up.dir.join(to));
    let status = Command::new("cp").args(["-R", from, to]).current_dir(&up.dir).status().unwrap();
    assert!(status.success());
}

/// What a server advertises, and the configuration of a client.
const CLIENTS: &[&str] = &[
    "",
    "[promisor]\n\tacceptFromServer = None\n",
    "[promisor]\n\tacceptFromServer = all\n",
    "[promisor]\n\tacceptFromServer = bogus\n",
    "[promisor]\n\tacceptFromServer = KnownName\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://other.example/x\n",
    "[promisor]\n\tacceptFromServer = KnownUrl\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://other.example/x\n",
    "[promisor]\n\tacceptFromServer = KnownUrl\n\tstoreFields = token\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example/repo.git\n",
    "[promisor]\n\tacceptFromServer = KnownUrl\n\tcheckFields = token, bad\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example/repo.git\n\ttoken = t0k\n",
    "[promisor]\n\tacceptFromServer = KnownUrl\n\tcheckFields = token\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example/repo.git\n\ttoken = other\n",
    "[promisor]\n\tacceptFromServer = All\n\tcheckFields = token\n[remote \"x\"]\n\tpromisor = true\n\turl = https://x.example/\n\ttoken = t0k\n",
    "[promisor]\n\tacceptFromServerUrl = https://*.example/*\n",
    "[promisor]\n\tacceptFromServerUrl = named=https://lop.example/*\n\tstoreFields = TOKEN\n",
    "[promisor]\n\tacceptFromServerUrl = b..d=https://lop.example/*\n\tacceptFromServerUrl = nourl\n\tacceptFromServerUrl = http://lop.example/*\n",
    "[promisor]\n\tacceptFromServerUrl = named=https://*.example/**\n[remote \"named\"]\n\turl = https://lop.example/repo.git\n[remote \"named-1\"]\n\turl = https://taken.example/\n",
    "[promisor]\n\tacceptFromServerUrl = https://lop.example/repo.git\n[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example/repo.git\n",
];

const SERVERS: &[&str] = &[
    "[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example/repo.git\n\ttoken = t0k\n",
    "[remote \"lop\"]\n\tpromisor = true\n\turl = https://lop.example:8080/a,b;c%20/repo.git/\n\ttoken = t0k
[remote \"we ird\"]\n\tpartialCloneFilter = blob:none\n\turl = https://second.example/\u{e9}\n[remote \"nourl\"]\n\tpromisor\n
[remote \"/abs\"]\n\tpromisor\n\turl = x\n[remote \"no\"]\n\tpromisor = false\n\turl = y\n[extensions]\n\tpartialClone = lop\n",
];

#[test]
fn capability() {
    let Some(up) = Repo::new("promisor", "sha1") else { return };
    up.commit("x", 1_100_000_000, 1_100_000_000);
    for (i, server) in SERVERS.iter().enumerate() {
        let name = format!("server{i}");
        up.git(&["clone", "-q", "--bare", ".", &name]);
        let config = up.dir.join(&name).join("config");
        let old = std::fs::read_to_string(&config)
            .unwrap()
            .replace("repositoryformatversion = 0", "repositoryformatversion = 1");
        let config_with =
            |promisor: &str| std::fs::write(&config, format!("{old}[promisor]\n{promisor}{server}")).unwrap();
        config_with("\tadvertise = true\n\tsendFields = partialclonefilter, token, bad\n");

        let env = [("GIT_PROTOCOL", "version=2")];
        let theirs = up.run("git", &["upload-pack", "--http-backend-info-refs", &name], &env, b"");
        let text = String::from_utf8_lossy(&theirs.stdout).into_owned();
        let info =
            text.lines().find_map(|l| l[4..].strip_prefix("promisor-remote=")).unwrap_or_else(|| panic!("{text}"));
        let ours = up.ours(&["-C", &name, "promisor-remote", "info"], &[], b"");
        assert_eq!(String::from_utf8_lossy(&ours.stdout).trim_end(), info);
        let warnings =
            |text: String| text.lines().filter(|l| l.contains("warning")).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(warnings(stderr(&ours)), warnings(stderr(&theirs)));

        // Without the filter, which the client would have to parse
        config_with("\tadvertise = true\n\tsendFields = token\n");
        let ours = up.ours(&["-C", &name, "promisor-remote", "info"], &[], b"");
        let info = String::from_utf8_lossy(&ours.stdout).trim_end().to_owned();

        for client in CLIENTS {
            let _ = std::fs::remove_dir_all(up.dir.join("theirs"));
            up.git(&["init", "-q", "-b", "main", "theirs"]);
            let config = up.dir.join("theirs/.git/config");
            let old = std::fs::read_to_string(&config).unwrap();
            std::fs::write(&config, old + client).unwrap();
            copy(&up, "theirs", "ours");
            let ours = up.ours(&["-C", "ours", "promisor-remote", "reply", &info], &[], b"");
            let trace = up.dir.join("trace");
            let _ = std::fs::remove_file(&trace);
            let env = [("GIT_TRACE_PACKET", trace.to_str().unwrap())];
            let server = format!("file://{}", up.dir.join(&name).display());
            let theirs = up.run("git", &["-C", "theirs", "fetch", "-q", &server, "main"], &env, b"");
            assert!(theirs.status.success(), "{}", stderr(&theirs));
            let trace = std::fs::read_to_string(&trace).unwrap();
            let sent = trace.lines().find_map(|l| l.split_once("fetch> promisor-remote=")).map_or("", |(_, v)| v);
            assert_eq!(String::from_utf8_lossy(&ours.stdout).trim_end(), sent, "{client}");
            // The server warns about its own configuration.
            let theirs = stderr(&theirs).replace("warning: promisor remote name cannot begin with '/': /abs\n", "");
            assert_eq!(stderr(&ours), theirs, "{client}");
            let read = |side: &str| std::fs::read_to_string(up.dir.join(side).join(".git/config")).unwrap();
            assert_eq!(read("ours"), read("theirs"), "{client}");
        }
    }
}

#[test]
fn lazy_fetches() {
    let Some(up) = Repo::new("lazy", "sha256") else { return };
    up.write("a", "a\n");
    up.write("b", "b\n");
    up.commit("x", 1_100_000_000, 1_100_000_000);
    up.git(&["config", "uploadpack.allowFilter", "true"]);
    up.git(&["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let url = format!("file://{}", up.dir.display());
    up.git(&["clone", "-q", "--no-checkout", "--filter=blob:none", &url, "partial"]);
    let (a, b) = (up.text(&["rev-parse", "HEAD:a"]), up.text(&["rev-parse", "HEAD:b"]));
    let commit = up.text(&["rev-parse", "HEAD"]);
    let config = std::fs::read_to_string(up.dir.join("partial/.git/config")).unwrap();
    let broken = "[remote \"broken\"]\n\tpromisor = true\n\turl = /nonexistent\n";
    let none = "0123456789abcdef".repeat(4);
    for (extra, env) in [
        ("", vec![]),
        (broken, vec![]),
        ("", vec![("GIT_NO_LAZY_FETCH", "1")]),
        ("", vec![("GIT_INTERNAL_LAZY_FETCH_DEPTH", "5")]),
        ("", vec![("GIT_INTERNAL_LAZY_FETCH_DEPTH", "4")]),
        ("[promisor]\n\tquiet = true\n[remote \"origin\"]\n\turl = /gone\n", vec![]),
    ] {
        for name in [
            format!("{a}^{{blob}}"),
            format!("{b}^{{tree}}"),
            format!("{commit}:a"),
            format!("{none}^{{blob}}"),
            none.clone(),
        ] {
            let run = |side: &str| {
                copy(&up, "partial", "clone");
                std::fs::write(up.dir.join("clone/.git/config"), config.clone() + extra).unwrap();
                let args = ["-C", "clone", "rev-parse", "--verify", &name];
                let out = if side == "ours" { up.ours(&args, &env, b"") } else { up.run("git", &args, &env, b"") };
                let has = |oid| {
                    let env = [("GIT_NO_LAZY_FETCH", "1")];
                    up.run("git", &["-C", "clone", "cat-file", "-e", oid], &env, b"").status.success()
                };
                // The order of messages from both ends of a connection varies.
                let err = stderr(&out);
                let mut err: Vec<_> = err.lines().map(str::to_owned).collect();
                err.sort();
                (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), err, has(&a), has(&b))
            };
            assert_eq!(run("ours"), run("theirs"), "{name} {extra} {env:?}");
        }
    }
    let list = |args: &[&str]| {
        let out = up.ours(&[&["-C", "clone", "promisor-remote", "list"], args].concat(), &[], b"");
        String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out)
    };
    assert_eq!(list(&[]), "origin 0\n");
    assert_eq!(list(&["origi%6e"]), "origin 1\n");
    assert_eq!(list(&["x;origin"]), "origin 1\nwarning: accepted promisor remote 'x' not found\n");
}
