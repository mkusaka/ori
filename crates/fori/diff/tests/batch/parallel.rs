use super::*;
use fori_diff::merge::{Renames, trees};

fn large<H: HashKind>() -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-parallel-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::<H>::default();
    let mut stream = String::new();
    let mut roots = [Id::null(); 3];
    for (side, root) in roots.iter_mut().enumerate() {
        let mut data = Vec::new();
        stream.push_str("commit refs/heads/many\ncommitter T <t@example.org> 1000000000 +0000\ndata 1\nx\ndeleteall\n");
        for prefix in ["direct", if side == 1 { "new" } else { "old" }] {
            for i in 0..40 {
                let name = format!("{prefix}{i:02}");
                let body = format!("{i} first\n{i} second\n{side} change\n{i} third\n{i} fourth\n");
                writeln!(stream, "M 100644 inline {name}\ndata {}\n{body}", body.len())
                    .map_err(|_| Error::invalid("import"))?;
                let item = db.add(0o100644, body.into_bytes())?;
                append_entry(&mut data, TreeEntry { name: name.as_bytes(), item })?;
            }
        }
        stream.push('\n');
        *root = db.add(DIRECTORY, data)?.id;
    }
    repo.run(&["fast-import", "--quiet"], stream.as_bytes())?;
    let [base, a, b] = roots;
    let request = format!("{base} -- {a} {b}\n");
    let hex = roots.map(|id| id.hex());
    for limit in [39, 40] {
        let bytes = repo.run(
            &["-c", &format!("merge.renameLimit={limit}"), "merge-tree", "--stdin", "-z", "--write-tree", "--messages"],
            request.as_bytes(),
        )?;
        for workers in [1, 4] {
            let options = Options {
                workers,
                labels: hex.each_ref().map(|v| v.as_bytes()),
                renames: Some(Renames { limit, ..Renames::default() }),
                ..Options::default()
            };
            let result = trees(&db, roots, &options)?;
            assert_eq!(result.plan.needed_rename_limit, if limit == 39 { 40 } else { 0 });
            let mut fields = bytes.split(|&b| b == 0);
            check(&mut fields, result, limit)?;
            assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
        }
    }
    eprintln!(
        "{}: 40 direct merges + 40x40 candidate matrix, limits 39/40, 1 vs up to {} workers matched git",
        H::FORMAT.name(),
        fori_core::threads(4)
    );
    Ok(())
}
#[test]
fn zero_uses_merge_default() -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-merge-limit-{}", std::process::id()));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", "--object-format=sha1"], b"")?;
    let mut db = Memory::<Sha1>::default();
    let mut stream = String::new();
    let mut roots = [Id::null(); 3];
    // Each pair would be similar enough for a rename, but neither exact
    // matches nor shared basenames reduce the matrix before the limit.
    for (root, prefix) in roots.iter_mut().zip(["old", "new", ""]) {
        let mut data = Vec::new();
        stream.push_str("commit refs/heads/many\ncommitter T <t@example.org> 1000000000 +0000\ndata 1\nx\ndeleteall\n");
        if !prefix.is_empty() {
            let body = format!("same first line\n{prefix}\n");
            let item = db.add(0o100644, body.as_bytes().to_vec())?;
            for i in 0..7001 {
                let name = format!("{prefix}{i:04}");
                writeln!(stream, "M 100644 inline {name}\ndata {}\n{body}", body.len())
                    .map_err(|_| Error::invalid("import"))?;
                append_entry(&mut data, TreeEntry { name: name.as_bytes(), item })?;
            }
        }
        stream.push('\n');
        *root = db.add(DIRECTORY, data)?.id;
    }
    repo.run(&["fast-import", "--quiet"], stream.as_bytes())?;
    let [base, a, b] = roots;
    let bytes = repo.run(
        &["-c", "merge.renameLimit=0", "merge-tree", "--stdin", "-z", "--write-tree", "--messages"],
        format!("{base} -- {a} {b}\n").as_bytes(),
    )?;
    for workers in [1, 4] {
        let options =
            Options { workers, renames: Some(Renames { limit: 0, ..Renames::default() }), ..Options::default() };
        let result = trees(&db, roots, &options)?;
        assert_eq!(result.plan.needed_rename_limit, 7001);
        assert_eq!(db.blobs.load(Relaxed), 0);
        check(&mut bytes.split(|&b| b == 0), result, workers)?;
    }
    eprintln!("merge.renameLimit=0: 7001x7001 skipped, 0 blob reads, 1/4 workers matched git");
    Ok(())
}
#[test]
fn stable_order() -> Result<()> {
    large::<Sha1>()?;
    large::<Sha256>()
}
