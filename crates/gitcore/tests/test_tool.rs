//! Runs the same commands through upstream's test-tool and through the
//! `test_tool` example, and compares output, exit code and traces. Upstream is
//! a test observer only; see loose_objects.rs for how it is found.

#[path = "../../ori/tests/programs/mod.rs"]
mod programs;

use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("t/helper/test-tool").is_file());
    if found.is_none() {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream test-tool found; set ORI_WORK");
    }
    found
}

/// Two directories, each with a `bin/test-tool`: upstream's and ours.
struct Pair {
    root: PathBuf,
    /// Compare sorted lines of stderr, for output of parallel processes.
    unordered: bool,
    upstream: PathBuf,
}

impl Drop for Pair {
    fn drop(&mut self) {
        programs::check_others(&self.root.join("another-git"));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(Debug, PartialEq)]
struct Outcome {
    code: Option<i32>,
    out: String,
    err: String,
    trace: String,
}

impl Pair {
    fn new(name: &str) -> Option<Pair> {
        let upstream = upstream()?;
        let root = std::env::temp_dir().join(format!("test-tool-{name}-{}", std::process::id()));
        // Below <target>/<profile>; how deep depends on the version of cargo.
        let exe = std::env::current_exe().unwrap();
        let ours = exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file());
        let ours = ours.expect("cargo builds the examples along with the tests");
        for (side, tool) in [("theirs", upstream.join("t/helper/test-tool")), ("ours", ours)] {
            std::fs::create_dir_all(root.join(side).join("bin")).unwrap();
            // No symbolic link: on Linux a program finds its installation behind that.
            let link = root.join(side).join("bin/test-tool");
            std::fs::hard_link(&tool, &link).or_else(|_| std::fs::copy(&tool, &link).map(drop)).unwrap();
        }
        Some(Pair { root, unordered: false, upstream })
    }

