//! Compares git-http-push with upstream's. Both push to a small WebDAV server
//! in this process.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use support::*;

/// What the server does wrong, as `key` or `key=value` in the file `dav` next to
/// the repository.
fn setting(root: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join("dav")).unwrap_or_default();
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=').unwrap_or((l, ""));
        (k == key).then(|| v.to_owned())
    })
}

fn xml(body: &str) -> Vec<u8> {
    let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{body}");
    response("207 Multi-Status", &["Content-Type: text/xml; charset=\"utf-8\""], body.as_bytes())
}

fn dav(request: &Request, root: &Path, _: usize) -> Vec<u8> {
    let path = request.path.split('?').next().unwrap();
    let file = root.join(path.trim_start_matches('/'));
    // `fail=PUT heads/main 403`
    if let Some(fail) = setting(root, "fail") {
        let parts: Vec<&str> = fail.split(' ').collect();
        if request.method == parts[0] && path.contains(parts[1]) {
            return response(&format!("{} Failed", parts[2]), &["Content-Type: text/plain"], b"on purpose\n");
        }
    }
    if setting(root, "slow").is_some() && request.method == "PUT" {
        std::fs::write(root.join("uploading"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let locked = root.join("locks").join(path.replace('/', "_"));
    let token = format!("opaquelocktoken:{}", path.replace('/', "-"));
    let has_token = request.header("If").is_some_and(|v| v == format!("(<{token}>)"));
    let created = || response("201 Created", &[], b"");
    let entry = |path: &str, is_dir: bool| {
        let host = setting(root, "absolute").map_or("", |_| "http://example.com");
        let slash = if is_dir && setting(root, "noslash").is_none() && !path.ends_with('/') { "/" } else { "" };
        let kind = if is_dir { "<D:collection/>" } else { "" };
        format!(
            "<D:response><D:href>{host}{path}{slash}</D:href><D:propstat><D:prop><lp1:resourcetype>{kind}\
             </lp1:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n"
        )
    };
    match &request.method[..] {
        "GET" => match std::fs::read(&file) {
            Ok(data) => response("200 OK", &[], &data),
            Err(_) => response("404 Not Found", &[], b""),
        },
        "PROPFIND" if request.header("Depth") == Some("0") => {
            let scope = if setting(root, "shared").is_some() { "shared" } else { "exclusive" };
            let end = if setting(root, "badprop").is_some() { "" } else { "</D:multistatus>" };
            xml(&format!(
                "<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{path}</D:href><D:propstat><D:prop>\
                 <D:supportedlock><D:lockentry><D:lockscope><D:{scope}/></D:lockscope><D:locktype><D:write/>\
                 </D:locktype></D:lockentry></D:supportedlock></D:prop></D:propstat></D:response>{end}"
            ))
        }
        "PROPFIND" => {
            let Ok(dir) = std::fs::read_dir(&file) else { return response("404 Not Found", &[], b"") };
            let mut names: Vec<_> = dir.map(|e| e.unwrap()).collect();
            names.sort_by_key(|e| e.file_name());
            let base = path.trim_end_matches('/');
            let mut text = entry(path, true);
            for e in names {
                text += &entry(&format!("{base}/{}", e.file_name().to_str().unwrap()), e.path().is_dir());
            }
            xml(&format!("<D:multistatus xmlns:D=\"DAV:\" xmlns:lp1=\"DAV:\">\n{text}</D:multistatus>"))
        }
        "MKCOL" if file.exists() => response("405 Method Not Allowed", &[], b""),
        "MKCOL" => {
            std::fs::create_dir(&file).unwrap();
            created()
        }
        "LOCK" if has_token => xml("<D:prop xmlns:D=\"DAV:\"/>"),
        "LOCK" if locked.exists() => response("423 Locked", &[], b""),
        "LOCK" => {
            let _ = std::fs::create_dir(root.join("locks"));
            std::fs::write(&locked, &token).unwrap();
            let timeout = setting(root, "timeout").unwrap_or("Second-600".into());
            let end = if setting(root, "badlock").is_some() { "" } else { "</D:prop>" };
            xml(&format!(
                "<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:owner><D:href>x</D:href></D:owner>\
                 <D:timeout>{timeout}</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken>\
                 </D:activelock></D:lockdiscovery>{end}"
            ))
        }
        "UNLOCK" if locked.exists() => {
            assert_eq!(request.header("Lock-Token").unwrap(), format!("<{token}>"));
            std::fs::remove_file(&locked).unwrap();
            response("204 No Content", &[], b"")
        }
        "UNLOCK" => response("409 Conflict", &[], b""),
        "PUT" if locked.exists() && !has_token => response("423 Locked", &[], b""),
        "PUT" => {
            std::fs::write(&file, &request.body).unwrap();
            created()
        }
        "MOVE" => {
            let destination = request.header("Destination").unwrap();
            let to = destination.split_once("://").and_then(|(_, rest)| rest.split_once('/')).unwrap().1;
            std::fs::rename(&file, root.join(to)).unwrap();
            created()
        }
        "DELETE" if std::fs::remove_file(&file).is_ok() => response("204 No Content", &[], b""),
        _ => response("404 Not Found", &[], b""),
    }
}

const URL: &str = "http://127.0.0.1:$PORT/r.git/";

struct Dav {
    test: Test,
    dirs: [PathBuf; 2],
}

impl Dav {
    fn new(name: &str) -> Option<Dav> {
        let test = Test::with(name, dav)?;
        test.git("served", &["init", "-q", "--bare", "-b", "main", "start.git"]);
        test.git("", &["init", "-q", "-b", "main", "local"]);
        for (n, text) in ["one\n", "two\n", "three\n"].iter().enumerate() {
            let dir = test.root.join(format!("local/dir{}", n % 2));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("file"), text).unwrap();
            test.git("local", &["add", "."]);
            test.git("local", &["-c", "commit.gpgSign=false", "commit", "-q", "-m", text]);
            test.git("local", &["branch", &format!("b{n}")]);
        }
        test.git("local", &["-c", "tag.gpgSign=false", "tag", "-a", "-m", "tag", "v1"]);
        // The remote has the first commit, and something else.
        let server = format!("{}/served/start.git", test.root.display());
        test.git("local", &["push", "-q", &server, "b0:refs/heads/main", "b0:refs/heads/deep/old"]);
        test.git("served/start.git", &["update-server-info"]);
        let dirs = [
            test.exec_path("exec-theirs", &[]),
            test.exec_path(
                "exec-ours",
                &[
                    ("git-http-push", env!("CARGO_BIN_EXE_git-http-push")),
                    ("git-remote-http", env!("CARGO_BIN_EXE_git-remote-http")),
                ],
            ),
        ];
        Some(Dav { test, dirs })
    }

    /// Runs the script in the local repository, with $URL, after `prepare` has
    /// changed the one on the server.
    #[track_caller]
    fn both(&self, settings: &str, prepare: &str, script: &str) -> Outcome {
        let test = &self.test;
        let copy = |from: &str, to: &str| {
            let _ = std::fs::remove_dir_all(test.root.join(to));
            assert!(Command::new("cp").arg("-R").args([from, to]).current_dir(&test.root).status().unwrap().success());
        };
        let shell = |program: &str, dir: &str, exec: &Path| {
            let mut cmd = test.command(Path::new("/bin/sh"));
            cmd.args(["-c", &test.fill(program)]).current_dir(test.root.join(dir)).env("GIT_EXEC_PATH", exec);
            cmd.env("PATH", format!("{}:/usr/bin:/bin", exec.display())).env("EMAIL", "a&b@example.com");
            cmd.env("URL", test.fill(URL)).env("GIT_HTTP_MAX_REQUESTS", "1");
            for role in ["AUTHOR", "COMMITTER"] {
                cmd.env(format!("GIT_{role}_NAME"), "A").env(format!("GIT_{role}_EMAIL"), "a@example.com");
                cmd.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
            }
            cmd
        };
        let [theirs, ours] = [0, 1].map(|i| {
            copy("served/start.git", "served/r.git");
            copy("local", "work");
            let _ = std::fs::remove_dir_all(test.root.join("served/locks"));
            std::fs::write(test.root.join("served/dav"), "").unwrap();
            let status = shell(prepare, "served/r.git", &test.upstream).stdout(Stdio::null()).status().unwrap();
            assert!(status.success(), "{prepare}");
            std::fs::write(test.root.join("served/dav"), settings).unwrap();
            let mut outcome =
                test.run(shell(script, "work", &self.dirs[i]), &Case { input: Some(""), ..Case::default() });
            // All files of the repository, and the locks that are left.
            let list = "cd ..; ls locks 2>/dev/null; cd r.git; find . -type f | sort | xargs shasum; git fsck 2>&1";
            let out = shell(list, "served/r.git", &test.upstream).output().unwrap();
            outcome.files = String::from_utf8_lossy(&out.stdout).into_owned();
            outcome
        });
        assert!(theirs == ours, "{settings:?} {prepare} {script}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }
}

#[test]
fn pushes() {
    let Some(dav) = Dav::new("dav-push") else { return };
    let ok = |prepare: &str, script: &str| {
        let outcome = dav.both("", prepare, script);
        assert_eq!(outcome.code, Some(0), "{script}\n{outcome}");
        outcome
    };
    let pushed = ok(":", "git http-push --verbose $URL main");
    assert!(pushed.err.contains("    done\n"), "{pushed}");
    ok(":", "git http-push --helper-status $URL main b1:refs/heads/new/b v1:refs/tags/v1");
    ok(":", "git http-push --all $URL");
    ok(":", "git http-push --all --verbose --helper-status $URL && git http-push --all --verbose --helper-status $URL");
    ok(":", "git http-push --dry-run --helper-status $URL main b1");
    ok(":", "git http-push $URL");
    ok(":", "git http-push --helper-status $URL refs/heads/none:refs/heads/none 2>/dev/null; git http-push $URL b0");
    ok(":", "git http-push --helper-status $URL :refs/heads/deep/old");
    ok(":", "git http-push --helper-status $URL :deep/old b2:x/y");
    ok("rm info/refs", "git http-push $URL main");
    ok("git repack -adq && git update-server-info", "git http-push --verbose $URL main");
    ok("git repack -adq && rm objects/info/packs", "git http-push --verbose $URL main");
    // Something that is not there locally: loose, or in a pack.
    let other =
        "git update-ref refs/heads/other $(git commit-tree -m other -p main main^{tree}) && git update-server-info";
    ok(other, "git http-push --verbose $URL main && git fsck");
    ok(
        &format!("{other} && git repack -adq && git update-server-info"),
        "git http-push --verbose $URL main && git fsck",
    );
    ok("printf 'ref: refs/heads/main\n' >refs/heads/sym", "git http-push --verbose $URL b1:refs/heads/new; true");
    // Through the remote helper.
    ok(":", "GIT_SMART_HTTP=0 git push $URL main b1:refs/heads/new");
    ok(":", "GIT_SMART_HTTP=0 git push -v --dry-run $URL main :deep/old");
    ok(":", "GIT_SMART_HTTP=0 git push -q $URL :deep/old");
}

#[test]
fn refusals_and_failures() {
    let Some(dav) = Dav::new("dav-fail") else { return };
    let run = |settings: &str, script: &str| dav.both(settings, ":", script);
    for args in ["", "-h", "--all", "-d $URL", "-D $URL a b", "--unknown $URL main", "$URL a:b:c", "$URL main --all"] {
        run("", &format!("git http-push {args}"));
    }
    run("", "cd / && git http-push $URL main");
    run("", "git http-push http://127.0.0.1:1/ main");
    run("", "git http-push http://127.0.0.1:$PORT/none.git/ main");
    run("", "git http-push --helper-status $URL nosuch");
    // Not a fast-forward, forced or not.
    let other = "c=$(git commit-tree -m x b0^{tree})";
    run("", &format!("{other}; git http-push --helper-status $URL $c:refs/heads/main main:refs/heads/new"));
    run("", &format!("{other}; git http-push --helper-status --force $URL $c:refs/heads/main"));
    run("", &format!("{other}; git http-push --helper-status $URL +$c:refs/heads/main"));
    // What cannot be deleted
    run("", "git http-push --helper-status $URL :refs/heads/main");
    run("", "git http-push --helper-status $URL :refs/heads/none");
    dav.both("", "git update-ref refs/heads/x/old main", "git http-push --helper-status $URL :refs/heads/old");
    dav.both("", "git rev-parse main >HEAD.new && mv HEAD.new HEAD", "git http-push $URL :deep/old");

    let push = "git http-push --verbose --helper-status $URL main b1:refs/heads/new";
    for settings in [
        "shared",
        "badprop",
        "badlock",
        "absolute",
        "noslash",
        "timeout=Second-0",
        "timeout=Infinite",
        "timeout=Second-20",
        "fail=PROPFIND r.git 403",
        "fail=PROPFIND refs/ 403",
        "fail=PROPFIND objects/ 500",
        "fail=GET info/refs 500",
        "fail=GET info/refs 404",
        "fail=GET objects/info/packs 500",
        "fail=GET refs/heads/main 500",
        "fail=LOCK info/refs 403",
        "fail=LOCK heads/new 403",
        "fail=MKCOL refs/heads/ 409",
        "fail=MKCOL objects/ 409",
        "fail=PUT objects/ 403",
        "fail=PUT heads/main 403",
        "fail=PUT info/refs 403",
        "fail=MOVE objects/ 403",
        "fail=UNLOCK heads/main 400",
    ] {
        run(settings, push);
    }
    run("fail=DELETE heads/ 403", "git http-push --helper-status $URL :deep/old");
    run("fail=GET HEAD 403", "git http-push --helper-status $URL :deep/old");
}

/// Upstream reads beyond the end of its refspecs for this, and does not end if
/// the URL has no slash at the end.
#[test]
fn branches_are_deleted() {
    let Some(dav) = Dav::new("dav-delete") else { return };
    let test = &dav.test;
    let push = |args: &[&str]| {
        let mut cmd = test.command(Path::new(env!("CARGO_BIN_EXE_git-http-push")));
        cmd.current_dir(test.root.join("local")).args(args.iter().map(|a| test.fill(a)));
        test.run(cmd, &Case { input: Some(""), ..Case::default() })
    };
    let url = "http://127.0.0.1:$PORT/start.git/";
    let old = test.root.join("served/start.git/refs/heads/deep/old");
    test.git("served/start.git", &["update-ref", "refs/heads/side", &test.git("local", &["rev-parse", "b0"])]);
    let missing = test.git("served/start.git", &["commit-tree", "-m", "x", "main^{tree}"]);
    std::fs::write(test.root.join("served/start.git/refs/heads/missing"), missing + "\n").unwrap();
    for (args, message) in [
        (["-d", url, "none"], "No remote branch matches none"),
        (["-d", url, "main"], "Remote branch refs/heads/main is the current HEAD"),
        (["-D", url, "main"], "Remote branch refs/heads/main is the current HEAD"),
    ] {
        let outcome = push(&args);
        assert!(outcome.err.contains(message) && outcome.err.contains("Unable to delete remote branch"), "{outcome}");
    }
    let outcome = push(&["-d", "--dry-run", url, "deep/old"]);
    assert!(outcome.err.contains("Removing remote branch 'refs/heads/deep/old'") && old.exists(), "{outcome}");
    let outcome = push(&["-d", url.trim_end_matches('/'), "deep/old"]);
    assert!(outcome.code == Some(0) && !old.exists(), "{outcome}");
}

/// The locks go away when the program is told to stop. It knows of a lock once it
/// has read the answer to its request, so that a signal which comes as soon as
/// the server has the lock can leave it behind, also with upstream's. The first
/// upload comes after all locks.
#[test]
fn signals() {
    let Some(dav) = Dav::new("dav-signal") else { return };
    let test = &dav.test;
    std::fs::write(test.root.join("served/dav"), "slow").unwrap();
    std::os::unix::fs::symlink("start.git", test.root.join("served/r.git")).unwrap();
    let script = "git http-push $URL main & pid=$!; \
        while ! [ -e ../served/uploading ] && kill -0 $pid; do sleep 0.02; done; \
        ls ../served/locks; kill -TERM $pid; wait $pid";
    let mut cmd = test.command(Path::new("/bin/sh"));
    let program = env!("CARGO_BIN_EXE_git-http-push");
    let script = script.replace("git http-push", program).replace("$URL", &test.fill(URL));
    cmd.args(["-c", &script]).current_dir(test.root.join("local")).env("GIT_HTTP_MAX_REQUESTS", "1");
    let outcome = test.run(cmd, &Case { input: Some(""), ..Case::default() });
    assert!(outcome.out.contains("_r.git_refs_heads_main"), "{outcome}");
    assert_eq!(std::fs::read_dir(test.root.join("served/locks")).unwrap().count(), 0, "{outcome}");
    assert!(outcome.code == Some(128 + 15) && outcome.err.contains("Removing remote locks..."), "{outcome}");
}
