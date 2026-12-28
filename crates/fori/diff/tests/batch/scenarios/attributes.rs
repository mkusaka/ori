use super::*;

fn compare_drivers<H: HashKind>() -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-attributes-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::<H> { drivers: true, ..Memory::default() };
    let mut stream = Vec::new();
    let mut refs = String::new();
    let mut roots = [Id::null(); 3];
    for (slot, name) in roots.iter_mut().zip(["base", "ours", "theirs"]) {
        let spec = format!("binary={name} custom={name} text={name} union={name}");
        *slot = materialize(&mut db, &mut stream, &edit(Files::new(), &spec)?)?;
        writeln!(refs, "create refs/tags/{name} {slot}").map_err(|_| bad())?;
    }
    repo.run(&["fast-import", "--quiet"], &stream)?;
    repo.run(&["update-ref", "--stdin"], refs.as_bytes())?;
    let path = repo.0.join(".git/info/attributes");
    std::fs::write(&path, b"* conflict-marker-size=11\nbinary -merge\ncustom merge=test\nunion merge=union\n")
        .map_err(|e| Error::io("attributes", &path, e))?;
    let out = repo.run(
        &[
            "-c",
            "merge.test.driver=cat %O %A %B >joined && mv joined %A",
            "merge-tree",
            "--stdin",
            "-z",
            "--write-tree",
            "--messages",
        ],
        b"base -- ours theirs\n",
    )?;
    let mut fields = out.split(|&b| b == 0);
    check(&mut fields, trees(&db, roots, &Options::default())?, 0)?;
    assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
    Ok(())
}
#[test]
fn merge_attributes() -> Result<()> {
    compare_drivers::<Sha1>()?;
    compare_drivers::<Sha256>()
}