    fn file(&self, name: &str, content: &str, mode: u32) {
        for side in ["theirs", "ours"] {
            let path = self.root.join(side).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    fn run(&self, side: &str, args: &[&str], env: &[(&str, &str)], input: &str) -> Outcome {
        let dir = self.root.join(side);
        let trace = dir.join("trace");
        let _ = std::fs::remove_file(&trace);
        let mut path = OsString::from(dir.join("bin"));
        path.push(":");
        path.push(&self.upstream);
        path.push(":");
        path.push(programs::refuse_others(&self.root.join("another-git")));
        path.push(":/usr/bin:/bin");
        let here = dir.to_str().unwrap();
        let (program, args) = match args {
            ["git", args @ ..] => ("git", args),
            args => ("test-tool", args),
        };
        let mut child = Command::new(program)
            .args(args.iter().map(|a| a.replace("$PWD", here)))
            .current_dir(&dir)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &dir)
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EXEC_PATH", &self.upstream)
            .envs(env.iter().map(|(k, v)| (k, v.replace("$PWD", here))))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Commands that do not read it may be gone already.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let res = child.wait_with_output().unwrap();
        let text = |v: &[u8]| String::from_utf8_lossy(v).replace(here, "<PWD>");
        Outcome {
            code: res.status.code(),
            out: text(&res.stdout),
            err: text(&res.stderr),
            // The kernel knows a process by its executable, not by the link to it.
            trace: std::fs::read(&trace).map_or(String::new(), |v| text(&v)).replace("test_tool", "test-tool"),
        }
    }

    fn compare(&self, args: &[&str], env: &[(&str, &str)], input: &str, scrub: fn(&str) -> String) -> Outcome {
        self.compare_with(args, args, env, input, scrub)
    }

    /// `args` that start with "git" run upstream's git, others the test tool.
    fn compare_with(
        &self,
        theirs: &[&str],
        args: &[&str],
        env: &[(&str, &str)],
        input: &str,
        scrub: fn(&str) -> String,
    ) -> Outcome {
        let [theirs, ours] = [("theirs", theirs), ("ours", args)].map(|(side, args)| {
            let mut o = self.run(side, args, env, input);
            o.err = scrub_location(&o.err);
            if self.unordered {
                let mut lines: Vec<&str> = o.err.lines().collect();
                lines.sort_unstable();
                o.err = lines.join("\n");
            }
            o.trace = scrub(&o.trace);
            o
        });
        assert!(theirs == ours, "{args:?} {env:?}\n--- upstream\n{}\n--- ours\n{}", show(&theirs), show(&ours));
        ours
    }
}

fn show(o: &Outcome) -> String {
    format!("code {:?}\nstdout:\n{}\nstderr:\n{}\ntrace:\n{}", o.code, o.out, o.err, o.trace)
}

/// `BUG: file:line: msg`
fn scrub_location(s: &str) -> String {
    let line = |l: &str| match l.strip_prefix("BUG: ").and_then(|r| r.split_once(": ")) {
        Some((_, msg)) => format!("BUG: _LOC_: {msg}\n"),
        None => format!("{l}\n"),
    };
    s.lines().map(line).collect()
}

/// Replaces digit runs that follow `key`.
fn scrub_number(s: &str, key: &str, token: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(pos) = rest.find(key) {
        let (head, tail) = rest.split_at(pos + key.len());
        out.push_str(head);
        let n = tail.bytes().take_while(|c| c.is_ascii_digit() || *c == b'.').count();
        if n > 0 {
            out.push_str(token);
        }
        rest = &tail[n..];
    }
    out + rest
}

fn scrub_common(s: &str) -> String {
    [("elapsed:", "_T_"), ("pid:", "_P_"), (" total:", "_T_"), (" min:", "_T_"), (" max:", "_T_")]
        .iter()
        .fold(s.to_owned(), |s, (key, token)| scrub_number(&s, key, token))
}

/// Without `clock file:line`, whose width depends on the file.
fn scrub_normal(s: &str) -> String {
    let line = |l: &str| match l.get(8..9) == Some(".") && l.get(2..3) == Some(":") {
        true => l[16..].split_once(' ').unwrap().1.trim_start().to_owned() + "\n",
        false => l.to_owned() + "\n",
    };
    scrub_common(s).lines().map(line).collect()
}

/// Aligned columns `depth | thread | event | repo | t_abs | t_rel | category | rest`,
/// possibly after `clock file:line | sid |`. Threads finish in any order.
fn scrub_perf(s: &str) -> String {
    let mut threads = Vec::new();
    let mut out = String::new();
    for line in scrub_common(s).lines() {
        let mut cols: Vec<&str> = line.split('|').collect();
        let long = !cols[0].starts_with('d');
        if long {
            cols.remove(0);
        }
        for t in [4, 5] {
            assert_eq!(cols[t].len(), 11, "{line}");
            if !cols[t].trim().is_empty() {
                cols[t] = " _T_ ";
            }
        }
        let line = cols.join("|") + "\n";
        if cols[1].trim().starts_with("th") && cols[1].trim() != "thread" {
            threads.push(line);
        } else {
            out += &line;
        }
    }
    threads.sort();
    out + &threads.concat()
}

fn scrub_event(s: &str) -> String {
    let mut threads = Vec::new();
    let mut out = String::new();
    for line in s.lines() {
        assert!(line.starts_with('{') && line.ends_with('}'), "{line}");
        let mut line = line.to_owned();
        for key in ["line", "pid", "t_abs", "t_rel", "t_total", "t_min", "t_max"] {
            line = scrub_number(&line, &format!("\"{key}\":"), "_N_");
        }
        for key in ["sid", "time", "file"] {
            let marker = format!("\"{key}\":\"");
            if let Some(pos) = line.find(&marker) {
                let start = pos + marker.len();
                let end = start + line[start..].find('"').unwrap();
                let slashes = if key == "sid" { line[start..end].matches('/').count() } else { 0 };
                line.replace_range(start..end, &format!("_{key}{slashes}_"));
            }
        }
        // See `c_format` about conversions other than %s.
        line = line.replace("%d", "%s");
        line.push('\n');
        if line.contains("\"thread\":\"th") { threads.push(line) } else { out += &line }
    }
    threads.sort();
    out + &threads.concat()
}

type Target = (&'static str, &'static str, fn(&str) -> String);
const TARGETS: [Target; 3] = [
    ("GIT_TRACE2", "GIT_TRACE2_BRIEF", scrub_normal),
    ("GIT_TRACE2_PERF", "GIT_TRACE2_PERF_BRIEF", scrub_perf),
    ("GIT_TRACE2_EVENT", "GIT_TRACE2_EVENT_BRIEF", scrub_event),
];

#[test]
fn trace2_events() {
    let Some(pair) = Pair::new("events") else { return };
    pair.file(
        ".gitconfig",
        "[user]\n\tname = A\n[foo]\n\ttrue\n\turl = https://u:p@example.com/x\n[trace2]\n\tconfigParams = foo.*,user.name\n\tenvVars = LC_ALL,FOO,NOT_SET\n",
        0o644,
    );
    let cases: &[&[&str]] = &[
        &["trace2", "001return", "0"],
        &["trace2", "001return", "1"],
        &["trace2", "001return", "300"],
        &["trace2", "002exit", "0"],
        &["trace2", "002exit", "3"],
        &["trace2", "003error", "hello world", "this is a test", "quote \" back\\slash\ttab"],
        &["trace2", "003error"],
        &["trace2", "004child"],
        &["trace2", "004child", "test-tool", "trace2", "004child", "test-tool", "trace2", "001return", "5"],
        &["trace2", "004child", "does-not-exist"],
        &["trace2", "004child", "sh", "-c", "kill -TERM $$"],
        &["trace2", "004child", "git", "version"],
        &["trace2", "005exec", "version"],
        &["trace2", "005exec", "no-such-command"],
        &["trace2", "006data", "test_category", "k1", "v1", "test_category", "k2", "v2"],
        &["trace2", "006data", "x"],
        &["trace2", "007bug"],
        &["trace2", "008bug"],
        &["trace2", "009bug_BUG"],
        &["trace2", "010bug_BUG"],
        &["trace2", "100timer", "5", "2"],
        &["trace2", "101timer", "5", "2", "3"],
        &["trace2", "200counter", "5", "10", "15"],
        &["trace2", "201counter", "2", "3", "3"],
        &["trace2", "300redact_start", "git", "clone", "https://user:pwd@example.com/", "clone2"],
        &["trace2", "300redact_start", "git", "clone", "https://user@example.com/", "ftp://a:b@c"],
        &["trace2", "301redact_child_start", "git", "clone", "https://user:pwd@example.com/", "clone2"],
        &["trace2", "302redact_exec", "git", "git", "clone", "https://user:pwd@example.com/", "clone2"],
        &["trace2", "303redact_def_param", "url.x", "https://user:pwd@example.com/"],
        &["trace2", "nonsense"],
        &["string-list", "nonsense"],
    ];
    for (var, brief, scrub) in TARGETS {
        let mut bodies = String::new();
        for args in cases {
            for extra in [(brief, "1"), ("FOO", "bar baz")] {
                bodies += &pair.compare(args, &[(var, "$PWD/trace"), extra], "", scrub).trace;
            }
        }
        assert!(bodies.contains("trace2"), "{var}");
        let args = ["trace2", "300redact_start", "git", "https://user:pwd@example.com/"];
        let o = pair.compare(&args, &[(var, "$PWD/trace"), (brief, "1"), ("GIT_TRACE2_REDACT", "0")], "", scrub);
        assert!(o.trace.contains("user:pwd"), "{}", o.trace);
    }
}

#[test]
fn trace2_ancestry() {
    let Some(pair) = Pair::new("ancestry") else { return };
    let child = ["test-tool", "trace2", "001return", "0"];
    for (i, target) in ["normal", "perf", "event"].iter().enumerate() {
        let mut args = vec!["trace2", "400ancestry", target, "$PWD/trace"];
        args.extend(child);
        let o = pair.compare(&args, &[], "", TARGETS[i].2);
        assert!(o.trace.contains("cmd_ancestry") && o.trace.contains("test-tool"), "{}", o.trace);
    }
}

#[test]
fn trace2_destinations() {
    let Some(pair) = Pair::new("dst") else { return };
    let args = ["trace2", "001return", "0"];
    let (var, _, scrub) = TARGETS[2];
    // stderr, numbered descriptors, a missing directory, a relative path.
    for value in
        ["0", "1", "2", "false", "true", "$PWD/no/such/dir", "relative", "9", "af_unix:rel", "af_unix:$PWD/none"]
    {
        for debug in ["0", "1"] {
            let [theirs, ours] = ["theirs", "ours"].map(|side| {
                let mut o = pair.run(side, &args, &[(var, value), ("GIT_TRACE2_DST_DEBUG", debug)], "");
                let (json, other): (Vec<&str>, Vec<&str>) = o.err.lines().partition(|l| l.starts_with('{'));
                o.err = scrub(&json.join("\n")) + &other.join("\n");
                o
            });
            assert!(theirs == ours, "{value} {debug}\n{}\n{}", show(&theirs), show(&ours));
        }
    }
    // A directory gets one file per process, up to trace2.maxFiles, which
    // counts "." and ".." as well.
    pair.file(".gitconfig", "[trace2]\n\tmaxFiles = 5\n", 0o644);
    for side in ["theirs", "ours"] {
        let traces = pair.root.join(side).join("traces");
        std::fs::create_dir(&traces).unwrap();
        for _ in 0..5 {
            pair.run(side, &args, &[(var, "$PWD/traces")], "");
        }
        let mut names: Vec<String> =
            std::fs::read_dir(&traces).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names.len(), 4, "{side} {names:?}");
        assert_eq!(names[3], "git-trace2-discard", "{side}");
        let discard = std::fs::read_to_string(traces.join(&names[3])).unwrap();
        assert!(discard.contains("\"event\":\"too_many_files\""), "{side}: {discard}");
        let kept = std::fs::read_to_string(traces.join(&names[0])).unwrap();
        assert!(kept.contains(&format!("\"sid\":\"{}\"", names[0])), "{side}: {kept}");
    }
}

