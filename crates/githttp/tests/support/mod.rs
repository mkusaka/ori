//! What the tests of the HTTP programs share: a server in the test process, and
//! running programs. Upstream is a test observer only; see gitcore's tests for
//! how it is found.
#![allow(dead_code)]

#[path = "../../../ori/tests/programs/mod.rs"]
mod programs;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git-remote-http").is_file());
    if found.is_none() {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream git-remote-http found; set ORI_WORK");
    }
    found
}

pub struct Request {
    pub method: String,
    /// Without scheme and host, which requests to a proxy have.
    pub path: String,
    pub headers: Vec<String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|h| {
            let (n, v) = h.split_once(':')?;
            n.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

#[derive(Default)]
pub struct State {
    /// The requests as they came, and how often each path was asked for.
    log: String,
    count: HashMap<String, usize>,
    /// Connections that have not ended yet.
    open: usize,
}

/// Ends a connection, even if `Respond` panics.
struct Open(Arc<Mutex<State>>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.lock().unwrap().open -= 1;
    }
}

pub type Respond = fn(&Request, &Path, usize) -> Vec<u8>;

pub struct Server {
    port: u16,
    state: Arc<Mutex<State>>,
}

pub fn response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    headers.iter().for_each(|h| out += &format!("{h}\r\n"));
    out += &format!("Content-Length: {}\r\n\r\n", body.len());
    [out.as_bytes(), body].concat()
}

pub fn read_request(input: &mut BufReader<TcpStream>) -> Option<(String, Request)> {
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
    let method = lines.first()?.split(' ').next()?.to_owned();
    let path = lines.first()?.split(' ').nth(1)?;
    let path = path.split_once("://").map_or(path, |(_, rest)| &rest[rest.find('/').unwrap_or(0)..]).to_owned();
    let mut request = Request { method, path, headers: lines[1..].to_vec(), body: Vec::new() };
    let len = request.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    request.body.resize(len, 0);
    input.read_exact(&mut request.body).ok()?;
    while request.header("Transfer-Encoding").is_some() {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        let len = usize::from_str_radix(line.trim(), 16).ok()?;
        let mut chunk = vec![0; len + 2];
        input.read_exact(&mut chunk).ok()?;
        request.body.extend_from_slice(&chunk[..len]);
        if len == 0 {
            break;
        }
    }
    let mut text = lines.join("\n") + "\n";
    if !request.body.is_empty() {
        text += &format!("{}\n", String::from_utf8_lossy(&request.body));
    }
    Some((text + "\n", request))
}

impl Server {
    pub fn start(root: PathBuf, respond: Respond) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, state, root) = (stream.unwrap(), shared.clone(), root.clone());
                state.lock().unwrap().open += 1;
                std::thread::spawn(move || {
                    let _open = Open(state.clone());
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

    /// The requests of the programs that ran since the last time. They have ended,
    /// but the server may not have read all that they sent.
    pub fn take_log(&self) -> String {
        // The end of this connection comes after all earlier ones are accepted.
        let mut last = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        last.write_all(b"\0").unwrap();
        let _ = last.read(&mut [0]);
        let start = Instant::now();
        loop {
            let mut state = self.state.lock().unwrap();
            if state.open == 0 {
                return std::mem::take(&mut *state).log;
            }
            drop(state);
            assert!(start.elapsed() < Duration::from_secs(60), "a connection stays open");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

pub struct Test {
    pub root: PathBuf,
    pub upstream: PathBuf,
    pub server: Server,
}

impl Drop for Test {
    fn drop(&mut self) {
        programs::check_others(&self.root.join("another-git"));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(PartialEq)]
pub struct Outcome {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
    pub requests: String,
    pub files: String,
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
pub fn scrub(text: &str) -> String {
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
    /// `respond` gets the directory `served`, and how often the path was asked for.
    pub fn with(name: &str, respond: Respond) -> Option<Test> {
        let upstream = upstream()?;
        let root = std::env::temp_dir().join(format!("githttp-{name}-{}", std::process::id()));
        for dir in ["served/info", "home", "repo"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let server = Server::start(root.join("served"), respond);
        let test = Test { root, upstream, server };
        test.script("askpass", "echo \"askpass: $1\" >&2\ncase \"$1\" in *sername*) echo user;; *) echo pass;; esac\n");
        assert!(test.command(&test.upstream.join("git")).args(["init", "-q", "."]).status().unwrap().success());
        Some(test)
    }

    pub fn script(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    /// `$PATH` with the programs of `dir`.
    pub fn path(&self, dir: &Path) -> String {
        let others = self.root.join("another-git");
        format!("{}:{}:/usr/bin:/bin", dir.display(), programs::refuse_others(&others).display())
    }

    pub fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(self.root.join("repo")).env_clear();
        cmd.env("PATH", self.path(&self.upstream));
        cmd.env("HOME", self.root.join("home")).env("GIT_EXEC_PATH", &self.upstream).env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("LC_ALL", "C").env("GIT_TEMPLATE_DIR", "").env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_ASKPASS", self.root.join("askpass"));
        cmd
    }

    /// `$PORT` and `$ROOT` are replaced in all strings.
    pub fn fill(&self, s: &str) -> String {
        s.replace("$PORT", &self.server.port.to_string()).replace("$ROOT", self.root.to_str().unwrap())
    }

    pub fn run(&self, mut cmd: Command, case: &Case<'_>) -> Outcome {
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
        let input = case.input.map_or_else(|| case.commands.join("\n") + "\n\n", str::to_owned);
        let _ = child.stdin.take().unwrap().write_all(self.fill(&input).as_bytes());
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

    /// A place for the programs before those of upstream, which are there, too.
    pub fn exec_path(&self, name: &str, programs: &[(&str, &str)]) -> PathBuf {
        let dir = self.root.join(name);
        std::fs::create_dir(&dir).unwrap();
        for path in std::fs::read_dir(&self.upstream).unwrap().map(|e| e.unwrap().path()) {
            let name = path.file_name().unwrap().to_str().unwrap();
            if (name == "git" || name.starts_with("git-") && !name.contains('.')) && path.is_file() {
                let path = programs.iter().find(|p| p.0 == name).map_or(path.clone(), |p| p.1.into());
                std::os::unix::fs::symlink(path, dir.join(name)).unwrap();
            }
        }
        dir
    }

    /// Prepares a repository or checks it with upstream's git.
    pub fn git(&self, dir: &str, args: &[&str]) -> String {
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
}

#[derive(Debug, Clone, Copy)]
pub struct Case<'a> {
    pub url: &'a str,
    pub config: &'a [&'a str],
    pub env: &'a [(&'a str, &'a str)],
    pub commands: &'a [&'a str],
    /// Instead of commands, if they are not to end with an empty line.
    pub input: Option<&'a str>,
    pub files: &'a [(&'a str, &'a str)],
}

impl Default for Case<'_> {
    fn default() -> Self {
        Case { url: "http://127.0.0.1:$PORT/repo", config: &[], env: &[], commands: &["list"], input: None, files: &[] }
    }
}
