//! Compares the requests, messages and traces of the `http_tool` example with
//! those of upstream's git-remote-http. Both talk to a server in this process.
//! Upstream is a test observer only; see gitcore's tests for how it is found.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const OID: &str = "ce013625030ba8dba906f756967f9e9ca394464a";

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git-remote-http").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream git-remote-http found; set ORI_WORK");
    }
    found
}

struct Request {
    /// Without scheme and host, which requests to a proxy have.
    path: String,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|h| {
            let (n, v) = h.split_once(':')?;
            n.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

#[derive(Default)]
struct State {
    /// The requests as they came, and how often each path was asked for.
    log: String,
    count: HashMap<String, usize>,
}

struct Server {
    port: u16,
    state: Arc<Mutex<State>>,
}

fn response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    headers.iter().for_each(|h| out += &format!("{h}\r\n"));
    out += &format!("Content-Length: {}\r\n\r\n", body.len());
    [out.as_bytes(), body].concat()
}

const TEXT: &str = "Content-Type: text/plain; charset=ISO-8859-1";

/// `/<behavior>/<path>`: the behavior decides whether the file is served.
fn respond(request: &Request, root: &Path, count: usize) -> Vec<u8> {
    let path = request.path.split('?').next().unwrap();
    let (behavior, file) = path[1..].split_once('/').unwrap_or((&path[1..], ""));
    let auth = request.header("Authorization");
    let unauthorized =
        |headers: &[&str]| response("401 Unauthorized", &[&[TEXT], headers].concat(), b"who \xe4re you?\n");
    match behavior {
        "basic" if auth != Some("Basic dXNlcjpwYXNz") => unauthorized(&[
            "WWW-Authenticate: FooBar param1=\"value1\"",
            " \t",
            "\tparam2=\"value2\"",
            "www-authenticate:Basic realm=\"example.com\"",
        ]),
        "digest" if auth.is_none() => unauthorized(&[
            "WWW-Authenticate: Digest realm=\"r\", nonce=\"abc\", qop=\"auth\"",
            "WWW-Authenticate: Basic realm=\"r\"",
        ]),
        "negotiate" if auth != Some("Basic dXNlcjpwYXNz") => {
            unauthorized(&["WWW-Authenticate: Negotiate", "WWW-Authenticate: Basic realm=\"r\""])
        }
        "bearer" if auth != Some("Bearer token2") => unauthorized(&["WWW-Authenticate: Bearer x=y"]),
        "proxied" if request.header("Proxy-Authorization") != Some("Basic cHVzZXI6cHBhc3M=") => {
            response("407 Proxy Authentication Required", &["Proxy-Authenticate: Basic realm=\"p\""], b"")
        }
        "redirect" => response(
            "302 Found",
            &[&format!("Location: /repo/{file}?{}", request.path.split_once('?').map_or("", |q| q.1))],
            b"",
        ),
        "redirect-auth" => response("301 Moved", &[&format!("Location: /basic/{file}?x")], b""),
        "redirect-post" => response("307 Again", &["Location: /echo/"], b""),
        "redirect-ftp" => response("302 Found", &["Location: ftp://127.0.0.1/x"], b""),
        "loop" => response("302 Found", &["Location: /loop/info/refs"], b""),
        "echo" => response("200 OK", &[], &[b"got ", &request.body[..], b"\n"].concat()),
        "error" => response("500 Oops", &[TEXT], b" first \n second\n"),
        "forbidden" => response("403 Forbidden", &["Content-Type: text/html"], b"<html>"),
        "busy" => response("503 Busy", &["Retry-After: 0"], b""),
        "limited" => response("429 Slow down", &[TEXT, "Retry-After: 5"], b"too fast\n"),
        "limited-once" if count < 1 => response("429 Slow down", &["Retry-After: 1"], b"noise"),
        "limited-now" if count < 2 => response("429 Slow down", &["Retry-After: 3", "Retry-After: 0 "], b""),
        "limited-date" if count < 2 => response("429 Slow down", &["Retry-After: Fri, 31 Dec 1999 23:59:59 GMT"], b""),
        "limited-default" if count < 1 => response("429 Slow down", &[], b""),
        "truncated" => b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec(),
        "cookies" => {
            let refs = std::fs::read(root.join(file)).unwrap_or_default();
            response("200 OK", &["Set-Cookie: seen=1; Path=/; Expires=Fri, 31 Dec 2055 23:59:59 GMT"], &refs)
        }
        _ => match std::fs::read(root.join(file)) {
            Err(_) => response("404 Not Found", &[TEXT], b"no such r\xe9po\n"),
            Ok(data) => {
                let start =
                    request.header("Range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok());
                match start {
                    Some(start) if start >= data.len() => response("416 Range", &[], b""),
                    Some(start) => {
                        let range = format!("Content-Range: bytes {start}-{}/{}", data.len() - 1, data.len());
                        response("206 Partial Content", &[&range], &data[start..])
                    }
                    None => response("200 OK", &["ETag: \"x\""], &data),
                }
            }
        },
    }
}

fn read_request(input: &mut BufReader<TcpStream>) -> Option<(String, Request)> {
    let mut lines: Vec<String> = Vec::new();
    loop {
        let mut line = Vec::new();
        // There is no TLS here, nor is this a SOCKS proxy.
        if input.fill_buf().ok()?.first().is_none_or(|&c| c < b' ' && c != b'\r') {
            return None;
        }
        input.read_until(b'\n', &mut line).ok()?;
        let line = String::from_utf8_lossy(&line).trim_end().to_owned();
        if line.is_empty() {
            break;
        }
        lines.push(line);
    }
    let path = lines.first()?.split(' ').nth(1)?;
    let path = path.split_once("://").map_or(path, |(_, rest)| &rest[rest.find('/').unwrap_or(0)..]).to_owned();
    let mut request = Request { path, headers: lines[1..].to_vec(), body: Vec::new() };
    let len = request.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    request.body.resize(len, 0);
    input.read_exact(&mut request.body).ok()?;
    let mut text = lines.join("\n") + "\n";
    if len > 0 {
        text += &format!("{}\n", String::from_utf8_lossy(&request.body));
    }
    Some((text + "\n", request))
}

impl Server {
    fn start(root: PathBuf) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, state, root) = (stream.unwrap(), shared.clone(), root.clone());
                std::thread::spawn(move || {
                    let mut input = BufReader::new(stream.try_clone().unwrap());
                    let mut stream = stream;
                    while let Some((text, request)) = read_request(&mut input) {
                        let count = {
                            let mut state = state.lock().unwrap();
                            state.log += &text;
                            let n = state.count.entry(request.path.clone()).or_default();
                            *n += 1;
                            *n - 1
                        };
                        let response = respond(&request, &root, count);
                        let truncated = request.path.starts_with("/truncated");
                        if stream.write_all(&response).is_err() || truncated {
                            break;
                        }
                    }
                });
            }
        });
        Server { port, state }
    }

    fn take_log(&self) -> String {
        std::mem::take(&mut *self.state.lock().unwrap()).log
    }
}

