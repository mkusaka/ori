//! Compares the diff, merge, delta, zlib and bitmap modules with a prebuilt
//! upstream Git, byte for byte. The upstream build only serves as an observer.
//!
//! Usage: diffalgo_compare <upstream-build-dir> <upstream-source-repo> [<seed>]
//!
//! The source repository provides real text: files of three releases are
//! exported to a temporary directory. Exits with 1 if anything differs.

use gitcore::diff_delta::diff_delta;
use gitcore::ewah::{Bitmap, EwahBitmap, ewah_xor};
use gitcore::git_zlib::{GitZstream, Z_BUF_ERROR, Z_DEFAULT_COMPRESSION, Z_FINISH, Z_OK, Z_STREAM_END};
use gitcore::patch_delta::patch_delta;
use gitcore::regex::{REG_EXTENDED, REG_NEWLINE, Regex};
use gitcore::xdiff::*;
use gitcore::xdiff_interface::{xdi_diff_outf, xdiff_set_find_func};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::rc::Rc;

const RELEASES: [&str; 3] = ["v2.40.0", "v2.45.0", "v2.98.0"];
const ALGORITHMS: [(&str, u64); 4] =
    [("myers", 0), ("minimal", XDF_NEED_MINIMAL), ("patience", XDF_PATIENCE_DIFF), ("histogram", XDF_HISTOGRAM_DIFF)];
const FUNCNAME: &str = "!^static [a-z]+;\n^((struct|static|int|void|def|fn) .*)$\n^[A-Z_]+";

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

struct Ctx {
    git: PathBuf,
    test_tool: PathBuf,
    tmp: PathBuf,
    checks: BTreeMap<&'static str, (usize, usize)>,
}

impl Ctx {
    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.tmp)
            .env("HOME", &self.tmp)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", self.tmp.parent().unwrap())
            .env("LC_ALL", "C");
        for (name, value) in [("NAME", "A"), ("EMAIL", "a@example.com"), ("DATE", "1700000000 +0000")] {
            cmd.env(format!("GIT_AUTHOR_{name}"), value).env(format!("GIT_COMMITTER_{name}"), value);
        }
        cmd
    }

    fn check(&mut self, kind: &'static str, what: &str, same: bool) {
        let (total, failed) = self.checks.entry(kind).or_default();
        *total += 1;
        if !same {
            *failed += 1;
            if *failed <= 10 {
                println!("MISMATCH {kind}: {what}");
            }
        }
    }
}

fn run(cmd: &mut Command, input: &[u8]) -> Output {
    let mut child =
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("cannot run upstream");
    let mut stdin = child.stdin.take().unwrap();
    std::thread::scope(|s| {
        s.spawn(move || {
            let _ = stdin.write_all(input);
        });
        child.wait_with_output().unwrap()
    })
}