#[test]
fn trace2_unix_sockets() {
    use std::io::Read as _;
    let Some(pair) = Pair::new("sock") else { return };
    // Socket paths are short.
    let path = std::env::temp_dir().join(format!("t2s-{}", std::process::id()));
    let value = path.to_str().unwrap();
    let mut seen = Vec::new();
    for side in ["theirs", "ours"] {
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = String::new();
            listener.accept().unwrap().0.read_to_string(&mut s).unwrap();
            s
        });
        let args = ["trace2", "003error", "x"];
        let env = [("GIT_TRACE2_EVENT", &*format!("af_unix:stream:{value}")), ("GIT_TRACE2_DST_DEBUG", "1")];
        pair.run(side, &args, &env, "");
        seen.push(scrub_event(&server.join().unwrap().replace(pair.root.join(side).to_str().unwrap(), "<PWD>")));
        std::fs::remove_file(&path).unwrap();
        let socket = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
        socket.set_nonblocking(true).unwrap();
        pair.run(side, &args, &[("GIT_TRACE2_EVENT", &format!("af_unix:{value}"))], "");
        let mut packets = String::new();
        let mut buf = [0; 8192];
        while let Ok(n) = socket.recv(&mut buf) {
            packets += std::str::from_utf8(&buf[..n]).unwrap();
        }
        seen.push(scrub_event(&packets.replace(pair.root.join(side).to_str().unwrap(), "<PWD>")));
        std::fs::remove_file(&path).unwrap();
    }
    assert!(seen[0].contains("\"event\":\"atexit\""));
    assert_eq!(seen[0], seen[2]);
    assert_eq!(seen[1], seen[3]);
}