struct Test {
    root: PathBuf,
    upstream: PathBuf,
    ours: PathBuf,
    server: Server,
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(PartialEq)]
struct Outcome {
    code: Option<i32>,
    out: String,
    err: String,
    requests: String,
    files: String,
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "code {:?}\nstdout:\n{}\nstderr:\n{}\nrequests:\n{}\nfiles:\n{}",
            self.code, self.out, self.err, self.requests, self.files
        )
    }
}

/// Without what differs between two runs.
fn scrub(text: &str) -> String {
    let mut out = String::new();
    // When libcurl notices this depends on how fast the response comes.
    for line in text.lines().filter(|l| !l.ends_with("Info: Request completely sent off")) {
        let mut line = line.to_owned();
        for key in [
            " port ",
            "bundle for host: ",
            "cnonce=\"",
            "response=\"",
            " after ",
            "expire in ",
            "bytes sent: ",
            "uploaded and sent off: ",
        ] {
            let mut from = 0;
            while let Some(i) = line[from..].find(key) {
                let start = from + i + key.len();
                let len = line[start..].bytes().take_while(|c| c.is_ascii_alphanumeric() || b"+/=".contains(c)).count();
                line.replace_range(start..start + len, "_");
                from = start;
            }
        }
        out += &line;
        out.push('\n');
    }
    out
}

impl Test {
    fn new(name: &str) -> Option<Test> {
        let upstream = upstream()?;
        let root = std::env::temp_dir().join(format!("githttp-{name}-{}", std::process::id()));
        for dir in ["served/info", "home", "repo"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("served/info/refs"), format!("{OID}\trefs/heads/main\n{OID}\trefs/heads/x\n"))
            .unwrap();
        std::fs::write(root.join("served/HEAD"), "ref: refs/heads/main\n").unwrap();
        let exe = std::env::current_exe().unwrap();
        let ours = exe.ancestors().map(|p| p.join("examples/http_tool")).find(|p| p.is_file());
        let server = Server::start(root.join("served"));
        let ours = ours.expect("cargo builds the examples along with the tests");
        let test = Test { root, upstream, ours, server };
        test.script("askpass", "echo \"askpass: $1\" >&2\ncase \"$1\" in *sername*) echo user;; *) echo pass;; esac\n");
        assert!(test.command(&test.upstream.join("git")).args(["init", "-q", "."]).status().unwrap().success());
        Some(test)
    }

    fn script(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(self.root.join("repo")).env_clear();
        cmd.env("PATH", format!("{}:/usr/bin:/bin", self.upstream.display()));
        cmd.env("HOME", self.root.join("home")).env("GIT_EXEC_PATH", &self.upstream).env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("LC_ALL", "C").env("GIT_TEMPLATE_DIR", "").env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_ASKPASS", self.root.join("askpass"));
        cmd
    }

    /// `$PORT` and `$ROOT` are replaced in all strings.
    fn fill(&self, s: &str) -> String {
        s.replace("$PORT", &self.server.port.to_string()).replace("$ROOT", self.root.to_str().unwrap())
    }

    fn run(&self, mut cmd: Command, case: &Case<'_>) -> Outcome {
        self.server.take_log();
        for name in ["file", "file.temp", "jar", "trace"] {
            let _ = std::fs::remove_file(self.root.join(name));
        }
        case.files.iter().for_each(|(name, text)| std::fs::write(self.root.join(name), text).unwrap());
        let config: String = case.config.iter().map(|c| self.fill(c) + "\n").collect();
        std::fs::write(self.root.join("home/.gitconfig"), config).unwrap();
        cmd.envs(case.env.iter().map(|(k, v)| (k, self.fill(v))));
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let _ = child.stdin.take().unwrap().write_all(self.fill(&(case.commands.join("\n") + "\n\n")).as_bytes());
        let out = child.wait_with_output().unwrap();
        let requests = scrub(&self.server.take_log());
        let mut files = String::new();
        for name in ["file", "file.temp", "jar", "trace"] {
            if let Ok(data) = std::fs::read(self.root.join(name)) {
                files += &format!("--- {name}\n{}", scrub(&String::from_utf8_lossy(&data)));
            }
        }
        let text = |data: &[u8]| scrub(&String::from_utf8_lossy(data));
        Outcome { code: out.status.code(), out: text(&out.stdout), err: text(&out.stderr), requests, files }
    }

