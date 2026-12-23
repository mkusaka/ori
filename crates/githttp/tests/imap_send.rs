//! Compares `git imap-send` with upstream's. Both talk to a server in this
//! process, through libcurl or a tunnel. Upstream is a test observer only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git-imap-send").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream git-imap-send found; set ORI_WORK");
    }
    found
}

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN AUTH=CRAM-MD5 AUTH=XOAUTH2 AUTH=OAUTHBEARER] hello";

/// What the server says to commands that start like this, with `$T` for the
/// tag; an empty name is the greeting. The first answer that fits is taken, and
/// "close" ends the connection. After "refuse:", the server does not ask for the
/// literal of the command.
type Answers<'a> = &'a [(&'a str, &'a str)];

fn converse(stream: TcpStream, answers: &[(String, String)]) -> std::io::Result<String> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut input = BufReader::new(stream.try_clone()?);
    let mut stream = stream;
    let mut log = String::new();
    let answer = |command: &str| {
        let found =
            answers.iter().find(|(start, _)| command.starts_with(start) && start.is_empty() == command.is_empty());
        found.map(|(_, answer)| answer.clone())
    };
    let greeting = answer("").unwrap_or_else(|| GREETING.to_owned());
    if greeting == "close" {
        return Ok(log);
    }
    stream.write_all(format!("{greeting}\r\n").as_bytes())?;
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).unwrap_or(0) > 0 {
        let text = String::from_utf8_lossy(&line).into_owned();
        line.clear();
        log += &text;
        let Some((tag, command)) = text.trim_end().split_once(' ') else { continue };
        let answer = answer(command);
        if let Some((_, size)) = command.strip_suffix('}').and_then(|c| c.rsplit_once('{')) {
            let refused = answer.as_deref().is_some_and(|a| a.starts_with("refuse:"));
            if !size.ends_with('+') && !refused {
                stream.write_all(b"+ go ahead\r\n")?;
            }
            if !refused {
                let mut data = vec![0; size.trim_end_matches('+').parse::<usize>().unwrap() + 2];
                input.read_exact(&mut data)?;
                log += &String::from_utf8_lossy(&data);
            }
        }
        let answer = answer.unwrap_or_else(|| "$T OK done".to_owned());
        if answer.trim_start_matches("refuse:") == "close" {
            break;
        }
        let answer = answer.trim_start_matches("refuse:").replace("$T", tag);
        stream.write_all(format!("{answer}\r\n").as_bytes())?;
        if command == "LOGOUT" {
            break;
        }
    }
    Ok(log)
}

type Scenario = Vec<(String, String)>;

