//! Checks the reftable port against repositories of upstream git, which is a
//! test observer only.
//!
//! Upstream is looked for in `$ORI_WORK/upstream`, and otherwise in
//! `.work/upstream` below any parent directory. The tests are skipped with a
//! message when it has not been built.

use gitcore::reftable::constants::{BLOCK_TYPE_LOG, BLOCK_TYPE_OBJ, BLOCK_TYPE_REF};
use gitcore::reftable::system::{Hooks, set_hooks};
use gitcore::reftable::{
    Hash, LogRecord, LogUpdate, LogValue, RefRecord, RefValue, Result, Stack, StackOptions, Table, WriteOptions, Writer,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn upstream() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    match std::env::var_os("ORI_WORK") {
        Some(work) => candidates.push(Path::new(&work).join("upstream")),
        None => {
            candidates.extend(Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().map(|p| p.join(".work/upstream")));
        }
    }
    let found = candidates.into_iter().find(|p| p.join("git").is_file());
    if found.is_none() {
        eprintln!("SKIPPED: no upstream git build found; set ORI_WORK");
    }
    found
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("reftable-upstream-test-{}-{n}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A repository that is driven with upstream git.
struct Repo {
    upstream: PathBuf,
    dir: TempDir,
    config: Vec<String>,
    hash: Hash,
}

impl Repo {
    fn new(upstream: &Path, hash: Hash, config: &[&str]) -> Repo {
        let config = config.iter().map(|c| (*c).to_string()).collect();
        let repo = Repo { upstream: upstream.to_path_buf(), dir: TempDir::new(), config, hash };
        let format = if hash == Hash::Sha1 { "sha1" } else { "sha256" };
        repo.git(&["init", "-q", "-b", "main", "--ref-format=reftable", &format!("--object-format={format}")]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_input(args, "")
    }

    fn git_input(&self, args: &[&str], input: &str) -> String {
        let mut cmd = Command::new(self.upstream.join("git"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.dir.0)
            .env("GIT_EXEC_PATH", &self.upstream)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CEILING_DIRECTORIES", self.dir.0.parent().unwrap())
            .env("GIT_TEMPLATE_DIR", "")
            .env("GIT_TEST_FSYNC", "0")
            .env("TZ", "UTC");
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "A U Thor")
                .env(format!("GIT_{who}_EMAIL"), "author@example.com")
                .env(format!("GIT_{who}_DATE"), "1700000000 -0730");
        }
        for c in &self.config {
            cmd.args(["-c", c]);
        }
        let mut child = cmd
            .args(args)
            .current_dir(&self.dir.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_string();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?} failed: {stderr}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn reftable_dir(&self) -> PathBuf {
        self.dir.0.join(".git/reftable")
    }

    fn open(&self) -> Stack {
        open_stack(&self.reftable_dir(), self.hash)
    }

    /// Creates commits and tags, and many refs of all kinds with reflogs.
    fn populate(&self, nrefs: usize) -> Vec<String> {
        let tree = self.git_input(&["mktree"], "").trim().to_string();
        let mut oids = Vec::new();
        for i in 0..5 {
            oids.push(self.git_input(&["commit-tree", &tree], &format!("commit {i}")).trim().to_string());
        }
        self.git_input(&["update-ref", "--stdin", "-m", "start"], &format!("create refs/heads/main {}\n", oids[0]));
        for i in 0..20 {
            self.git(&["tag", "-a", "-m", "tag", &format!("annotated-{i:02}"), &oids[i % 5]]);
        }

        let mut input = String::new();
        for i in 0..nrefs {
            writeln!(input, "create refs/heads/topic/{i:05} {}", oids[i % 5]).unwrap();
            if i % 3 == 0 {
                writeln!(input, "create refs/tags/v{i} {}", oids[i % 4]).unwrap();
            }
        }
        self.git_input(&["update-ref", "--stdin", "-m", "bulk\tcreate"], &input);

        let mut input = String::new();
        for i in (0..nrefs).step_by(7) {
            writeln!(input, "update refs/heads/topic/{i:05} {}", oids[(i + 1) % 5]).unwrap();
        }
        for i in (3..nrefs).step_by(49) {
            writeln!(input, "delete refs/heads/topic/{i:05}").unwrap();
        }
        self.git_input(&["update-ref", "--stdin", "-m", "second round"], &input);

        for (i, oid) in oids.iter().enumerate().skip(1) {
            self.git(&["update-ref", "-m", &format!("move {i}"), "refs/heads/main", oid]);
        }
        self.git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/topic/00001"]);
        self.git(&["symbolic-ref", "-m", "switch", "HEAD", "refs/heads/topic/00002"]);
        oids
    }

    /// Compares all refs and reflogs as seen by upstream and by the port.
    fn assert_same_content(&self) {
        let mut st = self.open();
        st.reload().unwrap();
        let hex = |h: &[u8]| hex(&h[..self.hash.size()]);

        let refs = all_refs(&st);
        let mut ours = String::new();
        for (name, r) in &refs {
            let mut target = r;
            while let RefValue::Symref(t) = &target.value {
                target = &refs[&String::from_utf8(t.clone()).unwrap()];
            }
            let symref = if let RefValue::Symref(t) = &r.value { str::from_utf8(t).unwrap() } else { "" };
            let peeled = target.val2().map_or(String::new(), |h| hex(h));
            writeln!(ours, "{name} {} {peeled} {symref}", hex(target.val1().unwrap())).unwrap();
        }
        let format = "--format=%(refname) %(objectname) %(*objectname) %(symref)";
        assert_eq!(ours, self.git(&["for-each-ref", "--include-root-refs", format]));

        let mut logs: BTreeMap<String, String> = BTreeMap::new();
        let mut it = st.init_log_iterator().unwrap();
        let mut l = LogRecord::default();
        if it.seek_log(b"").unwrap() {
            while it.next_log(&mut l).unwrap() {
                let u = l.update().unwrap();
                let out = logs.entry(String::from_utf8(l.refname.clone()).unwrap()).or_default();
                if u.old_hash == u.new_hash && u.new_hash == [0; 32] {
                    continue; // Only marks the existence of the reflog.
                }
                let text = |s: &[u8]| String::from_utf8(s.to_vec()).unwrap();
                let message = text(u.message.as_deref().unwrap());
                let (new, name, email, time) = (hex(&u.new_hash), text(&u.name), text(&u.email), u.time);
                let subject = message.trim_end_matches('\n');
                // The backend stores minutes.
                let tz = i32::from(u.tz_offset);
                let tz = tz / 60 * 100 + tz % 60;
                writeln!(out, "{new} {name} <{email}> {time} {tz:+05} {subject}").unwrap();
            }
        }
        let list = self.git(&["reflog", "list"]);
        assert_eq!(logs.keys().cloned().collect::<Vec<_>>(), list.lines().collect::<Vec<_>>());
        assert!(logs.len() > 2);
        // One process per ref would be slow, so check a sample.
        let step = logs.len() / 20 + 1;
        for (i, (name, ours)) in logs.iter().enumerate() {
            if i % step == 0 || name == "HEAD" || name == "refs/heads/main" {
                assert_eq!(*ours, self.reflog(name), "reflog of {name}");
            }
        }
    }

    fn reflog(&self, name: &str) -> String {
        let out = self.git(&["reflog", "show", "--date=raw", "--format=%H %gn <%ge> %gd %gs", name, "--"]);
        out.lines().fold(String::new(), |mut acc, line| {
            // Turns "short-name@{date}" into the date.
            let (who, rest) = line.split_once("> ").unwrap();
            let (_, rest) = rest.split_once("@{").unwrap();
            let (date, subject) = rest.split_once('}').unwrap();
            writeln!(acc, "{who}> {date}{subject}").unwrap();
            acc
        })
    }

    fn verify(&self) {
        self.git(&["refs", "verify", "--strict"]);
        self.git(&["fsck", "--strict", "--no-dangling"]);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}

fn unhex(s: &str) -> [u8; 32] {
    let mut h = [0; 32];
    for (i, b) in h[..s.len() / 2].iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    h
}

fn open_stack(dir: &Path, hash_id: Hash) -> Stack {
    // As with GIT_TEST_FSYNC=0.
    set_hooks(Hooks { fsync: |_| 0, ..Hooks::DEFAULT });
    let opts = StackOptions { hash_id, suppress_deletions: true, ..Default::default() };
    Stack::new(dir.as_os_str().as_bytes(), &opts).unwrap()
}

fn all_refs(st: &Stack) -> BTreeMap<String, RefRecord> {
    let mut refs = BTreeMap::new();
    let mut it = st.init_ref_iterator().unwrap();
    let mut r = RefRecord::default();
    if it.seek_ref(b"").unwrap() {
        while it.next_ref(&mut r).unwrap() {
            assert!(refs.insert(String::from_utf8(r.refname.clone()).unwrap(), r.clone()).is_none());
        }
    }
    refs
}

fn hashes() -> [Hash; 2] {
    [Hash::Sha1, Hash::Sha256]
}

/// The options that refs/reftable-backend.c uses by default.
fn backend_options() -> WriteOptions {
    WriteOptions {
        block_size: 4096,
        exact_log_message: true,
        default_permissions: 0o644,
        lock_timeout_ms: 100,
        ..Default::default()
    }
}

#[test]
fn reads_upstream_repositories() {
    let Some(upstream) = upstream() else { return };
    for hash in hashes() {
        let repo = Repo::new(&upstream, hash, &[]);
        repo.populate(3000);
        repo.assert_same_content();
        repo.git(&["pack-refs"]);
        repo.assert_same_content();
    }
}

/// Reads all records of a table, including deletions, and writes them again.
fn rewrite(table: &Rc<Table>, opts: &WriteOptions) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf, table.hash_id(), opts).unwrap();
    w.set_limits(table.min_update_index(), table.max_update_index()).unwrap();
    let mut it = table.init_ref_iterator().unwrap();
    let mut r = RefRecord::default();
    if it.seek_ref(b"").unwrap() {
        while it.next_ref(&mut r).unwrap() {
            w.add_ref(&r).unwrap();
        }
    }
    let mut it = table.init_log_iterator().unwrap();
    let mut l = LogRecord::default();
    if it.seek_log(b"").unwrap() {
        while it.next_log(&mut l).unwrap() {
            w.add_log(&l).unwrap();
        }
    }
    w.close().unwrap();
    drop(w);
    buf
}

#[test]
fn writes_the_same_bytes_as_upstream() {
    let Some(upstream) = upstream() else { return };
    let base = backend_options();
    let variants: [(&[&str], WriteOptions); 4] = [
        (&[], base.clone()),
        (&["reftable.blockSize=512"], WriteOptions { block_size: 512, ..base.clone() }),
        (
            &["reftable.blockSize=16384", "reftable.restartInterval=3"],
            WriteOptions { block_size: 16384, restart_interval: 3, ..base.clone() },
        ),
        (
            &["reftable.indexObjects=false", "reftable.blockSize=1024"],
            WriteOptions { block_size: 1024, skip_index_objects: true, ..base },
        ),
    ];
    let mut compared = 0;
    let mut blocks = BTreeMap::new();
    for hash in hashes() {
        for (config, opts) in &variants {
            let repo = Repo::new(&upstream, hash, config);
            repo.populate(1500);
            for pack in [false, true] {
                if pack {
                    repo.git(&["pack-refs"]);
                }
                let st = repo.open();
                assert!(!st.tables().is_empty());
                for table in st.tables() {
                    let path = repo.reftable_dir().join(std::ffi::OsStr::from_bytes(table.name()));
                    let theirs = std::fs::read(path).unwrap();
                    assert!(rewrite(table, opts) == theirs, "{hash:?} {config:?} differs");
                    compared += 1;
                    let mut it = table.block_iterator();
                    while let Some(block) = it.next_block().unwrap() {
                        *blocks.entry(block.block_type).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    assert!(compared >= 2 * variants.len() * 2);
    for typ in [BLOCK_TYPE_REF, BLOCK_TYPE_OBJ, BLOCK_TYPE_LOG] {
        assert!(blocks[&typ] > 0);
    }
    eprintln!("compared {compared} tables with blocks {blocks:?}");
}

/// The update index range and the contents of each table.
fn table_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let list = std::fs::read_to_string(dir.join("tables.list")).unwrap();
    list.lines().map(|name| (name[..29].to_string(), std::fs::read(dir.join(name)).unwrap())).collect()
}

/// Replays each transaction of upstream, and compares all files after each.
#[test]
fn compacts_the_same_tables_as_upstream() {
    let Some(upstream) = upstream() else { return };
    for (hash, config, factor) in
        [(Hash::Sha1, &[][..], 0), (Hash::Sha256, &[][..], 0), (Hash::Sha1, &["reftable.geometricFactor=4"][..], 4)]
    {
        let repo = Repo::new(&upstream, hash, config);
        let tree = repo.git_input(&["mktree"], "").trim().to_string();
        let oid = repo.git_input(&["commit-tree", &tree], "commit").trim().to_string();

        let copy = TempDir::new();
        for e in std::fs::read_dir(repo.reftable_dir()).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), copy.0.join(e.file_name())).unwrap();
        }
        let mut ours = open_stack(&copy.0, hash);
        let opts = WriteOptions { auto_compaction_factor: factor, ..backend_options() };

        let mut max_tables = 0;
        for i in 0..60_usize {
            // Transactions of varying size, some of them deletions.
            let mut input = String::new();
            let names: Vec<_> = (0..1 + (i * 37) % 23).map(|j| format!("refs/heads/{i:03}-{j:02}")).collect();
            for name in &names {
                writeln!(input, "create {name} {oid}").unwrap();
            }
            repo.git_input(&["update-ref", "--stdin", "-m", "some message"], &input);

            let index = ours.next_update_index();
            let mut refs: Vec<_> = names
                .iter()
                .map(|n| RefRecord {
                    refname: n.clone().into(),
                    update_index: index,
                    value: RefValue::Val1(unhex(&oid)),
                })
                .collect();
            let mut logs: Vec<_> = names
                .iter()
                .map(|n| LogRecord {
                    refname: n.clone().into(),
                    update_index: index,
                    value: LogValue::Update(LogUpdate {
                        new_hash: unhex(&oid),
                        name: "A U Thor".into(),
                        email: "author@example.com".into(),
                        time: 1700000000,
                        tz_offset: -450,
                        message: Some("some message\n".into()),
                        ..Default::default()
                    }),
                })
                .collect();
            ours.add(
                |w| {
                    w.set_limits(index, index)?;
                    w.add_refs(&mut refs)?;
                    w.add_logs(&mut logs)
                },
                &opts,
            )
            .unwrap();

            let (a, b) = (table_files(&copy.0), table_files(&repo.reftable_dir()));
            let ranges = |t: &[(String, Vec<u8>)]| t.iter().map(|t| (t.0.clone(), t.1.len())).collect::<Vec<_>>();
            assert_eq!(ranges(&a), ranges(&b), "after transaction {i}");
            assert!(a == b, "contents differ after transaction {i}");
            max_tables = max_tables.max(a.len());
        }
        assert!(max_tables > 2);
        assert!(ours.compaction_stats().attempts > 5);
    }
}

#[test]
fn upstream_accepts_our_changes() {
    let Some(upstream) = upstream() else { return };
    for hash in hashes() {
        let repo = Repo::new(&upstream, hash, &[]);
        let oids = repo.populate(500);
        let mut st = repo.open();
        let opts = backend_options();

        for i in 0..30_usize {
            let add_records = |w: &mut Writer<'_>, index: u64| -> Result<()> {
                w.set_limits(index, index)?;
                let old = unhex(&oids[i % 5]);
                let new = unhex(&oids[(i + 1) % 5]);
                let mut refs = Vec::new();
                let mut logs = Vec::new();
                for j in 0..40 {
                    let refname = format!("refs/heads/ours/{i:03}/{j:03}").into_bytes();
                    let update = LogUpdate {
                        old_hash: old,
                        new_hash: new,
                        name: "Someone".into(),
                        email: "someone@example.com".into(),
                        time: 1700000000 + i as u64,
                        tz_offset: 330,
                        message: Some(format!("update {i}\n").into()),
                    };
                    logs.push(LogRecord {
                        refname: refname.clone(),
                        update_index: index,
                        value: LogValue::Update(update),
                    });
                    refs.push(RefRecord { refname, update_index: index, value: RefValue::Val1(new) });
                }
                if i % 2 == 1 {
                    refs.push(RefRecord {
                        refname: format!("refs/heads/ours/{:03}/000", i - 1).into(),
                        update_index: index,
                        value: RefValue::Deletion,
                    });
                }
                refs.push(RefRecord {
                    refname: format!("refs/remotes/ours/{i:03}").into(),
                    update_index: index,
                    value: RefValue::Symref("refs/heads/main".into()),
                });
                w.add_refs(&mut refs)?;
                w.add_logs(&mut logs)
            };
            let mut add = st.new_addition(&opts).unwrap();
            let index = st.next_update_index();
            add.add(|w| add_records(w, index)).unwrap();
            add.commit(&mut st).unwrap();

            // Interleave with upstream, so that both reload.
            if i % 10 == 5 {
                repo.git(&["update-ref", "-m", "theirs", &format!("refs/heads/theirs/{i}"), &oids[0]]);
            }
        }
        repo.verify();
        repo.assert_same_content();

        st.compact_all(&opts, None).unwrap();
        assert_eq!(st.tables().len(), 1);
        repo.verify();
        repo.assert_same_content();

        // Upstream can continue from here.
        repo.git(&["update-ref", "-m", "last", "refs/heads/main", &oids[0]]);
        repo.git(&["pack-refs"]);
        repo.verify();
        repo.assert_same_content();
        st.clean().unwrap();
        drop(st);
        assert_eq!(std::fs::read_dir(repo.reftable_dir()).unwrap().count(), 2);
    }
}

/// Both implementations write to one repository at the same time.
#[test]
fn concurrent_with_upstream() {
    let Some(upstream) = upstream() else { return };
    let repo = Repo::new(&upstream, Hash::Sha1, &["reftable.lockTimeout=-1"]);
    let oids = repo.populate(50);
    let n = 40;
    std::thread::scope(|s| {
        for t in 0..2 {
            let (repo, oids) = (&repo, &oids);
            s.spawn(move || {
                for i in 0..n {
                    repo.git(&["update-ref", &format!("refs/heads/theirs-{t}-{i}"), &oids[i % 5]]);
                }
            });
            s.spawn(move || {
                let mut st = repo.open();
                let opts = WriteOptions { lock_timeout_ms: -1, ..backend_options() };
                for i in 0..n {
                    let mut add = st.new_addition(&opts).unwrap();
                    let index = st.next_update_index();
                    add.add(|w| {
                        w.set_limits(index, index)?;
                        w.add_ref(&RefRecord {
                            refname: format!("refs/heads/ours-{t}-{i}").into(),
                            update_index: index,
                            value: RefValue::Val1(unhex(&oids[i % 5])),
                        })
                    })
                    .unwrap();
                    add.commit(&mut st).unwrap();
                }
            });
        }
    });
    repo.verify();
    repo.assert_same_content();
    let refs = all_refs(&repo.open());
    for who in ["theirs", "ours"] {
        for t in 0..2 {
            for i in 0..n {
                assert!(refs.contains_key(&format!("refs/heads/{who}-{t}-{i}")));
            }
        }
    }
}

const CHILD_ENV: &str = "REFTABLE_TEST_CHILD";

/// Not a test by itself: `cleans_up_on_signal_and_exit` runs it in a process of
/// its own.
#[test]
fn child_with_pending_addition() {
    let Some(arg) = std::env::var_os(CHILD_ENV) else { return };
    let arg = arg.into_string().unwrap();
    let (mode, dir) = arg.split_once(':').unwrap();
    let mut st = open_stack(Path::new(dir), Hash::Sha1);
    let mut add = st.new_addition(&backend_options()).unwrap();
    let _ = add.add(|w| {
        w.set_limits(1, 1)?;
        // Now there are a lock and a temporary file.
        println!("\nready");
        if mode == "exit" {
            gitcore::stdio::exit(3);
        }
        std::thread::sleep(std::time::Duration::from_secs(60));
        Ok(())
    });
}

#[test]
fn cleans_up_on_signal_and_exit() {
    for (mode, signal) in [("exit", None), ("wait", Some(libc::SIGTERM)), ("wait", Some(libc::SIGINT))] {
        let dir = TempDir::new();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "child_with_pending_addition", "--nocapture"])
            .env(CHILD_ENV, format!("{mode}:{}", dir.0.display()))
            .stdout(Stdio::piped());
        // Handlers chain to the inherited disposition, as upstream's do, and a
        // shell ignores SIGINT in its background jobs.
        // SAFETY: signal() is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                Ok(())
            })
        };
        let mut child = cmd.spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap() == "ready"));
        if let Some(signal) = signal {
            assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
            // SAFETY: signals our own child, which has not been waited for.
            unsafe { libc::kill(child.id() as i32, signal) };
        }
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), signal);
        assert_eq!(status.code(), if signal.is_none() { Some(3) } else { None });
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}
