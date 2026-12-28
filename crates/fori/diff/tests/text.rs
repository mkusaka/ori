#![forbid(unsafe_code)]
use fori_diff::text::{
    Unified, Whitespace, Workspace, is_binary,
    rename::{self, File, Signature},
};
use std::{error::Error, fs, path::PathBuf, process::Command};

type Test<T = ()> = Result<T, Box<dyn Error>>;
struct Fixture {
    root: PathBuf,
    git: PathBuf,
}
impl Fixture {
    fn new(name: &str) -> Test<Self> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let git = git.canonicalize().map_err(|e| format!("set FORI_GIT to the upstream Git executable: {e}"))?;
        let root = std::env::temp_dir().join(format!("fori-text-{name}-{}", std::process::id()));
        fs::create_dir(&root)?;
        Ok(Self { root, git })
    }
    fn command(&self) -> Command {
        let mut c = Command::new(&self.git);
        c.env_clear()
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "C")
            .current_dir(&self.root);
        c
    }
    fn run(&self, args: &[&str]) -> Test<String> {
        let out = self.command().args(args).output()?;
        if !out.status.success() {
            return Err(format!("{args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
        }
        Ok(String::from_utf8(out.stdout)?)
    }
    fn tree(&self, files: &[(String, Vec<u8>)]) -> Test<String> {
        for (name, data) in files {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
            fs::write(path, data)?;
        }
        self.run(&["add", "-A"])?;
        let tree = self.run(&["write-tree"])?;
        for (name, _) in files {
            fs::remove_file(self.root.join(name))?;
        }
        Ok(tree.trim().into())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
struct Random(u64);
impl Random {
    fn draw(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 32) as usize % bound
    }
    fn files(&mut self, prefix: &str) -> Vec<(String, Vec<u8>)> {
        let mut files = Vec::new();
        for i in 0..32 {
            let mut data = Vec::new();
            let family = i % 6;
            if family == 1 {
                data.push(0);
            }
            for n in 0..10 {
                let width = if family == 1 { 64 } else { 8 };
                let c = if self.draw(5) == 0 { self.draw(10) } else { n };
                data.extend(std::iter::repeat_n((family * 16 + c + 1) as u8, width));
                if family == 2 {
                    data.push(b'\r');
                }
                if n != 9 && family != 1 {
                    data.push(b'\n');
                }
            }
            files.push((format!("{prefix}{i:02}/f{}", if i < 15 { i } else { i % 8 }), data));
        }
        files
    }
}
fn inputs(files: &[(String, Vec<u8>)]) -> (Vec<File<'_, &[u8]>>, Vec<Signature>) {
    files
        .iter()
        .map(|(name, data)| {
            (File { path: name.as_bytes(), mode: 0o100644, id: data.as_slice() }, Signature::new(data, is_binary(data)))
        })
        .unzip()
}
impl Random {
    fn text(&mut self, len: usize) -> Vec<u8> {
        let lines: &[&[u8]] = &[b"a", b"b", b"", b"    a", b"\tb", b"}", b"void f() {", b"  ", b"a ", b"a  b", b"a b"];
        let mut data = Vec::new();
        for _ in 0..len {
            data.extend_from_slice(lines[self.draw(lines.len())]);
            if self.draw(5) == 0 {
                data.push(b'\r');
            }
            data.push(b'\n');
        }
        if self.draw(3) == 0 {
            data.pop();
        }
        data
    }
}
fn patches(count: usize) -> Test {
    let f = Fixture::new("patch")?;
    let mut rng = Random(614);
    let mut pairs = Vec::new();
    for i in 0..count {
        let n = if i == 0 { 600 } else { rng.draw(50) };
        let m = if i == 0 { 600 } else { rng.draw(50) };
        let a = rng.text(n);
        let mut b = rng.text(m);
        if i % 3 == 1 && a.len() > 6 {
            b.splice(..0, a.iter().copied().cycle().skip(5).take(a.len()));
        }
        if i % 17 == 4 {
            b.insert(0, 0);
        }
        if i % 7 == 6 && a.len() > 8 {
            let mid = a.len() / 2;
            b.clear();
            b.extend_from_slice(&a[mid..]);
            b.extend_from_slice(&a[..mid]);
        }
        pairs.push((a, b));
    }
    check_pairs(&f, &pairs)
}
#[test]
fn long_snakes_and_frequency_cutoffs() -> Test {
    let f = Fixture::new("frontiers")?;
    let mut rng = Random(311);
    let mut old = rng.text(850);
    let mut new = rng.text(870);
    let common = b"    }\n".repeat(180);
    old.extend_from_slice(&common);
    new.extend_from_slice(&common);
    old.extend(rng.text(920));
    new.extend(rng.text(800));
    let mut rare = b"unmatched\n".repeat(50);
    rare.extend_from_slice(b"    }\n");
    rare.extend(b"absent\n".repeat(50));
    let mut many = b"x\n".repeat(1000);
    let mut other = b"x\n".repeat(999);
    many.extend_from_slice(b"more\n");
    other.extend_from_slice(b"less\n");
    check_pairs(&f, &[(old, new), (rare, common), (many, other)])
}
fn check_pairs(f: &Fixture, pairs: &[(Vec<u8>, Vec<u8>)]) -> Test {
    let count = pairs.len();
    fs::create_dir(f.root.join("a"))?;
    fs::create_dir(f.root.join("b"))?;
    for (i, (a, b)) in pairs.iter().enumerate() {
        fs::write(f.root.join(format!("a/{i}")), a)?;
        fs::write(f.root.join(format!("b/{i}")), b)?;
    }
    let mut workspace = Workspace::default();
    let modes = [
        "--diff-algorithm=myers",
        "--patience",
        "--histogram",
        "--anchored=a",
        "--minimal",
        "-w",
        "-b",
        "--ignore-cr-at-eol",
        "--ignore-space-at-eol",
        "--ignore-blank-lines",
        "--no-indent-heuristic",
        "--text",
        "-U0",
        "--inter-hunk-context=4",
    ];
    let mut bytes = 0usize;
    for arg in modes {
        let mut options = Unified::default();
        match arg {
            "--patience" => options.diff.algorithm = fori_diff::text::Algorithm::Patience(&[]),
            "--anchored=a" => options.diff.algorithm = fori_diff::text::Algorithm::Patience(&[b"a"]),
            "--histogram" => options.diff.algorithm = fori_diff::text::Algorithm::Histogram,
            "--minimal" => options.diff.minimal = true,
            "-w" => options.diff.whitespace = Whitespace::IgnoreAll,
            "-b" => options.diff.whitespace = Whitespace::IgnoreChange,
            "--ignore-cr-at-eol" => options.diff.whitespace = Whitespace::IgnoreCrAtEol,
            "--ignore-space-at-eol" => options.diff.whitespace = Whitespace::IgnoreSpaceAtEol,
            "--ignore-blank-lines" => options.diff.ignore_blank_lines = true,
            "--no-indent-heuristic" => options.diff.indent_heuristic = false,
            "--text" => options.force_text = true,
            "-U0" => options.context = 0,
            "--inter-hunk-context=4" => options.inter_hunk = 4,
            _ => (),
        }

        let output = f.command().args(["diff", "--no-index", "--no-color", arg, "a", "b"]).output()?;
        assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
        let mut expected = vec![Vec::new(); count];
        let mut binary = vec![false; count];
        let mut index = None;
        for line in output.stdout.split_inclusive(|&c| c == b'\n') {
            if line.starts_with(b"diff --git ") {
                index = None;
            } else if let Some(path) = line.strip_prefix(b"Binary files a/a/") {
                let number = path.split(|&c| c == b' ').next().ok_or("binary path")?;
                binary[std::str::from_utf8(number)?.parse::<usize>()?] = true;
            } else if index.is_none()
                && let Some(path) = line.strip_prefix(b"+++ b/b/")
            {
                index = Some(std::str::from_utf8(path)?.trim().parse::<usize>()?);
            } else if let Some(i) = index {
                expected[i].extend_from_slice(line);
            }
        }
        for (i, (a, b)) in pairs.iter().enumerate() {
            let mut body = Vec::new();
            let stat = workspace.unified(a, b, options, &mut body)?;
            assert_eq!(binary[i], matches!(stat, fori_diff::text::Stat::Binary { .. }), "{arg} pair {i}");
            bytes += body.len();
            if body != expected[i] {
                let pretty = |v: &[u8]| String::from_utf8_lossy(v).into_owned();
                let k = body.iter().zip(&expected[i]).take_while(|(x, y)| x == y).count();
                let around = |s: &[u8]| pretty(&s[k.saturating_sub(80)..s.len().min(k + 80)]);
                panic!("{arg} pair {i} at {k}: actual {:?} expected {:?}", around(&body), around(&expected[i]));
            }
        }
    }
    eprintln!(
        "PASS git diff --no-index: {count} pairs x {} modes, {bytes} hunk bytes equal, binary flags equal: {}",
        modes.len(),
        modes.join(" ")
    );
    Ok(())
}
#[test]
fn random_patches() -> Test {
    let count = std::env::var("FORI_TEXT_PAIRS").ok().map(|s| s.parse()).transpose()?.unwrap_or(64);
    eprintln!("{count} random pairs: repeated lines, moved blocks, indented code, CRLF, incomplete lines, binary");
    patches(count)
}

#[test]
#[ignore = "requires FORI_GIT_SOURCE with Git v2.98.0 history"]
fn history_patches() -> Test {
    let f = Fixture::new("history")?;
    let source = std::env::var("FORI_GIT_SOURCE")?;
    let mut pairs = Vec::new();
    for path in ["diff.c", "xdiff/xdiffi.c", "builtin/log.c", "merge-ort.c"] {
        let commits = f.run(&["-C", &source, "log", "-5", "--format=%H", "v2.98.0", "--", path])?;
        let mut previous = None;
        for rev in commits.lines() {
            let object = f.command().args(["-C", &source, "show", &format!("{rev}:{path}")]).output()?;
            assert!(object.status.success());
            if let Some(new) = previous.replace(object.stdout.clone()) {
                pairs.push((object.stdout, new));
            }
        }
    }
    eprintln!("{} Git C history pairs, 14 Git diff modes", pairs.len());
    assert!(pairs.len() >= 8);
    let mut merger = Merger::default();
    let mut triples = 0;
    for window in pairs.windows(2) {
        if let [(base, ours), (theirs, middle)] = window
            && base == middle
        {
            check_merge(&f, &mut merger, triples, base, ours, theirs)?;
            triples += 1;
        }
    }
    eprintln!(
        "PASS git merge-file -p: {triples} Git C history triples byte-identical merge/diff3/zdiff3/ours/theirs/union"
    );
    assert!(triples >= 4);
    check_pairs(&f, &pairs)
}

#[test]
#[ignore = "requires FORI_GIT_SOURCE with t/t4018"]
fn builtin_headers() -> Test {
    let f = Fixture::new("headers")?;
    f.run(&["init", "-q"])?;
    fs::create_dir(f.root.join("a"))?;
    fs::create_dir(f.root.join("b"))?;
    let source = PathBuf::from(std::env::var_os("FORI_GIT_SOURCE").ok_or("need FORI_GIT_SOURCE")?);
    let mut names = Vec::new();
    let mut attrs = String::new();
    for file in fs::read_dir(source.join("t/t4018"))? {
        let file = file?;
        let name = file.file_name().into_string().map_err(|_| "filename")?;
        let Some((driver, _)) = name.split_once('-') else {
            continue;
        };
        if driver.starts_with("custom") {
            continue;
        }
        let old = fs::read(file.path())?;
        let new = String::from_utf8(old.clone())?.replace("ChangeMe", "IWasChanged");
        fs::write(f.root.join("a").join(&name), old)?;
        fs::write(f.root.join("b").join(&name), new)?;
        attrs.push_str(&format!("{name} diff={driver}\n"));
        names.push(name);
    }
    fs::write(f.root.join(".gitattributes"), attrs)?;
    let result = f.command().args(["diff", "--no-index", "-U1", "a", "b"]).output()?;
    assert_eq!(result.status.code(), Some(1));
    let mut workspace = Workspace::default();
    let mut expected = std::collections::BTreeMap::new();
    let mut name = None;
    for line in result.stdout.split_inclusive(|&c| c == b'\n') {
        if line.starts_with(b"diff --git ") {
            name = None;
        } else if let Some(path) = line.strip_prefix(b"+++ b/b/") {
            name = Some(std::str::from_utf8(path)?.trim());
        } else if let Some(key) = name {
            expected.entry(key).or_insert_with(Vec::new).extend_from_slice(line);
        }
    }
    eprintln!("{} upstream function header fixtures", names.len());
    assert!(names.len() > 150);
    for name in names {
        let old = fs::read(f.root.join("a").join(&name))?;
        let new = fs::read(f.root.join("b").join(&name))?;
        let driver = name.split_once('-').ok_or("driver")?.0;
        let mut actual = Vec::new();
        workspace.unified(&old, &new, Unified { context: 1, driver, ..Unified::default() }, &mut actual)?;
        let upstream = expected.get(name.as_str()).ok_or_else(|| format!("missing {name}"))?;
        assert_eq!(&actual, upstream, "{name}");
    }
    Ok(())
}

#[test]
fn stats() -> Test {
    use fori_diff::text::{ShortStat, Stat};
    let f = Fixture::new("stat")?;
    fs::create_dir(f.root.join("a"))?;
    fs::create_dir(f.root.join("b"))?;
    let mut workspace = Workspace::default();
    let mut totals = ShortStat::default();
    let mut expected = String::new();
    for (name, old, new) in
        [("file", b"1\n2\n3\n".as_slice(), b"1\n4".as_slice()), ("bin", b"\0old", b"\0new!"), ("empty", b"", b"line\n")]
    {
        fs::write(f.root.join("a").join(name), old)?;
        fs::write(f.root.join("b").join(name), new)?;
        let mut body = Vec::new();
        let stat = workspace.unified(old, new, Unified::default(), &mut body)?;
        assert_eq!(workspace.stat(old, new, Unified::default())?, stat);
        totals.record(stat);
        match stat {
            Stat::Binary { old, new } => {
                assert_eq!((old, new), (4, 5));
                assert!(body.is_empty());
                expected.push_str("-\t-\t");
            }
            Stat::Text { added, deleted } => expected.push_str(&format!("{added}\t{deleted}\t")),
        }
        expected.push_str(&format!("{{a => b}}/{name}\n"));
    }
    let result = f.command().args(["diff", "--no-index", "--stat", "--numstat", "--shortstat", "a", "b"]).output()?;
    let output = String::from_utf8(result.stdout)?;
    for line in expected.lines() {
        assert!(output.lines().any(|s| s == line), "{line:?} not found in {output:?}");
    }
    assert!(
        output.contains(&format!(
            "{} files changed, {} insertions(+), {} deletions(-)",
            totals.files, totals.added, totals.deleted
        )),
        "{output}"
    );
    assert!(output.contains("Bin 4 -> 5 bytes"));
    Ok(())
}

use fori_diff::text::merge::{Favor, Merger, Settings, Style};
#[test]
fn random_merges() -> Test {
    let f = Fixture::new("merge")?;
    let mut rng = Random(98);
    let mut merger = Merger::default();
    let count = std::env::var("FORI_TEXT_MERGES").ok().map(|s| s.parse()).transpose()?.unwrap_or(24);

    for index in 0..count {
        let mut base = rng.text(24);
        let mut ours = rng.text(22);
        let mut theirs = rng.text(23);
        if index % 2 == 0 {
            ours.clear();
            theirs.clear();
            for line in base.split_inclusive(|&c| c == b'\n') {
                for side in [&mut ours, &mut theirs] {
                    match rng.draw(6) {
                        0 => (),
                        1 => side.extend(rng.text(2)),
                        _ => side.extend_from_slice(line),
                    }
                }
            }
        }
        if index == 1 {
            base = b"a\r\nb\r\n".to_vec();
            ours = b"x\r\ny".to_vec();
            theirs = b"x\r\nz".to_vec();
        }
        check_merge(&f, &mut merger, index, &base, &ours, &theirs)?;
    }
    eprintln!(
        "PASS git merge-file -p: {count} random triples byte-identical merge/diff3/zdiff3; first 16 also ours/theirs/union, marker size 9, labels O/B/T"
    );
    Ok(())
}
fn check_merge(f: &Fixture, merger: &mut Merger, index: usize, base: &[u8], ours: &[u8], theirs: &[u8]) -> Test {
    for (name, bytes) in [("base", base), ("ours", ours), ("theirs", theirs)] {
        fs::write(f.root.join(name), bytes)?;
    }
    for arg in ["--diff-algorithm=myers", "--diff3", "--zdiff3", "--ours", "--theirs", "--union"]
        .into_iter()
        .take(if index < 16 { 6 } else { 3 })
    {
        let mut settings = Settings { ours: b"O", base: b"B", theirs: b"T", marker_size: 9, ..Settings::default() };
        match arg {
            "--diff3" => settings.style = Style::Diff3,
            "--zdiff3" => settings.style = Style::ZDiff3,
            "--ours" => settings.favor = Favor::Ours,
            "--theirs" => settings.favor = Favor::Theirs,
            "--union" => settings.favor = Favor::Union,
            _ => (),
        }
        let expected = f
            .command()
            .args([
                "merge-file",
                "-p",
                arg,
                "--marker-size=9",
                "-L",
                "O",
                "-L",
                "B",
                "-L",
                "T",
                "ours",
                "base",
                "theirs",
            ])
            .output()?;
        let actual = merger.merge_file(base, ours, theirs, settings)?;
        assert_eq!(
            expected.status.code(),
            Some(actual.conflicts.min(127) as i32),
            "{arg} {index}: {}",
            String::from_utf8_lossy(&expected.stderr)
        );
        if actual.data != expected.stdout {
            let k = actual.data.iter().zip(&expected.stdout).take_while(|(x, y)| x == y).count();
            let around = |s: &[u8]| String::from_utf8_lossy(&s[k.saturating_sub(80)..s.len().min(k + 80)]).into_owned();
            panic!("{arg} {index} byte {k}: actual {:?} expected {:?}", around(&actual.data), around(&expected.stdout));
        }
    }
    Ok(())
}

// Batch the oracle, not the implementation under test. The base consists
// exclusively of unique keys. Surviving keys stay in order; no replacement
// can match a key. Thus the two base scripts have no alignment choices.
// Four shared alphanumeric lines prevent conflict coalescing across cases.
#[test]
fn independent_replacements() -> Test {
    let f = Fixture::new("replacements")?;
    let mut rng = Random(781);
    let mut files = [Vec::new(), Vec::new(), Vec::new()];
    let mut ends = Vec::new();
    for case in 0..3072 {
        let [base, ours, theirs] = &mut files;
        for n in 0..4 {
            let key = format!("case {case} boundary {n}\n");
            for side in [&mut *base, &mut *ours, &mut *theirs] {
                side.extend_from_slice(key.as_bytes());
            }
        }
        for n in 0..=rng.draw(6) {
            let key = format!("old {case} {n}\n");
            base.extend_from_slice(key.as_bytes());
            for side in [&mut *ours, &mut *theirs] {
                match rng.draw(6) {
                    0 => (),
                    1 | 2 => side.extend_from_slice(key.as_bytes()),
                    _ => {
                        let len = 1 + rng.draw(7);
                        side.extend(rng.text(len));
                        if !side.ends_with(b"\n") {
                            side.push(b'\n');
                        }
                    }
                }
            }
        }
        ends.push([base.len(), ours.len(), theirs.len()]);
    }
    for (name, bytes) in ["base", "ours", "theirs"].into_iter().zip(&files) {
        fs::write(f.root.join(name), bytes)?;
    }
    let mut merger = Merger::default();
    for (style, flag) in
        [(Style::Merge, "--diff-algorithm=myers"), (Style::Diff3, "--diff3"), (Style::ZDiff3, "--zdiff3")]
    {
        let expected = f.command().args(["merge-file", "-p", flag, "ours", "base", "theirs"]).output()?;
        let settings = Settings { style, base: b"base", ours: b"ours", theirs: b"theirs", ..Settings::default() };
        let mut start = [0; 3];
        let mut consumed = 0;
        let mut conflicts = 0;
        for (case, &end) in ends.iter().enumerate() {
            let [base, ours, theirs] = std::array::from_fn(|i| &files[i][start[i]..end[i]]);
            let result = merger.merge_file(base, ours, theirs, settings)?;
            let next = consumed + result.data.len();
            assert_eq!(expected.stdout.get(consumed..next), Some(result.data.as_slice()), "{style:?} case {case}");
            conflicts += result.conflicts;
            consumed = next;
            start = end;
        }
        assert_eq!(expected.status.code(), Some(conflicts.min(127) as i32));
        assert_eq!(expected.stdout.len(), consumed);
        eprintln!(
            "PASS git merge-file -p {style:?}: {} independent random replacement triples, {conflicts} conflicts, {consumed} bytes equal",
            ends.len()
        );
    }
    Ok(())
}

#[test]
fn binary_merge() -> Test {
    let f = Fixture::new("binary")?;
    let (base, ours, theirs) = (&b"base"[..], &b"\0ours"[..], &b"theirs"[..]);
    for (name, data) in [("ours", ours), ("base", base), ("theirs", theirs)] {
        fs::write(f.root.join(name), data)?;
    }
    let mut merger = Merger::default();
    for style in ["--diff-algorithm=myers", "--diff3", "--zdiff3"] {
        let expected = f.command().args(["merge-file", "-p", style, "ours", "base", "theirs"]).output()?;
        assert!(!expected.status.success() && expected.stdout.is_empty());
        assert!(merger.merge_file(base, ours, theirs, Settings::default()).is_err());
    }
    let tentative = merger.merge(base, ours, theirs, Settings::default());
    assert!(tentative.binary);
    assert_eq!(tentative.data, ours);
    assert_eq!(tentative.conflicts, 1);
    let favored = merger.merge(base, ours, theirs, Settings { favor: Favor::Theirs, ..Settings::default() });
    assert_eq!(favored.data, theirs);
    assert_eq!(favored.conflicts, 0);
    Ok(())
}
#[test]
fn random_renames() -> Test {
    let f = Fixture::new("rename")?;
    f.run(&["init", "-q"])?;
    let mut rng = Random(42);
    let mut matched = 0;
    for _ in 0..3 {
        let a = rng.files("a");
        let b = rng.files("b");
        let old = f.tree(&a)?;
        let new = f.tree(&b)?;
        let (src, x) = inputs(&a);
        let (dst, y) = inputs(&b);
        for (percent, limit) in [(50, 0), (40, 3), (100, 0), (75, 0)] {
            let output = f.run(&[
                "diff-tree",
                "-r",
                "--name-status",
                "--diff-filter=R",
                &format!("-M{percent}%"),
                &format!("-l{limit}"),
                &old,
                &new,
            ])?;
            let found = rename::select(&src, &dst, percent * 600, limit, |i, j| x[i].score(&y[j]));
            let mut actual: Vec<_> = found
                .pairs
                .iter()
                .map(|p| format!("R{:03}\t{}\t{}", p.score / 600, a[p.source].0, b[p.destination].0))
                .collect();
            let mut expected: Vec<_> = output.lines().collect();
            actual.sort();
            expected.sort();
            assert_eq!(actual, expected, "{percent}% limit {limit}");
            matched += actual.len();
        }
    }
    eprintln!(
        "PASS git diff-tree -M: 3 random tree pairs x (-M50% -l0, -M40% -l3, -M100% -l0, -M75% -l0): {matched} identical source/destination/score tuples"
    );
    Ok(())
}