    #[track_caller]
    fn compare(&self, case: &Case<'_>) -> Outcome {
        let url = self.fill(case.url);
        let mut theirs = self.command(&self.upstream.join("git-remote-http"));
        theirs.args(["origin", &url]);
        let mut ours = self.command(&self.ours);
        ours.args(["remote", "origin", &url]);
        let (theirs, ours) = (self.run(theirs, case), self.run(ours, case));
        assert!(theirs == ours, "{case:?}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }

    /// Prepares a repository or checks it with upstream's git.
    fn git(&self, dir: &str, args: &[&str]) -> String {
        let mut cmd = self.command(&self.upstream.join("git"));
        cmd.current_dir(self.root.join(dir)).args(args);
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "A").env(format!("GIT_{role}_EMAIL"), "a@example.com");
            cmd.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Runs `git http-fetch` of upstream and ours in new repositories, and
    /// compares what they say, ask for and leave behind.
    #[track_caller]
    fn compare_fetch(&self, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome {
        let sorted = |text: String, end: &str| {
            let mut parts: Vec<&str> = text.split_inclusive(end).collect();
            parts.sort_unstable();
            parts.concat()
        };
        let run = |program: &Path| {
            std::fs::remove_dir_all(self.root.join("repo/.git")).unwrap();
            self.git("repo", &["init", "-q", "."]);
            self.server.take_log();
            let mut cmd = self.command(program);
            cmd.env("GIT_COMMITTER_NAME", "A").env("GIT_COMMITTER_EMAIL", "a@example.com");
            cmd.env("GIT_COMMITTER_DATE", "1700000000 +0000");
            cmd.args(args.iter().map(|a| self.fill(a))).envs(env.iter().map(|(k, v)| (k, self.fill(v))));
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            let _ = child.stdin.take().unwrap().write_all(self.fill(input).as_bytes());
            let out = child.wait_with_output().unwrap();
            let text = |data: &[u8]| scrub(&String::from_utf8_lossy(data));
            let mut files = Vec::new();
            let mut dirs = vec![self.root.join("repo/.git")];
            while let Some(dir) = dirs.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let data = std::fs::read(&path).unwrap();
                    let name = path.strip_prefix(&self.root).unwrap().display().to_string();
                    let refs = name.contains("/refs/") || name.contains("/logs/");
                    let name = name.find("tmp_pack_").map_or(&name[..], |i| &name[..i + 9]);
                    files.push(format!("{name} {} {}\n", data.len(), if refs { text(&data) } else { String::new() }));
                }
            }
            files.sort();
            Outcome {
                code: out.status.code(),
                // Requests run at the same time.
                out: text(&out.stdout),
                err: sorted(text(&out.stderr), "\n"),
                requests: sorted(scrub(&self.server.take_log()), "\n\n"),
                files: files.concat(),
            }
        };
        let theirs = run(&self.upstream.join("git-http-fetch"));
        let ours = run(Path::new(env!("CARGO_BIN_EXE_git-http-fetch")));
        assert!(theirs == ours, "{args:?} {env:?}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }

    fn ours(&self, args: &[&str]) -> Outcome {
        let mut cmd = self.command(&self.ours);
        cmd.args(args.iter().map(|a| self.fill(a)));
        self.run(cmd, &Case::default())
    }
}

#[derive(Debug, Clone, Copy)]
struct Case<'a> {
    url: &'a str,
    config: &'a [&'a str],
    env: &'a [(&'a str, &'a str)],
    commands: &'a [&'a str],
    files: &'a [(&'a str, &'a str)],
}

impl Default for Case<'_> {
    fn default() -> Self {
        Case { url: "http://127.0.0.1:$PORT/repo", config: &[], env: &[], commands: &["list"], files: &[] }
    }
}

macro_rules! case {
    ($($field:ident: $value:expr),* $(,)?) => {
        Case { $($field: $value,)* ..Case::default() }
    };
}

