use super::*;
use fori_diff::{
    merge::{Base, recursive},
    text::merge::Style,
};

fn histories(count: usize) -> Vec<String> {
    let mut seed = 71u64;
    let mut data: Vec<_> = include_str!("recursive.txt")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .map(str::to_owned)
        .collect();
    for i in 0..count {
        let mut snapshots = vec![];
        for _ in 0..5 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            snapshots.push(format!("file=common:{}:end", seed >> 60));
        }
        data.push(format!("random-{i} {}", snapshots.join("|")));
    }
    data
}

fn crosses<H: HashKind>(count: usize) -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-cross-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::<H>::default();
    let mut stream = Vec::new();
    let mut cases = Vec::new();
    let mut requests = String::new();
    let histories = histories(count);
    for (n, row) in histories.iter().enumerate() {
        let (name, trees) = row.split_once(' ').ok_or_else(|| Error::invalid("scenario"))?;
        let mut roots = Vec::new();
        let start = 7 * n + 1;
        for (i, tree) in trees.split('|').enumerate() {
            let mark = start + i;
            let parents = match i {
                0 => String::new(),
                1 | 2 => format!("from :{start}\n"),
                3 | 5 => format!("from :{}\nmerge :{}\n", mark - 2, mark - 1),
                _ => format!("from :{}\nmerge :{}\n", mark - 2, mark - 3),
            };
            stream.extend_from_slice(format!("commit refs/heads/c{mark}\nmark :{mark}\ncommitter T <t@example.org> {} +0000\ndata 1\nx\n{parents}deleteall\n",1000000000+mark).as_bytes());
            roots.push(scenarios::snapshot(&mut db, &mut stream, tree)?);
        }
        assert!(matches!(roots.len(), 5 | 7));
        let tip = roots.len() - 2;
        for (l, r) in [(tip, tip + 1), (tip + 1, tip)] {
            let left = format!("c{}", start + l);
            let right = format!("c{}", start + r);
            writeln!(requests, "{left} {right}").map_err(|_| Error::invalid("request"))?;
            cases.push((name, start, roots.clone(), [roots[l], roots[r]], left, right));
        }
    }
    repo.run(&["fast-import", "--quiet", "--export-marks=marks"], &stream)?;
    let marks = std::fs::read(repo.0.join("marks")).map_err(|e| Error::io("read marks", &repo.0, e))?;
    let mut ids = BTreeMap::new();
    for line in marks.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut parts = line.split(|&b| b == b' ');
        let key = parts.next().unwrap_or_default();
        ids.insert(key, Id::<H>::parse(parts.next().unwrap_or_default())?);
    }
    let mut failures = vec![];
    for (config, style) in [("merge", Style::Merge), ("diff3", Style::Diff3), ("zdiff3", Style::ZDiff3)] {
        let output = repo.run(
            &[
                "-c",
                &format!("merge.conflictStyle={config}"),
                "merge-tree",
                "--stdin",
                "-z",
                "--write-tree",
                "--messages",
            ],
            requests.as_bytes(),
        )?;
        let mut fields = output.split(|&b| b == 0);
        for (n, (name, start, roots, heads, left, right)) in cases.iter().enumerate() {
            let base = |i: usize| -> Result<Base<H>> {
                let name = format!(":{}", start + i);
                let commit = *ids.get(name.as_bytes()).ok_or_else(|| Error::invalid("mark"))?;
                Ok(Base {
                    tree: *roots.get(i).ok_or_else(|| Error::invalid("tree"))?,
                    commit,
                    label: commit.hex().as_bytes().iter().take(7).copied().collect(),
                })
            };
            let opts = Options { style, labels: [b"", left.as_bytes(), right.as_bytes()], ..Options::default() };
            let first = roots.len() - 4;
            let result = recursive(&db, *heads, &[base(first)?, base(first + 1)?], &opts, |_, right| {
                if right == base(4)?.commit { Ok(vec![base(1)?, base(2)?]) } else { Ok(vec![base(0)?]) }
            })?;
            checkout::verify(&db, heads[0], &result)?;
            if check(&mut fields, result, n).is_err() {
                failures.push((name, n, config));
            }
        }
        assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
        assert!(failures.is_empty(), "{failures:?}");
        eprintln!("{} {} directed criss-cross merges ({config}) matched git merge-tree", cases.len(), H::FORMAT.name());
    }
    Ok(())
}
#[test]
fn recursive_batch() -> Result<()> {
    crosses::<Sha1>(24)?;
    crosses::<Sha256>(24)
}
