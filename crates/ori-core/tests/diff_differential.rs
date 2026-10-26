use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::diff::{self, Algorithm, DiffOptions, DiffResult, Whitespace};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct CaseDir(PathBuf);

impl CaseDir {
    fn new(old: &[u8], new: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-diff-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("a"), old).unwrap();
        fs::write(path.join("b"), new).unwrap();
        Self(path)
    }
}

impl Drop for CaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reference_git() -> PathBuf {
    std::env::var_os("ORI_REFERENCE_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.build/git-install/bin/git")
        })
}

fn reference(old: &[u8], new: &[u8], args: &[&str]) -> Vec<u8> {
    let dir = CaseDir::new(old, new);
    let home = dir.0.join("home");
    fs::create_dir_all(&home).unwrap();
    let output = Command::new(reference_git())
        .env_clear()
        .arg("diff")
        .arg("--no-index")
        .arg("--no-color")
        .args(args)
        .arg(dir.0.join("a"))
        .arg(dir.0.join("b"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", home)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("run reference Git");
    assert!(
        output.status.success() || output.status.code() == Some(1),
        "reference Git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    hunk_body(&output)
}

fn hunk_body(output: &Output) -> Vec<u8> {
    let Some(at) = output.stdout.windows(2).position(|w| w == b"@@") else {
        return Vec::new();
    };
    output.stdout[at..].to_vec()
}

fn assert_same(old: &[u8], new: &[u8], opts: &[&str], options: &DiffOptions) {
    let want = reference(old, new, opts);
    let got = match diff::diff(old, new, options) {
        DiffResult::Text { patch, .. } => patch,
        DiffResult::Binary => panic!("unexpected binary result for text input"),
    };
    assert_eq!(got, want, "options={opts:?}\nold={old:?}\nnew={new:?}");
}

#[test]
fn blame_edit_ranges_bound_trace_memory_for_large_reorders() {
    let old = (0..6_000)
        .map(|line| format!("line-{line:05}\n"))
        .collect::<String>();
    let new = (0..6_000)
        .rev()
        .map(|line| format!("line-{line:05}\n"))
        .collect::<String>();
    let started = std::time::Instant::now();
    let options = DiffOptions {
        context: 0,
        ..DiffOptions::default()
    };
    let edits = diff::edit_ranges(old.as_bytes(), new.as_bytes(), &options)
        .expect("text diff should produce edit ranges");
    assert!(!edits.is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "large blame diff took {:?}",
        started.elapsed()
    );
}

#[test]
fn hand_picked_algorithm_whitespace_and_hunk_boundaries_match_git() {
    let cases: &[(&[u8], &[u8], &[&str])] = &[
        (
            b"alpha\nbeta\ngamma\n",
            b"alpha\nbeta changed\ngamma\n",
            &[],
        ),
        // Moved blocks, duplicate lines, braces, blank lines and adjacent
        // changes exercise Git's tie breaking and hunk-boundary heuristics.
        (
            b"fn first() {\n    open();\n}\n\nfn second() {\n    work();\n}\n",
            b"fn first() {\n    open();\n    work();\n}\n\nfn second() {\n}\n",
            &[],
        ),
        (
            b"1\n2\na\n\nb\n3\n4\n",
            b"1\n2\na\n\nb\na\n\nb\n3\n4\n",
            &[],
        ),
        (
            b"1\n2\n/* function */\nfoo() {\n    foo\n}\n\n3\n4\n",
            b"1\n2\n/* function */\nbar() {\n    foo\n}\n\n/* function */\nfoo() {\n    foo\n}\n\n3\n4\n",
            &[],
        ),
        (
            b"{\n  a();\n}\n\n{\n  b();\n}\n",
            b"{\n  b();\n}\n\n{\n  a();\n}\n",
            &["--minimal"],
        ),
        (
            b"head\n\n\nleft\n\n\nright\n\ntail\n",
            b"head\n\n\nLEFT\n\n\nRIGHT\n\ntail\n",
            &["--inter-hunk-context=2", "-U1"],
        ),
        (
            b"const  value = 1;\nnext\tline\n",
            b"const value = 1;\nnext line\n",
            &["-b"],
        ),
        (b"a b\t c\n", b"abc\n", &["-w"]),
        (b"x  \ny\n", b"x\ny\n", &["--ignore-space-at-eol"]),
        (b"x\r\ny\r\n", b"x\ny\n", &["--ignore-cr-at-eol"]),
        (
            b"kept\n\nold\n",
            b"kept\n\nnew\n",
            &["--ignore-blank-lines"],
        ),
        (
            b"# before\na\nold\nz\n",
            b"# before\na\nnew\nz\n",
            &["-I^#", "-U0"],
        ),
        (
            b"before\n#old\nafter\n",
            b"before\n#new\nafter\n",
            &["-I^#[[:alpha:]]+", "-U0"],
        ),
        (
            b"a\nb\nc\nd\n",
            b"a\nB\nc\nD\n",
            &["-U0", "--inter-hunk-context=1"],
        ),
        (
            b"fn a() {\n one\n}\nfn b() {\n two\n}\n",
            b"fn a() {\n ONE\n}\nfn b() {\n TWO\n}\n",
            &["-W"],
        ),
        (b"a\nb\n", b"a\nb", &["--patience"]),
        (b"a\na\nb\n", b"a\nb\na\n", &["--histogram"]),
        (
            b"A\nx\nA\nA\nA\nx\nA\nA\nA\n",
            b"A\nx\nA\nZ\nA\nx\nA\nA\nA\n",
            &["--histogram"],
        ),
        (
            b"a\nb\nc\na\nb\nc\n",
            b"x\n b\nz\na\nb\nc\n",
            &["--histogram", "-w"],
        ),
        (
            b"one\nanchor old\ntwo\n",
            b"one\nanchor new\ntwo\n",
            &["--anchored=anchor"],
        ),
        (b"a\nb\nc\n", b"c\na\nb\n", &["--anchored=c"]),
        (
            b"a\nb\nc\nd\ne\nf\n",
            b"c\na\nb\nf\nd\ne\n",
            &["--anchored=c", "--anchored=f"],
        ),
        (b"a\nb\nc\nd\ne\nc\n", b"c\na\nb\nc\nd\ne\n", &["--anchored=c"]),
    ];
    for &(old, new, args) in cases {
        let options = options_from_args(args);
        assert_same(old, new, args, &options);
    }
}

#[test]
fn seeded_randomized_differential_corpus() {
    let full = std::env::var("ORI_DIFF_CORPUS").as_deref() == Ok("full");
    let count = if full { 2_000 } else { 80 };
    let mut rng = Rng(0x6a09_e667_f3bc_c909);
    for case in 0..count {
        let old = random_file(&mut rng);
        let new = mutate_file(&old, case, &mut rng);
        let args = random_options(case, &mut rng);
        let options = options_from_args(&args);
        assert_same(&old, &new, &args, &options);
    }
}

#[test]
fn binary_detection_checks_only_the_first_eight_thousand_bytes() {
    let mut text = vec![b'a'; 8_000];
    text.push(0);
    let late_nul = diff::diff(&text, b"ordinary text\n", &DiffOptions::default());
    assert!(matches!(late_nul, DiffResult::Text { .. }));

    let mut binary = vec![b'a'; 7_999];
    binary.push(0);
    let early_nul = diff::diff(&binary, b"ordinary text\n", &DiffOptions::default());
    assert!(matches!(early_nul, DiffResult::Binary));
}

#[test]
fn reports_insertions_and_deletions_for_the_patch_body() {
    let result = diff::diff(
        b"one\ntwo\n",
        b"one\nthree\nfour\n",
        &DiffOptions::default(),
    );
    let DiffResult::Text {
        insertions,
        deletions,
        ..
    } = result
    else {
        panic!("text result expected");
    };
    assert_eq!((insertions, deletions), (2, 1));
}

fn random_options(case: usize, rng: &mut Rng) -> Vec<&'static str> {
    const ALGORITHMS: [&str; 5] = [
        "--diff-algorithm=myers",
        "--minimal",
        "--patience",
        "--histogram",
        "--anchored=a",
    ];
    const WHITESPACE: [&str; 7] = [
        "-w",
        "-b",
        "--ignore-space-at-eol",
        "--ignore-cr-at-eol",
        "--ignore-blank-lines",
        "-I^#",
        "",
    ];
    let mut args = vec![ALGORITHMS[case % ALGORITHMS.len()]];
    let ws = WHITESPACE[(case / ALGORITHMS.len() + rng.next() as usize) % WHITESPACE.len()];
    if !ws.is_empty() {
        args.push(ws);
    }
    if case.is_multiple_of(3) {
        args.push("-U0");
    } else if case % 3 == 1 {
        args.push("-U2");
    }
    args
}

fn options_from_args(args: &[&str]) -> DiffOptions {
    let mut options = DiffOptions::default();
    for arg in args {
        match *arg {
            "--diff-algorithm=myers" => options.algorithm = Algorithm::Myers,
            "--minimal" => options.algorithm = Algorithm::Minimal,
            "--patience" => options.algorithm = Algorithm::Patience,
            "--histogram" => options.algorithm = Algorithm::Histogram,
            "--anchored=a" => options.algorithm = Algorithm::Anchored(vec![b"a".to_vec()]),
            "--anchored=anchor" => {
                options.algorithm = Algorithm::Anchored(vec![b"anchor".to_vec()])
            }
            "--anchored=c" => options.algorithm = Algorithm::Anchored(vec![b"c".to_vec()]),
            "--anchored=f" => match &mut options.algorithm {
                Algorithm::Anchored(prefixes) => prefixes.push(b"f".to_vec()),
                _ => options.algorithm = Algorithm::Anchored(vec![b"f".to_vec()]),
            },
            "-w" => options.whitespace = Whitespace::IgnoreAll,
            "-b" => options.whitespace = Whitespace::IgnoreChange,
            "--ignore-space-at-eol" => options.whitespace = Whitespace::IgnoreSpaceAtEol,
            "--ignore-cr-at-eol" => options.whitespace = Whitespace::IgnoreCrAtEol,
            "--ignore-blank-lines" => options.ignore_blank_lines = true,
            "-I^#" => options.ignore_matching_lines.push(b"^#".to_vec()),
            "-I^#[[:alpha:]]+" => options
                .ignore_matching_lines
                .push(b"^#[[:alpha:]]+".to_vec()),
            "-U0" => options.context = 0,
            "-U2" => options.context = 2,
            "-U1" => options.context = 1,
            "--inter-hunk-context=2" => options.inter_hunk_context = 2,
            "--inter-hunk-context=1" => options.inter_hunk_context = 1,
            "-W" => options.function_context = true,
            _ => unreachable!("unrecognized test option: {arg}"),
        }
    }
    options
}

fn random_file(rng: &mut Rng) -> Vec<u8> {
    let count = rng.range(0, 9);
    let mut lines = Vec::new();
    for i in 0..count {
        let mut line = if rng.range(0, 6) == 0 {
            vec![b'#', b'a' + rng.range(0, 3) as u8, b'0' + i as u8]
        } else if i == count / 2 && rng.range(0, 5) == 0 {
            Vec::new()
        } else {
            vec![b'a' + rng.range(0, 4) as u8, b'0' + i as u8]
        };
        if rng.range(0, 4) == 0 {
            line.extend_from_slice(if rng.range(0, 2) == 0 { b" " } else { b"\t" });
        }
        if i + 1 < count || rng.range(0, 5) != 0 {
            line.extend_from_slice(if rng.range(0, 4) == 0 { b"\r\n" } else { b"\n" });
        }
        lines.push(line);
    }
    lines.concat()
}

fn mutate_file(old: &[u8], case: usize, rng: &mut Rng) -> Vec<u8> {
    let mut lines: Vec<Vec<u8>> = old
        .split_inclusive(|byte| *byte == b'\n')
        .map(<[u8]>::to_vec)
        .collect();
    if lines.is_empty() {
        return b"a\n".to_vec();
    }
    let at = rng.range(0, lines.len());
    match case % 5 {
        0 | 4 => {
            let ending = if lines[at].ends_with(b"\r\n") {
                b"\r\n".as_slice()
            } else if lines[at].ends_with(b"\n") {
                b"\n".as_slice()
            } else {
                b"".as_slice()
            };
            let mut line = vec![b'z', b'0' + at as u8, b'!'];
            line.extend_from_slice(ending);
            lines[at] = line;
        }
        1 => lines.insert(at, format!("inserted{}\n", case % 10).into_bytes()),
        2 => {
            lines.remove(at);
        }
        _ => {
            let ending = if lines[at].ends_with(b"\r\n") {
                b"\r\n".as_slice()
            } else if lines[at].ends_with(b"\n") {
                b"\n".as_slice()
            } else {
                b"".as_slice()
            };
            let mut line = lines[at]
                .strip_suffix(ending)
                .unwrap_or(&lines[at])
                .to_vec();
            line.extend_from_slice(b" ");
            line.extend_from_slice(ending);
            lines[at] = line;
        }
    }
    lines.concat()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, min: usize, max: usize) -> usize {
        min + self.next() as usize % (max - min)
    }
}
