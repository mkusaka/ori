//! Compares `git imap-send` with upstream's. Both talk to a server in this
//! process, through libcurl or a tunnel, or directly in programs with OpenSSL.
//! Upstream is a test observer only.
//!
//! On macOS, `--features openssl` needs an upstream that is built with
//! `NO_APPLE_COMMON_CRYPTO=1` in `.work/upstream-openssl`.

#[path = "../../ori/tests/programs/mod.rs"]
mod programs;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// Whether the programs know TLS themselves.
const OPENSSL: bool = cfg!(any(target_os = "linux", feature = "openssl"));

fn upstream() -> Option<PathBuf> {
    let name = if OPENSSL && !cfg!(target_os = "linux") { "upstream-openssl" } else { "upstream" };
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join(name)],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work").join(name)).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git-imap-send").is_file());
    if found.is_none() {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream git-imap-send found; set ORI_WORK");
    }
    found
}

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN AUTH=CRAM-MD5 AUTH=XOAUTH2 AUTH=OAUTHBEARER] hello";

/// What the server says to commands that start like this, with `$T` for the
/// tag; an empty name is the greeting. The first answer that fits is taken, and
/// "close" ends the connection. After "refuse:", the server does not ask for the
/// literal of the command. The name "tls" stands for the certificate of a
/// server that starts with TLS, and one that agrees to STARTTLS needs "cert".
/// With "rejected", there is no log, because the client may hang up at any time.
type Answers<'a> = &'a [(&'a str, &'a str)];

fn openssl() -> Command {
    let ours = Path::new("/opt/homebrew/opt/openssl@3/bin/openssl");
    Command::new(if ours.is_file() { ours } else { Path::new("openssl") })
}

type Connection = (BufReader<Box<dyn Read>>, Box<dyn Write>, Option<Child>);

/// Puts `openssl s_server` between us and the client.
fn secure(client: TcpStream, cert: &str) -> std::io::Result<Connection> {
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut cmd = openssl();
    cmd.args(["s_server", "-quiet", "-naccept", "1", "-accept", &format!("127.0.0.1:{port}"), "-cert", cert]);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut tries = 0;
    let server = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(server) => break server,
            Err(e) if tries == 600 => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        tries += 1;
    };
    for (mut from, mut to) in [(client.try_clone()?, server.try_clone()?), (server, client)] {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
        });
    }
    let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    Ok((BufReader::new(Box::new(stdout)), Box::new(stdin), Some(child)))
}

