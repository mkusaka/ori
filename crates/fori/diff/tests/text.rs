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
    fs::create_dir(f.root.join("a"))?;
    fs::create_dir(f.root.join("b"))?;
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
        fs::write(f.root.join(format!("a/{i}")), &a)?;
        fs::write(f.root.join(format!("b/{i}")), &b)?;
        pairs.push((a, b));
    }
    let mut workspace = Workspace::default();
    for arg in [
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
        "-U0",
        "--inter-hunk-context=4",
    ] {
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
            "-U0" => options.context = 0,
            "--inter-hunk-context=4" => options.inter_hunk = 4,
            _ => (),
        }
        let output = f.command().args(["diff", "--no-index", "--no-color", arg, "a", "b"]).output()?;
        assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
        let mut expected = vec![Vec::new(); count];
        let mut index = None;
        for line in output.stdout.split_inclusive(|&c| c == b'\n') {
            if line.starts_with(b"diff --git ") {
                index = None;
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
            workspace.unified(a, b, options, &mut body);
            if body != expected[i] {
                let pretty = |v: &[u8]| String::from_utf8_lossy(v).into_owned();
                let k = body.iter().zip(&expected[i]).take_while(|(x, y)| x == y).count();
                let around = |s: &[u8]| pretty(&s[k.saturating_sub(80)..s.len().min(k + 80)]);
                panic!("{arg} pair {i} at {k}: actual {:?} expected {:?}", around(&body), around(&expected[i]));
            }
        }
    }
    Ok(())
}
#[test]
fn random_patches() -> Test {
    patches(64)
}

#[test]
fn random_merges() -> Test {
    use fori_diff::text::merge::{Favor, Merger, Settings, Style};
    let f = Fixture::new("merge")?;
    let mut rng = Random(98);
    let mut merger = Merger::default();
    for index in 0..16 {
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
        for (name, bytes) in [("base", &base), ("ours", &ours), ("theirs", &theirs)] {
            fs::write(f.root.join(name), bytes)?;
        }
        for arg in ["--diff-algorithm=myers", "--diff3", "--zdiff3", "--ours", "--theirs", "--union"] {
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
            let actual = merger.merge(&base, &ours, &theirs, settings);
            assert_eq!(
                expected.status.code(),
                Some(actual.conflicts.min(127) as i32),
                "{arg} {index}: {}",
                String::from_utf8_lossy(&expected.stderr)
            );
            if actual.data != expected.stdout {
                panic!(
                    "{arg} {index}: actual {:?} expected {:?}",
                    String::from_utf8_lossy(&actual.data),
                    String::from_utf8_lossy(&expected.stdout)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn random_renames() -> Test {
    let f = Fixture::new("rename")?;
    f.run(&["init", "-q"])?;
    let mut rng = Random(42);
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
        }
    }
    Ok(())
}