#[test]
fn requests() {
    let Some(test) = Test::new("requests") else { return };
    let plain = test.compare(&Case::default());
    assert_eq!(plain.code, Some(0));
    assert!(plain.requests.contains("Git-Protocol: version=2"), "{plain}");
    assert_eq!(plain.out, format!("@refs/heads/main HEAD\n{OID} refs/heads/main\n{OID} refs/heads/x\n\n"));

    for config in [
        &["[http] extraHeader = One: 1", "[http] extraHeader = Two: 2"][..],
        &["[http] extraHeader = One: 1", "[http] extraHeader =", "[http] extraHeader = Two: 2"],
        &["[http] extraHeader"],
        &["[http \"http://127.0.0.1:$PORT/\"] extraHeader = Best: 1", "[http] extraHeader = Any: 1"],
        &["[http \"http://127.0.0.1:$PORT/other\"] userAgent = no"],
        &["[http] userAgent = agent"],
        &["[http] version = HTTP/1.1"],
        &["[http] version = HTTP/2"],
        &["[http] version = 3"],
        &["[http] sslVersion = tlsv1.2"],
        &["[http] sslVersion = nonsense", "[http] delegation = nonsense"],
        &["[http] delegation = policy", "[http] sslTry", "[http] noEPSV", "[http] sslVerify = false"],
        &["[http] sslVerify = nonsense"],
        &["[http] minSessions = 3", "[http] maxRequests = 0", "[http] lowSpeedLimit = 1", "[http] lowSpeedTime = 9"],
        &["[http] maxRequests = x"],
        &["[http] postBuffer = -1"],
        &["[http] keepAliveIdle = 5", "[http] keepAliveInterval = 5", "[http] keepAliveCount = 5"],
        &["[http] sslBackend = nonsense"],
        &["[http] sslBackend"],
        &["[http] curloptResolve = example.invalid:80:127.0.0.1", "[http] curloptResolve ="],
        &["[http] proactiveAuth = nonsense"],
        &["[http] followRedirects = nonsense"],
        &["[protocol] version = 1"],
        &["[protocol] version = 0", "[core] bare = nonsense"],
        &["[protocol] version = 7"],
        &["[protocol] allow = never"],
        &["[protocol \"http\"] allow = nonsense"],
    ] {
        test.compare(&case!(config: config));
    }
    for env in [
        &[("GIT_HTTP_USER_AGENT", "other"), ("GIT_USER_AGENT", "agent")][..],
        &[("GIT_USER_AGENT", "agent")],
        &[("LANGUAGE", "ko_KR.UTF-8:sr@latin:de")],
        &[("LANGUAGE", "a:b:c:d:e:f:g:h:i:j:k")],
        &[("LANGUAGE", ":"), ("LC_ALL", "de_DE.UTF-8"), ("GIT_TEXTDOMAINDIR", "$ROOT")],
        &[("LANGUAGE", ""), ("LC_ALL", "de_DE.UTF-8"), ("GIT_TEXTDOMAINDIR", "$ROOT")],
        &[("LC_ALL", ""), ("LANG", "fr_CA.UTF-8"), ("GIT_TEXTDOMAINDIR", "$ROOT")],
        &[("LC_ALL", ""), ("LANG", "no such")],
        &[("GIT_HTTP_LOW_SPEED_LIMIT", "x"), ("GIT_TCP_KEEPIDLE", ""), ("GIT_TCP_KEEPINTVL", "99999999999999999999")],
        &[("GIT_HTTP_MAX_REQUESTS", "1"), ("GIT_SSL_NO_VERIFY", "1"), ("GIT_SSL_VERSION", "sslv9")],
        &[("GIT_ALLOW_PROTOCOL", "https:ftp")],
        &[("GIT_CURL_FTP_NO_EPSV", "1"), ("GIT_SSL_CIPHER_LIST", "nonsense"), ("GIT_SSL_CAINFO", "/nonexistent")],
    ] {
        test.compare(&case!(env: env));
    }
    let env = &[("LC_ALL", "de_DE.UTF-8"), ("GIT_TEXTDOMAINDIR", "$ROOT")];
    let german = test.compare(&case!(env: env));
    assert!(german.requests.contains("Accept-Language: de-DE, *;q=0.9\n"), "{german}");
    let many = ["xx_YY"; 900].join(":");
    test.compare(&case!(env: &[("LANGUAGE", &many)]));
}

#[test]
fn failures_and_redirections() {
    let Some(test) = Test::new("failures") else { return };
    for url in [
        "http://127.0.0.1:$PORT/repo/nowhere",
        "http://127.0.0.1:$PORT/repo?x=y",
        "http://127.0.0.1:$PORT/error",
        "http://127.0.0.1:$PORT/forbidden",
        "http://127.0.0.1:$PORT/busy",
        "http://127.0.0.1:$PORT/truncated",
        "http://127.0.0.1:$PORT/redirect",
        "http://user@127.0.0.1:$PORT/redirect",
        "http://user:secret@127.0.0.1:$PORT/redirect",
        "http://127.0.0.1:$PORT/redirect-auth",
        "http://127.0.0.1:$PORT/redirect-ftp",
        "http://127.0.0.1:$PORT/loop",
        "http://127.0.0.1:1/refused",
        "https://127.0.0.1:$PORT/plain",
        "http://[::x]/",
        "http://127.0.0.1:$PORT/li%0ane",
        "scheme://127.0.0.1/x",
    ] {
        for config in [&[][..], &["[http] followRedirects = true"], &["[http] followRedirects = false"]] {
            test.compare(&case!(url: url, config: config));
        }
    }
    for (env, config) in [
        (&[("GIT_SSL_CERT", "/nonexistent"), ("GIT_SSL_CERT_PASSWORD_PROTECTED", "1")][..], &[][..]),
        (&[("GIT_SSL_CERT_TYPE", "DER")], &["[http] sslCert = ~/none", "[http] sslCertPasswordProtected"]),
        (&[], &["[http] pinnedPubkey = ~/none", "[http] sslCAInfo = /nonexistent"]),
    ] {
        test.compare(&case!(url: "https://127.0.0.1:$PORT/repo", env: env, config: config));
    }
}

#[test]
fn authentication() {
    let Some(test) = Test::new("auth") else { return };
    const HELPER: &str = "[credential] helper = \"!f() { echo helper $1 >&2; sed 's/:$PORT//;s/^/  /' >&2; test $1 = get && cat $ROOT/answer; }; f\"";
    let logins = ["username=user\npassword=pass\n", "username=user\npassword=wrong\n", ""];
    for behavior in ["basic", "digest", "negotiate", "proxied"] {
        for login in ["", "user@", "user:pass@", "user:wrong@"] {
            for empty_auth in ["", "[http] emptyAuth", "[http] emptyAuth = false", "[http] emptyAuth = auto"] {
                let url = format!("http://{login}127.0.0.1:$PORT/{behavior}");
                test.compare(&case!(url: &url, config: &[empty_auth]));
            }
        }
        let url = format!("http://127.0.0.1:$PORT/{behavior}");
        for answer in logins {
            for proactive in ["", "[http] proactiveAuth = basic", "[http] proactiveAuth = auto"] {
                test.compare(&case!(url: &url, config: &[HELPER, proactive], files: &[("answer", answer)]));
            }
        }
        test.compare(&case!(url: &url, files: &[("home/.netrc", "machine 127.0.0.1 login user password pass\n")]));
        std::fs::remove_file(test.root.join("home/.netrc")).unwrap();
    }
    let start = "capability[]=authtype\ncapability[]=state\nauthtype=Bearer\n";
    for (token, extra) in
        [("token2", ""), ("token1", ""), ("token1", "continue=1\nstate[]=x\n"), ("token2", "ephemeral=1\n")]
    {
        let answer = format!("{start}credential={token}\n{extra}");
        for proactive in ["", "[http] proactiveAuth = auto"] {
            let url = "http://127.0.0.1:$PORT/bearer";
            test.compare(&case!(url: url, config: &[HELPER, proactive], files: &[("answer", &answer)]));
        }
    }
}

