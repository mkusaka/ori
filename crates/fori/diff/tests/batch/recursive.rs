use super::*;
use fori_diff::{
    merge::{Base, recursive},
    text::merge::Style,
};

fn crosses<H: HashKind>(count: usize) -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-cross-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::<H>::default();
    let mut stream = String::new();
    let mut cases = Vec::new();
    let mut requests = String::new();
    let mut seed = 71u64;
    for n in 0..count {
        let mut roots = [Id::null(); 5];
        let start = 5 * n + 1;
        for (i, tree) in roots.iter_mut().enumerate() {
            let mark = start + i;
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let data = format!("common\n{}\nend\n", seed >> 60);
            let item = db.add(0o100644, data.as_bytes().to_vec())?;
            *tree = db.tree(&[(b"file", item)])?;
            let parents = match i {
                0 => String::new(),
                1 | 2 => format!("from :{start}\n"),
                3 => format!("from :{}\nmerge :{}\n", start + 1, start + 2),
                _ => format!("from :{}\nmerge :{}\n", start + 2, start + 1),
            };
            writeln!(stream,"commit refs/heads/c{mark}\nmark :{mark}\ncommitter T <t@example.org> {} +0000\ndata 1\nx\n{parents}deleteall\nM 100644 inline file\ndata {}\n{data}\n",1000000000+mark,data.len()).map_err(|_|Error::invalid("import"))?;
        }
        let left = format!("c{}", start + 3);
        let right = format!("c{}", start + 4);
        writeln!(requests, "{left} {right}").map_err(|_| Error::invalid("request"))?;
        cases.push((roots, left, right));
    }
    repo.run(&["fast-import", "--quiet", "--export-marks=marks"], stream.as_bytes())?;
    let marks = std::fs::read(repo.0.join("marks")).map_err(|e| Error::io("read marks", &repo.0, e))?;
    let mut ids = BTreeMap::new();
    for line in marks.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut parts = line.split(|&b| b == b' ');
        let key = parts.next().unwrap_or_default();
        ids.insert(key, Id::<H>::parse(parts.next().unwrap_or_default())?);
    }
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
        for (n, (roots, left, right)) in cases.iter().enumerate() {
            let base = |i: usize| -> Result<Base<H>> {
                let name = format!(":{}", 5 * n + i + 1);
                let commit = *ids.get(name.as_bytes()).ok_or_else(|| Error::invalid("mark"))?;
                Ok(Base {
                    tree: *roots.get(i).ok_or_else(|| Error::invalid("tree"))?,
                    commit,
                    label: commit.hex().as_bytes().iter().take(7).copied().collect(),
                })
            };
            let opts = Options { style, labels: [b"", left.as_bytes(), right.as_bytes()], ..Options::default() };
            let result = recursive(&db, [roots[3], roots[4]], &[base(1)?, base(2)?], &opts, |_, _| Ok(vec![base(0)?]))?;
            check(&mut fields, result, n)?;
        }
        assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
        eprintln!("{count} {} criss-cross merges ({config}) matched git merge-tree", H::FORMAT.name());
    }
    Ok(())
}
#[test]
fn recursive_batch() -> Result<()> {
    crosses::<Sha1>(24)?;
    crosses::<Sha256>(24)
}