/// The inputs of t0500-progress-display.sh.
#[test]
fn progress() {
    let Some(pair) = Pair::new("progress") else { return };
    let script = std::fs::read_to_string(pair.upstream.join("t/t0500-progress-display.sh")).unwrap();
    let mut inputs = Vec::new();
    let mut lines = script.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("cat >in <<") {
            let body = lines.by_ref().take_while(|l| l.trim_start_matches('\t') != "EOF");
            inputs.push(body.map(|l| l.trim_start_matches('\t').to_owned() + "\n").collect::<String>());
        }
    }
    assert!(inputs.len() >= 10, "{}", inputs.len());
    for input in &inputs {
        let o = pair.compare(&["progress"], &[("GIT_TRACE2_EVENT", "$PWD/trace")], input, scrub_event);
        assert_eq!(o.code, Some(0));
        pair.compare(&["progress"], &[("COLUMNS", "40")], input, scrub_normal);
    }
}

/// t0061-run-command.sh
#[test]
fn run_command() {
    let Some(pair) = Pair::new("run") else { return };
    pair.file("hello.sh", "#!/bin/sh\necho hi\n", 0o755);
    pair.file("hello", "echo no interpreter line\n", 0o755);
    pair.file("not-exec.sh", "#!/bin/sh\necho hi\n", 0o644);
    pair.file(
        "stdin-script",
        "#!/bin/sh\necho listening for stdin:\nwhile read line; do echo \"$line\"; done\n",
        0o755,
    );
    let hello = ["sh", "-c", "printf \"%s\\n%s\\n\" Hello World"];
    let mut cases: Vec<Vec<&str>> = [
        &["start-command-ENOENT", "./does-not-exist"][..],
        &["start-command-ENOENT", "does-not-exist"],
        &["run-command", "./hello.sh"],
        &["run-command", "./hello"],
        &["run-command", "./not-exec.sh"],
        &["run-command", "hello"],
        &["run-command", "sh", "-c", "exit 7"],
        &["run-command", "sh", "-c", "kill -INT $$"],
        &["run-command", "sh", "-c", "kill -PIPE $$"],
        &["run-command-stdin", "2", "./stdin-script"],
        &["run-command-stdin", "1", "true"],
        &["run-command-abort", "3", "false"],
        &["run-command-no-jobs", "3", "true"],
        &["--ungroup", "run-command-no-jobs", "3", "true"],
        &["run-command-parallel", "2", "./does-not-exist"],
        &["nonsense", "2", "x"],
    ]
    .iter()
    .map(|c| c.to_vec())
    .collect();
    for jobs in ["1", "3", "4", "5"] {
        cases.push([&["run-command-parallel", jobs][..], &hello].concat());
        cases.push([&["--ungroup", "run-command-parallel", jobs][..], &["true"]].concat());
    }
    for case in &cases {
        let mut args = vec!["run-command"];
        args.extend(case);
        pair.compare(&args, &[], "", scrub_normal);
    }
    for env in [
        &["env", "abc=1", "env", "def=2"][..],
        &["env", "abc", "env", "abc=1", "env", "abc=2"],
        &["env", "abc", "env", "def=1"],
        &["env", "non-exist", "env", "def=1"],
        &["env", "abc", "env", "xyz", "env", "abc=3"],
        &["env", "abc=2", "env", "abc"],
        &["env", "sp ace=a b'c"],
    ] {
        let mut args = vec!["run-command"];
        args.extend(env);
        args.extend(["run-command", "true"]);
        let env = [("GIT_TRACE", "1"), ("GIT_TRACE_BARE", "1"), ("abc", "1"), ("xyz", "2")];
        pair.compare(&args, &env, "", scrub_normal);
    }
}

