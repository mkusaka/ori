//! Compares the requests, messages and traces of the programs with those of
//! upstream's. Both talk to a server in this process, which passes requests for
//! smart HTTP on to upstream's http-backend.

mod support;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use support::*;

const REMOTE_HTTP: &str = env!("CARGO_BIN_EXE_git-remote-http");
const HTTP_FETCH: &str = env!("CARGO_BIN_EXE_git-http-fetch");
const OID: &str = "ce013625030ba8dba906f756967f9e9ca394464a";

/// Runs git-http-backend for `/git/<path>`.
fn backend(request: &Request, root: &Path) -> Vec<u8> {
    let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
    let mut cmd = Command::new(upstream().unwrap().join("git-http-backend"));
    cmd.env_clear().env("PATH", "/usr/bin:/bin").env("GIT_EXEC_PATH", upstream().unwrap());
    cmd.env("GIT_CONFIG_NOSYSTEM", "1").env("HOME", root).env("GIT_PROJECT_ROOT", root).env("GIT_HTTP_EXPORT_ALL", "1");
    cmd.env("PATH_INFO", &path[4..]).env("QUERY_STRING", query).env("REQUEST_METHOD", &request.method);
    cmd.env("REMOTE_USER", "user").env("CONTENT_LENGTH", request.body.len().to_string());
    for (name, header) in [
        ("CONTENT_TYPE", "Content-Type"),
        ("HTTP_CONTENT_ENCODING", "Content-Encoding"),
        ("GIT_PROTOCOL", "Git-Protocol"),
    ] {
        request.header(header).into_iter().for_each(|value| _ = cmd.env(name, value));
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut stdin, body) = (child.stdin.take().unwrap(), request.body.clone());
    let writer = std::thread::spawn(move || _ = stdin.write_all(&body));
    let out = child.wait_with_output().unwrap().stdout;
    writer.join().unwrap();
    let end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let headers = String::from_utf8(out[..end].to_vec()).unwrap();
    let status = headers.lines().find_map(|l| l.strip_prefix("Status: ")).unwrap_or("200 OK");
    response(status, &headers.lines().filter(|l| !l.starts_with("Status: ")).collect::<Vec<_>>(), &out[end + 4..])
}

const TEXT: &str = "Content-Type: text/plain; charset=ISO-8859-1";