fn run_ok(cmd: &mut Command, input: &[u8]) -> Vec<u8> {
    let out = run(cmd, input);
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

type Lines = Vec<Vec<u8>>;

fn random_line(rng: &mut Rng, words: usize) -> Vec<u8> {
    const WORDS: [&str; 12] =
        ["int x;", "}", "{", "return 0;", "static void", "struct foo {", "if (a)", "#1", "/* c */", "else", "a", "B_C"];
    let mut line = match rng.below(6) {
        0 => vec![],
        1 => vec![b'\t'],
        2 => b"\t\t".to_vec(),
        3 => b"    ".to_vec(),
        _ if rng.one_in(8) => b"  \t".to_vec(),
        _ => vec![],
    };
    if !rng.one_in(5) {
        let w = rng.below(words);
        line.extend_from_slice(WORDS[w % WORDS.len()].as_bytes());
        if w >= WORDS.len() {
            line.extend_from_slice(format!(" {}", w / WORDS.len()).as_bytes());
        }
    }
    line
}

fn random_lines(rng: &mut Rng, count: usize, words: usize) -> Lines {
    (0..count).map(|_| random_line(rng, words)).collect()
}

fn mutate(rng: &mut Rng, lines: &[Vec<u8>], edits: usize, words: usize) -> Lines {
    let mut out = lines.to_vec();
    for _ in 0..edits {
        let at = rng.below(out.len() + 1);
        let len = (1 + rng.below(8)).min(out.len() - at);
        match rng.below(7) {
            0 => drop(out.drain(at..at + len)),
            1 | 2 => {
                let count = 1 + rng.below(6);
                let new = random_lines(rng, count, words);
                out.splice(at..at, new);
            }
            3 => {
                let new = random_lines(rng, len, words);
                out.splice(at..at + len, new);
            }
            4 => {
                // duplicate or move a block
                let block = out[at..at + len].to_vec();
                if rng.one_in(2) {
                    out.drain(at..at + len);
                }
                let to = rng.below(out.len() + 1);
                out.splice(to..to, block);
            }
            5 if len > 0 => {
                let line = &mut out[at];
                match rng.below(5) {
                    0 => line.push(b' '),
                    1 => line.push(b'\r'),
                    2 => line.insert(0, b' '),
                    3 => *line = line.iter().flat_map(|&c| if c == b' ' { vec![c, b'\t'] } else { vec![c] }).collect(),
                    _ => line.retain(|&c| c != b' '),
                }
            }
            _ => out.insert(at, vec![]),
        }
    }
    out
}

fn text(rng: &mut Rng, lines: &[Vec<u8>], crlf: bool) -> Vec<u8> {
    let mut out = lines.join(if crlf { &b"\r\n"[..] } else { b"\n" });
    if !lines.is_empty() && !rng.one_in(6) {
        out.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
    }
    out
}

/// Versions of one text: the base and two derived ones.
type Triple = [Vec<u8>; 3];

fn generated(rng: &mut Rng, count: usize) -> Vec<(String, Triple)> {
    (0..count)
        .map(|i| {
            let size = [0, 1, 3, 10, 30, 100, 300][rng.below(7)];
            let words = [2, 5, 12, 60, 5000][rng.below(5)];
            let base = random_lines(rng, size, words);
            let max_edits = 2 + size / 8;
            let edits = rng.below(max_edits);
            let ours = mutate(rng, &base, edits, words);
            let edits = rng.below(max_edits);
            let origin = if rng.one_in(3) { &ours } else { &base };
            let mut theirs = mutate(rng, origin, edits, words);
            if rng.one_in(20) {
                theirs = random_lines(rng, size, words);
            }
            let crlf = rng.one_in(8);
            let mixed = rng.one_in(3);
            let t = [text(rng, &base, crlf), text(rng, &ours, crlf), text(rng, &theirs, crlf ^ (crlf && mixed))];
            (format!("gen{i:05}"), t)
        })
        .collect()
}

/// Texts that take the cost limit and the snake heuristic of the Myers diff.
fn expensive(rng: &mut Rng) -> Vec<(String, Triple)> {
    let shapes = [
        (6000, 3, 3000),
        (6000, 200, 2500),
        (12000, 4000, 4000),
        (20000, 100_000, 3000),
        (4000, 40_000, 40),
        (9000, 12, 900),
    ];
    let mut out = Vec::new();
    for (i, (size, words, edits)) in shapes.into_iter().enumerate() {
        let base = random_lines(rng, size, words);
        let ours = mutate(rng, &base, edits, words);
        // Long equal stretches in a different order give good snakes.
        let mut blocks: Vec<&[Vec<u8>]> = base.chunks(150).collect();
        for _ in 0..blocks.len() / 3 {
            let (a, b) = (rng.below(blocks.len()), rng.below(blocks.len()));
            blocks.swap(a, b);
        }
        let theirs = mutate(rng, &blocks.concat(), edits / 4, words);
        out.push((format!("big{i}"), [text(rng, &base, false), text(rng, &ours, false), text(rng, &theirs, false)]));
    }
    out
}

/// Texts so long that the edit cost passes the threshold of the snake
/// heuristic before it reaches the cost limit. The edits are dense, with a
/// long unchanged run now and then.
fn snakes(rng: &mut Rng) -> Vec<(String, Triple)> {
    (0..4)
        .map(|i| {
            let words = 30_000;
            let base: Lines = (0..60_000).map(|_| format!("w{}", rng.below(words)).into_bytes()).collect();
            let derive = |rng: &mut Rng, gap: usize| {
                let mut out = Lines::new();
                let mut at = 0;
                while at < base.len() {
                    let run = if rng.one_in(12) { 15 + rng.below(40) } else { rng.below(gap) };
                    let end = (at + run).min(base.len());
                    out.extend_from_slice(&base[at..end]);
                    at = end;
                    if rng.one_in(2) {
                        at += 1 + rng.below(3);
                    } else {
                        out.extend((0..1 + rng.below(3)).map(|_| base[rng.below(base.len())].clone()));
                    }
                }
                out
            };
            let ours = derive(rng, 3 + 2 * i);
            let theirs = derive(rng, 6 + 4 * i);
            (format!("snake{i}"), [text(rng, &base, false), text(rng, &ours, false), text(rng, &theirs, false)])
        })
        .collect()
}

/// Indented texts in which added blocks repeat their surroundings, so that
/// the indent heuristic has many positions to choose from.
fn indented(rng: &mut Rng, count: usize) -> Vec<(String, Triple)> {
    (0..count)
        .map(|i| {
            let block = |rng: &mut Rng| -> Lines {
                (0..2 + rng.below(12))
                    .map(|_| match rng.below(4) {
                        0 => vec![],
                        _ => [&b"            "[..rng.below(12)], b"x"].concat(),
                    })
                    .collect()
            };
            let mut versions = [Lines::new(), Lines::new(), Lines::new()];
            for _ in 0..40 {
                let unit = block(rng);
                let separator = format!("-- {}", rng.below(1 << 30)).into_bytes();
                for version in &mut versions {
                    for _ in 0..1 + rng.below(3) {
                        version.extend_from_slice(&unit);
                    }
                    version.push(separator.clone());
                }
            }
            (format!("indent{i}"), versions.map(|v| text(rng, &v, false)))
        })
        .collect()
}

fn real(ctx: &Ctx, repo: &Path) -> Vec<(String, Triple)> {
    let mut trees = Vec::new();
    for release in RELEASES {
        let dir = ctx.tmp.join("releases").join(release);
        fs::create_dir_all(&dir).unwrap();
        let mut archive = ctx.command(&ctx.git);
        archive.arg("-C").arg(repo).args(["archive", "--format=tar", release]);
        let paths =
            ["builtin", "xdiff", "refs", "Documentation/config", "Makefile", "diff.c", "sequencer.c", "t/lib-httpd.sh"];
        let tar = run_ok(archive.args(paths), b"");
        run_ok(ctx.command(Path::new("tar")).arg("-xf").arg("-").arg("-C").arg(&dir), &tar);
        let mut files = BTreeMap::new();
        collect_files(&dir, &dir, &mut files);
        trees.push(files);
    }
    let common = trees[0].keys().filter(|name| trees[1].contains_key(*name) && trees[2].contains_key(*name));
    common
        .filter(|name| trees.iter().all(|t| !t[*name].contains(&0)))
        .map(|name| (format!("real_{}", name.replace('/', "_")), [0, 1, 2].map(|i| trees[i][name].clone())))
        .collect()
}

fn collect_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            out.insert(path.strip_prefix(root).unwrap().to_str().unwrap().into(), fs::read(&path).unwrap());
        }
    }
}