/// Follows t1800-hook.sh.
#[test]
fn hooks() {
    let Some(mut pair) = Pair::new("hooks") else { return };
    for side in ["theirs", "ours"] {
        let init = ["git", "init", "-q", "--template=", "repo"];
        assert_eq!(pair.run(side, &init, &[("GIT_CONFIG_GLOBAL", "/dev/null")], "").code, Some(0));
    }
    let print = "#!/bin/sh\necho \"out $1 $2\"\necho err >&2\nexit 3\n";
    pair.file("repo/.git/hooks/test-hook", print, 0o755);
    pair.file("repo/.git/hooks/pre-push", print, 0o755);
    pair.file("repo/.git/hooks/commit-msg", print, 0o644);
    pair.file("repo/.git/hooks/bad-shebang", "#!/no/such/interpreter\n", 0o755);
    pair.file("repo/.git/hooks/post-commit", "#!/bin/sh\ncat\n", 0o755);
    pair.file("repo/my-hooks/test-hook", "#!/bin/sh\necho mine; pwd\n", 0o755);
    pair.file("repo/input", "1\n2\n3\n", 0o644);
    pair.file(".gitconfig", "[hook \"global\"]\n\tevent = pre-push\n\tevent = other\n\tcommand = echo global\n", 0o644);
    let base = "[hook \"a\"]\n\tevent = test-hook\n\tevent = pre-push\n\tcommand = echo a\n\
                [hook \"b\"]\n\tevent = test-hook\n\tevent = post-commit\n\tcommand = cat; echo b $1; false #\n";
    let configs = [
        "",
        "[core]\n\thooksPath = my-hooks\n",
        "[advice]\n\tignoredHook = false\n",
        "[hook]\n\tjobs = 2\n",
        "[hook]\n\tjobs = 2\n[hook \"a\"]\n\tparallel\n[hook \"b\"]\n\tparallel = true\n[hook \"global\"]\n\tparallel = 1\n",
        "[hook]\n\tjobs = -1\n",
        "[hook]\n\tjobs = -2\n",
        "[hook]\n\tjobs = many\n",
        "[hook]\n\tjobs\n",
        "[hook \"test-hook\"]\n\tjobs = 1\n[hook]\n\tjobs = 3\n",
        "[hook \"test-hook\"]\n\tjobs = -5\n",
        "[hook \"a\"]\n\tjobs = 3\n",
        "[hook \"a\"]\n\tenabled = false\n",
        "[hook \"a\"]\n\tenabled = false\n\tenabled\n",
        "[hook \"test-hook\"]\n\tenabled = false\n",
        "[hook \"pre-push\"]\n\tenabled = false\n",
        "[hook \"pre-push\"]\n\tenabled = maybe\n",
        "[hook \"a\"]\n\tevent =\n",
        "[hook \"b\"]\n\tevent = test-hook\n[hook \"a\"]\n\tevent = test-hook\n",
        "[hook \"c\"]\n\tevent = test-hook\n",
        "[hook \"c\"]\n\tevent = test-hook\n\tenabled = false\n",
        "[hook \"c\"]\n\tevent\n",
        "[hook \"c\"]\n\tcommand\n",
        "[hook \"pre-push\"]\n\tevent = pre-push\n\tcommand = true\n",
        "[hook \"strange\"]\n\tevent = strange\n\tcommand = echo strange\n",
    ];
    let mut commands: Vec<Vec<&str>> = Vec::new();
    for name in ["test-hook", "pre-push", "commit-msg", "post-commit", "bad-shebang", "strange", "none"] {
        commands.push(vec!["list", "--allow-unknown-hook-name", "--show-scope", name]);
        commands.push(vec!["run", "--allow-unknown-hook-name", name, "--", "x", "y z"]);
        commands.push(vec!["run", "--allow-unknown-hook-name", "--jobs=1", "--to-stdin=input", name]);
    }
    commands.push(vec!["run", "--jobs=2", "pre-push"]);
    commands.push(vec!["run", "test-hook"]);
    commands.push(vec!["run", "--ignore-missing", "post-merge"]);
    for (i, config) in configs.iter().enumerate() {
        let config = format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n{base}{config}");
        pair.file("repo/.git/config", &config, 0o644);
        // Every command runs with the first configurations, a few with the rest.
        let relevant = |c: &&Vec<&str>| {
            let hook = c.iter().any(|a| ["test-hook", "pre-push", "strange"].contains(a));
            i < 3 || hook && !c.contains(&"--to-stdin=input")
        };
        for command in commands.iter().filter(relevant) {
            pair.unordered = config.contains("jobs = ") || command.contains(&"--jobs=2");
            let [theirs, ours] =
                [&["git", "-C", "repo", "hook"][..], &["-C", "repo", "hook"]].map(|p| [p, command].concat());
            pair.compare_with(&theirs, &ours, &[], "", scrub_normal);
        }
    }
    for command in [["list", "pre-push"], ["run", "pre-push"], ["run", "post-merge"]] {
        pair.compare_with(
            &[&["git", "hook"][..], &command].concat(),
            &[&["hook"][..], &command].concat(),
            &[],
            "",
            scrub_normal,
        );
    }
}