/// `/<behavior>/<path>`: the behavior decides whether the file is served.
fn respond(request: &Request, root: &Path, count: usize) -> Vec<u8> {
    let path = request.path.split('?').next().unwrap();
    let (behavior, file) = path[1..].split_once('/').unwrap_or((&path[1..], ""));
    let auth = request.header("Authorization");
    let unauthorized =
        |headers: &[&str]| response("401 Unauthorized", &[&[TEXT], headers].concat(), b"who \xe4re you?\n");
    let smart =
        |name: &str, body: &[u8]| response("200 OK", &[&format!("Content-Type: application/x-git-{name}")], body);
    let post = request.method == "POST";
    match behavior {
        "git" => backend(request, root),
        // Tell the behavior by the service only, so that info/refs works.
        "git-busy" if post && count < 1 => response("429 Slow down", &["Retry-After: 0"], b""),
        "git-error" if post => response("500 Oops", &[TEXT], b"not shown\n"),
        "git-auth" if post && auth != Some("Basic dXNlcjpwYXNz") => {
            unauthorized(&["WWW-Authenticate: Basic realm=\"r\""])
        }
        "git-empty" if post => smart("upload-pack-result", b""),
        "git-short" if post => smart("upload-pack-result", b"0010abc"),
        "git-header" if post => smart("upload-pack-result", b"0008NAK\n00"),
        "git-bad" if post => smart("upload-pack-result", b"zzzz"),
        "git-end" if post => smart("upload-pack-result", b"0002"),
        "git-busy" | "git-error" | "git-auth" | "git-empty" | "git-short" | "git-header" | "git-bad" | "git-end" => {
            let path = format!("/git{}", &request.path[1 + behavior.len()..]);
            let headers = request.headers.clone();
            backend(&Request { method: request.method.clone(), path, headers, body: request.body.clone() }, root)
        }
        "smart" => smart("upload-pack-advertisement", &std::fs::read(root.join("smart")).unwrap()),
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
        "limited-twice" if count < 2 => response("429 Slow down", &[], b""),
        "limited-zeros" if count < 2 => response("429 Slow down", &["Retry-After: 000"], b""),
        "limited-invalid" if count < 1 => response("429 Slow down", &["Retry-After: soon"], b""),
        "truncated" => b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec(),
        "cookies" => {
            let refs = std::fs::read(root.join(file)).unwrap_or_default();
            response("200 OK", &["Set-Cookie: seen=1; Path=/; Expires=Fri, 31 Dec 2055 23:59:59 GMT"], &refs)
        }
        _ => match object(root, file) {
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

/// With a file "pause", the answer to a request for an object takes as many milliseconds as it says.
/// A client with one request at a time then never finds two of them done in one turn.
fn object(root: &Path, file: &str) -> std::io::Result<Vec<u8>> {
    if file.contains("objects/") {
        let pause = std::fs::read_to_string(root.join("pause")).ok().and_then(|text| text.parse().ok());
        std::thread::sleep(std::time::Duration::from_millis(pause.unwrap_or(0)));
    }
    std::fs::read(root.join(file))
}

fn start(name: &str) -> Option<Test> {
    let test = Test::with(name, respond)?;
    let served = |name: &str| test.root.join("served").join(name);
    std::fs::create_dir_all(served("info")).unwrap();
    std::fs::write(served("info/refs"), format!("{OID}\trefs/heads/main\n{OID}\trefs/heads/x\n")).unwrap();
    std::fs::write(served("HEAD"), "ref: refs/heads/main\n").unwrap();
    Some(test)
}

/// The requests of the walker, without what differs between two runs of upstream.
/// It asks for several objects at the same time. A handle keeps its Accept-Encoding,
/// so whether requests for objects and alternates have it depends on which handle
/// is free.
fn parallel(requests: &str) -> Vec<String> {
    let kept = |request: &str| {
        let path = request.split(' ').nth(1).unwrap_or_default();
        let varies = path.contains("/objects/") && !path.ends_with("/objects/info/packs");
        let lines = request.split_inclusive('\n').filter(|l| !varies || !l.starts_with("Accept-Encoding: "));
        lines.collect()
    };
    requests.split_inclusive("\n\n").map(kept).collect()
}

/// Requests for objects, the first of which is missing: the walker asks for alternates
/// as soon as it knows of one that is. So upstream's requests for objects come at any
/// place between HEAD and the packs: they are sorted, after all others in order.
fn objects_last(requests: &str) -> String {
    let object =
        |r: &String| r.split(' ').nth(1).is_some_and(|p| p.contains("/objects/") && !p.contains("/objects/info/"));
    let (mut objects, others): (Vec<_>, Vec<_>) = parallel(requests).into_iter().partition(object);
    objects.sort_unstable();
    others.concat() + &objects.concat()
}

/// examples/http_tool.rs
fn http_tool() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let http_tool = exe.ancestors().map(|p| p.join("examples/http_tool")).find(|p| p.is_file());
    http_tool.expect("cargo builds the examples along with the tests")
}

/// How often upstream alone is run if a walk of ours with one request at a time is
/// not like that of upstream: in blocks, until each run of ours is like one, up to all of them.
const BLOCK: usize = 20;
const BLOCKS: usize = 15;
/// How often ours is run then: a walker can be wrong in some runs only.
const OURS: usize = 5;
/// In milliseconds, see object().
const PAUSE: &str = "10";

const ONE_REQUEST: (&str, &str) = ("GIT_HTTP_MAX_REQUESTS", "1");

/// What is between the first and the last lines that two texts have in common.
fn difference(theirs: &str, ours: &str) -> String {
    let mut sides = [theirs, ours].map(|text| text.lines().collect::<Vec<_>>());
    for _ in 0..2 {
        let common = sides[0].iter().zip(&sides[1]).take_while(|(a, b)| a == b).count();
        sides.iter_mut().for_each(|lines| _ = lines.drain(..common));
        sides.iter_mut().for_each(|lines| lines.reverse());
    }
    format!("=== upstream, first run\n{}\n=== ours\n{}", sides[0].join("\n"), sides[1].join("\n"))
}

/// The outcomes of upstream, and how often each came.
type Seen = Vec<(Outcome, usize)>;

/// What a run says, asks for and leaves, without the order. Of an unfinished file only the name.
fn items(outcome: &Outcome) -> HashMap<&str, usize> {
    let files = outcome.files.lines().map(|l| l.find(".temp ").map_or(l, |i| &l[..i + 5]));
    let mut count = HashMap::new();
    for item in outcome.err.lines().chain(outcome.requests.split_inclusive("\n\n")).chain(files) {
        *count.entry(item).or_default() += 1;
    }
    count
}

/// What is in no run of upstream, or more or less often than in any of them.
fn outside<'a>(ours: &Outcome, theirs: impl Iterator<Item = &'a Outcome> + Clone) -> Vec<String> {
    let mut found = Vec::new();
    if !theirs.clone().any(|o| (o.code, &o.out) == (ours.code, &ours.out)) {
        found.push(format!("code {:?} and output {:?}", ours.code, ours.out));
    }
    let theirs: Vec<_> = theirs.map(items).collect();
    let ours = items(ours);
    let all: BTreeSet<&str> = theirs.iter().chain([&ours]).flat_map(|items| items.keys().copied()).collect();
    for item in all {
        let count = |items: &HashMap<&str, usize>| items.get(item).copied().unwrap_or(0);
        let (min, max) = (theirs.iter().map(count).min().unwrap_or(0), theirs.iter().map(count).max().unwrap_or(0));
        if !(min..=max).contains(&count(&ours)) {
            found.push(format!("{} times, upstream {min} to {max}: {item}", count(&ours)));
        }
    }
    found
}

trait Compare {
    fn compare(&self, case: &Case<'_>) -> Outcome;
    fn compare_fetch(&self, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome;
    fn judge(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        input: &str,
        ours: &dyn Fn() -> Outcome,
        blocks: usize,
    ) -> Result<Outcome, String>;
    fn run_upstream(&self, args: &[&str], env: &[(&str, &str)], input: &str, runs: usize, seen: &mut Seen);
    fn fetch(&self, program: &Path, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome;
    fn ours(&self, args: &[&str]) -> Outcome;
}

impl Compare for Test {
    #[track_caller]
    fn compare(&self, case: &Case<'_>) -> Outcome {
        let url = self.fill(case.url);
        let mut theirs = self.command(&self.upstream.join("git-remote-http"));
        theirs.args(["origin", &url]);
        let mut ours = self.command(Path::new(REMOTE_HTTP));
        ours.args(["origin", &url]);
        let (mut theirs, mut ours) = (self.run(theirs, case), self.run(ours, case));
        if case.commands.iter().any(|c| c.matches("fetch ").count() > 1) {
            theirs.requests = objects_last(&theirs.requests);
            ours.requests = objects_last(&ours.requests);
        }
        assert!(theirs == ours, "{case:?}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }

    /// Runs `git http-fetch` of upstream and ours in new repositories, and
    /// compares what they say, ask for and leave behind.
    #[track_caller]
    fn compare_fetch(&self, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome {
        let ours = || self.fetch(Path::new(HTTP_FETCH), args, env, input);
        let blocks = if env.contains(&ONE_REQUEST) { BLOCKS } else { 0 };
        self.judge(args, env, input, &ours, blocks).unwrap_or_else(|message| panic!("{message}"))
    }

    /// Whether upstream does exactly what `ours` does. With one request at a time that
    /// includes the order. While the walker waits for an object, it goes on with those
    /// that it will need later. How many of them come before it says or does something
    /// else is a matter of time, and differs between runs of upstream, too: see
    /// docs/harness-audit.md. If there is a difference, upstream alone runs again. Then
    /// most runs of ours have to be exactly like one of those, and all without exception
    /// have to stay within what upstream does, see outside().
    fn judge(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        input: &str,
        ours: &dyn Fn() -> Outcome,
        blocks: usize,
    ) -> Result<Outcome, String> {
        let mut runs: Vec<Outcome> = (0..if blocks > 0 { OURS } else { 1 }).map(|_| ours()).collect();
        let mut seen = Seen::new();
        self.run_upstream(args, env, input, 1, &mut seen);
        let is_among = |run: &Outcome, seen: &Seen| seen.iter().any(|(theirs, _)| theirs == run);
        let mut block = 0;
        while block < blocks && !runs.iter().all(|run| is_among(run, &seen)) {
            self.run_upstream(args, env, input, BLOCK, &mut seen);
            block += 1;
        }
        let Some(odd) = runs.iter().position(|run| !is_among(run, &seen)) else {
            if block > 0 {
                let counts: Vec<_> = seen.iter().map(|s| s.1).collect();
                println!("upstream varies: {args:?}: {counts:?} of {} runs", 1 + block * BLOCK);
                for run in runs.iter().filter(|run| **run != seen[0].0) {
                    println!("{}", difference(&seen[0].0.to_string(), &run.to_string()));
                }
            }
            return Ok(runs.swap_remove(0));
        };
        let theirs = || seen.iter().map(|(theirs, _)| theirs);
        let mut wrong: Vec<String> = runs.iter().flat_map(|run| outside(run, theirs())).collect();
        if blocks > 0 && wrong.is_empty() {
            runs.extend((0..BLOCK).map(|_| ours()));
            wrong.extend(runs.iter().flat_map(|run| outside(run, theirs())));
            let known = runs.iter().filter(|run| is_among(run, &seen)).count();
            println!("ours varies: {args:?}: {known} of {} runs are like one of upstream", runs.len());
            if wrong.is_empty() && known > runs.len() / 2 {
                return Ok(runs.swap_remove(0));
            }
        }
        let theirs: String = seen.iter().map(|(o, count)| format!("=== upstream, {count} times\n{o}\n")).collect();
        let wrong = wrong.join("\n");
        Err(format!("{args:?} {env:?}: not like upstream\n{wrong}\n{theirs}=== ours\n{}", runs[odd]))
    }

    /// Counts the different outcomes of upstream alone.
    fn run_upstream(&self, args: &[&str], env: &[(&str, &str)], input: &str, runs: usize, seen: &mut Seen) {
        for _ in 0..runs {
            let outcome = self.fetch(&self.upstream.join("git-http-fetch"), args, env, input);
            match seen.iter_mut().find(|(o, _)| *o == outcome) {
                Some((_, count)) => *count += 1,
                None => seen.push((outcome, 1)),
            }
        }
    }

    /// The outcome of a program that fetches into a new repository. With more than one
    /// request at a time, it is without the order and what else depends on time.
    fn fetch(&self, program: &Path, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome {
        let one = env.contains(&ONE_REQUEST);
        let sorted = |text: String, end: &str| {
            let mut parts: Vec<&str> = text.split_inclusive(end).collect();
            parts.sort_unstable();
            parts.concat()
        };
        std::fs::remove_dir_all(self.root.join("repo/.git")).unwrap();
        self.git("repo", &["init", "-q", "."]);
        let pause = std::env::var("PAUSE").unwrap_or_else(|_| PAUSE.to_owned());
        std::fs::write(self.root.join("served/pause"), if one { &pause } else { "0" }).unwrap();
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
                // An object that is being fetched when the program ends: upstream, too, sometimes
                // has got its data by then.
                let len = if !one && name.ends_with(".temp") && !name.contains("/pack/") { 0 } else { data.len() };
                let more = match name {
                    _ if refs => text(&data),
                    // What is finished has the same content, too.
                    _ if name.contains("/objects/") && !name.ends_with(".temp") => {
                        let mut hasher = DefaultHasher::new();
                        data.hash(&mut hasher);
                        format!("{:x}", hasher.finish())
                    }
                    _ => String::new(),
                };
                files.push(format!("{name} {len} {more}\n"));
            }
        }
        files.sort();
        let (err, requests) = (text(&out.stderr), scrub(&self.server.take_log()));
        let (err, requests) =
            if one { (err, requests) } else { (sorted(err, "\n"), sorted(parallel(&requests).concat(), "\n\n")) };
        Outcome { code: out.status.code(), out: text(&out.stdout), err, requests, files: files.concat() }
    }

    fn ours(&self, args: &[&str]) -> Outcome {
        let mut cmd = self.command(&http_tool());
        cmd.args(args.iter().map(|a| self.fill(a)));
        self.run(cmd, &Case::default())
    }
}

macro_rules! case {
    ($($field:ident: $value:expr),* $(,)?) => {
        Case { $($field: $value,)* ..Case::default() }
    };
}

#[test]
fn requests() {
    let Some(test) = start("requests") else { return };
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
        &["[http] minSessions = 0"],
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
    let Some(test) = start("failures") else { return };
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
    let Some(test) = start("auth") else { return };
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
    let Some(test) = start("proxies") else { return };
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
    let Some(test) = start("cookies") else { return };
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
    let Some(test) = start("retries") else { return };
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
    let retries = ("GIT_HTTP_MAX_RETRIES", "3");
    let one = ("GIT_HTTP_RETRY_AFTER", "1");
    for (behavior, env) in [
        ("limited-twice", &[retries, one][..]),
        ("limited-twice", &[retries, one, ("GIT_HTTP_MAX_RETRY_TIME", "1")]),
        ("limited-twice", &[retries, ("GIT_HTTP_RETRY_AFTER", "0")]),
        ("limited-twice", &[retries, ("GIT_HTTP_RETRY_AFTER", "3"), ("GIT_HTTP_MAX_RETRY_TIME", "2")]),
        ("limited-twice", &[("GIT_HTTP_MAX_RETRIES", "0")]),
        ("limited-twice", &[("GIT_HTTP_MAX_RETRIES", "-1")]),
        ("limited-twice", &[("GIT_HTTP_MAX_RETRIES", "x"), one]),
        ("limited-zeros", &[retries]),
        ("limited-invalid", &[retries, one]),
        ("limited-now", &[retries, ("GIT_HTTP_RETRY_STATUS_CODES", "503")]),
        ("busy", &[("GIT_HTTP_MAX_RETRIES", "2"), ("GIT_HTTP_RETRY_STATUS_CODES", "429, 503")]),
    ] {
        let url = format!("http://127.0.0.1:$PORT/{behavior}");
        let config = &["[http] maxRetries = 1", "[http] retryAfter = 2", "[http] maxRetryTime = 4"];
        test.compare(&case!(url: &url, config: config, env: env));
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
    let mut cmd = test.command(Path::new(REMOTE_HTTP));
    cmd.args(["origin", &url]);
    test.run(cmd, &case);
    // Both retried twice, without a wait.
    assert_eq!(events(), theirs);
}

#[test]
fn traces() {
    let Some(test) = start("traces") else { return };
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
}

#[test]
fn downloads() {
    let Some(test) = start("downloads") else { return };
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
    let Some(test) = start("posts") else { return };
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
    let Some(test) = start("objects") else { return };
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

/// Commits the `n`-th state of some files.
fn commit(test: &Test, dir: &str, n: usize, parents: &[&str]) -> String {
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
}

/// Fills the served repository, and returns two commits, a merge and one of its parents.
fn history(test: &Test) -> [String; 3] {
    test.git("served", &["init", "-q", "--bare", "."]);
    let mut head = commit(test, "served", 0, &[]);
    for n in 1..4 {
        head = commit(test, "served", n, &[&head]);
    }
    let side = commit(test, "served", 9, &[&head]);
    let merge = commit(test, "served", 10, &[&head, &side]);
    test.git("served", &["update-ref", "refs/heads/main", &merge]);
    [head, side, merge]
}

/// The comparison of walks that fail notices walkers that stop too early or too late:
/// those of examples/http_tool.rs, which differ from ours in nothing else.
#[test]
fn failed_walks_are_told_apart() {
    let Some(test) = start("walks") else { return };
    let [head, _, merge] = history(&test);
    let blob = test.git("served", &["rev-parse", &format!("{head}:dir/f1")]);
    std::fs::remove_file(test.root.join("served/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    let url = "http://127.0.0.1:$PORT/repo";
    let objects = test.git("served", &["rev-list", "--objects", "--no-object-names", "--missing=allow-any", &merge]);
    let walk = |how: &str| {
        let args = [&["walk", how, &merge, url][..], &objects.lines().collect::<Vec<_>>()].concat();
        test.fetch(&http_tool(), &args, &[ONE_REQUEST], "")
    };
    let judge = |how, blocks| test.judge(&["-v", &merge, url], &[ONE_REQUEST], "", &|| walk(how), blocks);
    // The same in one of four runs.
    let sometimes = |how: &str| {
        let count = Cell::new(0);
        let ours = || {
            count.set(count.get() + 1);
            walk(if count.get() % 4 == 0 { how } else { "as-ours" })
        };
        test.judge(&["-v", &merge, url], &[ONE_REQUEST], "", &ours, 1)
    };
    let usual = judge("as-ours", BLOCKS).unwrap_or_else(|message| panic!("{message}"));
    for how in ["stop-at-once", "fetch-all"] {
        let outcome = walk(how);
        let count = |outcome: &Outcome| outcome.requests.matches("GET ").count();
        assert_eq!(how == "fetch-all", count(&outcome) > count(&usual), "{outcome}");
        assert_eq!((outcome.code, &outcome.out), (usual.code, &usual.out));
        assert!(judge(how, 1).is_err(), "{how} was not noticed");
        assert!(sometimes(how).is_err(), "{how} in one of four runs was not noticed");
    }
}

/// Not a test of ours: shows how upstream alone varies, for docs/harness-audit.md.
#[test]
#[ignore = "only counts the outcomes of upstream"]
fn failed_walks_of_upstream() {
    let Some(test) = start("vary") else { return };
    let [head, _, merge] = history(&test);
    let blob = test.git("served", &["rev-parse", &format!("{head}:dir/f1")]);
    let blob = test.root.join("served/objects").join(&blob[..2]).join(&blob[2..]);
    std::fs::remove_file(&blob).unwrap();
    std::fs::write(&blob, "<html>not found</html>").unwrap();
    let runs = std::env::var("RUNS").map_or(200, |n| n.parse().unwrap());
    let mut seen = Vec::new();
    test.run_upstream(&["-v", &merge, "http://127.0.0.1:$PORT/repo"], &[ONE_REQUEST], "", runs, &mut seen);
    // Each outcome compared with those of all other runs.
    let mut strays = 0;
    for (i, (outcome, count)) in seen.iter().enumerate() {
        println!("=== {count} of {runs} runs\n{outcome}");
        if *count == 1 {
            let others = seen.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, (other, _))| other);
            let wrong = outside(outcome, others);
            strays += usize::from(!wrong.is_empty());
            wrong.iter().for_each(|what| println!("OUTSIDE {what}"));
        }
    }
    let once = seen.iter().filter(|s| s.1 == 1).count();
    println!("SUM {} outcomes of {runs} runs, {once} came once, {strays} of them outside the others", seen.len());
}

#[test]
fn http_fetch() {
    let Some(test) = start("fetch") else { return };
    let served = |path: &str| test.root.join("served").join(path);
    let [head, side, merge] = history(&test);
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
    // The bad line comes first: after a good one, a transfer is already going on, and may end or not.
    fails(test.compare_fetch(&["--stdin", url], &[], &format!("nothing\n{merge}\theads/a\n")));
    fails(test.compare_fetch(&["refs/heads/none", url], &[], ""));
    fails(test.compare_fetch(&["bad name", url], &[], ""));
    fails(test.compare_fetch(&["0123456789012345678901234567890123456789", url], &[], ""));
    fails(test.compare_fetch(&[&merge, "http://127.0.0.1:$PORT/error"], &[], ""));
    fails(test.compare_fetch(&[&merge, "http://127.0.0.1:1/"], &[], ""));
    ok(test.compare_fetch(&[&merge, url], &[ONE_REQUEST], ""));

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
        fails(test.compare_fetch(&["-v", &merge, url], &[ONE_REQUEST], ""));
        for bad in
            [&b"<html>not found</html>"[..], &good[..good.len() / 2], b"", &std::fs::read(loose(&merge)).unwrap()]
        {
            std::fs::write(loose(oid), bad).unwrap();
            fails(test.compare_fetch(&["-v", &merge, url], &[ONE_REQUEST], ""));
        }
        std::fs::write(loose(oid), good).unwrap();
    }

    // An alternate, which is where the packs are.
    std::fs::create_dir(served("alt.git")).unwrap();
    test.git("served/alt.git", &["init", "-q", "--bare", "."]);
    std::fs::write(served("alt.git/objects/info/alternates"), "../../objects\n").unwrap();
    let top = commit(&test, "served/alt.git", 11, &[&merge]);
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
        fails(test.compare_fetch(&["-v", &top, alt], &[ONE_REQUEST], ""));
        let follow = ("GIT_CONFIG_PARAMETERS", "'http.followredirects=true'");
        let outcome = test.compare_fetch(&["-v", &top, alt], &[ONE_REQUEST, follow], "");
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

#[test]
fn remote_helper() {
    let Some(test) = start("helper") else { return };
    let url = "http://127.0.0.1:$PORT/repo";
    test.compare(&case!(commands: &["capabilities", "list", "list for-push", "list x"]));
    for input in ["", "capabilities\n", "capabilities", "nonsense\n", "option", "fetch", "list", "list\n", "push x:y\n"]
    {
        test.compare(&case!(input: Some(input)));
    }
    for option in [
        "verbosity 2",
        "verbosity 2x",
        "verbosity",
        "verbosity ",
        "v 1",
        " 1",
        "progress true",
        "progress",
        "progress no",
        "depth 3",
        "depth -1",
        "depth x",
        "deepen-since yesterday",
        "deepen-not v1",
        "deepen-relative true",
        "deepen-relative 1",
        "deepen",
        "followtags false",
        "followtags 0",
        "dry-run true",
        "dry-run x",
        "check-connectivity true",
        "check-connectivity x",
        "cas main:x",
        "cas \"ma\\tin\"",
        "cas \"main",
        "force-if-includes true",
        "force-if-includes x",
        "cloning true",
        "cloning x",
        "update-shallow true",
        "update-shallow x",
        "pushcert true",
        "pushcert false",
        "pushcert if-asked",
        "pushcert x",
        "atomic true",
        "atomic x",
        "thin false",
        "thin x",
        "push-option x",
        "push-option \"x\\ny\"",
        "push-option \"x",
        "family ipv4",
        "family ipv6",
        "family all",
        "family ipv5",
        "from-promisor x",
        "refetch x",
        "filter blob:none",
        "object-format true",
        "object-format sha256",
        "unknown x",
        "verbosityx 1",
    ] {
        test.compare(&case!(commands: &[&format!("option {option}")]));
    }
    test.compare(&case!(commands: &["option object-format true", "list"]));
    test.compare(&case!(url: "http://127.0.0.1:$PORT/redirect", commands: &["option verbosity 0", "list"]));
    test.compare(&case!(commands: &["get nospace"]));
    test.compare(
        &case!(commands: &["stateless-connect git-upload-pack", "stateless-connect git-receive-pack", "list"]),
    );
    test.compare(&case!(env: &[("GIT_SMART_HTTP", "0")]));
    test.compare(&case!(url: "http://127.0.0.1:$PORT/repo/?a=b"));

    // Not a list of refs, or another kind of it.
    let long = "ab".repeat(32);
    for refs in [
        String::new(),
        "\n".into(),
        "<html>\n".into(),
        "x\ty\n".into(),
        format!("{OID}\trefs/heads/main"),
        format!("{OID}\trefs/heads/main\n{OID}"),
        format!("{OID}\trefs/heads/main\nx\n"),
        format!("{OID}\trefs/heads/main\n{long}\trefs/heads/x\n"),
        format!("{}\trefs/heads/main\n", "x".repeat(40)),
        format!("{OID}\trefs/heads/a\tb\n"),
        format!("{OID}\t{OID}\trefs/heads/main\n"),
        format!("{long}\trefs/heads/main\n"),
    ] {
        std::fs::write(test.root.join("served/info/refs"), &refs).unwrap();
        test.compare(&case!(commands: &["option object-format true", "list"]));
    }
    for head in [&format!("{OID}\n")[..], "ref: refs/heads/none\n", "nonsense\n"] {
        std::fs::write(test.root.join("served/info/refs"), format!("{OID}\trefs/heads/main\n")).unwrap();
        std::fs::write(test.root.join("served/HEAD"), head).unwrap();
        test.compare(&Case::default());
    }

    // The start of smart HTTP.
    let line = |text: &str| format!("{:04x}{text}", text.len() + 4);
    let service = line("# service=git-upload-pack\n");
    let main = line(&format!("{OID} refs/heads/main\0multi_ack symref=HEAD:refs/heads/main agent=x\n"));
    for start in [
        String::new(),
        "0000".into(),
        "zzzz".into(),
        "0040x".into(),
        line("# service=git-receive-pack\n"),
        line("version 1\n"),
        line("version 2\n"),
        line("version 2\n") + &line("ls-refs\n") + "0000",
        line("ERR no\n"),
        service.clone(),
        format!("{service}0000"),
        format!("{service}00000000"),
        format!("{service}{}0000{main}0000", line("metadata\n")),
        format!("{service}{}{main}0000", line("\n")),
        format!("{service}0000{main}"),
        format!("{service}0000{}{main}0000", line("version 1\n")),
        format!("{service}0000{}", line("ERR access denied\n")),
        format!("{service}0000{}0000", line(&format!("{} capabilities^{{}}\0agent=x", "0".repeat(40)))),
        format!("{service}0000{main}{}0000", line(&format!("shallow {OID}"))),
        format!("{service}0000{}0000", line("nonsense")),
    ] {
        std::fs::write(test.root.join("served/smart"), &start).unwrap();
        for env in [&[][..], &[("GIT_CONFIG_PARAMETERS", "'protocol.version=0'")]] {
            let url = "http://127.0.0.1:$PORT/smart";
            test.compare(&case!(url: url, env: env, commands: &["list"]));
            test.compare(&case!(url: url, env: env, input: Some("stateless-connect git-upload-pack\n")));
        }
    }

    // Arguments and places.
    let programs = [test.upstream.join("git-remote-http"), REMOTE_HTTP.into()];
    let run = |args: &[&str], env: &[(&str, &str)], input: &str, config: &[&str]| {
        let case = case!(env: env, input: Some(input), config: config);
        let [theirs, ours] = [0, 1].map(|i| {
            let mut cmd = test.command(&programs[i]);
            cmd.args(args.iter().map(|a| test.fill(a)));
            test.run(cmd, &case)
        });
        assert!(theirs == ours, "{args:?} {input:?}\n=== upstream\n{theirs}\n=== ours\n{ours}");
    };
    let config = "[remote \"other\"] url = http://127.0.0.1:$PORT/repo";
    run(&[], &[], "", &[]);
    run(&["other"], &[], "list\n\n", &[config]);
    run(&["http://127.0.0.1:$PORT/repo"], &[], "list\n\n", &[]);
    for commands in ["list\n\n", "fetch x\n\n", "capabilities\n\n"] {
        run(&["origin", url], &[("GIT_DIR", "$ROOT/none")], commands, &[]);
    }
    let zero = "0".repeat(40);
    for fetch in [
        "fetch x".to_owned(),
        format!("fetch {OID}x"),
        format!("fetch {OID} "),
        format!("fetch {OID}\nlist"),
        format!("fetch {OID} refs/heads/main\nfetch {zero} x"),
    ] {
        test.compare(&case!(commands: &[&fetch]));
        test.compare(&case!(commands: &["option depth 1", &fetch]));
        test.compare(&case!(commands: &["option deepen-since now", &fetch]));
    }
}

/// The whole of git with one program or the other, against http-backend.
struct Smart {
    test: Test,
    /// Places for the program before those of upstream: with upstream's, and ours.
    dirs: [PathBuf; 2],
}

const SMART_URL: &str = "http://127.0.0.1:$PORT/git/r.git";

impl Smart {
    fn new(name: &str) -> Option<Smart> {
        let test = start(name)?;
        test.git("served", &["init", "-q", "--bare", "-b", "main", "start.git"]);
        let start = "served/start.git";
        std::fs::write(
            test.root.join("big"),
            (0..90_000).map(|i| format!("{}\n", i * 7919 % 99_991)).collect::<String>(),
        )
        .unwrap();
        let blob = test.git(start, &["hash-object", "-w", "../../big"]);
        test.git(start, &["update-index", "--add", "--cacheinfo", &format!("100644,{blob},big")]);
        let tree = test.git(start, &["write-tree"]);
        let mut commits = vec![test.git(start, &["commit-tree", "-m", "0", &tree])];
        for n in 1..60 {
            let parent = commits.last().unwrap().clone();
            commits.push(test.git(start, &["commit-tree", "-m", &n.to_string(), "-p", &parent, &tree]));
            // Many refs make for a request that is worth compressing.
            test.git(start, &["update-ref", &format!("refs/heads/b{n}"), &commits[n]]);
        }
        test.git(start, &["update-ref", "refs/heads/main", &commits[59]]);
        test.git(start, &["-c", "tag.gpgSign=false", "tag", "-a", "-m", "tag", "v1", &commits[30]]);
        test.git(start, &["config", "http.receivepack", "true"]);
        test.git(start, &["config", "uploadpack.allowFilter", "true"]);
        test.git(start, &["config", "receive.advertisePushOptions", "true"]);
        test.git(start, &["update-server-info"]);

        let dirs =
            [test.exec_path("exec-theirs", &[]), test.exec_path("exec-ours", &[("git-remote-http", REMOTE_HTTP)])];
        Some(Smart { test, dirs })
    }

    fn reset(&self) {
        let root = &self.test.root;
        for dir in ["served/r.git", "repo"] {
            let _ = std::fs::remove_dir_all(root.join(dir));
        }
        let mut cp = Command::new("cp");
        assert!(cp.arg("-R").args(["start.git", "r.git"]).current_dir(root.join("served")).status().unwrap().success());
        std::fs::create_dir(root.join("repo")).unwrap();
        self.test.git("repo", &["init", "-q", "-b", "main", "."]);
    }

    #[track_caller]
    fn both(&self, script: &str, protocol: &str) -> Outcome {
        let script = &script.replace("{url}", SMART_URL);
        let test = &self.test;
        let [theirs, ours] = [0, 1].map(|i| {
            self.reset();
            let mut cmd = test.command(Path::new("/bin/sh"));
            cmd.args(["-c", &test.fill(script)]).env("GIT_EXEC_PATH", &self.dirs[i]);
            cmd.env("PATH", test.path(&self.dirs[i]));
            for role in ["AUTHOR", "COMMITTER"] {
                cmd.env(format!("GIT_{role}_NAME"), "A").env(format!("GIT_{role}_EMAIL"), "a@example.com");
                cmd.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
            }
            let protocol = format!("[protocol] version = {protocol}");
            let config = [&protocol[..], "[gc] auto = 0", "[commit] gpgSign = false", "[maintenance] auto = false"];
            let mut outcome = test.run(cmd, &case!(input: Some(""), config: &config));
            // The helper, git and what they run write at the same time.
            let mut err: Vec<&str> = outcome.err.split_inclusive('\n').collect();
            err.sort_unstable();
            outcome.err = err.concat();
            outcome.files = test.git("served/r.git", &["for-each-ref"]) + "\n" + &test.git("repo", &["for-each-ref"]);
            outcome
        });
        assert!(theirs == ours, "{script} {protocol}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }

    #[track_caller]
    fn ok(&self, script: &str, protocol: &str) -> Outcome {
        let outcome = self.both(script, protocol);
        assert_eq!(outcome.code, Some(0), "{script} {protocol}\n{outcome}");
        outcome
    }

    #[track_caller]
    fn fails(&self, script: &str, protocol: &str) -> Outcome {
        let outcome = self.both(script, protocol);
        assert_ne!(outcome.code, Some(0), "{script} {protocol}\n{outcome}");
        outcome
    }

    fn fetches(&self, protocol: &str) {
        let ok = |script: &str| self.ok(script, protocol);
        let fails = |script: &str| self.fails(script, protocol);
        let all = "'refs/heads/*:refs/remotes/o/*'";
        ok("git ls-remote {url} && git ls-remote --symref {url} HEAD");
        ok(&format!("git fetch -q {{url}} {all} && git fsck"));
        ok("git fetch -q --depth=2 {url} main && git fetch -q --deepen=3 {url} main && \
            git fetch -q --unshallow {url} main && git log --format=%s FETCH_HEAD");
        ok("git fetch -q --filter=blob:none {url} main && \
            git rev-list --objects --missing=print FETCH_HEAD | tail -1");
        ok("git fetch -q --shallow-exclude=v1 {url} main && git log --format=%s FETCH_HEAD");
        // Something in common, in several rounds.
        let outcome = ok(&format!(
            "git fetch -q {{url}} {all} && for i in $(seq 90); do printf 'commit refs/heads/l%s\\ncommitter A <a@b> \
             1700000000 +0000\\ndata 0\\nfrom refs/remotes/o/b%s^0\\n\\n' $i $((i % 59 + 1)); done | \
             git fast-import --quiet && c=$(git -C ../served/r.git commit-tree -m new -p main main^{{tree}}) && \
             git -C ../served/r.git update-ref refs/heads/new $c && git fetch -q {{url}} new"
        ));
        assert!(outcome.requests.contains("Content-Encoding: gzip"), "{outcome}");
        fails("git fetch -q {url} none");
        fails("git ls-remote http://127.0.0.1:$PORT/git/none.git");
        for behavior in ["busy", "error", "auth", "empty", "bad", "end", "short", "header"] {
            // The programs of upstream wait for each other for good if the last
            // packet is not complete, unless the helper looks at it.
            if ["short", "header"].contains(&behavior) && protocol != "2" {
                continue;
            }
            let fetch = format!("git -c http.maxRetries=1 fetch -q http://127.0.0.1:$PORT/git-{behavior}/r.git main");
            if ["busy", "auth"].contains(&behavior) {
                ok(&fetch)
            } else {
                fails(&fetch)
            };
        }
    }
}

#[test]
fn smart_fetch_v0() {
    let Some(smart) = Smart::new("smart0") else { return };
    smart.fetches("0");
    // The helper and `git fetch` write to the same stream, so that a "done" can stand in front.
    let shown = smart.ok("git fetch -v -v -v {url} main 2>&1 | grep -o 'POST.*'", "0");
    assert!(shown.out.contains(" bytes)"), "{shown}");
    smart.fails("git archive --remote={url} main", "0");
}

#[test]
fn smart_fetch_v2() {
    let Some(smart) = Smart::new("smart2") else { return };
    smart.fetches("2");
    smart.ok("git fetch -q {url} main && git fsck", "1");
    // The handle of a finished request is cleaned up before it is asked for the type of the answer.
    smart.both("git -c http.minSessions=0 fetch -q {url} main", "2");
    // Without the smart protocol, the walker does it.
    for script in [
        "git ls-remote {url}",
        "git fetch -q {url} main && git fsck",
        "git fetch -q --depth=1 {url} main",
        "git fetch -q {url} none",
    ] {
        // Loose objects are asked for in no particular order.
        smart.both(&format!("export GIT_SMART_HTTP=0 GIT_HTTP_MAX_REQUESTS=1; {script}"), "2");
    }
    smart.ok("git archive --remote={url} main | git get-tar-commit-id", "2");
    smart.fails("git archive --remote={url} main:none", "2");
}

#[test]
fn smart_push() {
    let Some(smart) = Smart::new("push") else { return };
    // The body does not fit into the buffer.
    let commit = "git fetch -q {url} main && c=$(git commit-tree -m new -p FETCH_HEAD FETCH_HEAD^{tree})";
    let big = format!(
        "{commit} && b=$( (cat ../big; od -An -tx1 ../big) | git hash-object -w --stdin) && \
         t=$(printf '100644 blob %s\\tb\\n' $b | git mktree) && c=$(git commit-tree -m big -p $c $t)"
    );
    smart.ok(&format!("{commit} && git push -q {{url}} $c:refs/heads/main"), "2");
    for (place, good) in [("git", true), ("git-auth", true), ("git-error", false)] {
        let url = format!("http://127.0.0.1:$PORT/{place}/r.git");
        let outcome =
            smart.both(&format!("{big} && git -c http.postBuffer=65536 push -q {url} $c:refs/heads/main"), "2");
        assert_eq!(outcome.code == Some(0), good, "{outcome}");
        assert!(!good || outcome.requests.contains("Transfer-Encoding: chunked"), "{outcome}");
    }
    for arguments in [
        "--dry-run {url} $c:refs/heads/main",
        "--porcelain {url} $c:refs/heads/main :refs/heads/b3",
        "--atomic {url} $c:refs/heads/main FETCH_HEAD^:refs/heads/b4",
        "--force-with-lease=main:$c {url} $c:refs/heads/main",
        "--force-with-lease=main:FETCH_HEAD {url} $c:refs/heads/main",
        "-o one -o 'two \"x' {url} $c:refs/heads/main",
        "--no-thin -v {url} $c:refs/heads/n1",
        "--signed=if-asked {url} $c:refs/heads/n1",
        "{url} FETCH_HEAD^^:refs/heads/main",
        "{url} $c:refs/heads/main FETCH_HEAD^^:refs/heads/b59",
        "http://127.0.0.1:$PORT/git-error/r.git $c:refs/heads/main",
        "http://127.0.0.1:$PORT/git/none.git $c:refs/heads/main",
    ] {
        smart.both(&format!("{commit} && git push {arguments}"), "2");
    }
}
