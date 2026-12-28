//! Small tree descriptions for the public Git merge tests. Each row builds
//! three real commits; a single merge-tree process checks the whole suite.
use super::*;
use fori_diff::{
    base_name_compare,
    merge::{DirectoryRenames, Renames, trees},
};

mod attributes;
mod index;
pub(super) fn snapshot<H: HashKind>(db: &mut Memory<H>, stream: &mut Vec<u8>, spec: &str) -> Result<Id<H>> {
    import_tree(db, stream, &edit(Files::new(), spec)?)
}

type Files = BTreeMap<String, (u32, Vec<u8>)>;
fn bad() -> Error {
    Error::invalid("invalid scenario")
}
fn body(s: &str) -> Result<Vec<u8>> {
    let mut data = String::new();
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = s.split(':');
    if s.starts_with('%') {
        parts.next();
        for n in 1..=10 {
            writeln!(data, "Random base content line {n}").map_err(|_| bad())?;
        }
    } else if s.starts_with('#') {
        let start =
            parts.next().and_then(|v| v.strip_prefix('#')).and_then(|v| v.parse::<u16>().ok()).ok_or_else(bad)?;
        let end = parts.next().and_then(|v| v.parse::<u16>().ok()).ok_or_else(bad)?;
        for n in start..=end {
            writeln!(data, "{n}").map_err(|_| bad())?;
        }
    }
    for line in parts {
        writeln!(data, "{}", line.replace('_', " ").replace("\\0", "\0")).map_err(|_| bad())?;
    }
    Ok(data.into_bytes())
}
fn edit(mut files: Files, changes: &str) -> Result<Files> {
    for token in changes.split_ascii_whitespace() {
        if let Some(extra) = token.strip_prefix("*=") {
            for (_, data) in files.values_mut() {
                data.extend(body(extra)?);
            }
        } else if token == "@88" {
            for i in 1..=88 {
                files.insert(format!("dir/unchanged/file_{i}"), (0o100644, format!("content {i}\n").into_bytes()));
            }
        } else if token.starts_with('-') || token.contains('>') {
            let (from, to) =
                token.split_once('>').map_or((token.trim_start_matches('-'), None), |(from, to)| (from, Some(to)));
            let old: Vec<_> = files
                .keys()
                .filter(|p| p.as_str() == from || p.strip_prefix(from).is_some_and(|s| s.starts_with('/')))
                .cloned()
                .collect();
            assert!(!old.is_empty(), "unknown move source {from}");
            for path in old {
                let item = files.remove(&path).ok_or_else(bad)?;
                if let Some(dest) = to {
                    files.insert(path.replacen(from, dest, 1), item);
                }
            }
        } else {
            let (mode, token) = if let Some(s) = token.strip_prefix('~') {
                (0o120000, s)
            } else if let Some(s) = token.strip_prefix('^') {
                (0o160000, s)
            } else if let Some(s) = token.strip_prefix('+') {
                (0o100755, s)
            } else {
                (0o100644, token)
            };
            let (path, content) = token.split_once('=').unwrap_or((token, token.rsplit('/').next().ok_or_else(bad)?));
            let bytes = if mode == 0o120000 { content.as_bytes().to_vec() } else { body(content)? };
            files.insert(path.to_owned(), (mode, bytes));
        }
    }
    Ok(files)
}
fn materialize<H: HashKind>(db: &mut Memory<H>, stream: &mut Vec<u8>, files: &Files) -> Result<Id<H>> {
    stream.extend_from_slice(
        b"commit refs/heads/scenarios\ncommitter T <t@example.org> 1000000000 +0000\ndata 1\nx\ndeleteall\n",
    );
    import_tree(db, stream, files)
}
fn import_tree<H: HashKind>(db: &mut Memory<H>, stream: &mut Vec<u8>, files: &Files) -> Result<Id<H>> {
    let mut dirs = BTreeMap::<&str, Vec<(&[u8], Item<H>)>>::new();
    dirs.entry("").or_default();
    for (path, (mode, bytes)) in files {
        let item = if *mode == 0o160000 {
            let id = hash_object(ObjectKind::Commit, bytes)?;
            stream.extend_from_slice(format!("M 160000 {id} {path}\n").as_bytes());
            Item { mode: *mode, id }
        } else {
            stream.extend_from_slice(format!("M {mode:o} inline {path}\ndata {}\n", bytes.len()).as_bytes());
            stream.extend_from_slice(bytes);
            stream.push(b'\n');
            db.add(*mode, bytes.clone())?
        };
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        dirs.entry(parent).or_default().push((name.as_bytes(), item));
    }
    stream.push(b'\n');
    while let Some((dir, mut children)) = dirs.pop_last() {
        children.sort_by(|a, b| base_name_compare(a.0, a.1.mode, b.0, b.1.mode));
        let id = db.tree(&children)?;
        if dir.is_empty() {
            return Ok(id);
        }
        let (parent, name) = dir.rsplit_once('/').unwrap_or(("", dir));
        dirs.entry(parent).or_default().push((name.as_bytes(), Item { mode: DIRECTORY, id }));
    }
    Err(bad())
}
fn suite<H: HashKind>(title: &str, data: &str, policies: &[DirectoryRenames]) -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-{title}-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::default();
    let mut cases = vec![];
    let mut stream = Vec::new();
    let mut requests = String::new();
    for row in data.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (name, rest) = row.split_once(' ').ok_or_else(bad)?;
        let mut parts = rest.split('|');
        let original = edit(Files::new(), parts.next().ok_or_else(bad)?)?;
        let mut tree = |files: &Files| materialize::<H>(&mut db, &mut stream, files);
        let base = tree(&original)?;
        let a = tree(&edit(original.clone(), parts.next().ok_or_else(bad)?)?)?;
        let b = tree(&edit(original, parts.next().ok_or_else(bad)?)?)?;
        let orders = [(a, b), (b, a)];
        let selected = match name.split_once(':') {
            Some((_, "A")) => orders.get(..1),
            Some((_, "B")) => orders.get(1..),
            _ => Some(orders.as_slice()),
        };
        for &(left, right) in selected.ok_or_else(bad)? {
            writeln!(requests, "{base} -- {left} {right}").map_err(|_| bad())?;
            cases.push((name, [base, left, right]));
        }
    }
    repo.run(&["fast-import", "--quiet"], &stream)?;
    let mut failures = vec![];
    for &policy in policies {
        let config = match policy {
            DirectoryRenames::Apply => "true",
            DirectoryRenames::Conflict => "conflict",
            DirectoryRenames::Disabled => "false",
        };
        let output = repo.run(
            &[
                "-c",
                &format!("merge.directoryRenames={config}"),
                "merge-tree",
                "--stdin",
                "-z",
                "--write-tree",
                "--messages",
            ],
            requests.as_bytes(),
        )?;
        let mut fields = output.split(|&b| b == 0);
        for (i, (name, roots)) in cases.iter().enumerate() {
            let labels = roots.map(|id| id.hex());
            let opts = Options {
                labels: labels.each_ref().map(|v| v.as_bytes()),
                renames: Some(Renames { directories: policy, ..Renames::default() }),
                ..Options::default()
            };
            let result = trees(&db, *roots, &opts).map_err(|e| Error::invalid(format!("{title} {name}: {e}")))?;
            checkout::verify(&db, roots[1], &result)?;
            if let Err(e) = check(&mut fields, result, i) {
                eprintln!("{title} {name} {policy:?} {i}: {e}");
                failures.push((name, config, i));
            }
        }
        assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
    }
    assert!(failures.is_empty(), "{title} mismatches {failures:?}");
    eprintln!("{title}: {} {} directed triples matched, policies {policies:?}", H::FORMAT.name(), cases.len());
    Ok(())
}
#[test]
fn corner_scenarios() -> Result<()> {
    for (title, data) in [
        ("t6422", include_str!("t6422.txt")),
        ("t6424", include_str!("t6424.txt")),
        ("t6430", include_str!("t6430.txt")),
    ] {
        suite::<Sha1>(title, data, &[DirectoryRenames::Conflict])?;
        suite::<Sha256>(title, data, &[DirectoryRenames::Conflict])?;
    }
    Ok(())
}
#[test]
fn directory_scenarios() -> Result<()> {
    let data = include_str!("t6423.txt");
    let policies = [DirectoryRenames::Apply, DirectoryRenames::Conflict];
    suite::<Sha1>("t6423", data, &policies)?;
    suite::<Sha256>("t6423", data, &policies)
}