fn converse(client: TcpStream, answers: &[(String, String)]) -> std::io::Result<String> {
    client.set_read_timeout(Some(Duration::from_secs(60)))?;
    let file = |name: &str| answers.iter().find(|(key, _)| key == name).map(|(_, file)| file);
    let plain = |client: &TcpStream| -> std::io::Result<Connection> {
        Ok((BufReader::new(Box::new(client.try_clone()?)), Box::new(client.try_clone()?), None))
    };
    let (mut input, mut stream, mut tls) = match file("tls") {
        Some(cert) => secure(client.try_clone()?, cert)?,
        None => plain(&client)?,
    };
    let mut log = String::new();
    let answer = |command: &str| {
        let found =
            answers.iter().find(|(start, _)| command.starts_with(start) && start.is_empty() == command.is_empty());
        found.map(|(_, answer)| answer.clone())
    };
    let greeting = answer("").unwrap_or_else(|| GREETING.to_owned());
    if greeting == "close" {
        // Newer versions of libcurl tell this from a failure to connect.
        std::thread::sleep(Duration::from_millis(200));
        if let Some(mut child) = tls {
            child.kill()?;
            child.wait()?;
        }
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
            if let Some(child) = &mut tls {
                child.kill()?;
            }
            break;
        }
        let answer = answer.trim_start_matches("refuse:").replace("$T", tag);
        stream.write_all(format!("{answer}\r\n").as_bytes())?;
        if command == "LOGOUT" {
            break;
        }
        if let (Some(cert), "STARTTLS") = (file("cert"), command) {
            if answer.ends_with("OK go") {
                (input, stream, tls) = secure(client.try_clone()?, cert)?;
            }
        } else if command.starts_with("AUTHENTICATE") && answer.starts_with('+') {
            // The answer to the last request ends the exchange.
            for more in answer.split("\r\n") {
                assert!(more.starts_with('+'), "{more}");
                input.read_until(b'\n', &mut line)?;
                log += &String::from_utf8_lossy(&line);
                line.clear();
            }
            stream.write_all(format!("{tag} OK in\r\n").as_bytes())?;
        }
    }
    if let Some(mut child) = tls {
        // Ends with the connection.
        child.wait()?;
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
        programs::check_others(&self.root.join("another-git"));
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
        std::fs::write(root.join("tunnel.pl"), TUNNEL).unwrap();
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
                let log = if scenario.iter().any(|(name, _)| name == "rejected") { String::new() } else { log };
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
        let others = self.root.join("another-git");
        let others = programs::refuse_others(&others).display();
        cmd.env("PATH", format!("{}:{others}:/usr/bin:/bin", self.upstream.display()))
            .env("GIT_EXEC_PATH", &self.upstream);
        cmd.env("SSL_CERT_FILE", self.root.join("trusted.pem"));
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

/// Ends when the server hangs up. Not every `nc` does.
const TUNNEL: &str = r#"use strict; use IO::Select; use IO::Socket::INET;
my $server = IO::Socket::INET->new("127.0.0.1:$ARGV[0]") or exit 1;
my $all = IO::Select->new($server, \*STDIN);
while (1) {
	for my $from ($all->can_read) {
		my $count = sysread $from, my $data, 65536;
		if ($count) {
			syswrite $from == $server ? \*STDOUT : $server, $data;
		} elsif ($from == $server) {
			exit 0;
		} else {
			$all->remove($from);
			shutdown $server, 1;
		}
	}
}
"#;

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
    let tunnel = [&LOGIN[..], &["tunnel = perl tunnel.pl $PORT"]].concat();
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
    let tunnel = [&LOGIN[..], &["tunnel = perl tunnel.pl $PORT"]].concat();
    let sent = test.compare(&tunnel, &[], MESSAGE, &[]);
    assert!(sent.contains("code Some(0)") && sent.contains("Subject: [PATCH]"), "{sent}");
    test.compare(&tunnel, &["-v", "--draft"], &MESSAGE.repeat(3), &[]);
    test.compare(&tunnel, &["-q", "-q"], MESSAGE, &[]);
    test.compare(&with(&tunnel, "preformattedhtml = true"), &["-q"], &MESSAGE.repeat(2), &[]);
    // Programs with OpenSSL would start TLS.
    let greeting = if OPENSSL { "* OK [CAPABILITY LITERAL+] x" } else { "* OK [CAPABILITY LITERAL+ STARTTLS] x" };
    test.compare(&tunnel, &["-v", "--no-curl"], MESSAGE, &[("", greeting)]);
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

/// Directly to the server, which only programs with OpenSSL can.
#[test]
fn without_libcurl() {
    if !OPENSSL {
        eprintln!("SKIPPED: this build has no OpenSSL");
        return;
    }
    let Some(test) = Test::new("direct") else { return };
    let host = [&LOGIN[..], &["host = localhost", "port = $PORT"]].concat();
    let direct = |config: &[&str], args: &[&str], answers: Answers<'_>| {
        test.compare(config, &[&["--no-curl"], args].concat(), MESSAGE, answers)
    };
    let sent = direct(&host, &[], &[]);
    assert!(sent.contains("code Some(0)") && sent.contains("Resolving localhost... OK"), "{sent}");
    assert!(sent.contains("Subject: [PATCH]") && sent.contains("sent in the clear"), "{sent}");
    direct(&host, &["-v"], &[("", "* PREAUTH hello")]);
    direct(&host, &["--list"], &[("LIST", "* LIST () \"/\" INBOX\r\n$T OK done")]);
    direct(&host, &[], &[("", "close")]);
    direct(&[&LOGIN[..], &["host = localhost", "port = 1"]].concat(), &[], &[]);
    direct(&[&LOGIN[..], &["host = none.invalid"]].concat(), &[], &[]);

    // authentication
    for method in ["PLAIN", "CRAM-MD5", "XOAUTH2", "OAUTHBEARER", "NONE"] {
        let method = format!("authMethod = {method}");
        let config = with(&host, &method);
        for answer in [
            "$T NO no",
            "$T OK at once",
            "+",
            "+ PDE4OTYuNjk3MTcwOTUyQHBvc3RvZmZpY2UucmVzdG9uLm1jaS5uZXQ+",
            "+ YWI=",
            "+ YQ==",
            "+ YWJj\r\n+ ZGVm",
            "+ ?",
            "+ YWJ",
        ] {
            direct(&config, &["-v"], &[("AUTHENTICATE", answer)]);
        }
        direct(&config, &[], &[("", "* OK [CAPABILITY X] x")]);
    }

    if openssl().arg("version").output().is_err() {
        eprintln!("SKIPPED: TLS needs the program openssl");
        return;
    }
    // certificates: name, common name, alternative names
    let certs = [
        ("good", "/CN=other", "DNS:x.example.com,DNS:LocalHost"),
        ("common", "/CN=localhost", "DNS:other"),
        ("wildcard", "/CN=*.localhost", "DNS:*.localhost"),
        ("address", "/CN=other", "IP:127.0.0.1,email:localhost"),
        ("nameless", "/O=nobody", "DNS:other"),
    ];
    let path = |name: &str| test.root.join(format!("{name}.pem")).into_os_string().into_string().unwrap();
    let mut trusted = Vec::new();
    for (name, subject, names) in certs {
        let mut cmd = openssl();
        cmd.args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", subject, "-addext"]);
        cmd.args([&format!("subjectAltName={names}"), "-keyout", &path("key"), "-out", &path("cert")]);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let cert = std::fs::read(path("cert")).unwrap();
        std::fs::write(path(name), [std::fs::read(path("key")).unwrap(), cert.clone()].concat()).unwrap();
        trusted.extend(cert);
    }
    let imaps = [&LOGIN[..], &["host = imaps://localhost", "port = $PORT"]].concat();
    let starttls = "* OK [CAPABILITY IMAP4rev1 STARTTLS AUTH=CRAM-MD5] hello";
    let challenge = ("AUTHENTICATE", "+ YWJj");
    for trust in [false, true] {
        std::fs::write(path("trusted"), if trust { &trusted[..] } else { b"" }).unwrap();
        for (name, ..) in certs {
            let cert = path(name);
            for verify in ["sslverify = true", "sslverify = false"] {
                let ok = verify.ends_with("false") || (trust && matches!(name, "good" | "common"));
                let end = if ok { ("", "") } else { ("rejected", "") };
                let answers = [("tls", &cert[..]), ("", GREETING), end];
                let sent = direct(&with(&imaps, verify), &[], &answers);
                assert_eq!(sent.contains("code Some(0)"), ok, "{sent}");
                assert!(!sent.contains("sent in the clear"), "{sent}");
                let answers = [("", starttls), ("STARTTLS", "$T OK go"), ("cert", &cert), challenge, end];
                let sent = direct(&with(&host, verify), &["-v"], &answers);
                assert_eq!(sent.contains("code Some(0)"), ok, "{sent}");
            }
        }
    }
    let good = path("good");
    let answers = [("", starttls), ("STARTTLS", "$T OK go"), ("cert", &good[..]), challenge];
    direct(
        &with(&host, "authmethod = CRAM-MD5"),
        &["-v"],
        &[&[("CAPABILITY", "* CAPABILITY AUTH=CRAM-MD5\r\n$T OK")], &answers[..]].concat(),
    );
    direct(&host, &[], &[("", starttls), ("STARTTLS", "$T NO never")]);
    direct(&host, &[], &[("", starttls), ("STARTTLS", "close")]);
    // no TLS where it is expected
    direct(&imaps, &[], &[("rejected", "")]);
    for command in ["", "LOGIN", "EXAMINE", "APPEND", "LOGOUT"] {
        direct(&imaps, &[], &[("tls", &good), (command, "close")]);
    }
    // TLS through a tunnel
    let tunnel = with(&LOGIN, "tunnel = perl tunnel.pl $PORT");
    direct(&with(&tunnel, "host = localhost"), &[], &answers);
    // longer than a name that TLS can send
    direct(&with(&tunnel, &format!("host = {}", "x".repeat(300))), &[], &answers);
    direct(&tunnel, &[], &answers);
}