#[test]
fn proxies() {
    let Some(test) = Test::new("proxies") else { return };
    let url = "http://example.invalid/proxied";
    for config in [
        &["[http] proxy = http://puser:ppass@127.0.0.1:$PORT"][..],
        &["[http] proxy = puser:ppass@127.0.0.1:$PORT"],
        &["[http] proxy = http://puser@127.0.0.1:$PORT"],
        &["[http] proxy = http://127.0.0.1:$PORT"],
        &["[http] proxy = http://puser:ppass@127.0.0.1:$PORT", "[http] proxyAuthMethod = basic"],
        &["[http] proxy = http://puser:ppass@127.0.0.1:$PORT", "[http] proxyAuthMethod = nonsense"],
        &["[http] proxy = http://127.0.0.1:1", "[remote \"origin\"] proxy = puser:ppass@127.0.0.1:$PORT"],
        &["[remote \"origin\"] proxy = puser:x@127.0.0.1:$PORT", "[remote \"origin\"] proxyAuthMethod = basic"],
        &["[http] proxy = nonsense://127.0.0.1:$PORT"],
        &["[http] proxy = http://127.0.0.1:$PORT/path"],
        &["[http] proxy = socks5://127.0.0.1/path"],
        &["[http] proxy = socks5://localhost/no such socket"],
        &["[http] proxy = socks4://127.0.0.1:1"],
        &[
            "[http] proxy = https://127.0.0.1:$PORT",
            "[http] proxySSLCert = /nonexistent",
            "[http] proxySSLCertPasswordProtected",
        ],
    ] {
        test.compare(&case!(url: url, config: config));
    }
    let direct = "http://127.0.0.1:$PORT/repo";
    for (url, env) in [
        (url, &[("http_proxy", "http://puser:ppass@127.0.0.1:$PORT")][..]),
        (url, &[("ALL_PROXY", "http://127.0.0.1:1"), ("all_proxy", "http://puser:ppass@127.0.0.1:$PORT")]),
        (url, &[("http_proxy", "http://puser:ppass@127.0.0.1:$PORT"), ("GIT_HTTP_PROXY_AUTHMETHOD", "digest")]),
        (direct, &[("HTTPS_PROXY", "http://127.0.0.1:1")]),
        (direct, &[("http_proxy", "http://127.0.0.1:1"), ("NO_PROXY", "x"), ("no_proxy", "127.0.0.1")]),
        (direct, &[("http_proxy", "")]),
    ] {
        test.compare(&case!(url: url, env: env));
    }
    test.compare(&case!(url: direct, config: &["[http] proxy ="], env: &[("http_proxy", "http://127.0.0.1:1")]));
}

#[test]
fn cookies() {
    let Some(test) = Test::new("cookies") else { return };
    let jar = "127.0.0.1\tFALSE\t/\tFALSE\t0\tsession\tvalue\n127.0.0.1\tFALSE\t/repo\tFALSE\t0\tother\tx=y\n";
    for config in [
        &["[http] cookieFile = $ROOT/jar"][..],
        &["[http] cookieFile = $ROOT/jar", "[http] saveCookies"],
        &["[http] cookieFile = $ROOT/none"],
        &["[http] cookieFile = -"],
        &["[http] cookieFile =", "[http] saveCookies"],
        &["[http] saveCookies"],
    ] {
        for url in ["http://127.0.0.1:$PORT/repo", "http://127.0.0.1:$PORT/cookies"] {
            let env = &[("GIT_TRACE_CURL", "1"), ("GIT_TRACE_BARE", "1")];
            test.compare(&case!(url: url, config: config, env: env, files: &[("jar", jar)]));
        }
    }
}

#[test]
fn retries() {
    let Some(test) = Test::new("retries") else { return };
    for (behavior, config) in [
        ("limited", &[][..]),
        ("limited", &["[http] maxRetries = 2", "[http] maxRetryTime = 4"]),
        ("limited-once", &["[http] maxRetries = 1"]),
        ("limited-now", &["[http] maxRetries = 1"]),
        ("limited-now", &["[http] maxRetries = 3"]),
        ("limited-date", &["[http] maxRetries = 3"]),
        ("limited-default", &["[http] maxRetries = 3", "[http] retryAfter = 1"]),
        ("limited-default", &["[http] maxRetries = 3", "[http] retryAfter = 1", "[http] maxRetryTime = 0"]),
        ("limited-now", &["[http] maxRetries = 3", "[http] retryStatusCodes = 400, 5x 503"]),
        ("busy", &["[http] maxRetries = 3", "[http] retryStatusCodes = 400, 5x 503"]),
        ("busy", &["[http] maxRetries = 3", "[http] retryStatusCodes = 503x,5033"]),
    ] {
        let url = format!("http://127.0.0.1:$PORT/{behavior}");
        test.compare(&case!(url: &url, config: config));
    }
    // The environment is stronger, and the events tell what happened.
    let env = &[("GIT_HTTP_MAX_RETRIES", "2"), ("GIT_TRACE2_EVENT", "$ROOT/events"), ("GIT_TRACE2_EVENT_NESTING", "9")];
    let events = || {
        let text = std::fs::read_to_string(test.root.join("events")).unwrap();
        std::fs::remove_file(test.root.join("events")).unwrap();
        let data: Vec<String> = text
            .lines()
            .filter_map(|l| l.split_once("\"category\":\"http\"").map(|(_, rest)| rest.to_owned()))
            .collect();
        assert_eq!(data.len(), 4, "{text}");
        data
    };
    let case = case!(url: "http://127.0.0.1:$PORT/limited-now", env: env);
    let url = test.fill(case.url);
    let mut cmd = test.command(&test.upstream.join("git-remote-http"));
    cmd.args(["origin", &url]);
    test.run(cmd, &case);
    let theirs = events();
    let mut cmd = test.command(&test.ours);
    cmd.args(["remote", "origin", &url]);
    test.run(cmd, &case);
    // Both retried twice, without a wait.
    assert_eq!(events(), theirs);
}