/// Each server answers the clients of both sides.
#[test]
fn simple_ipc() {
    let Some(pair) = Pair::new("ipc") else { return };
    let same = |args: &[&str]| pair.compare(&[&["simple-ipc"], args].concat(), &[], "", |s| s.to_owned());
    // The other side's server is at a path that takes chdir() to reach.
    let far = format!("{}/ipc", ["../theirs", &"d".repeat(120)].join("/"));
    let (far_theirs, far_ours) = (format!("--name={far}"), format!("--name={}", far.replace("theirs", "ours")));
    for side in ["theirs", "ours"] {
        std::fs::create_dir(pair.root.join(side).join("d".repeat(120))).unwrap();
    }
    assert_eq!(same(&["is-active"]).code, Some(1));
    assert_eq!(same(&["send", "--token=ping"]).code, Some(1));
    assert_eq!(same(&["start-daemon", "--threads=4"]).code, Some(0));
    assert_eq!(same(&["is-active"]).code, Some(0));
    assert_eq!(same(&["run-daemon"]).code, Some(1));
    assert_eq!(pair.run("theirs", &["simple-ipc", "start-daemon", &far_theirs], &[], "").code, Some(0));
    assert_eq!(pair.run("ours", &["simple-ipc", "start-daemon", &far_ours], &[], "").code, Some(0));
    for command in ["ping", "big", "chunk", "other"] {
        let token = format!("--token={command}");
        let answer = same(&["send", &token]);
        assert_eq!(answer.code, Some(0));
        for name in [&far_theirs, &far_ours] {
            assert_eq!(same(&["send", &token, name]).out, answer.out);
        }
    }
    same(&["sendbytes", "--bytecount=100000", "--byte=A"]);
    for (side, name) in [("theirs", "--name=../ours/ipc-test"), ("ours", "--name=../theirs/ipc-test")] {
        let args = ["simple-ipc", "multiple", name, "--threads=7", "--bytecount=19", "--batchsize=13"];
        let out = pair.run(side, &args, &[], "");
        assert!(out.out.ends_with("client (good 91) (join 0), (errors 0)\n"), "{}", show(&out));
        assert_eq!(out.out.lines().filter(|l| l.starts_with("sent:C") && l.contains(" rcvd:C")).count(), 13);
    }
    assert_eq!(same(&["stop-daemon"]).code, Some(0));
    for (side, name) in [("theirs", &far_ours), ("ours", &far_theirs)] {
        assert_eq!(pair.run(side, &["simple-ipc", "stop-daemon", name], &[], "").code, Some(0));
        assert_eq!(same(&["is-active", name]).code, Some(1));
    }
    assert_eq!(same(&["is-active"]).code, Some(1));
    pair.file("ipc-test", "a file is in the way", 0o644);
    same(&["is-active"]);
}