struct Variant {
    args: &'static [&'static str],
    set: u64,
    clear: u64,
    ctxlen: i64,
    interhunkctxlen: i64,
    emit: u64,
    ignore: Option<&'static str>,
    anchor: Option<&'static str>,
    funcname: bool,
}

const DEFAULT: Variant = Variant {
    args: &[],
    set: 0,
    clear: 0,
    ctxlen: 3,
    interhunkctxlen: 0,
    emit: 0,
    ignore: None,
    anchor: None,
    funcname: false,
};

const VARIANTS: [Variant; 14] = [
    DEFAULT,
    Variant { args: &["-U0"], ctxlen: 0, ..DEFAULT },
    Variant { args: &["-U1", "--inter-hunk-context=2"], ctxlen: 1, interhunkctxlen: 2, ..DEFAULT },
    Variant { args: &["--no-indent-heuristic"], clear: XDF_INDENT_HEURISTIC, ..DEFAULT },
    Variant { args: &["-W"], emit: XDL_EMIT_FUNCCONTEXT, ..DEFAULT },
    Variant {
        args: &["-W", "-U1", "--ignore-blank-lines"],
        ctxlen: 1,
        set: XDF_IGNORE_BLANK_LINES,
        emit: XDL_EMIT_FUNCCONTEXT,
        ..DEFAULT
    },
    Variant { args: &["-w"], set: XDF_IGNORE_WHITESPACE, ..DEFAULT },
    Variant { args: &["-b"], set: XDF_IGNORE_WHITESPACE_CHANGE, ..DEFAULT },
    Variant { args: &["--ignore-space-at-eol"], set: XDF_IGNORE_WHITESPACE_AT_EOL, ..DEFAULT },
    Variant { args: &["--ignore-cr-at-eol"], set: XDF_IGNORE_CR_AT_EOL, ..DEFAULT },
    Variant {
        args: &["-b", "--ignore-blank-lines"],
        set: XDF_IGNORE_WHITESPACE_CHANGE | XDF_IGNORE_BLANK_LINES,
        ..DEFAULT
    },
    Variant { args: &["-I^#|^[[:space:]]*int"], ignore: Some("^#|^[[:space:]]*int"), ..DEFAULT },
    Variant { args: &["--anchored=struct foo"], anchor: Some("struct foo"), ..DEFAULT },
    Variant { args: &["-W"], emit: XDL_EMIT_FUNCCONTEXT, funcname: true, ..DEFAULT },
];