struct Test {
    root: PathBuf,
    upstream: PathBuf,
    port: u16,
    scenarios: Sender<Scenario>,
    logs: Receiver<String>,
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const MESSAGE: &str = "From 1234567890 Mon Sep 17 00:00:00 2001\nFrom: A <a@example.com>\nDate: Mon, 1 Jan 2024 00:00:00 +0000\n\
                       Subject: [PATCH] <one> & \"two\"\n\nbody\nFrom here to there\n\n a <b> & c\n-- \n2.0\n\n";

impl Test {
    fn new(name: &str) -> Option<Test> {
        let upstream = upstream()?;
        let root = std::env::temp_dir().join(format!("imap-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (scenarios, next) = channel::<Scenario>();
        let (send, logs) = channel();
        std::thread::spawn(move || {
            let mut scenario = Vec::new();
            for stream in listener.incoming() {
                while let Ok(newer) = next.try_recv() {
                    scenario = newer;
                }
                let log = converse(stream.unwrap(), &scenario).unwrap_or_else(|e| format!("{:?}\n", e.kind()));
                if send.send(log).is_err() {
                    break;
                }
            }
        });
        Some(Test { root: root.canonicalize().unwrap(), upstream, port, scenarios, logs })
    }

    fn run(&self, program: &Path, config: &[&str], args: &[&str], input: &str, answers: Answers<'_>) -> String {
        while self.logs.try_recv().is_ok() {}
        self.scenarios.send(answers.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()).unwrap();
        let fill = |s: &str| s.replace("$PORT", &self.port.to_string());
        let config: String = config.iter().map(|c| fill(c) + "\n").collect();
        std::fs::write(self.root.join(".gitconfig"), format!("[imap]\n{config}")).unwrap();
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root).env_clear().env("HOME", &self.root).env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("PATH", format!("{}:/usr/bin:/bin", self.upstream.display())).env("GIT_EXEC_PATH", &self.upstream);
        cmd.env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0").env("GIT_CEILING_DIRECTORIES", &self.root);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        // libcurl leaves without saying goodbye.
        let log = self.logs.recv_timeout(Duration::from_millis(500)).unwrap_or_else(|_| "no connection".to_owned());
        format!(
            "code {:?}\nstdout:\n{}\nstderr:\n{}\nserver:\n{log}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    #[track_caller]
    fn compare(&self, config: &[&str], args: &[&str], input: &str, answers: Answers<'_>) -> String {
        let theirs = self.run(&self.upstream.join("git-imap-send"), config, args, input, answers);
        let ours = self.run(Path::new(env!("CARGO_BIN_EXE_git-imap-send")), config, args, input, answers);
        assert!(theirs == ours, "{config:?} {args:?} {answers:?}\n=== upstream\n{theirs}\n=== ours\n{ours}");
        ours
    }
}

const LOGIN: [&str; 3] = ["folder = Dra ft/s", "user = me", "pass = \"se cret\""];

#[test]
fn arguments_and_input() {
    let Some(test) = Test::new("arguments") else { return };
    let host = ["host = imap://127.0.0.1", "port = $PORT", "user = u", "pass = p"];
    test.compare(&[], &[], MESSAGE, &[]);
    test.compare(&host, &[], MESSAGE, &[]);
    test.compare(&host, &["-h"], "", &[]);
    test.compare(&host, &["extra"], "", &[]);
    test.compare(&host, &["--unknown"], "", &[]);
    test.compare(&["host"], &[], "", &[]);
    test.compare(&["folder"], &[], "", &[]);
    test.compare(&["port = x"], &[], "", &[]);
    test.compare(&["sslverify = x"], &[], "", &[]);
    for input in ["", "x", "From", "From x\n", "hello\n\nworld\n", &MESSAGE.replace("Date", "Dated")] {
        test.compare(&host, &["-f", "x"], input, &[]);
        test.compare(&host, &["-f", "x", "--no-curl"], input, &[]);
    }
}

#[test]
fn through_libcurl() {
    let Some(test) = Test::new("curl") else { return };
    let host = [&LOGIN[..], &["host = 127.0.0.1", "port = $PORT"]].concat();
    let sent = test.compare(&host, &[], MESSAGE, &[]);
    assert!(sent.contains("code Some(0)") && sent.contains("Subject: [PATCH]"), "{sent}");
    let two = format!("noise\n{MESSAGE}{MESSAGE}");
    test.compare(&host, &["-q"], &MESSAGE.repeat(2), &[]);
    test.compare(&host, &["--folder=INBOX"], &two, &[]);
    test.compare(&[&host[..], &["preformattedHTML"]].concat(), &["--draft"], &MESSAGE.repeat(2), &[]);
    test.compare(&host, &["--list"], "", &[("LIST", "* LIST () \"/\" INBOX\r\n* LIST () \"/\" \"a b\"\r\n$T OK done")]);
    test.compare(&host, &[], MESSAGE, &[("AUTHENTICATE", "$T NO wrong"), ("LOGIN", "$T NO wrong")]);
    test.compare(&host, &["--list"], MESSAGE, &[("", "* OK hi"), ("LOGIN", "$T NO wrong")]);
    test.compare(&host, &[], MESSAGE, &[("APPEND", "$T NO full")]);
    test.compare(&host, &[], MESSAGE, &[("", "close")]);
    for method in ["PLAIN", "CRAM-MD5", "XOAUTH2", "OAUTHBEARER", "NONE"] {
        test.compare(&[&host[..], &[&format!("authMethod = {method}")]].concat(), &[], MESSAGE, &[]);
    }
    // Credentials come from a helper, which gets to know how it went.
    let helper =
        "[credential]\nhelper = \"!f() { echo \\\"$1\\\" >&2; cat >&2; echo username=her; echo password=pw; }; f\"";
    let host = ["host = imap://127.0.0.1/", "port = $PORT", "folder = x", helper];
    test.compare(&host, &[], MESSAGE, &[]);
    test.compare(&host, &[], MESSAGE, &[("AUTHENTICATE", "$T NO wrong"), ("LOGIN", "$T NO wrong")]);
    test.compare(&["host = 127.0.0.1", "port = 1", "folder = x", helper], &[], MESSAGE, &[]);
}

fn with<'a>(config: &[&'a str], more: &'a str) -> Vec<&'a str> {
    [config, &[more]].concat()
}

/// Upstream's `issue_imap_cmd()` then waits without end for the answer.
#[test]
fn a_tunnel_that_ends_before_a_literal() {
    let Some(test) = Test::new("literal") else { return };
    let tunnel = [&LOGIN[..], &["tunnel = nc 127.0.0.1 $PORT"]].concat();
    let ours = test.run(
        Path::new(env!("CARGO_BIN_EXE_git-imap-send")),
        &tunnel,
        &[],
        &MESSAGE.repeat(2),
        &[("APPEND", "refuse:close")],
    );
    // Like upstream after any other failure to send a message.
    assert!(ours.contains("code Some(0)") && ours.matches("unexpected EOF").count() == 1, "{ours}");
}

#[test]
fn through_a_tunnel() {
    let Some(test) = Test::new("tunnel") else { return };
    let tunnel = [&LOGIN[..], &["tunnel = nc 127.0.0.1 $PORT"]].concat();
    let sent = test.compare(&tunnel, &[], MESSAGE, &[]);
    assert!(sent.contains("code Some(0)") && sent.contains("Subject: [PATCH]"), "{sent}");
    test.compare(&tunnel, &["-v", "--draft"], &MESSAGE.repeat(3), &[]);
    test.compare(&tunnel, &["-q", "-q"], MESSAGE, &[]);
    test.compare(&with(&tunnel, "preformattedhtml = true"), &["-q"], &MESSAGE.repeat(2), &[]);
    test.compare(&tunnel, &["-v", "--no-curl"], MESSAGE, &[("", "* OK [CAPABILITY LITERAL+ STARTTLS] x")]);
    test.compare(&tunnel, &["-v"], MESSAGE, &[("", "* PREAUTH hello")]);
    test.compare(
        &tunnel,
        &["-f", "a\"b"],
        MESSAGE,
        &[("", "* OK hello"), ("CAPABILITY", "* CAPABILITY LITERAL+\r\n$T OK x")],
    );
    for answer in ["$T NO x", "$T BAD x", "$T", "close"] {
        test.compare(&tunnel, &[], MESSAGE, &[("EXAMINE", answer)]);
        test.compare(&tunnel, &[], MESSAGE, &[("EXAMINE", "$T NO x"), ("CREATE", answer)]);
        test.compare(&tunnel, &[], MESSAGE, &[("LOGIN", answer)]);
        test.compare(&tunnel, &[], MESSAGE, &[("CAPABILITY", answer), ("", "* OK hello")]);
        test.compare(&tunnel, &[], &MESSAGE.repeat(2), &[("APPEND", answer)]);
        test.compare(&tunnel, &[], MESSAGE, &[("LOGOUT", answer)]);
        test.compare(&tunnel, &["--list"], MESSAGE, &[("LIST", answer)]);
    }
    test.compare(&tunnel, &[], &MESSAGE.repeat(2), &[("APPEND", "refuse:$T NO too large")]);
    test.compare(
        &tunnel,
        &["--list"],
        "",
        &[("LIST", "* LIST () \"/\" INBOX\r\n* LIST () \"/\" \"a b\"\r\n$T OK done")],
    );
    let long = format!("* OK {}", "x".repeat(2000));
    for greeting in [
        "close",
        "",
        " ",
        "*",
        "+ OK",
        "* BYE",
        "* OK [",
        "* OK []",
        "* OK [ALERT]  look",
        "* OK [CAPABILITY LOGINDISABLED]",
        &long,
    ] {
        test.compare(&tunnel, &[], MESSAGE, &[("", greeting)]);
    }
    for answer in [
        "",
        "*",
        "* x",
        "* 3 EXISTS",
        "* NAMESPACE ((\"\" \"/\")) NIL (x) more",
        "* NAMESPACE (",
        "* BYE [UIDNEXT 0]",
        "* NO [UIDNEXT 4] x",
        "* OK [UIDVALIDITY]",
        "* OK [UIDVALIDITY 1x]",
        "* OK [UIDVALIDITY 99999999999]",
        "* OK [UIDVALIDITY \"7\"]",
        "* OK [FLAGS",
        "* CAPABILITY LITERAL+",
        "+ what",
        "abc OK",
        "99 OK",
        "2147483648 OK",
    ] {
        test.compare(&tunnel, &["-v"], MESSAGE, &[("EXAMINE", &format!("{answer}\r\n$T OK [ALERT] fine"))]);
    }
    for method in ["PLAIN", "CRAM-MD5", "XOAUTH2", "OAUTHBEARER", "NONE"] {
        test.compare(&with(&tunnel, &format!("authmethod = {method}")), &[], MESSAGE, &[]);
        test.compare(&with(&tunnel, &format!("authmethod = {method}")), &[], MESSAGE, &[("", "* OK [CAPABILITY X] x")]);
    }
    test.compare(&[&LOGIN[..], &["tunnel = exit 3"]].concat(), &[], MESSAGE, &[]);
    test.compare(&[&LOGIN[..], &["host = name", "tunnel = /none/such"]].concat(), &[], MESSAGE, &[]);
}
