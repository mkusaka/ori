use super::*;
use fori_diff::TreeIter;
use std::{fmt::Write, path::PathBuf, process::Command};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn run(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let mut cmd =
            Command::new(git.canonicalize().map_err(|e| Error::io("set FORI_GIT to built upstream git", git, e))?);
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args);
        let out = fori_core::child::capture(cmd, input)?;
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Ok(out.stdout)
    }
}

fn make<H: HashKind>(db: &mut Memory<H>, stream: &mut Vec<u8>, seed: &mut u64) -> Result<Id<H>> {
    let mut tree = Vec::new();
    stream.extend_from_slice(
        b"commit refs/heads/triples\ncommitter T <t@example.org> 1000000000 +0000\ndata 1\nx\ndeleteall\n",
    );
    for (name, mode) in [("f", 0o100644), ("g", 0o100755), ("link", 0o120000), ("raw", 0o100644)] {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let choice = *seed >> 61;
        if choice == 0 {
            continue;
        }
        let mode = if name == "g" && choice.is_multiple_of(2) { 0o100644 } else { mode };
        let data = format!("{name}{}{}\n", if name == "raw" { "\0" } else { " " }, choice);
        stream.extend_from_slice(format!("M {mode:o} inline {name}\ndata {}\n{data}\n", data.len()).as_bytes());
        let item = db.add(mode, data.into_bytes())?;
        append_entry(&mut tree, TreeEntry { name: name.as_bytes(), item })?;
    }
    stream.push(b'\n');
    Ok(db.add(DIRECTORY, tree)?.id)
}

fn compare<H: HashKind>(count: usize) -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-merge-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::default();
    let mut seed = 120;
    let mut stream = Vec::new();
    let mut requests = String::new();
    let mut cases = Vec::<[Id<H>; 3]>::new();
    for _ in 0..count {
        let mut next = || make(&mut db, &mut stream, &mut seed);
        let roots = [next()?, next()?, next()?];
        let [base, a, b] = roots;
        writeln!(requests, "{base} -- {a} {b}").map_err(|_| Error::invalid("request"))?;
        cases.push(roots);
    }
    repo.run(&["fast-import", "--quiet"], &stream)?;
    let bytes =
        repo.run(&["merge-tree", "--stdin", "-z", "--write-tree", "--messages", "-Xno-renames"], requests.as_bytes())?;
    let mut fields = bytes.split(|&b| b == 0);
    for (n, roots) in cases.into_iter().enumerate() {
        let hex = roots.map(|id| id.hex());
        let options = Options { labels: hex.each_ref().map(|v| v.as_bytes()), ..Options::default() };
        let result = by_path(&db, roots, &options)?;
        let clean = fields.next();
        let tree = fields.next();
        let stages: Vec<_> = fields.by_ref().take_while(|s| !s.is_empty()).collect();
        let mut messages = vec![];
        while let Some(size) = fields.next().filter(|s| !s.is_empty()) {
            let paths = match size {
                b"1" => 1,
                b"2" => 2,
                b"3" => 3,
                _ => return Err(Error::invalid("unexpected message path count")),
            };
            let paths: Vec<_> = fields.by_ref().take(paths).map(<[u8]>::to_vec).collect();
            messages.push((fields.next(), paths));
            fields.next();
        }
        let plan = result.plan;
        let mut actual = vec![];
        for (path, items) in plan.conflicts {
            for (i, slot) in items.iter().enumerate() {
                if let Some(item) = slot {
                    let mut line = format!("{:06o} {} {}\t", item.mode, item.id, i + 1).into_bytes();
                    line.extend_from_slice(&path);
                    actual.push(line);
                }
            }
        }
        let kinds: Vec<_> = plan
            .messages
            .into_iter()
            .map(|msg| {
                let kind: &[u8] = match msg.kind {
                    Kind::AutoMerging => b"Auto-merging",
                    Kind::Contents => b"CONFLICT (contents)",
                    Kind::Binary => b"CONFLICT (binary)",
                    Kind::ModifyDelete => b"CONFLICT (modify/delete)",
                };
                (Some(kind), msg.paths)
            })
            .collect();
        assert_eq!(clean, Some(if actual.is_empty() { b"1".as_slice() } else { b"0".as_slice() }), "case {n}");
        assert_eq!(actual, stages, "case {n}");
        assert_eq!(kinds, messages, "case {n}");
        if tree != Some(result.root.hex().as_bytes()) {
            for id in roots {
                if let Some(data) = db.objects.get(&id) {
                    eprintln!("{:?}", TreeIter::<H>::new(data).collect::<Vec<_>>());
                }
            }
            return Err(Error::invalid(format!("tree mismatch at case {n}: {}", result.root)));
        }
    }
    assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
    eprintln!("{count} {} by-path triples matched git merge-tree", H::FORMAT.name());
    Ok(())
}

#[test]
fn by_path_batch() -> Result<()> {
    compare::<Sha1>(64)?;
    compare::<Sha256>(64)
}
