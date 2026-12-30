use std::{
    cell::RefCell,
    collections::HashMap,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

thread_local! {
    static SPANS: RefCell<Option<Vec<usize>>> = const { RefCell::new(None) };
    pub(super) static WIDTH_BATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn observe(bytes: &[u8]) {
    SPANS.with_borrow_mut(|spans| {
        if let Some(spans) = spans {
            spans.push(bytes.as_ptr().addr());
        }
    });
}

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn packed_bodies_are_read_by_offset_and_rendered_by_path() -> Result<(), Box<dyn std::error::Error>> {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let path = std::env::temp_dir().join(format!("fori-packed-diff-{}", std::process::id()));
    std::fs::create_dir(&path)?;
    let root = Fixture(path);
    let run = |args: &[&str], input: &[u8]| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut child = Command::new(&git)
            .current_dir(&root.0)
            .env("HOME", &root.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("missing stdin")?.write_all(input)?;
        let result = child.wait_with_output()?;
        assert!(result.status.success());
        Ok(result.stdout)
    };
    run(&["init", "-q", "-b", "main", "--object-format=sha1"], b"")?;
    let mut input = Vec::new();
    for n in (1..=320).rev() {
        writeln!(input, "blob\nmark :{n}\ndata 8\nline{n:03}\n")?;
    }
    writeln!(input, "commit refs/heads/main\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx")?;
    for n in 1..=320 {
        writeln!(input, "M 100644 :{n} file{n:03}")?;
    }
    input.push(b'\n');
    run(&["fast-import", "--quiet"], &input)?;
    let idx = std::fs::read_dir(root.0.join(".git/objects/pack"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "idx"))
        .ok_or("missing pack")?;
    let table = String::from_utf8(run(&["verify-pack", "-v", idx.to_str().ok_or("pack name")?], b"")?)?;
    let mut locations = HashMap::new();
    for line in table.lines() {
        let mut fields = line.split_ascii_whitespace();
        if let (Some(id), Some("blob"), Some(offset)) = (fields.next(), fields.next(), fields.nth(2)) {
            locations.insert(id, offset.parse::<u64>()?);
        }
    }
    let tree = String::from_utf8(run(&["ls-tree", "HEAD"], b"")?)?;
    let offsets: Vec<_> =
        tree.lines().filter_map(|line| locations.get(line.split_ascii_whitespace().nth(2)?).copied()).collect();
    assert_eq!(offsets.len(), 320);
    // Ambient diff.colorMoved serializes the queue even when stdout has no color.
    let args = ["diff-tree", "--root", "--no-commit-id", "-r", "--no-color-moved", "--no-renames", "-p", "HEAD"];
    let mut argv = vec!["-C".into(), root.0.clone().into_os_string()];
    argv.extend(args.iter().map(std::ffi::OsString::from));
    let mut out = Vec::new();
    SPANS.replace(Some(Vec::new()));
    let status = crate::options::dispatch(&argv, &mut out)?;
    let spans = SPANS.take().ok_or("no observed spans")?;
    assert!(matches!(status, crate::ExitStatus::Success));
    assert_eq!(out, run(&args, b"")?);
    assert_eq!(spans.len(), offsets.len());
    // Reader appends decoded bytes directly to one contiguous arena per
    // batch. The borrowed slices expose their physical order independently
    // of the order in which the patch renderer consumes them.
    for (index, (pack, arena)) in offsets.chunks(64).zip(spans.chunks(64)).enumerate() {
        assert!(pack.is_sorted_by(|a, b| a > b));
        assert!(arena.windows(2).all(|w| matches!(w, [a,b] if a.checked_sub(*b) == Some(8))));
        println!(
            "diff batch {index}: 64 reverse-path requests; all 64 body spans contiguous in ascending verify-pack offset order; rendered patch identical to Git ({} bytes total)",
            out.len()
        );
    }
    // -M defers emission until all candidates are known. The observer is
    // thread-local, so it sees only the first partition in the parallel run.
    let args = ["diff-tree", "--root", "--no-commit-id", "-r", "--no-color-moved", "-M", "-p", "HEAD"];
    argv.truncate(2);
    argv.extend(args.iter().map(std::ffi::OsString::from));
    SPANS.replace(Some(Vec::new()));
    let mut parallel = Vec::new();
    WIDTH_BATCHES.set(0);
    let status = crate::options::dispatch(&argv, &mut parallel)?;
    let local = SPANS.take().ok_or("no observed spans")?.len();
    assert!(matches!(status, crate::ExitStatus::Success));
    assert_eq!(parallel, out);
    assert_eq!(WIDTH_BATCHES.get(), 1, "abbreviations must span body pages");
    assert_eq!(parallel, run(&args, b"")?);
    assert_eq!(local, if fori_core::threads(2) == 2 { 192 } else { 320 });
    println!("ordered patch: {local} of 320 files on calling thread, {} bytes identical", parallel.len());
    Ok(())
}