/// Splits the output for two directories into the hunks of each file.
fn hunks_by_file(out: &[u8]) -> HashMap<String, Vec<u8>> {
    let mut files = HashMap::new();
    let (mut name, mut in_hunks) = (String::new(), false);
    for line in out.split_inclusive(|&c| c == b'\n') {
        if line.starts_with(b"diff --git ") {
            let line = String::from_utf8_lossy(line);
            name = line.trim_end().rsplit('/').next().unwrap().to_string();
            in_hunks = false;
            files.insert(name.clone(), Vec::new());
        } else if in_hunks || line.starts_with(b"@@") {
            in_hunks = true;
            files.get_mut(&name).expect("hunk without header").extend_from_slice(line);
        }
    }
    files
}

fn our_diff(a: &[u8], b: &[u8], algorithm: u64, v: &Variant) -> Result<Vec<u8>, XdiffError> {
    let ignore_regex: Vec<Rc<Regex>> =
        v.ignore.iter().map(|re| Rc::new(Regex::new(re.as_bytes(), REG_EXTENDED | REG_NEWLINE).unwrap())).collect();
    let anchors: Vec<Vec<u8>> = v.anchor.iter().map(|a| a.as_bytes().to_vec()).collect();
    let algorithm = if v.anchor.is_some() { XDF_PATIENCE_DIFF } else { algorithm };
    let flags = (XDF_INDENT_HEURISTIC | v.set | algorithm) & !v.clear;
    let xpp = XpParam { flags, ignore_regex: &ignore_regex, anchors: &anchors };
    let mut xecfg = XdEmitConf {
        ctxlen: v.ctxlen,
        interhunkctxlen: v.interhunkctxlen,
        flags: XDL_EMIT_FUNCNAMES | v.emit,
        find_func: None,
    };
    if v.funcname {
        xdiff_set_find_func(&mut xecfg, FUNCNAME.as_bytes(), REG_EXTENDED);
    }
    let mut out = Vec::new();
    let line_fn = |out: &mut Vec<u8>, line: &[u8]| {
        out.extend_from_slice(line);
        false
    };
    xdi_diff_outf(a, b, None, Some(&line_fn), &mut out, &xpp, &xecfg)?;
    Ok(out)
}