#[test]
fn column_filter() {
    let Some(pair) = Pair::new("column") else { return };
    let lines: String = (0..30).map(|i| format!("{}\n", "word".repeat(i % 5 + 1))).collect();
    for (args, options) in [
        (["16", "0", "", "0"], &["--raw-mode=16", "--padding=1"][..]),
        (["17", "60", "> ", "2"], &["--raw-mode=17", "--width=60", "--indent=> ", "--padding=2"]),
        (["144", "50", "", "1"], &["--raw-mode=144", "--width=50", "--padding=1"]),
    ] {
        let expected = pair.run("theirs", &[&["git", "column"], options].concat(), &[("COLUMNS", "70")], &lines);
        let ours = pair.run("ours", &[&["column-filter"][..], &args].concat(), &[("COLUMNS", "70")], &lines);
        assert_eq!(ours.out, format!("before\n{}after 0 -1 0 -1\n", expected.out));
    }
}

fn pkt(line: &str) -> String {
    format!("{:04x}{line}", line.len() + 4)
}

#[test]
fn object_info() {
    let Some(pair) = Pair::new("object-info") else { return };
    pair.file("some file", "hello\n", 0o644);
    for side in ["theirs", "ours"] {
        for args in [&["init", "-q"][..], &["config", "transfer.advertiseobjectinfo", "true"], &["add", "some file"]] {
            assert_eq!(pair.run(side, &[&["git"], args].concat(), &[], "").code, Some(0));
        }
    }
    let blob = "oid ce013625030ba8dba906f756967f9e9ca394464a";
    let missing = "oid ce013625030ba8dba906f756967f9e9ca394464b";
    for args in [
        &["size", "type", blob, missing][..],
        &["type\n", blob],
        &["size\n", blob, blob],
        &["size"],
        &[blob],
        &[],
        &["size", "oid ce0136", "bogus", "oid", blob],
        &["size", &format!("{blob} trailing")],
        &["size", "EOF"],
    ] {
        let lines: String =
            args.iter().map(|a| if *a == "EOF" { "0001".into() } else { pkt(a) }).collect::<String>() + "0000";
        let input = [&pkt("command=object-info"), &pkt("object-format=sha1"), "0001", &lines].concat();
        pair.compare_with(&["serve-v2", "--stateless-rpc"], &["object-info"], &[], &input, scrub_normal);
    }
}

