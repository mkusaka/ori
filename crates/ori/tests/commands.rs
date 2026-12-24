//! Runs the same commands with upstream git and with ours, and compares
//! output, exit code and the files they leave. Upstream is a test observer
//! only: tests are skipped with a message when it has not been built. It is
//! looked for in `$ORI_WORK/upstream`, and otherwise in `.work/upstream` below
//! any parent directory.

mod programs;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn upstream() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match std::env::var_os("ORI_WORK") {
        Some(work) => vec![Path::new(&work).join("upstream")],
        None => Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")).collect(),
    };
    let found = candidates.into_iter().find(|p| p.join("git").is_file());
    if found.is_none() {
        assert!(std::env::var_os("ORI_WORK").is_none(), "ORI_WORK is set, but has no upstream build");
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
    }
    found
}

/// A directory for each side, both seen as `<root>/dir` by the commands.
struct Pair {
    root: PathBuf,
    upstream: PathBuf,
}

#[derive(PartialEq, Debug)]
struct Outcome {
    code: Option<i32>,
    out: String,
    err: String,
    files: BTreeMap<String, String>,
}

impl Drop for Pair {
    fn drop(&mut self) {
        programs::check_others(&self.root.join("another-git"));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(data: &[u8]) -> String {
    data.escape_ascii().to_string().replace("\\n", "\n")
}

fn files(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = format!("{prefix}{}", e.file_name().display());
        if name == ".git" {
            continue;
        } else if e.file_type().unwrap().is_dir() {
            files(&e.path(), &format!("{name}/"), out);
        } else {
            let mode = e.metadata().unwrap().permissions().mode();
            out.insert(format!("{name} {mode:o}"), text(&std::fs::read(e.path()).unwrap_or_default()));
        }
    }
}

impl Pair {
    fn new(name: &str) -> Option<Pair> {
        let upstream = upstream()?;
        let root = std::env::temp_dir().join(format!("ori-{name}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let pair = Pair { root: root.canonicalize().unwrap(), upstream };
        for side in ["theirs", "ours"] {
            std::fs::create_dir_all(pair.root.join(side).join("dir")).unwrap();
            std::fs::create_dir(pair.root.join(side).join("bin")).unwrap();
        }
        programs::install(Path::new(env!("CARGO_BIN_EXE_git")), &pair.root.join("ours/bin"));
        symlink(pair.upstream.join("git"), pair.root.join("theirs/bin/git")).unwrap();
        pair.upstream_git(&["init", "-q", "."]);
        Some(pair)
    }

    /// Runs upstream git in both directories, to prepare them.
    fn upstream_git(&self, args: &[&str]) {
        for side in ["theirs", "ours"] {
            let mut cmd = self.command("theirs");
            cmd.args(args).current_dir(self.root.join(side).join("dir"));
            assert!(cmd.status().unwrap().success(), "{args:?}");
        }
    }

    /// Writes a file in both directories.
    fn file(&self, name: &str, data: impl AsRef<[u8]>, mode: u32) {
        for side in ["theirs", "ours"] {
            let path = self.root.join(side).join("dir").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &data).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        }
    }

    fn command(&self, side: &str) -> Command {
        let bin = self.root.join(side).join("bin");
        let dir = self.root.join(side).join("dir");
        let exec_path = if side == "ours" { &bin } else { &self.upstream };
        let mut cmd = Command::new(bin.join("git"));
        cmd.current_dir(&dir).env_clear();
        let others = self.root.join("another-git");
        let others = programs::refuse_others(&others);
        cmd.env("PATH", format!("{}:{}:{}:/usr/bin:/bin", bin.display(), dir.display(), others.display()));
        cmd.env("HOME", &dir).env("GIT_EXEC_PATH", exec_path).env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("LC_ALL", "C").env("GIT_TEMPLATE_DIR", "").env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    fn run(&self, side: &str, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> Outcome {
        let mut cmd = self.command(side);
        cmd.args(args).envs(env.iter().copied());
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        let mut left = BTreeMap::new();
        files(&self.root.join(side).join("dir"), "", &mut left);
        let scrub = |data: &[u8]| text(data).replace(&format!("{}/{side}/", self.root.display()), "<root>/");
        Outcome { code: out.status.code(), out: scrub(&out.stdout), err: scrub(&out.stderr), files: left }
    }

    /// Returns what both sides printed to stdout.
    #[track_caller]
    fn compare_env(&self, args: &[&str], env: &[(&str, &str)], input: impl AsRef<[u8]>) -> String {
        let mut theirs = self.run("theirs", args, env, input.as_ref());
        let mut ours = self.run("ours", args, env, input.as_ref());
        if theirs != ours {
            // Show only the files that differ.
            let differing = |a: &BTreeMap<_, _>, b: &BTreeMap<_, _>| {
                a.iter()
                    .filter(|(k, v)| b.get(*k) != Some(*v))
                    .map(|(k, v): (&String, &String)| (k.clone(), v.clone()))
                    .collect()
            };
            (theirs.files, ours.files) = (differing(&theirs.files, &ours.files), differing(&ours.files, &theirs.files));
            let input = text(input.as_ref());
            panic!("{args:?} {env:?}\n--- input\n{input}\n--- theirs\n{theirs:#?}\n--- ours\n{ours:#?}");
        }
        ours.out
    }

    #[track_caller]
    fn compare(&self, args: &[&str], input: impl AsRef<[u8]>) -> String {
        self.compare_env(args, &[], input)
    }
}

/// `-c <config>` for each setting, followed by the arguments.
fn with_config<'a>(config: &[&'a str], args: &[&'a str]) -> Vec<&'a str> {
    config.iter().flat_map(|c| ["-c", c]).chain(args.iter().copied()).collect()
}

/// Reproducible pseudo-random numbers below `n`.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

/// How many random inputs to try: `$ORI_RANDOM`, or few.
fn random_rounds() -> usize {
    std::env::var("ORI_RANDOM").map_or(40, |n| n.parse().unwrap())
}

/// Upstream's mail samples, one message each.
fn sample_mails(pair: &Pair) -> Vec<(String, Vec<u8>)> {
    let data = pair.upstream.join("t/t5100");
    let mut mails = Vec::new();
    for mbox in ["sample.mbox", "rfc2047-samples.mbox", "quoted-cr.mbox", "sample.mboxrd"] {
        let to = pair.root.join(mbox);
        std::fs::create_dir(&to).unwrap();
        let out = format!("-o{}", to.display());
        let mboxrd: &[&str] = if mbox.ends_with("rd") { &["--mboxrd"] } else { &[] };
        let input = data.join(mbox);
        let args = [&["mailsplit", &out], mboxrd, &[input.to_str().unwrap()]].concat();
        assert_eq!(pair.run("theirs", &args, &[], b"").code, Some(0));
        let mut names: Vec<_> = std::fs::read_dir(&to).unwrap().map(|e| e.unwrap().path()).collect();
        names.sort();
        mails.extend(names.iter().map(|p| (p.display().to_string(), std::fs::read(p).unwrap())));
    }
    let single = ["nul-plain", "nul-b64.in", "info-from.in", "embed-from.in", "quoted-from.in", "comment.in"];
    for name in single.iter().chain(&["quoted-string.in"]) {
        mails.push((name.to_string(), std::fs::read(data.join(name)).unwrap()));
    }
    assert!(mails.len() > 35, "{}", mails.len());
    mails
}

const FLOWED: &str = "From: A <a@example.com>
Subject: =?UTF-8?q?flowed=20=C3=A9?=
 =?ISO-8859-1?B?6Q==?= tail
Date: Fri, 9 Jun 2006 00:44:16 -0700
Content-Type: text/plain; charset=ISO-8859-1; format=flowed; delsp=yes

From: B <b@example.com>
Subject: [PATCH] in body
  continued

soft \x20
break\x20
 stuffed
\x20
--\x20
sig
---
 file | 1 +

diff --git a/file b/file
--- a/file
+++ b/file
@@ -1 +1,2 @@
  context\x20
+added
";

const MULTIPART: &str = "From: \"Doe, John\" <john@example.com> (comment (nested\\)) )
Subject: Re: re: [PATCH 1/2] [topic] sub:  ject
Message-ID: <id@example.com>
Content-Type: multipart/mixed; boundary=\"outer\"

preamble
--outer
Content-Type: multipart/alternative; boundary=inner

--inner
Content-Type: text/plain; charset=UTF-8
Content-Transfer-Encoding: quoted-printable

log =C3=A9 mess=
age =3D=
=ZZ
-- >8 -- cut here
Subject: after scissors

real log
--inner--

--outer
Content-Transfer-Encoding: base64

LS0tCiBmIHwgMQoKZGlmZiAtLWdpdCBhL2YgYi9mCi0tLSBhL2YKKysrIGIvZgpAQCAtMSArMSBA
QAotYQ0KK2INCg==
--outer--
trailing
";

#[test]
fn mailinfo() {
    let Some(pair) = Pair::new("mailinfo") else { return };
    let run = |config: &[&str], opts: &[&str], mail: &[u8]| {
        pair.compare(&with_config(config, &[&["mailinfo"], opts, &["msg", "patch"]].concat()), mail)
    };
    let mut mails = sample_mails(&pair);
    mails.push(("flowed".into(), FLOWED.into()));
    mails.push(("multipart".into(), MULTIPART.into()));
    let options: [&[&str]; 7] = [
        &[],
        &["-u", "--scissors", "-m"],
        &["--no-inbody-headers", "-k"],
        &["-n", "-b", "--quoted-cr=nowarn"],
        &["--encoding=ISO-8859-1", "--quoted-cr=strip"],
        &["-b", "--message-id"],
        &["--scissors", "--no-inbody-headers"],
    ];
    for (i, (_, mail)) in mails.iter().enumerate() {
        run(&[], &[], mail);
        run(&["i18n.commitencoding=ISO-8859-1"], options[1 + i % (options.len() - 1)], mail);
    }
    for (_, mail) in &mails[mails.len() - 2..] {
        for opts in options {
            run(&[], opts, mail);
        }
    }

    let from = |f: &str| format!("From: {f}\n\nbody\n");
    for f in [
        "Real Name <user@example.com>",
        "user@example.com",
        "user@example.com (Real Name)",
        "John (zzz) Doe <john.doe@xz> (Comment)",
        "bob \"unterminated string smith <bob@example.com>",
        "bob (unterminated comment smith <bob@example.com>",
        "\"quoted \\\"pair\\\" , x\" <q@example.com>",
        "no address",
        "Bogus <bogus>",
        "Bogus bogus>",
        "<a@b> c@d",
        "very long name very long name very long name very long name very long name <l@example.com>",
        "@",
        "=?UTF-8?q?J=C3=B6rg?= =?UTF-8?q?_Doe?= <j@example.com>",
        "=?UTF-8?x?J?= <j@example.com>",
        "=?UTF-8?q?ok?= =?UTF-8?q?broken <j@example.com>",
        "=?NOSUCH?q?ok?= <j@example.com>",
        "=?UTF-8?q?a=00b?= <j@example.com>",
        "=??q?a?= <j@example.com>",
    ] {
        run(&[], &[], from(f).as_bytes());
    }
    for s in [
        "[PATCH] [other] [PATCH] message",
        "[other] message",
        "[PATCH] [other] message",
        "[other] [PATCH] message",
        "[PATCH] [PATCH] message",
        "[unclosed message",
        "Re: RE: re:x",
        "reality : check",
        "  :\t spaces   within  ",
        "[a]b",
        "",
    ] {
        for opts in [&[][..], &["-k"], &["-b"]] {
            run(&[], opts, format!("Subject: {s}\n").as_bytes());
        }
    }
    for s in
        ["-- >8 --", "- - >8 - - cut", "-->8--", "8< 8< 8<", "-- %< -- remove this --", "--------", ">8", "- 8<  -"]
    {
        run(&[], &["--scissors"], format!("Subject: x\n\nbefore\nSubject: y\n{s}\nSubject: z\n\nafter\n").as_bytes());
    }
    run(&["mailinfo.scissors=true"], &[], MULTIPART.as_bytes());
    run(&["mailinfo.scissors=true"], &["--no-scissors"], MULTIPART.as_bytes());
    run(&["mailinfo.quotedcr=strip"], &[], MULTIPART.as_bytes());
    run(&["mailinfo.quotedcr=bad"], &[], MULTIPART.as_bytes());
    run(&["mailinfo.quotedcr"], &[], MULTIPART.as_bytes());
    run(&[], &["--quoted-cr=bad"], MULTIPART.as_bytes());
    run(&[], &[], b"");
    run(&[], &[], b" \n\n");
    run(&[], &["extra"], b"x");
    run(&[], &["-h"], b"");
    let missing = pair.run("ours", &["mailinfo", "missing/msg", "patch"], &[], b"x");
    assert_eq!((missing.code, &*missing.err), (Some(1), "missing/msg: No such file or directory\n"));
    let nested = "Content-Type: multipart/mixed; boundary=";
    let nested: String = (0..6).map(|i| format!("{nested}b{i}\n\n--b{i}\n")).collect();
    run(&[], &[], nested.as_bytes());

    // Damaged mails: lines dropped, repeated or swapped, bytes changed.
    let mut random = Random(5);
    let small: Vec<_> = mails.iter().filter(|(_, m)| m.len() < 6000).collect();
    for _ in 0..random_rounds() {
        let (_, mail) = small[random.below(small.len())];
        let mut lines: Vec<Vec<u8>> = mail.split_inclusive(|&c| c == b'\n').map(<[u8]>::to_vec).collect();
        for _ in 0..1 + random.below(4) {
            let (i, j) = (random.below(lines.len()), random.below(lines.len()));
            match random.below(5) {
                0 if lines.len() > 1 => _ = lines.remove(i),
                1 => lines.insert(j, lines[i].clone()),
                2 => lines.swap(i, j),
                _ => {
                    let k = random.below(lines[i].len());
                    lines[i][k] = b"\0\n\r =?_-<>@\"()[]:;8\xe9a\\"[random.below(22)];
                }
            }
        }
        run(&[], options[random.below(options.len())], &lines.concat());
    }
}

#[test]
fn interpret_trailers() {
    let Some(pair) = Pair::new("trailers") else { return };
    pair.file("echoscript", "#!/bin/sh\necho who is \"$1\"\n", 0o755);
    let patch = "---\n foo | 2 +-\n\ndiff --git a/foo b/foo\n--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-a\n+b\n-- \n2.98\n";
    let messages: Vec<String> = [
        "",
        "subject",
        "subject\n\nbody\n",
        "area: change",
        "subj: a\nsubj: b\n",
        "subject\n\nFixes: \nAcked-by= \nReviewed-by: \nSigned-off-by: A <a@example.com>\n",
        "subject\n\nbody\n\nFixes: x\nAcked-by: Peff\nBug #42\nAcked-by: Junio\n\n\n",
        "subject\n\nReviewed-by: Johannes\nReviewed-by: Zoe\n   with a long\n\tcontinuation\nSigned-off-by: C\n",
        "subject\n\nthis is not a trailer\nthis is not a trailer\nI-am-not-configured: x\nReview: y\n",
        "subject\n\nthis is not a trailer\nSigned-off-by: x\nno\nno: a\n(cherry picked from commit x)\n",
        "subject\n\n continuation first\nFixes: a\n",
        "subject\n\nFixes: a\n---\nAcked-by: b\n",
        "subject\n\nFixes: a\n# comment\n\n# Conflicts:\n#\ta\n",
        "subject\n\nFixes: a\nConflicts:\n\tone\n\ttwo\n\n",
        "subject\n\nFixes: a\n# ------------------------ >8 ------------------------\n# x\ndiff\n",
        "# c\n\n\nsubject\n# c\n\n: no token\nFixes : spaced\nBug#1\nBug : 2\n",
        "\n\n\n",
        "subject\n\nnot a trailer: x y\nfixes:lower\nFIXES:upper\n",
    ]
    .iter()
    .flat_map(|m| [m.to_string(), format!("{m}{patch}")])
    .collect();

    let full: &[&str] = &[
        "trailer.fix.key=Fixes: ",
        "trailer.ack.key=Acked-by= ",
        "trailer.review.key=Reviewed-by",
        "trailer.bug.key=Bug #",
        "trailer.sign.key=Signed-off-by: ",
        "trailer.sign.command=echo \"$GIT_AUTHOR_NAME <x@example.com>\"",
        "trailer.sign.ifexists=addIfDifferentNeighbor",
        "trailer.bug.where=before",
        "trailer.ack.where=after",
        "trailer.fix.ifmissing=doNothing",
        "trailer.separators=:=#",
    ];
    let configs: Vec<Vec<&str>> = vec![
        vec![],
        full.to_vec(),
        [full, &["trailer.where=start", "trailer.ifexists=replace", "trailer.ifmissing=donothing"]].concat(),
        vec!["trailer.separators=%:", "trailer.fix.where=before", "core.commentChar=;"],
        vec!["trailer.bug.cmd=./echoscript", "trailer.bug.ifexists=add", "trailer.x.key=Rep\u{e9}: "],
        vec!["trailer.fix.command=echo $ARG here; false", "trailer.fix.ifexists=doNothing"],
        vec!["trailer.where=nowhere", "trailer.fix.ifexists=x", "trailer.fix.ifmissing=y", "trailer.fix.bogus=1"],
        vec!["trailer.a.key=one", "trailer.a.key=two", "trailer.fix.cmd=a", "trailer.fix.cmd=b"],
        vec!["trailer.fix.key"],
        vec!["trailer.separators="],
    ];
    let commands: &[&[&str]] = &[
        &[],
        &["--trailer", "ack: Peff", "--trailer", "fix=22", "--trailer", "bug: 42", "--trailer", "Reviewed-by:"],
        &["--trim-empty", "--trailer", "fix", "--trailer", "ack=", "--trailer", "new: value"],
        &["--parse"],
        &["--only-trailers", "--trailer", "sign: me", "--trailer", "Fixes: a"],
        &["--where", "start", "--if-exists", "add", "--trailer", "Fixes: a", "--no-if-exists", "--trailer", "acked: b"],
        &[
            "--where=before",
            "--if-exists=replace",
            "--if-missing=add",
            "--trailer=fix:7",
            "--no-where",
            "--trailer=a:8",
        ],
        &["--if-missing=doNothing", "--trailer", "fix: 1", "--no-if-missing", "--trailer", "zzz: 1"],
        &["--if-exists=addIfDifferentNeighbor", "--where=after", "--trailer", "Fixes: a", "--trailer", "Fixes: a"],
        &["--no-divider", "--unfold"],
        &["--only-input"],
        &["--trailer", "a:1", "--no-trailer", "--trailer", "b:2"],
        &["--trailer", ": x", "--trailer", "ok: 1"],
        &["--trailer", ""],
    ];
    for (c, config) in configs.iter().enumerate() {
        for (i, args) in commands.iter().enumerate() {
            let args = with_config(config, &[&["interpret-trailers"], *args].concat());
            // Every message with some of the settings, some with every one.
            for (_, m) in messages.iter().enumerate().filter(|(j, _)| (c + i + j) % 7 == 0 || (c < 2 && i < 2)) {
                pair.compare(&args, m);
            }
        }
    }

    pair.file("file", format!("{}{patch}", messages[12]), 0o640);
    pair.file("other", &messages[5], 0o644);
    pair.file("readonly", &messages[5], 0o444);
    std::fs::create_dir(pair.root.join("ours/dir/d")).unwrap();
    std::fs::create_dir(pair.root.join("theirs/dir/d")).unwrap();
    let it = |args: &[&str]| pair.compare(&[&["interpret-trailers"], args].concat(), "subject\n");
    it(&["--trailer", "Fixes: 1", "file", "other"]);
    it(&["--in-place", "--trailer", "Fixes: 1", "file", "other"]);
    it(&["--in-place", "missing"]);
    it(&["--in-place", "readonly"]);
    it(&["--in-place", "d"]);
    it(&["--in-place"]);
    it(&["missing"]);
    it(&["--parse", "--trailer", "a:b"]);
    it(&["--where=bad", "--trailer", "a:b"]);
    it(&["--if-exists=bad"]);
    it(&["--if-missing=bad"]);
    it(&["--no-parse"]);
    it(&["--parse=x"]);
    it(&["-h"]);
}

const HELPERS: [(&str, &str); 8] = [
    ("useless", ""),
    ("quit", "echo quit=1"),
    ("verbatim", "test -z \"$1\" || echo username=$1\ntest -z \"$2\" || echo password=$2"),
    ("expiry", "echo username=$1\necho password=$2\necho password_expiry_utc=$3"),
    (
        "cred",
        "echo 'capability[]=authtype'\necho 'capability[]=state'\necho authtype=$1\necho credential=$2\necho 'state[]=cred:foo'\ntest -z \"$3\" || echo $3",
    ),
    ("control", "printf 'username=\\007latrix\\033[31m \\303\\251 Lestrange\\n'"),
    ("junk", "echo username=x\necho no-separator\necho password=y"),
    ("fail", "echo username=x\nexit 3"),
];

#[test]
fn credential() {
    let Some(pair) = Pair::new("credential") else { return };
    for (name, body) in HELPERS {
        let dump = format!("in=$(cat)\nfor last; do :; done\nprintf '%s\\n' \"{name}: $last\" \"$in\" >&2\n");
        // The arguments of the helper come before the operation.
        let script =
            format!("#!/bin/sh\n{dump}test \"$last\" = get || exit 0\ntest $# -gt 1 || set -- '' ''\n{body}\n");
        pair.file(&format!("git-credential-{name}"), script, 0o755);
    }
    pair.file(
        "askpass",
        "#!/bin/sh\necho \"askpass: $*\" >&2\nwhat=$(echo $1 | cut -d' ' -f1)\necho askpass-$what\n",
        0o755,
    );
    pair.file("askempty", "#!/bin/sh\necho\n", 0o755);
    pair.file("askfail", "#!/bin/sh\nexit 1\n", 0o755);
    let run_env = |config: &[&str], op: &str, env: &[(&str, &str)], input: &str| {
        pair.compare_env(&with_config(config, &["credential", op]), env, input)
    };
    let run = |config: &[&str], op: &str, input: &str| run_env(config, op, &[("GIT_ASKPASS", "./askpass")], input);

    let http = "protocol=http\nhost=example.com\n";
    let caps = "capability[]=authtype\ncapability[]=state\n";
    let inputs = [
        http.to_owned(),
        format!("{caps}{http}"),
        format!("{caps}{http}state[]=a:1\nstate[]=b:2\nwwwauth[]=Basic realm=x\nwwwauth[]=Bearer\n"),
        format!("{http}username=one\n"),
        format!("{http}username=one\npassword=two\n"),
        format!("{http}username=one\npassword=two\npassword_expiry_utc=5\n"),
        format!("{http}username=one\npassword=two\npassword_expiry_utc=9999999999\noauth_refresh_token=xyz\n"),
        format!("{caps}{http}authtype=Bearer\ncredential=token\n"),
        format!("{caps}{http}authtype=Bearer\ncredential=token\nephemeral=1\ncontinue=1\n"),
        format!("{http}path=foo.git\nunknown=1\n"),
        "protocol=https\nhost=example.org\npath=foo.git\n\nusername=ignored\n".to_owned(),
        "protocol=http\n".to_owned(),
        "host=example.com\n".to_owned(),
        "url=https://user:pa%40ss@example.com:8080/org/repo.git/\n".to_owned(),
        "url=cert:///path/to/cert.pem\n".to_owned(),
        "garbage\n".to_owned(),
        String::new(),
        "protocol=http\r\nhost=example.com\r\n".to_owned(),
    ];
    let helpers: &[&[&str]] = &[
        &[],
        &["useless"],
        &["verbatim foo bar"],
        &["verbatim '' three", "verbatim two ''"],
        &["useless", "verbatim one two", "verbatim three four"],
        &["quit", "verbatim foo bar"],
        &["expiry a b 5", "verbatim c d"],
        &["expiry a b 9999999999"],
        &["expiry a b junk"],
        &["cred Bearer token"],
        &["cred Bearer token ephemeral=1", "useless"],
        &["cred Multi one continue=1"],
        &["junk"],
        &["fail", "missing", "verbatim foo bar"],
        &["verbatim file file", "", "verbatim cmdline cmdline"],
        &["!f() { cat >/dev/null; echo username=sh; echo password=$1; }; f"],
        &["./git-credential-verbatim abs path"],
    ];
    for (h, helpers) in helpers.iter().enumerate() {
        let config: Vec<String> = helpers.iter().map(|h| format!("credential.helper={h}")).collect();
        let config: Vec<&str> = config.iter().map(|c| c.as_str()).collect();
        for (i, input) in inputs.iter().enumerate().filter(|(i, _)| h < 2 || (i + h) % 5 == 0) {
            run(&config, "fill", input);
            if (i + h) % 3 == 0 {
                run(&config, "approve", input);
                run(&config, "reject", input);
            }
        }
    }
    run(&["credential.helper=control"], "fill", http);
    run(&["credential.helper=control", "credential.sanitizePrompt=false"], "fill", http);

    // Which configuration applies.
    let yep = "helper=!echo password=yep; cat >&2;:";
    let url = "url=https://user@example.com/org/repo.git\n";
    for partial in [
        "example.com",
        "example.com/org/repo.git",
        "user@example.com",
        "other@example.com",
        "https://",
        "http://",
        "https://example.com/",
        "https://example.com/org",
        "https://example.com/o",
        "https://example.com/org/repo.git",
        "https://user@example.com/org/",
        "https://*.com",
        "/org/repo.git",
        "/repo",
        "dont.use.this",
        "with%0anewline",
        "https://example.com:443",
    ] {
        run(&[&format!("credential.{partial}.{yep}")], "fill", url);
        run(
            &[&format!("credential.{partial}.username=conf"), "credential.helper=useless"],
            "fill",
            "url=https://example.com/org/repo.git\n",
        );
    }
    let https = "credential.https://example.com";
    run(&[&format!("{https}/%2566.git.{yep}")], "fill", "url=https://u@example.com/%2566.git\n");
    run(
        &[&format!("{https}/per\u{fa}.git.{yep}"), &format!("{https}.useHttpPath=true")],
        "fill",
        "url=https://u@example.com/per%C3%BA.git\n",
    );
    run(
        &[&format!("{https}/path.git.username=bob"), &format!("{https}.username=alice")],
        "fill",
        "url=https://example.com/path.git\n",
    );
    run(&["credential.https://*.org.useHttpPath", "credential.helper=verbatim a b"], "fill", &inputs[10]);
    run(&["credential.usehttppath=true"], "fill", "url=https://example.com%23%3f%2f/foo.git\n");
    run(&["credential.usehttppath=true"], "fill", "url=https://example.com?foo.git\n");
    run(&["credential.username"], "fill", http);
    run(&["credential.helper"], "fill", http);

    for url in ["https://one.example.com?%0ahost=two/", "https://example%0d.com/", "no-scheme", "://x", "https://"] {
        run(&[], "fill", &format!("url={url}\n"));
        run(&["credential.protectProtocol=false"], "fill", &format!("url={url}\n"));
    }

    // Where the prompt goes.
    for env in [
        &[("GIT_ASKPASS", "./askempty")][..],
        &[("GIT_ASKPASS", "./askfail")],
        &[("GIT_ASKPASS", "./no-such-program")],
        &[("GIT_ASKPASS", ""), ("SSH_ASKPASS", "./askpass")],
        &[("SSH_ASKPASS", "./askpass")],
        &[],
    ] {
        run_env(&[], "fill", env, http);
    }
    run_env(&["core.askpass=./askpass"], "fill", &[("SSH_ASKPASS", "./askfail")], http);
    run_env(&["credential.interactive=false"], "fill", &[("GIT_ASKPASS", "./askpass")], http);
    run_env(&["credential.interactive=never", "credential.helper=useless"], "fill", &[], http);

    run(&[], "capability", "");
    run(&[], "bogus", http);
    run(&[], "-h", "");
    pair.compare(&["credential"], "");
}

#[test]
fn hook() {
    let Some(pair) = Pair::new("hook") else { return };
    pair.file(".git/hooks/pre-commit", "#!/bin/sh\necho hook \"$@\"\ncat\nexit 3\n", 0o755);
    pair.file("in", "from file\n", 0o644);
    let config = ["hook.a.command=echo a; cat", "hook.a.event=pre-commit", "hook.b.command=echo b", "hook.b.event=odd"];
    let run = |args: &[&str]| {
        pair.compare(&with_config(&config, &[&["hook"], args].concat()), "stdin\n");
        pair.compare(&[&["hook"], args].concat(), "stdin\n");
    };
    for args in [
        &["run", "pre-commit"][..],
        &["run", "pre-commit", "--", "x", "y z"],
        &["run", "pre-commit", "x"],
        &["run", "--to-stdin=in", "-j1", "pre-commit"],
        &["run", "-j-2", "pre-commit"],
        &["run", "odd"],
        &["run", "--allow-unknown-hook-name", "odd"],
        &["run", "commit-msg"],
        &["run", "--ignore-missing", "commit-msg"],
        &["run"],
        &["run", "-h"],
        &["list", "pre-commit"],
        &["list", "--show-scope", "pre-commit"],
        &["list", "-z", "--allow-unknown-hook-name", "odd"],
        &["list", "odd"],
        &["list", "commit-msg"],
        &["list"],
        &["list", "-h"],
        &[],
        &["-h"],
        &["bogus"],
    ] {
        run(args);
    }
}

/// A signal in the middle of `git worktree add`, while the lock of a reference
/// is held: what was made is removed, and the signal ends the command at once.
#[test]
fn interrupted_worktree_add() {
    use std::os::unix::process::ExitStatusExt;
    let Some(pair) = Pair::new("worktree-signal") else { return };
    let identity = ["-c", "user.name=A", "-c", "user.email=a@example.com"];
    pair.upstream_git(&[&identity[..], &["commit", "-q", "--allow-empty", "-m", "one"]].concat());
    for (signal, expected) in [("TERM", libc::SIGTERM), ("INT", libc::SIGINT), ("HUP", libc::SIGHUP)] {
        let hook = format!("#!/bin/sh\ncase $1 in prepared) kill -{signal} $PPID;; esac\n");
        pair.file(".git/hooks/reference-transaction", hook, 0o755);
        for side in ["theirs", "ours"] {
            let out = pair.command(side).args(["worktree", "add", "-q", "--detach", "wt"]).output().unwrap();
            assert_eq!(out.status.signal(), Some(expected), "{side}: {out:?}");
            assert_eq!(text(&out.stderr), "", "{side}: goes on after {signal}");
            let dir = pair.root.join(side).join("dir");
            assert!(!dir.join("wt").exists(), "{side}: {signal}");
            assert!(!dir.join(".git/worktrees/wt").exists(), "{side}: {signal}");
        }
    }
}

#[test]
fn unknown_commands() {
    let Some(pair) = Pair::new("unknown") else { return };
    for name in ["git-frotz", "git-frob.exe", "git-xyzzy"] {
        pair.file(name, format!("#!/bin/sh\necho {name}\n"), 0o755);
    }
    pair.file("git-broken", "#!/no/such/interpreter\n", 0o755);
    pair.file("git-notexec", "", 0o644);
    let alias = ["alias.lgf=version", "alias.st.command=version", "alias.odd.other=x"];
    for cmd in [
        "xyzzz",
        "stats",
        "lgg",
        "comit",
        "sta",
        "zzzzzzzzzzzz",
        "frotx",
        "broken",
        "odd.othr",
        "vresion",
        "notexec",
        "\u{e9}t",
    ] {
        pair.compare(&[cmd], "");
        for value in ["never", "prompt", "show", "0", "1", "-3", "2", "immediate", "yes", "bad"] {
            if ["xyzzz", "lgg", "vresion", "sta"].contains(&cmd) {
                let set = format!("help.autocorrect={value}");
                pair.compare(&with_config(&[&alias[..], &[&set]].concat(), &[cmd]), "");
            }
        }
    }
    pair.compare(&with_config(&["alias.x=nosuch"], &["x"]), "");
    // Not compared: git-shell may be installed, and is in upstream's exec path.
    let ours = pair.run("ours", &["--list-cmds=others"], &[], b"").out;
    let ours: Vec<_> =
        ours.lines().filter(|name| ["broken", "frob", "frotz", "notexec", "xyzzy"].contains(name)).collect();
    assert_eq!(ours, ["broken", "frob", "frotz", "xyzzy"]);
    pair.compare(&with_config(&["completion.commands=-add foo  -log"], &["--list-cmds=list-mainporcelain,config"]), "");
}

#[test]
fn editor() {
    let Some(pair) = Pair::new("editor") else { return };
    pair.file("ed", "#!/bin/sh\necho \"args: $#\" >&2\necho '# edited' >>\"$1\"\n", 0o755);
    pair.file("file", "[a]\n\tb = c\n", 0o644);
    for env in [
        &[("GIT_EDITOR", "./ed")][..],
        &[("GIT_EDITOR", "./ed 'x y'")],
        &[("GIT_EDITOR", ":")],
        &[("GIT_EDITOR", "false")],
        &[("GIT_EDITOR", "./no-such-editor")],
        &[("GIT_EDITOR", "kill -INT $$;:")],
        &[("VISUAL", "./ed"), ("EDITOR", "false"), ("TERM", "xterm")],
        &[("VISUAL", "./ed"), ("EDITOR", "false"), ("TERM", "dumb")],
        &[("EDITOR", "./ed")],
        &[],
    ] {
        pair.compare_env(&["config", "--file", "file", "--edit"], env, "");
        pair.compare_env(&with_config(&["core.editor=echo core"], &["config", "edit"]), env, "");
    }
}

/// A directory for tests of what must differ from upstream.
struct Alone(PathBuf);

impl Drop for Alone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.with_extension("bin"));
        programs::check_others(&self.0.with_extension("another-git"));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Alone {
    fn new(name: &str) -> Alone {
        let root = std::env::temp_dir().join(format!("ori-{name}-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.with_extension("bin")).unwrap();
        programs::install(Path::new(env!("CARGO_BIN_EXE_git")), &root.with_extension("bin"));
        Alone(root)
    }

    fn git(&self, args: &[&str], env: &[(&str, &str)], input: &str) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_git"));
        cmd.current_dir(&self.0).args(args).env("HOME", &self.0).env("GIT_CONFIG_NOSYSTEM", "1").env("LC_ALL", "C");
        let bin = self.0.with_extension("bin");
        let others = self.0.with_extension("another-git");
        cmd.env("PATH", format!("{}:{}:/usr/bin:/bin", bin.display(), programs::refuse_others(&others).display()));
        cmd.env("GIT_EXEC_PATH", bin);
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "A").env(format!("GIT_{who}_EMAIL"), "a@b");
        }
        cmd.envs(env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn files(&self) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        files(&self.0, "", &mut found);
        found
    }
}

/// The programs of the system are not taken for ours: they are found only where
/// ours are missing, and then they fail.
#[test]
fn programs_of_another_git() {
    let alone = Alone::new("another");
    let others = alone.0.join("another-git");
    let run = |path: &Path, script: &str| {
        let path = format!("{}:{}:/usr/bin:/bin", path.display(), programs::refuse_others(&others).display());
        let out = Command::new("/bin/sh").args(["-c", script]).env("PATH", path).output().unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let bin = alone.0.with_extension("bin");
    for name in ["git", "git-upload-pack", "git-receive-pack", "git-upload-archive", "git-shell"] {
        assert_eq!(run(&bin, &format!("command -v {name}")), (Some(0), format!("{}/{name}\n", bin.display())));
    }
    programs::check_others(&others);
    assert_eq!(run(&alone.0, "git-upload-pack .").0, Some(99));
    assert!(std::panic::catch_unwind(|| programs::check_others(&others)).is_err());
}

/// Upstream stops at a reference that it cannot migrate, removes the old
/// storage, and reports success. We must not lose the others.
#[test]
fn migration_of_broken_references() {
    let dir = Alone::new("migrate");
    // Files below ".git" are not listed.
    let git = |args: &[&str]| dir.git(&[&["--git-dir=r"], args].concat(), &[], "");
    assert!(git(&["init", "-q", "--bare", "--ref-format=files", "r"]).status.success());
    let tree = git(&["mktree"]).stdout;
    let tree = std::str::from_utf8(&tree).unwrap().trim();
    let commit = git(&["commit-tree", "-m", "x", tree]).stdout;
    let commit = std::str::from_utf8(&commit).unwrap().trim();
    for name in ["refs/heads/a", "refs/heads/z", "refs/tags/t"] {
        assert!(git(&["update-ref", name, commit]).status.success());
    }
    std::fs::write(dir.0.join("r/refs/heads/broken"), "garbage\n").unwrap();
    let before = dir.files();
    let refs = git(&["for-each-ref"]);
    assert_eq!(refs.stdout.iter().filter(|&&c| c == b'\n').count(), 3, "{refs:?}");
    for args in
        [&["refs", "migrate", "--ref-format=reftable", "--dry-run"][..], &["refs", "migrate", "--ref-format=reftable"]]
    {
        let outcome = git(args);
        let message = "'refs/heads/broken' has neither a valid OID nor a target";
        assert!(
            outcome.status.code() == Some(255) && String::from_utf8_lossy(&outcome.stderr).contains(message),
            "{outcome:?}"
        );
        let mut after = dir.files();
        after.retain(|name, _| !name.contains("ref_migration."));
        assert_eq!(before, after);
        assert_eq!(refs, git(&["for-each-ref"]));
    }
}

/// strtol() with base 0 takes the base from the number. In glibc, that
/// includes binary numbers.
#[test]
fn numbers_of_any_base() {
    let Some(pair) = Pair::new("bases") else { return };
    for value in ["0b11", "0B11", "0b1k", "0b", "0b2", "-0b11", "0x1f", "017", "08", "0x"] {
        for kind in ["--type=int", "--type=bool-or-int"] {
            pair.compare(&["-c", &format!("a.b={value}"), "config", kind, "a.b"], "");
        }
    }
    let author = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    for i in 0..12 {
        let mut commit = author.to_vec();
        let date = format!("--date={} +0000", 1_700_000_000 + i);
        commit.extend(["commit", "-q", "--allow-empty", "-m", "x", &date]);
        for side in ["theirs", "ours"] {
            let env = [("GIT_COMMITTER_DATE", "1700000000 +0000")];
            assert_eq!(pair.run(side, &commit, &env, b"").code, Some(0));
        }
    }
    let head = pair.compare(&["rev-parse", "HEAD"], "");
    for (depth, commits) in [("0x2", 2), ("010", 8), ("3", 3)] {
        pair.compare(&["init", "-q", depth], "");
        pair.compare(
            &["-C", depth, "fetch-pack", "-q", "--no-progress", &format!("--depth={depth}"), "..", "HEAD"],
            "",
        );
        let log = pair.compare(&["-C", depth, "rev-list", head.trim()], "");
        assert_eq!(log.lines().count(), commits, "{depth}");
    }
}

/// A child process keeps the connection open, as socket() does not set
/// FD_CLOEXEC.
#[test]
fn trace_socket_of_children() {
    let Some(pair) = Pair::new("t2") else { return };
    let path = pair.root.join("s");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for mut connection in listener.incoming().flatten() {
            std::io::copy(&mut connection, &mut std::io::sink()).unwrap();
        }
    });
    let count =
        |env: &[(&str, &str)]| pair.compare_env(&["-c", "alias.fds=!ls /dev/fd", "fds"], env, "").lines().count();
    let without = count(&[]);
    let with = count(&[("GIT_TRACE2_EVENT", &format!("af_unix:stream:{}", path.display()))]);
    assert_eq!(with, without + 1);
}

/// The merge scripts make $GIT_DIR absolute with cd and pwd, which keep the
/// symbolic links and use $PWD.
#[test]
fn git_dir_of_merge_programs() {
    let Some(pair) = Pair::new("merge-dir") else { return };
    let user = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    let git = |args: &[&str]| pair.upstream_git(&[&user[..], args].concat());
    pair.file("a", "1\n2\n3\n4\n5\n6\n7\n", 0o644);
    git(&["add", "a"]);
    git(&["commit", "-qm", "base"]);
    git(&["tag", "base"]);
    pair.file("a", "1\n2\n3\n4\n5\n6\ntheirs\n", 0o644);
    git(&["commit", "-qam", "theirs"]);
    git(&["tag", "theirs"]);
    git(&["commit", "-q", "--allow-empty", "-m", "more"]);
    git(&["tag", "more"]);
    git(&["reset", "-q", "--hard", "base"]);
    pair.file("a", "ours\n2\n3\n4\n5\n6\n7\n", 0o644);
    git(&["commit", "-qam", "ours"]);
    pair.file(".git/info/attributes", "a filter=show\n", 0o644);
    git(&["config", "filter.show.smudge", "echo \"$GIT_DIR\" >>dirs; cat"]);
    for side in ["theirs", "ours"] {
        symlink("dir", pair.root.join(side).join("link")).unwrap();
    }
    for (program, remotes) in [("resolve", &["theirs"][..]), ("octopus", &["theirs", "more"])] {
        for (git_dir, pwd) in [
            (".git", ""),
            (".git", "link"),
            ("../link/.git", ""),
            ("../link/.git", "link"),
            ("./../dir/.git/", "link"),
            ("$ROOT/link/.git", ""),
            ("$ROOT/link/../dir//.git", "dir"),
            ("", ""),
        ] {
            // The scripts are slow, and share this code.
            if program == "octopus" && git_dir != "../link/.git" {
                continue;
            }
            let [theirs, ours] = ["theirs", "ours"].map(|side| {
                let root = pair.root.join(side);
                let root = root.to_str().unwrap();
                pair.run(side, &["reset", "-q", "--hard"], &[], b"");
                let _ = std::fs::remove_file(format!("{root}/dir/dirs"));
                let git_dir = git_dir.replace("$ROOT", root);
                let pwd = format!("{root}/{pwd}");
                let mut env = vec![("PWD", &*pwd)];
                if !git_dir.is_empty() {
                    env.push(("GIT_DIR", &git_dir));
                }
                let program = format!("merge-{program}");
                let args = [&[&*program, "base", "--", "HEAD"], remotes].concat();
                let mut o = pair.run(side, &args, &env, b"");
                o.files.values_mut().for_each(|data| *data = data.replace(root, "<root>"));
                o
            });
            assert_eq!(theirs, ours, "{program} {git_dir} {pwd}");
            assert_eq!(ours.code, Some(0), "{ours:?}");
            assert!(ours.files.keys().any(|name| name.starts_with("dirs ")), "{ours:?}");
        }
    }
}

/// strcasecmp() is that of the system and depends on the locale: 0xc3 equals
/// 0xe3 with UTF-8 on macOS and in locales of one byte per character, where i
/// is not the small letter of I in Turkish.
#[test]
fn case_in_locales() {
    use std::os::unix::ffi::OsStrExt;
    let Some(pair) = Pair::new("locales") else { return };
    let index = b"100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391\t";
    let object = pair.compare(&["hash-object", "-w", "--stdin"], "");
    assert!(index[7..].starts_with(object.trim().as_bytes()));
    pair.file(".mailmap", b"Mapped <new@x> <\xc3@x>\n", 0o644);
    pair.file(".gitattributes", b"\xc3 one\nx\xc3* two\nWIN three\n", 0o644);
    pair.file(".gitignore", b"\xc3\n*\xc3\nIGN\n", 0o644);
    pair.compare(&["-c", "user.name=a", "-c", "user.email=a@x", "commit", "-q", "--allow-empty", "-m", "x"], "");
    let mut locales = Vec::new();
    for locale in ["C", "en_US.UTF-8", "en_US.ISO8859-1", "de_DE.ISO-8859-1", "tr_TR.ISO8859-9"] {
        // Only upstream may have been installed with translations.
        let env = [("LC_ALL", locale), ("LANGUAGE", "en")];
        let ignore_case = ["-c", "core.ignorecase=true"];
        for config in [&[][..], &ignore_case] {
            let run = |args: &[&str], input: &[u8]| pair.compare_env(&[config, args].concat(), &env, input);
            let paths = b"\xc3\0\xe3\0x\xe3y\0win\0a\xe3\0ign\0";
            run(&["check-attr", "-z", "--stdin", "-a"], paths);
            run(&["check-ignore", "-v", "-n", "-z", "--stdin"], paths);
            run(&["update-index", "--index-info"], &[&index[..], b"\xc3\n", index, b"\xe3\n", index, b"I\n"].concat());
            run(&["ls-files", "-s"], b"");
            for path in [&b"\xe3\n"[..], b"i\n"] {
                let icase = [&b":(icase)"[..], path].concat();
                run(&["rm", "-q", "--cached", "--ignore-unmatch", "--pathspec-from-file=-"], &icase);
                run(&["ls-files", "-s"], b"");
            }
            run(&["read-tree", "--empty"], b"");
            for color in ["WHITE", "BRIGHTwhite", "Italic", "reset MAGENTA"] {
                run(&["-c", &format!("a.b={color}"), "config", "--type=color", "a.b"], b"");
            }
        }
        let mapped = pair.compare_env(&["check-mailmap", "--stdin"], &env, b"A <\xe3@x>\nB <\xc3@x>\n");
        if mapped.lines().next().is_some_and(|line| line.contains("Mapped")) {
            locales.push(locale);
        }
        // An argument that is not UTF-8.
        let [theirs, ours] = ["theirs", "ours"].map(|side| {
            let mut cmd = pair.command(side);
            cmd.envs(env).args(["interpret-trailers", "--if-exists=addIfDifferent", "--trailer"]);
            cmd.arg(std::ffi::OsStr::from_bytes(b"Key: \xe3")).arg(pair.root.join(side).join("message"));
            std::fs::write(pair.root.join(side).join("message"), b"x\n\nKey: \xc3\n").unwrap();
            let out = cmd.output().unwrap();
            (out.status.code(), text(&out.stdout), text(&out.stderr))
        });
        assert_eq!(theirs, ours, "{locale}");
    }
    if cfg!(target_os = "macos") {
        assert_eq!(locales, ["en_US.UTF-8", "en_US.ISO8859-1", "tr_TR.ISO8859-9"]);
    }

    // Characters whose first bytes differ in "case" only.
    for branch in ["\u{e9}", "\u{30ac}", "\u{c8}", "Z", "a"] {
        pair.compare(&["branch", branch], "");
    }
    for locale in ["C", "en_US.UTF-8", "en_US.ISO8859-1"] {
        let env = [("LC_ALL", locale), ("LANGUAGE", "en")];
        for sort in ["--sort=refname", "--sort=-refname", "--sort=contents:subject"] {
            pair.compare_env(&["for-each-ref", "--ignore-case", sort], &env, "");
            pair.compare_env(&["branch", "--ignore-case", sort], &env, "");
        }
    }
}

/// "revert" of the interactive mode does not detect renames, although git commit turns that on for other diffs: the new
/// file with the former content of a rewritten one is removed from the index and does not get into the commit.
#[test]
fn interactive_revert_does_not_detect_renames() {
    let Some(pair) = Pair::new("interactive-revert") else { return };
    let env = [
        ("GIT_AUTHOR_NAME", "A"),
        ("GIT_AUTHOR_EMAIL", "a@example.com"),
        ("GIT_AUTHOR_DATE", "1112911993 -0700"),
        ("GIT_COMMITTER_NAME", "C"),
        ("GIT_COMMITTER_EMAIL", "c@example.com"),
        ("GIT_COMMITTER_DATE", "1112911993 -0700"),
    ];
    let lines = |range: std::ops::Range<u32>| range.map(|n| format!("{n}\n")).collect::<String>();
    pair.file("old", lines(1..300), 0o644);
    pair.upstream_git(&["add", "old"]);
    pair.compare_env(&["commit", "-q", "-m", "one"], &env, "");

    pair.file("old", lines(1000..1400), 0o644);
    pair.file("new", lines(1..300), 0o644);
    pair.upstream_git(&["add", "old", "new"]);
    let args = ["commit", "-q", "--interactive", "--allow-empty", "-m", "two"];
    pair.compare_env(&args, &env, "revert\n*\n\nquit\n");
    assert_eq!(pair.compare(&["ls-tree", "--name-only", "HEAD"], ""), "old\n");
}