fn compare_diffs(ctx: &mut Ctx, kind: &'static str, texts: &[(String, Triple)], variants: &[Variant]) {
    let dirs = ["base", "ours", "theirs"].map(|side| ctx.tmp.join(kind).join(side));
    for (i, dir) in dirs.iter().enumerate() {
        fs::create_dir_all(dir).unwrap();
        for (name, versions) in texts {
            fs::write(dir.join(name), &versions[i]).unwrap();
        }
    }
    let attributes = ctx.tmp.join("attributes");
    fs::write(&attributes, "* diff=test\n").unwrap();

    for v in variants {
        for (algorithm, flag) in ALGORITHMS {
            if v.anchor.is_some() && flag != 0 {
                continue;
            }
            for (from, to) in [(0, 1), (1, 2)] {
                let mut cmd = ctx.command(&ctx.git);
                if v.funcname {
                    cmd.arg("-c").arg(format!("core.attributesFile={}", attributes.display()));
                    cmd.arg("-c").arg(format!("diff.test.xfuncname={FUNCNAME}"));
                }
                cmd.args(["diff", "--no-index", &format!("--diff-algorithm={algorithm}")]).args(v.args);
                let out = run(cmd.arg(&dirs[from]).arg(&dirs[to]), b"");
                assert!(out.status.code().is_some_and(|c| c <= 1), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
                let expected = hunks_by_file(&out.stdout);
                for (name, versions) in texts {
                    let got = our_diff(&versions[from], &versions[to], flag, v);
                    let want = expected.get(name).map_or(&b""[..], Vec::as_slice);
                    let what = format!("{name} {from}..{to} {algorithm} {:?}", v.args);
                    ctx.check(kind, &what, got.as_deref() == Ok(want));
                }
            }
        }
    }
}

/// Both implementations give up when a histogram bucket has 64 records.
fn compare_histogram_failure(ctx: &mut Ctx) {
    let distinct: String = (0..128 * 66).map(|i| format!("{i}\n")).collect();
    for lines in [64, 65, 66] {
        let colliding: String = (0..lines).map(|k| format!("{}\n", 128 * k + (128 - k) % 128)).collect();
        let (a, b) = (format!("{distinct}middle\n{colliding}"), format!("{distinct}middle\nother\n"));
        fs::write(ctx.tmp.join("a"), &a).unwrap();
        fs::write(ctx.tmp.join("b"), &b).unwrap();
        let out = run(ctx.command(&ctx.git).args(["diff", "--no-index", "--histogram", "a", "b"]), b"");
        let want = (out.status.code() == Some(1)).then(|| hunks_by_file(&out.stdout).remove("b").unwrap());
        let got = our_diff(a.as_bytes(), b.as_bytes(), XDF_HISTOGRAM_DIFF, &DEFAULT).ok();
        ctx.check("histogram limit", &format!("{lines} lines"), got == want);
    }
}

fn compare_merges(ctx: &mut Ctx, kind: &'static str, rng: &mut Rng, texts: &[(String, Triple)], per_text: usize) {
    for (name, [base, ours, theirs]) in texts {
        for (file, data) in [("base", base), ("ours", ours), ("theirs", theirs)] {
            fs::write(ctx.tmp.join(file), data).unwrap();
        }
        for _ in 0..per_text {
            let (algorithm, flags) = ALGORITHMS[rng.below(4)];
            let (style_arg, style) =
                [(None, 0), (Some("--diff3"), XDL_MERGE_DIFF3), (Some("--zdiff3"), XDL_MERGE_ZEALOUS_DIFF3)]
                    [rng.below(3)];
            let (favor_arg, favor) = [
                (None, 0),
                (None, 0),
                (None, 0),
                (Some("--ours"), XDL_MERGE_FAVOR_OURS),
                (Some("--theirs"), XDL_MERGE_FAVOR_THEIRS),
                (Some("--union"), XDL_MERGE_FAVOR_UNION),
            ][rng.below(6)];
            let marker_size = [0, 7, 3, 20][rng.below(4)];
            let labels = [["ours", "base", "theirs"], ["", "x y", ""]][rng.below(2)];
            let mut cmd = ctx.command(&ctx.git);
            cmd.args(["merge-file", "-p", "-q"]).args(style_arg).args(favor_arg);
            cmd.arg(format!("--diff-algorithm={algorithm}")).arg(format!("--marker-size={marker_size}"));
            cmd.args(labels.iter().flat_map(|label| ["-L", label])).args(["ours", "base", "theirs"]);
            let out = run(&mut cmd, b"");
            let xmp = XmParam {
                xpp: XpParam { flags, ..Default::default() },
                marker_size,
                level: XDL_MERGE_ZEALOUS_ALNUM,
                favor,
                style,
                file1: labels[0].as_bytes(),
                ancestor: labels[1].as_bytes(),
                file2: labels[2].as_bytes(),
            };
            let same = match xdl_merge(base, ours, theirs, &xmp) {
                Ok(r) => out.status.code() == Some(r.conflicts.min(127)) && out.stdout == r.buf,
                Err(XdiffError) => out.status.code() == Some(255),
            };
            ctx.check(kind, &format!("{name} {algorithm} {style_arg:?} {favor_arg:?} {marker_size}"), same);
        }
    }
}

fn compare_deltas(ctx: &mut Ctx, rng: &mut Rng, pairs: &[(&[u8], &[u8])]) {
    for (i, &(src, dst)) in pairs.iter().enumerate() {
        fs::write(ctx.tmp.join("src"), src).unwrap();
        fs::write(ctx.tmp.join("dst"), dst).unwrap();
        let test_tool = |ctx: &Ctx, mode: &str, data: &str| -> Option<Vec<u8>> {
            let mut cmd = ctx.command(&ctx.test_tool);
            let ok = run(cmd.args(["delta", mode, "src", data, "out"]), b"").status.success();
            ok.then(|| fs::read(ctx.tmp.join("out")).unwrap())
        };
        let want = test_tool(ctx, "-d", "dst");
        let got = diff_delta(src, dst, 0);
        ctx.check("delta creation", &format!("pair {i}"), got == want);
        let Some(mut delta) = want else { continue };
        ctx.check("delta application", &format!("pair {i}"), patch_delta(src, &delta).as_deref() == Some(dst));

        // Damage the delta after its header, so that its sizes stay sane.
        if delta.len() > 12 {
            for _ in 0..1 + rng.below(3) {
                let at = 8 + rng.below(delta.len() - 8);
                delta[at] = rng.below(256) as u8;
            }
            if rng.one_in(3) {
                delta.truncate(8 + rng.below(delta.len() - 8));
            }
            fs::write(ctx.tmp.join("damaged"), &delta).unwrap();
            let want = test_tool(ctx, "-p", "damaged");
            ctx.check("damaged delta", &format!("pair {i}"), patch_delta(src, &delta) == want);
        }
    }
}

/// The loop of upstream's t/helper/test-zlib.c.
fn pump(input: &[u8], deflate: bool) -> Option<Vec<u8>> {
    let mut s = if deflate { GitZstream::deflate_init(Z_DEFAULT_COMPRESSION) } else { GitZstream::inflate_init() };
    let (mut out, mut pos) = (Vec::new(), 0);
    loop {
        let mut buf = [0; 4096];
        let io = if deflate {
            s.deflate(&input[pos..], &mut buf, Z_FINISH)
        } else {
            s.inflate(&input[pos..], &mut buf, Z_FINISH)
        };
        pos += io.consumed;
        out.extend_from_slice(&buf[..io.produced]);
        if !(io.status == Z_OK || (io.status == Z_BUF_ERROR && io.produced == buf.len())) {
            return (io.status == Z_STREAM_END).then_some(out);
        }
    }
}

fn compare_zlib(ctx: &mut Ctx, inputs: &[&[u8]]) {
    for (i, input) in inputs.iter().enumerate() {
        let packed = run_ok(ctx.command(&ctx.test_tool).args(["zlib", "deflate"]), input);
        ctx.check("deflate", &format!("input {i}"), pump(input, true).as_ref() == Some(&packed));
        ctx.check("inflate", &format!("input {i}"), pump(&packed, false).as_deref() == Some(input));
    }
}

/// Rebuilds the bitmaps of a .bitmap file written by upstream.
fn compare_bitmaps(ctx: &mut Ctx, rng: &mut Rng) {
    let repo = ctx.tmp.join("repo");
    let git = |args: &[&str], input: &[u8]| run_ok(ctx.command(&ctx.git).arg("-C").arg(&repo).args(args), input);
    run_ok(ctx.command(&ctx.git).args(["init", "-q", "--bare"]).arg(&repo), b"");
    let mut import = Vec::new();
    for i in 0..3000 {
        let branch = rng.below(4);
        let data = format!("{}\n", rng.below(1 << 20)).repeat(1 + rng.below(40));
        let file = format!("d{}/f{}", rng.below(20), rng.below(30));
        let _ = write!(
            import,
            "commit refs/heads/b{branch}\ncommitter A <a@example.com> {} +0000\ndata 2\nm\n\nM 100644 inline {file}\ndata {}\n{data}\n",
            1_700_000_000 + i,
            data.len()
        );
    }
    git(&["fast-import", "--quiet"], &import);
    git(&["repack", "-adbq"], b"");
    let mut files = BTreeMap::new();
    collect_files(&repo.join("objects/pack"), &repo.join("objects/pack"), &mut files);
    let map = &files.iter().find(|(name, _)| name.ends_with(".bitmap")).expect("no bitmap written").1[..];
    assert!(map.starts_with(b"BITM"));
    let entries = u32::from_be_bytes(map[8..12].try_into().unwrap());

    let mut pos = 32;
    let read = |pos: &mut usize| {
        let mut ewah = EwahBitmap::new();
        let len = ewah.read_mmap(&map[*pos..]).unwrap();
        let raw = &map[*pos..*pos + len];
        *pos += len;
        (ewah, raw)
    };
    let serialized = |ewah: &EwahBitmap| {
        let mut out = Vec::new();
        ewah.serialize_strbuf(&mut out);
        out
    };
    let mut results = Vec::new();
    for i in 0..4 {
        // The type bitmaps are built with ewah_set().
        let (ewah, raw) = read(&mut pos);
        let mut rebuilt = EwahBitmap::new();
        ewah.each_bit(|bit| rebuilt.set(bit));
        results.push((format!("type {i}"), serialized(&rebuilt) == raw && serialized(&ewah) == raw));
    }
    let mut full: Vec<EwahBitmap> = Vec::new();
    for i in 0..entries {
        // The others come from bitmap_to_ewah(), possibly XORed.
        let xor_offset = usize::from(map[pos + 4]);
        pos += 6;
        let (stored, raw) = read(&mut pos);
        let mut resolved = Bitmap::from_ewah(&stored);
        let rebuilt = if xor_offset > 0 {
            let base = &full[full.len() - xor_offset];
            let mut plain = EwahBitmap::new();
            ewah_xor(&stored, base, &mut plain);
            resolved = Bitmap::from_ewah(&plain);
            let mut rebuilt = EwahBitmap::new();
            ewah_xor(&resolved.to_ewah(), base, &mut rebuilt);
            rebuilt
        } else {
            resolved.to_ewah()
        };
        results.push((format!("commit {i} xor {xor_offset}"), serialized(&rebuilt) == raw));
        full.push(resolved.to_ewah());
    }
    for (what, same) in results {
        ctx.check("bitmap", &what, same);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, build, repo, rest @ ..] = &args[..] else {
        eprintln!("usage: diffalgo_compare <upstream-build-dir> <upstream-source-repo> [<seed>]");
        gitcore::stdio::exit(2);
    };
    let seed = rest.first().map_or(1, |s| s.parse().expect("the seed is a number"));
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed);
    let build = fs::canonicalize(build).expect("no such build directory");
    let repo = fs::canonicalize(repo).expect("no such source repository");
    let tmp = std::env::temp_dir().join(format!("diffalgo-compare-{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    let tmp = fs::canonicalize(tmp).unwrap();
    let mut ctx =
        Ctx { git: build.join("git"), test_tool: build.join("t/helper/test-tool"), tmp, checks: BTreeMap::new() };

    let small = generated(&mut rng, 250);
    let big = expensive(&mut rng);
    let real = real(&ctx, &repo);

    compare_diffs(&mut ctx, "generated diff", &small, &VARIANTS);
    compare_diffs(&mut ctx, "expensive diff", &big, &VARIANTS[..2]);
    compare_diffs(&mut ctx, "snake diff", &snakes(&mut Rng(seed + 1)), &VARIANTS[..1]);
    compare_diffs(&mut ctx, "indent diff", &indented(&mut Rng(seed + 2), 300), &VARIANTS[..2]);
    compare_diffs(&mut ctx, "real diff", &real, &VARIANTS);
    compare_histogram_failure(&mut ctx);

    compare_merges(&mut ctx, "generated merge", &mut rng, &small, 3);
    compare_merges(&mut ctx, "expensive merge", &mut rng, &big, 4);
    compare_merges(&mut ctx, "real merge", &mut rng, &real, 3);

    let noise: Vec<Vec<u8>> =
        (0..8).map(|i| (0..40_000 << (i % 4)).map(|_| rng.below([256, 256, 2, 1][i / 2]) as u8).collect()).collect();
    let mut pairs: Vec<(&[u8], &[u8])> = Vec::new();
    for (_, [base, ours, theirs]) in small.iter().take(80).chain(&big).chain(real.iter().take(60)) {
        pairs.extend([(&base[..], &ours[..]), (theirs, base)]);
    }
    pairs.extend(noise.windows(2).map(|w| (&w[0][..], &w[1][..])));
    pairs.extend(noise.iter().map(|n| (&n[..], &n[n.len() / 3..])));
    compare_deltas(&mut ctx, &mut rng, &pairs);

    let mut inputs: Vec<&[u8]> = noise.iter().map(Vec::as_slice).collect();
    inputs.extend(small.iter().take(20).chain(&big).chain(real.iter().take(40)).map(|(_, t)| &t[0][..]));
    compare_zlib(&mut ctx, &inputs);
    compare_bitmaps(&mut ctx, &mut rng);

    let mut failures = 0;
    for (kind, (total, failed)) in &ctx.checks {
        println!("{kind}: {total} checks, {failed} mismatches");
        failures += failed;
    }
    if failures > 0 {
        println!("inputs kept in {}", ctx.tmp.display());
        gitcore::stdio::exit(1);
    }
    let _ = fs::remove_dir_all(&ctx.tmp);
}
