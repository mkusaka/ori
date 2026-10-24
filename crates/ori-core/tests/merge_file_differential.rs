use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ori_core::Error;
use ori_core::diff::{Algorithm, Whitespace};
use ori_core::merge_file::{self, ConflictStyle, Favor, MergeOptions};

static NEXT: AtomicUsize = AtomicUsize::new(0);

type MergeCase<'a> = (&'a [u8], &'a [u8], &'a [u8], &'a [&'a str]);

struct CaseDir(PathBuf);

impl CaseDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ori-merge-file-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::create_dir_all(path.join("home")).unwrap();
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

fn reference(dir: &CaseDir, ours: &[u8], base: &[u8], theirs: &[u8], args: &[&str]) -> Output {
    fs::write(dir.0.join("ours"), ours).unwrap();
    fs::write(dir.0.join("base"), base).unwrap();
    fs::write(dir.0.join("theirs"), theirs).unwrap();
    Command::new(reference_git())
        .env_clear()
        .arg("merge-file")
        .arg("-p")
        .arg("-L")
        .arg("O")
        .arg("-L")
        .arg("B")
        .arg("-L")
        .arg("T")
        .args(args)
        .arg(dir.0.join("ours"))
        .arg(dir.0.join("base"))
        .arg(dir.0.join("theirs"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", dir.0.join("home"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("run reference Git")
}

fn merge_options(style: ConflictStyle, favor: Favor, args: &[&str]) -> MergeOptions {
    let mut options = MergeOptions {
        style,
        favor,
        labels: [b"O".to_vec(), b"B".to_vec(), b"T".to_vec()],
        ..MergeOptions::default()
    };
    for arg in args {
        match *arg {
            "--diff-algorithm=myers" => options.diff.algorithm = Algorithm::Myers,
            "--diff-algorithm=minimal" => options.diff.algorithm = Algorithm::Minimal,
            "--diff-algorithm=patience" => options.diff.algorithm = Algorithm::Patience,
            "--diff-algorithm=histogram" => options.diff.algorithm = Algorithm::Histogram,
            "-w" => options.diff.whitespace = Whitespace::IgnoreAll,
            "-b" => options.diff.whitespace = Whitespace::IgnoreChange,
            "--ignore-space-at-eol" => options.diff.whitespace = Whitespace::IgnoreSpaceAtEol,
            "--ignore-cr-at-eol" => options.diff.whitespace = Whitespace::IgnoreCrAtEol,
            marker_size if marker_size.starts_with("--marker-size=") => {
                options.marker_size = marker_size[14..].parse().unwrap();
            }
            _ => panic!("unhandled diff option: {arg}"),
        }
    }
    options
}

fn git_options(style: ConflictStyle, favor: Favor, args: &[&str]) -> Vec<String> {
    let mut result = Vec::new();
    for arg in args {
        if let Some(algorithm) = arg.strip_prefix("--diff-algorithm=") {
            result.push("--diff-algorithm".to_owned());
            result.push(algorithm.to_owned());
        } else {
            result.push((*arg).to_owned());
        }
    }
    match style {
        ConflictStyle::Merge => {}
        ConflictStyle::Diff3 => result.push("--diff3".to_owned()),
        ConflictStyle::ZDiff3 => result.push("--zdiff3".to_owned()),
    }
    match favor {
        Favor::Normal => {}
        Favor::Ours => result.push("--ours".to_owned()),
        Favor::Theirs => result.push("--theirs".to_owned()),
        Favor::Union => result.push("--union".to_owned()),
    }
    result
}

fn assert_matches_git(
    dir: &CaseDir,
    ours: &[u8],
    base: &[u8],
    theirs: &[u8],
    style: ConflictStyle,
    favor: Favor,
    args: &[&str],
) {
    let git_args = git_options(style, favor, args);
    let git_args = git_args.iter().map(String::as_str).collect::<Vec<_>>();
    let expected = reference(dir, ours, base, theirs, &git_args);
    let expected_status = expected
        .status
        .code()
        .expect("reference Git has an exit code");
    assert!(
        (0..=127).contains(&expected_status),
        "reference Git failed with status {expected_status}: {}",
        String::from_utf8_lossy(&expected.stderr)
    );
    let actual = merge_file::merge_file(ours, base, theirs, &merge_options(style, favor, args))
        .unwrap_or_else(|err| {
            panic!("merge failed: {err}\nours={ours:?}\nbase={base:?}\ntheirs={theirs:?}")
        });
    assert_eq!(
        actual.content, expected.stdout,
        "style={style:?} favor={favor:?} args={args:?}\nours={ours:?}\nbase={base:?}\ntheirs={theirs:?}"
    );
    let expected_conflicts = expected_status as usize;
    assert_eq!(
        actual.conflicts, expected_conflicts,
        "conflict count mismatch for style={style:?} favor={favor:?}\nours={ours:?}\nbase={base:?}\ntheirs={theirs:?}"
    );
}

const STYLES: [ConflictStyle; 3] = [
    ConflictStyle::Merge,
    ConflictStyle::Diff3,
    ConflictStyle::ZDiff3,
];
const FAVORS: [Favor; 4] = [Favor::Normal, Favor::Ours, Favor::Theirs, Favor::Union];

#[test]
fn conflict_styles_favors_refinement_labels_and_line_endings_match_git() {
    let dir = CaseDir::new();
    let cases: &[MergeCase<'_>] = &[
        (
            b"a\nbase1\nbase2\nbase3\nz\n",
            b"a\ncommon1\nOURS\ncommon2\nz\n",
            b"a\ncommon1\nTHEIRS\ncommon2\nz\n",
            &[],
        ),
        (b"a\nb\nc\nd\n", b"a\nO\nc\nd\n", b"a\nb\nT\nd\n", &[]),
        (b"a\nbase\nz\n", b"a\nX\nz\n", b"a\nX\nz\n", &[]),
        (b"1\r\n2\r\n3", b"1\r\n2\r\n4", b"1\r\n2\r\n5", &[]),
        (
            b"line1\nline2\nline3",
            b"line1\nline2\nline3x",
            b"line1\nline2\nline3y",
            &[],
        ),
        (
            b"a\nB\nx\nD\nz\n",
            b"a\nb\nx\nd\nz\n",
            b"a\nB\nx\nD\nz\n",
            &["--marker-size=10"],
        ),
        (b"a\nb\n", b"a\nc\n", b"a\nd\n", &["--marker-size=0"]),
        (
            b"a\nb\nc\nd\ne\n",
            b"a\nx\nc\ny\ne\n",
            b"a\nX\nc\nY\ne\n",
            &[],
        ),
        (
            b"1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            b"1\n2\n3\n4\nA\nB\nC\nD\nE\n7\n8\n9\n",
            b"1\n2\n3\n4\nA\nX\nC\nY\nE\n7\n8\n9\n",
            &[],
        ),
        (
            b"1\n2\n3\nAA\n4\n5\nBB\n6\n7\n8\n",
            b"1\n2\n3\nCC\n4\n5\nDD\n6\n7\n8\n",
            b"1\n2\n3\nEE\n4\n5\nFF\n6\n7\n8\n",
            &[],
        ),
        (
            b"1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            b"1\n2\n3\n4\nA\nB\nC\nD\nE\nF\nG\nH\nI\nJ\n7\n8\n9\n",
            b"1\n2\n3\n4\nA\nB\nC\n5\n6\nG\nH\nI\nJ\n7\n8\n9\n",
            &[],
        ),
    ];
    for &(base, ours, theirs, args) in cases {
        for style in STYLES {
            for favor in FAVORS {
                assert_matches_git(&dir, ours, base, theirs, style, favor, args);
            }
        }
    }
}

#[test]
fn diff_algorithm_and_whitespace_options_are_forwarded_to_the_diff_engine() {
    let dir = CaseDir::new();
    let cases: &[MergeCase<'_>] = &[
        (
            b"int f() {\n}\n\nint g() {\n}\n",
            b"int g() {\n}\n\nint h() {\n}\n",
            b"int f() {\n}\n\nint g() {\nchanged\n}\n",
            &["--diff-algorithm=histogram"],
        ),
        (
            b"a\nb\nc\n",
            b"c\na\nb\n",
            b"a\nB\nc\n",
            &["--diff-algorithm=minimal"],
        ),
        (
            b"a\nb\nc\n",
            b"c\na\nb\n",
            b"a\nB\nc\n",
            &["--diff-algorithm=patience"],
        ),
    ];
    for &(base, ours, theirs, args) in cases {
        for style in STYLES {
            assert_matches_git(&dir, ours, base, theirs, style, Favor::Normal, args);
        }
    }

    for (base, ours, theirs, whitespace) in [
        (
            b"v = 1;\n".as_slice(),
            b"v=1;\n".as_slice(),
            b"v  = 1;\n".as_slice(),
            Whitespace::IgnoreAll,
        ),
        (
            b"a  b\n".as_slice(),
            b"a b\n".as_slice(),
            b"a   b\n".as_slice(),
            Whitespace::IgnoreChange,
        ),
        (
            b"x  \ny\n".as_slice(),
            b"x\ny\n".as_slice(),
            b"x \ny\n".as_slice(),
            Whitespace::IgnoreSpaceAtEol,
        ),
        (
            b"x\r\ny\r\n".as_slice(),
            b"x\ny\r\n".as_slice(),
            b"x\r\ny\n".as_slice(),
            Whitespace::IgnoreCrAtEol,
        ),
    ] {
        let mut options = MergeOptions::default();
        options.diff.whitespace = whitespace;
        let result = merge_file::merge_file(ours, base, theirs, &options).unwrap();
        assert_eq!(result.content, ours);
        assert_eq!(result.conflicts, 0);
    }

    let mut options = MergeOptions::default();
    options.diff.whitespace = Whitespace::IgnoreAll;
    let result =
        merge_file::merge_file(b"key=value\n", b"key = value\n", b"key = VALUE\n", &options)
            .unwrap();
    assert_eq!(result.content, b"key = VALUE\n");
    assert_eq!(result.conflicts, 0);
}

#[test]
fn seeded_randomized_corpus_matches_git_for_all_styles_and_favors() {
    let full = std::env::var("ORI_MERGE_CORPUS").as_deref() == Ok("full");
    let count = if full { 2_000 } else { 48 };
    let mut rng = Rng(0xbb67_ae85_84ca_a73b);
    let cases = (0..count)
        .map(|_| {
            let base = random_lines(&mut rng);
            let ours = mutate(&base, &mut rng, b'a');
            let theirs = mutate(&base, &mut rng, b'k');
            (
                serialize(&base, true),
                serialize(&ours, true),
                serialize(&theirs, true),
            )
        })
        .collect::<Vec<_>>();
    let worker_count = cases.len().clamp(1, 8);
    let chunk_size = cases.len().div_ceil(worker_count);
    std::thread::scope(|scope| {
        let workers = cases
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let dir = CaseDir::new();
                    for (base, ours, theirs) in chunk {
                        for style in STYLES {
                            for favor in FAVORS {
                                assert_matches_git(&dir, ours, base, theirs, style, favor, &[]);
                            }
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().expect("merge differential worker");
        }
    });
}

#[test]
fn counts_conflicts_separated_by_more_than_three_lines() {
    let dir = CaseDir::new();
    let close_base = b"a\nb\nc\nd\ne\nf\n";
    let close_ours = b"a\nO\nc\nd\nE\nf\n";
    let close_theirs = b"a\nT\nc\nd\nF\nf\n";
    let close = merge_file::merge_file(
        close_ours,
        close_base,
        close_theirs,
        &MergeOptions::default(),
    )
    .unwrap();
    assert_eq!(close.conflicts, 1);
    assert_matches_git(
        &dir,
        close_ours,
        close_base,
        close_theirs,
        ConflictStyle::Merge,
        Favor::Normal,
        &[],
    );

    let base = b"a\nb\n0\n1\n2\n3\ne\n";
    let ours = b"a\nO\n0\n1\n2\n3\nE\n";
    let theirs = b"a\nT\n0\n1\n2\n3\nF\n";
    let actual = merge_file::merge_file(ours, base, theirs, &MergeOptions::default()).unwrap();
    assert_eq!(actual.conflicts, 2);
    assert_eq!(actual.exit_code(), 2);
    assert_matches_git(
        &dir,
        ours,
        base,
        theirs,
        ConflictStyle::Merge,
        Favor::Normal,
        &[],
    );
}

#[test]
fn binary_inputs_are_rejected() {
    for (ours, base, theirs) in [
        (&b"a\0x"[..], &b"a\0b"[..], &b"a\0y"[..]),
        (&b"ax"[..], &b"a\0b"[..], &b"ay"[..]),
        (&b"ax"[..], &b"ab"[..], &b"a\0y"[..]),
    ] {
        let error = merge_file::merge_file(ours, base, theirs, &MergeOptions::default())
            .expect_err("binary data must not be line-merged");
        assert!(matches!(error, Error::Exit(-1, _)));
    }

    let mut late_nul = vec![b'x'; 9_001];
    late_nul[9_000] = 0;
    assert!(
        merge_file::merge_file(&late_nul, b"base\n", b"theirs\n", &MergeOptions::default())
            .is_err()
    );
}

fn random_lines(rng: &mut Rng) -> Vec<Vec<u8>> {
    (0..rng.below(9))
        .map(|index| vec![b'A' + index as u8])
        .collect()
}

fn mutate(base: &[Vec<u8>], rng: &mut Rng, replacement_base: u8) -> Vec<Vec<u8>> {
    base.iter()
        .enumerate()
        .map(|(index, line)| {
            if rng.below(4) == 0 {
                vec![replacement_base + index as u8]
            } else {
                line.clone()
            }
        })
        .collect()
}

fn serialize(lines: &[Vec<u8>], newline: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(line);
    }
    if newline && !lines.is_empty() {
        bytes.push(b'\n');
    }
    bytes
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, upper: u64) -> u64 {
        self.next() % upper
    }
}