#[test]
fn traces() {
    let Some(test) = Test::new("traces") else { return };
    let trace = ("GIT_TRACE_CURL", "$ROOT/trace");
    let bare = ("GIT_TRACE_BARE", "1");
    for behavior in ["repo", "redirect", "basic", "nowhere"] {
        let url = format!("http://user:pass@127.0.0.1:$PORT/{behavior}");
        for env in [
            &[trace, bare][..],
            &[trace, bare, ("GIT_TRACE_REDACT", "0")],
            &[trace, bare, ("GIT_TRACE_CURL_NO_DATA", "1")],
            &[trace, bare, ("GIT_TRACE_CURL_COMPONENTS", "http/1")],
            &[bare, ("GIT_CURL_VERBOSE", "1")],
        ] {
            let outcome = test.compare(&case!(url: &url, env: env));
            assert!((outcome.files + &outcome.err).contains("=> Send header"));
        }
    }
    // With the time and place, which differ.
    let outcome = test.ours(&["remote", "origin", "http://127.0.0.1:$PORT/repo"]);
    assert_eq!(outcome.err, "");
}

#[test]
fn downloads() {
    let Some(test) = Test::new("downloads") else { return };
    std::fs::write(test.root.join("served/data"), "0123456789".repeat(10_000)).unwrap();
    std::fs::write(test.root.join("served/empty"), "").unwrap();
    for (get, files) in [
        ("http://127.0.0.1:$PORT/repo/data", &[][..]),
        ("http://127.0.0.1:$PORT/repo/data", &[("file.temp", "01234")]),
        ("http://127.0.0.1:$PORT/repo/data", &[("file", "exists already")]),
        ("http://127.0.0.1:$PORT/repo/empty", &[]),
        ("http://127.0.0.1:$PORT/repo/empty", &[("file.temp", "too much")]),
        ("http://127.0.0.1:$PORT/repo/none", &[("file.temp", "01")]),
        ("http://127.0.0.1:$PORT/basic/data", &[("file.temp", "01")]),
        ("http://127.0.0.1:$PORT/limited-now/data", &[]),
        ("http://127.0.0.1:$PORT/truncated/data", &[]),
    ] {
        let command = format!("get {get} $ROOT/file");
        test.compare(&case!(commands: &[&command], files: files, config: &["[http] maxRetries = 5"]));
    }
    test.compare(&case!(commands: &["get http://127.0.0.1:$PORT/repo/data /nonexistent/file"]));
    test.compare(&case!(commands: &["get http://127.0.0.1:$PORT/repo/HEAD $ROOT/file", "list"]));
}

#[test]
fn posts() {
    let Some(test) = Test::new("posts") else { return };
    for command in ["post", "post-streamed"] {
        for path in ["echo", "redirect-post"] {
            let outcome = test.ours(&[command, &format!("http://127.0.0.1:$PORT/{path}"), "some data"]);
            assert_eq!((outcome.code, &outcome.out[..]), (Some(0), "got some data\nOk\n"), "{outcome}");
            assert_eq!(outcome.requests.matches("Content-Length: 9\n").count(), if path == "echo" { 1 } else { 2 });
        }
    }
}