#[test]
fn protocol_version() {
    let Some(pair) = Pair::new("protocol") else { return };
    for (value, version) in [("", 0), ("version=1", 1), ("a:version=2:version=1:version=7", 2), ("version=3", 0)] {
        let ours = pair.run("ours", &["protocol-version"], &[("GIT_PROTOCOL", value)], "");
        assert_eq!(ours.out, format!("{version}\n"));
    }
}

/// rev-list is always upstream's here; `git fetch` shows how it should be run.
#[test]
fn check_connected() {
    let Some(pair) = Pair::new("connected") else { return };
    let git = |args: &[&str], env: &[(&str, &str)]| {
        let o = pair.run("ours", &[&["git"], args].concat(), env, "");
        assert_eq!(o.code, Some(0), "{}", show(&o));
        o
    };
    let ident = [
        ("GIT_AUTHOR_NAME", "A"),
        ("GIT_AUTHOR_EMAIL", "a@example.com"),
        ("GIT_COMMITTER_NAME", "C"),
        ("GIT_COMMITTER_EMAIL", "c@example.com"),
    ];
    git(&["init", "-q", "src"], &[]);
    git(&["init", "-q", "dst"], &[]);
    git(&["-C", "src", "commit", "-q", "--allow-empty", "-m", "one"], &ident);
    let one = git(&["-C", "src", "rev-parse", "HEAD"], &[]).out;
    let rev_list = |o: &Outcome| -> Vec<String> {
        let lines = scrub_normal(&o.trace);
        lines.lines().filter(|l| l.contains("run_command:") && l.contains("rev-list")).map(str::to_owned).collect()
    };

    let trace = [("GIT_TRACE", "$PWD/trace")];
    let check = |args: &[&str], names: &str| {
        let o = pair.run("ours", &[&["-C", "dst", "check-connected"], args].concat(), &trace, names);
        assert_eq!(o.code, Some(0), "{}", show(&o));
        let [line] = &rev_list(&o)[..] else { panic!("{}", show(&o)) };
        (o.out, o.err.lines().filter(|l| !l.starts_with("trace:")).collect::<String>(), line.clone())
    };
    let missing = check(&[], &one);
    assert_eq!(missing.0, "1\n");
    assert!(missing.1.contains("bad object"), "{}", missing.1);
    assert_eq!(check(&["--quiet"], &one).1, "");
    // Nothing to check.
    assert_eq!(pair.run("ours", &["-C", "dst", "check-connected"], &[], "").out, "0\n");

    for (config, args, options) in [
        ("full", &[][..], &["--hidden=fetch"][..]),
        ("AUTO=1k", &[], &["--hidden=fetch"]),
        ("incremental", &[], &["--hidden=fetch"]),
        ("nonsense", &[], &["--hidden=fetch"]),
        ("incremental", &["--depth=1"], &["--deepen"]),
    ] {
        git(&["-C", "dst", "config", "transfer.connectivityCheck", config], &[]);
        let fetch = [&["-C", "dst", "fetch", "-q", "file://$PWD/src"], args].concat();
        let theirs = rev_list(&git(&fetch, &trace));
        let ours = check(options, &one);
        assert_eq!(ours.0, "0\n");
        let ours = ours.2.split_once("rev-list").unwrap().1.to_owned();
        assert!(theirs.iter().any(|l| l.ends_with(&ours)), "{config}: {ours}\n{theirs:#?}");
    }
}