/// Fetches the objects and packs of a repository that upstream has made. There
/// is no command to compare this with; upstream checks the result.
#[test]
fn objects_and_packs() {
    let Some(test) = Test::new("objects") else { return };
    let git = |dir: &str, args: &[&str]| test.git(dir, args);
    git("served", &["init", "-q", "--bare", "."]);
    std::fs::write(test.root.join("big"), (0..5000).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
    let blob = git("served", &["hash-object", "-w", "../big"]);
    let tree = git("served", &["mktree"]);
    let commit = git("served", &["commit-tree", "-m", "message", &tree]);
    let url = "http://127.0.0.1:$PORT/repo";
    let loose = |dir: &str, oid: &str| test.root.join(dir).join("objects").join(&oid[..2]).join(&oid[2..]);
    let objects = |oids: &[&str]| test.ours(&[&["objects", url], oids].concat());

    let missing = "0123456789012345678901234567890123456789";
    let outcome = objects(&[&blob, &tree, missing, &commit]);
    let expected = format!("{blob} 0 200 \n{tree} 0 200 \n{missing} -1 404 \n{commit} 0 200 \ndone 4 active 0\n");
    assert_eq!(outcome.out, expected, "{outcome}");
    assert_eq!(git("repo", &["cat-file", "-p", &blob]).lines().count(), 5000);
    git("repo", &["fsck", "--strict"]);

    // An earlier download is resumed if it was good.
    let data = std::fs::read(loose("served", &blob)).unwrap();
    let path = loose("repo/.git", &blob);
    let temp = PathBuf::from(format!("{}.temp", path.display()));
    for (previous, result, requested) in [
        (&data[..1000], "0 206", Some("bytes=1000-")),
        (&data[..], "0 416", Some("range")),
        (b"nonsense", "-1 206", Some("bytes=8-")),
        (b"", "0 200", None),
    ] {
        let _ = std::fs::remove_file(&path);
        std::fs::write(&temp, previous).unwrap();
        let outcome = objects(&[&blob]);
        assert!(outcome.out.starts_with(&format!("{blob} {result} ")), "{outcome}");
        assert_eq!(outcome.requests.contains("Range: "), requested.is_some(), "{outcome}");
        assert_eq!(path.is_file(), result.starts_with("0 "), "{outcome}");
        assert!(!temp.exists(), "{outcome}");
    }

    git("served", &["update-ref", "refs/heads/main", &commit]);
    git("served", &["repack", "-q", "-a", "-d"]);
    git("served", &["update-server-info"]);
    std::fs::remove_dir_all(test.root.join("repo/.git/objects")).unwrap();
    std::fs::create_dir_all(test.root.join("repo/.git/objects/pack")).unwrap();
    let outcome = test.ours(&["packs", url]);
    let lines: Vec<&str> = outcome.out.lines().collect();
    assert!(lines[0] == "0" && lines[1].ends_with(" 0 200") && lines[2..] == ["0"], "{outcome}");
    assert!(outcome.err.starts_with("Getting index for pack "), "{outcome}");
    assert_eq!(git("repo", &["cat-file", "-t", &commit]), "commit");
    git("repo", &["fsck", "--strict"]);
    // Nothing is fetched again, and the index file is gone.
    let again = test.ours(&["packs", url]);
    assert_eq!(again.out, "0\n", "{again}");
    let left: Vec<_> =
        std::fs::read_dir(test.root.join("repo/.git/objects")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["pack"]);

    // A pack download is resumed as well.
    let hash = lines[1].split(' ').next().unwrap();
    let data = std::fs::read(test.root.join(format!("served/objects/pack/pack-{hash}.pack"))).unwrap();
    std::fs::remove_dir_all(test.root.join("repo/.git/objects/pack")).unwrap();
    std::fs::create_dir_all(test.root.join("repo/.git/objects/pack")).unwrap();
    std::fs::write(test.root.join(format!("repo/.git/objects/pack/pack-{hash}.pack.temp")), &data[..99]).unwrap();
    let outcome = test.ours(&["packs", url]);
    assert!(outcome.err.contains("at byte 99\n") && outcome.requests.contains("Range: bytes=99-"), "{outcome}");
    git("repo", &["fsck", "--strict"]);
}

#[test]
fn http_fetch() {
    let Some(test) = Test::new("fetch") else { return };
    let served = |path: &str| test.root.join("served").join(path);
    let commit = |dir: &str, n: usize, parents: &[&str]| {
        for i in 0..4 {
            std::fs::create_dir_all(test.root.join("work/dir")).unwrap();
            std::fs::write(test.root.join(format!("work/dir/f{i}")), format!("{n} {}\n", i % 3)).unwrap();
        }
        let work = test.root.join("work");
        let work = format!("--work-tree={}", work.display());
        test.git(dir, &["--git-dir=.", &work, "add", "-A"]);
        let tree = test.git(dir, &["--git-dir=.", "write-tree"]);
        let mut args = vec!["--git-dir=.", "commit-tree", "-m", "message", &tree];
        parents.iter().for_each(|p| args.extend(["-p", *p]));
        test.git(dir, &args)
    };
    test.git("served", &["init", "-q", "--bare", "."]);
    let mut head = commit("served", 0, &[]);
    for n in 1..4 {
        head = commit("served", n, &[&head]);
    }
    let side = commit("served", 9, &[&head]);
    let merge = commit("served", 10, &[&head, &side]);
    test.git("served", &["update-ref", "refs/heads/main", &merge]);
    test.git("served", &["-c", "tag.gpgSign=false", "tag", "-a", "-m", "tag", "v1", &side]);
    let tag = test.git("served", &["rev-parse", "v1"]);
    let url = "http://127.0.0.1:$PORT/repo";
    let ok = |outcome: Outcome| assert_eq!(outcome.code, Some(0), "{outcome}");
    let fails = |outcome: Outcome| assert_ne!(outcome.code, Some(0), "{outcome}");

    // Loose objects.
    let loose = |oid: &str| served("objects").join(&oid[..2]).join(&oid[2..]);
    ok(test.compare_fetch(&["-a", "-v", &merge, url], &[], ""));
    test.git("repo", &["fsck", "--strict", &merge]);
    ok(test.compare_fetch(&["-v", "-w", "heads/new", "refs/heads/main", "http://127.0.0.1:$PORT/repo/"], &[], ""));
    assert_eq!(test.git("repo", &["rev-parse", "refs/heads/new"]), merge);
    ok(test.compare_fetch(&["-c", "-t", "--recover", &tag, url], &[], ""));
    test.git("repo", &["fsck", "--strict", &tag]);
    ok(test.compare_fetch(&["--stdin", url], &[], &format!("{merge}\theads/a\n{tag}\ttags/b\nrefs/heads/main\n")));
    ok(test.compare_fetch(&["--stdin", url], &[], ""));
    fails(test.compare_fetch(&["--stdin", url], &[], &format!("{merge}\theads/bad..name\n")));
    fails(test.compare_fetch(&["--stdin", url], &[], &format!("{merge}\theads/a\nnothing\n")));
    fails(test.compare_fetch(&["refs/heads/none", url], &[], ""));
    fails(test.compare_fetch(&["bad name", url], &[], ""));
    fails(test.compare_fetch(&["0123456789012345678901234567890123456789", url], &[], ""));
    fails(test.compare_fetch(&[&merge, "http://127.0.0.1:$PORT/error"], &[], ""));
    fails(test.compare_fetch(&[&merge, "http://127.0.0.1:1/"], &[], ""));
    ok(test.compare_fetch(&[&merge, url], &[("GIT_HTTP_MAX_REQUESTS", "1")], ""));

    // Arguments.
    for args in [
        &[][..],
        &[url],
        &["-h"],
        &["-w"],
        &["--stdin"],
        &["--stdin", &merge, url],
        &["--packfile=x", url],
        &["--packfile=0123456789012345678901234567890123456789", url],
        &["--index-pack-arg=x", &merge, url],
        &["--unknown", &merge, "http://127.0.0.1:$PORT/none", "more"],
    ] {
        fails(test.compare_fetch(args, &[], ""));
    }
    for args in [&[&merge[..], url][..], &["--packfile=x", url]] {
        fails(test.compare_fetch(args, &[("GIT_DIR", "$ROOT/none")], ""));
    }

    // Objects that are damaged, missing, or something else.
    let blob = test.git("served", &["rev-parse", &format!("{head}:dir/f1")]);
    let tree = test.git("served", &["rev-parse", &format!("{head}:dir")]);
    for oid in [&blob, &tree, &head] {
        let good = std::fs::read(loose(oid)).unwrap();
        std::fs::remove_file(loose(oid)).unwrap();
        fails(test.compare_fetch(&["-v", &merge, url], &[("GIT_HTTP_MAX_REQUESTS", "1")], ""));
        for bad in
            [&b"<html>not found</html>"[..], &good[..good.len() / 2], b"", &std::fs::read(loose(&merge)).unwrap()]
        {
            std::fs::write(loose(oid), bad).unwrap();
            fails(test.compare_fetch(&["-v", &merge, url], &[("GIT_HTTP_MAX_REQUESTS", "1")], ""));
        }
        std::fs::write(loose(oid), good).unwrap();
    }

    // An alternate, which is where the packs are.
    std::fs::create_dir(served("alt.git")).unwrap();
    test.git("served/alt.git", &["init", "-q", "--bare", "."]);
    std::fs::write(served("alt.git/objects/info/alternates"), "../../objects\n").unwrap();
    let top = commit("served/alt.git", 11, &[&merge]);
    test.git("served", &["repack", "-q", "-a", "-d"]);
    test.git("served", &["update-server-info"]);
    ok(test.compare_fetch(&["-v", &merge, url], &[], ""));
    test.git("repo", &["fsck", "--strict", &merge]);
    let alt = "http://127.0.0.1:$PORT/repo/alt.git";
    for (name, text, good) in [
        ("alternates", "../../objects\n", true),
        ("alternates", "/repo/objects\n", true),
        ("alternates", "/repo/objects", false),
        ("http-alternates", "/repo/objects\n", true),
        ("http-alternates", "../../objects/\n", false),
        ("http-alternates", "http://127.0.0.1:$PORT/repo/\n", false),
        ("http-alternates", "http://127.0.0.1:$PORT/repo/objects\n", true),
        ("http-alternates", "gopher://127.0.0.1/repo/objects\n", false),
    ] {
        for old in ["alternates", "http-alternates"] {
            let _ = std::fs::remove_file(served("alt.git/objects/info").join(old));
        }
        std::fs::write(served("alt.git/objects/info").join(name), test.fill(text)).unwrap();
        // One request at a time: whether the alternate is known when an object
        // is asked for depends on the order.
        let one = ("GIT_HTTP_MAX_REQUESTS", "1");
        fails(test.compare_fetch(&["-v", &top, alt], &[one], ""));
        let follow = ("GIT_CONFIG_PARAMETERS", "'http.followredirects=true'");
        let outcome = test.compare_fetch(&["-v", &top, alt], &[one, follow], "");
        assert_eq!(outcome.code == Some(0), good, "{outcome}");
    }
    std::fs::write(served("alt.git/objects/info/http-alternates"), "/repo/objects/\n").unwrap();
    test.compare_fetch(
        &["-v", &top, alt],
        &[("GIT_ALLOW_PROTOCOL", "https"), ("GIT_CONFIG_PARAMETERS", "'http.followredirects=true'")],
        "",
    );

    // Packs by their names.
    let pack = std::fs::read_dir(served("objects/pack")).unwrap().find_map(|e| {
        let name = e.unwrap().file_name().into_string().unwrap();
        Some(name.strip_prefix("pack-")?.strip_suffix(".pack")?.to_owned())
    });
    let pack = pack.unwrap();
    let (option, file) = (format!("--packfile={pack}"), format!("{url}/objects/pack/pack-{pack}.pack"));
    let index_pack = ["--index-pack-arg=index-pack", "--index-pack-arg=--stdin", "--index-pack-arg=--keep"];
    ok(test.compare_fetch(&[&[&option[..]], &index_pack[..], &[&file]].concat(), &[], ""));
    test.git("repo", &["fsck", "--strict", &merge]);
    let missing = "http://user:secret@127.0.0.1:$PORT/repo/none?token";
    for redact in ["1", "0"] {
        let args = [&[&option[..]], &index_pack[..], &[missing]].concat();
        fails(test.compare_fetch(&args, &[("GIT_TRACE_REDACT", redact)], ""));
    }
    fails(test.compare_fetch(
        &[&[&option[..]], &index_pack[..], &["http://127.0.0.1:$PORT/repo/HEAD"]].concat(),
        &[],
        "",
    ));
}
