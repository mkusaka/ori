#![forbid(unsafe_code)]
use super::{Recorder, Repo, Test};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Edit, Expected, Follow, LogPolicy, Phase, RefName, RefStore, Transaction, TransactionHook};
use std::{fs, sync::Barrier, thread};

const WHO: &[u8] = b"Test <test@example.org> 1700000000 +0000";

#[test]
fn legacy_names_cannot_be_reused_for_publication() -> Test {
    use fori_core::Sha1;
    use fori_refs::{Files, Reftable};

    for tables in [false, true] {
        let repo = super::fixture("sha1", tables, "repair-names")?;
        let dir = repo.0.join(".git");
        let store: Box<dyn RefStore<Sha1>> =
            if tables { Box::new(Reftable::new(&dir)) } else { Box::new(Files::new(&dir, &dir)) };
        let main = RefName::new(b"refs/heads/main")?;
        let before = store.read(main)?;
        let id = store.resolve(main)?.id.ok_or("missing branch")?;
        let refs = repo.git(&["show-ref"]);
        for raw in ["refs/heads/x..y", "refs/heads/x@{y", "refs/heads/x*", "refs/heads/x."] {
            let legacy = RefName::for_deletion(raw.as_bytes())?;
            for (name, change) in [(legacy, Change::Set(id)), (main, Change::Symbolic(legacy))] {
                let mut hook = Recorder::default();
                let edits = [Edit { name, expected: Expected::Any, change, follow: Follow::NoDeref, message: b"" }];
                let tx = Transaction { edits: &edits, committer: WHO, logs: LogPolicy::Normal, hook: Some(&mut hook) };
                let Err(err) = store.prepare(tx) else { panic!("accepted {raw}") };
                assert_eq!(err.to_string(), "invalid reference name");
                assert!(hook.0.is_empty());
            }
        }
        assert_eq!(store.read(main)?, before);
        assert_eq!(repo.git(&["show-ref"]), refs);
    }
    Ok(())
}

pub(super) fn batches<H: HashKind>(backend: &dyn RefStore<H>, git: &Repo, id: Id<H>, recorder: &mut Recorder) -> Test {
    use std::{io::Write, process::Stdio};
    let names = ["refs/heads/zebra", "refs/heads/apple"];
    for operation in ["create", "verify", "delete"] {
        let mut edits = Vec::new();
        let mut commands = Vec::new();
        for name in names {
            let (change, expected) = match operation {
                "create" => (Change::Set(id), Expected::Missing),
                "verify" => (Change::Verify, Expected::Id(id)),
                _ => (Change::Delete, Expected::Id(id)),
            };
            edits.push(Edit {
                name: RefName::new(name.as_bytes())?,
                change,
                expected,
                follow: Follow::Dereference,
                message: b"batch",
            });
            writeln!(commands, "{operation} {name} {}", id.hex().as_str())?;
        }
        let mut child = git
            .command(&["update-ref", "-m", "batch", "--stdin"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("missing input pipe")?.write_all(&commands)?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        backend
            .prepare(Transaction { edits: &edits, committer: WHO, logs: LogPolicy::Normal, hook: Some(recorder) })?
            .commit()?;
        let events = fs::read(git.0.join(".git/events"))?;
        let offset = events.iter().zip(&recorder.0).take_while(|(a, b)| a == b).count();
        assert_eq!(
            String::from_utf8_lossy(recorder.0.get(offset..).ok_or("hook length")?),
            String::from_utf8_lossy(events.get(offset..).ok_or("hook length")?),
            "{operation}"
        );
    }
    Ok(())
}

pub(super) fn policies<H: HashKind>(
    backend: &dyn RefStore<H>,
    ours: &Repo,
    git: &Repo,
    first: Id<H>,
    second: Id<H>,
    recorder: &mut Recorder,
) -> Test {
    let main = RefName::new(b"refs/heads/main")?;
    let alias = "refs/heads/alias";
    let custom = "refs/custom/log";
    let mut apply = |name: &str,
                     change: Change<'_, H>,
                     expected: Expected<'_, H>,
                     policy: LogPolicy,
                     message: &str,
                     args: &[&str]|
     -> Test {
        let edits = [Edit {
            name: RefName::new(name.as_bytes())?,
            change,
            expected,
            follow: Follow::NoDeref,
            message: message.as_bytes(),
        }];
        let result = backend
            .prepare(Transaction { edits: &edits, committer: WHO, logs: policy, hook: Some(recorder) })
            .and_then(|tx| tx.commit());
        let output = git.command(args).output()?;
        assert_eq!(
            output.status.success(),
            result.is_ok(),
            "{args:?} {result:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let events = fs::read(git.0.join(".git/events"))?;
        let offset = events.iter().zip(&recorder.0).take_while(|(a, b)| a == b).count();
        assert_eq!(recorder.0.get(offset..), events.get(offset..), "{args:?}");
        for query in [
            &["for-each-ref", "--format=%(refname) %(objectname) %(symref)"][..],
            &["reflog", "show", "--all", "--format=%gD %H %gs"],
        ] {
            assert_eq!(ours.git(query), git.git(query), "{args:?}");
        }
        Ok(())
    };
    apply(
        alias,
        Change::Symbolic(main),
        Expected::Any,
        LogPolicy::Normal,
        "sym",
        &["symbolic-ref", "-m", "sym", alias, "refs/heads/main"],
    )?;
    apply(
        alias,
        Change::Set(first),
        Expected::Any,
        LogPolicy::Normal,
        "detach",
        &["update-ref", "--no-deref", "-m", "detach", alias, first.hex().as_str()],
    )?;
    apply(
        alias,
        Change::Set(second),
        Expected::Id(second),
        LogPolicy::Normal,
        "wrong",
        &["update-ref", "--no-deref", "-m", "wrong", alias, second.hex().as_str(), second.hex().as_str()],
    )?;
    apply(
        "refs/heads/alias/sub",
        Change::Set(first),
        Expected::Any,
        LogPolicy::Normal,
        "conflict",
        &["update-ref", "-m", "conflict", "refs/heads/alias/sub", first.hex().as_str()],
    )?;
    apply(
        "refs/heads",
        Change::Set(first),
        Expected::Any,
        LogPolicy::Normal,
        "parent",
        &["update-ref", "-m", "parent", "refs/heads", first.hex().as_str()],
    )?;
    apply(
        alias,
        Change::Symbolic(main),
        Expected::Any,
        LogPolicy::Normal,
        "reattach",
        &["symbolic-ref", "-m", "reattach", alias, "refs/heads/main"],
    )?;
    apply(
        alias,
        Change::Delete,
        Expected::Any,
        LogPolicy::Normal,
        "drop alias",
        &["update-ref", "--no-deref", "-m", "drop alias", "-d", alias],
    )?;
    assert_eq!(ours.git(&["reflog", "list"]), git.git(&["reflog", "list"]));
    apply(
        alias,
        Change::Set(first),
        Expected::Missing,
        LogPolicy::Normal,
        "restore",
        &["update-ref", "--no-deref", "-m", "restore", alias, first.hex().as_str(), Id::<H>::null().hex().as_str()],
    )?;
    for (policy, config, value, msg) in [
        (LogPolicy::Existing, "false", first, "no-create"),
        (LogPolicy::Normal, "true", second, "normal"),
        (LogPolicy::Always, "always", first, "force"),
        (LogPolicy::Existing, "false", second, "append"),
    ] {
        apply(
            custom,
            Change::Set(value),
            Expected::Any,
            policy,
            msg,
            &["-c", &format!("core.logAllRefUpdates={config}"), "update-ref", "-m", msg, custom, value.hex().as_str()],
        )?;
    }
    let log = backend.reflog(RefName::new(custom.as_bytes())?)?;
    assert_eq!(log.entries().map(|entry| entry.message).collect::<Vec<_>>(), [b"force".as_slice(), b"append"]);
    assert_eq!(log.at_index(0), Some(second));
    assert_eq!(log.at_index(1), Some(first));
    assert_eq!(log.at_time(1699999999), Some(second));
    assert_eq!(log.at_time(1700000000), Some(second));
    for key in ["FETCH_HEAD", "MERGE_HEAD"] {
        let path = ours.0.join(".git").join(key);
        fs::write(&path, format!("{}\t\ttest\n{}\n", first.hex().as_str(), second.hex().as_str()))?;
        assert_eq!(backend.resolve(RefName::new(key.as_bytes())?)?.id, Some(first));
        assert_eq!(ours.git(&["rev-parse", key]).trim_ascii(), first.hex().as_bytes());
        fs::remove_file(path)?;
    }
    Ok(())
}

struct Veto(Phase, Recorder);
impl TransactionHook for Veto {
    fn run(&mut self, phase: Phase, lines: &[u8]) -> Result<()> {
        self.1.run(phase, lines)?;
        if phase == self.0 {
            return Err(Error::invalid("hook refused"));
        }
        Ok(())
    }
}

pub(super) fn refusals<H: HashKind>(backend: &dyn RefStore<H>, git: &Repo, first: Id<H>, recorder: Recorder) -> Test {
    let mut veto = Veto(Phase::Preparing, recorder);
    let name = RefName::new(b"HEAD")?;
    let before = backend.resolve(name)?;
    let edits = [Edit {
        name,
        change: Change::Set(first),
        expected: Expected::Any,
        follow: Follow::Dereference,
        message: b"refuse",
    }];
    let hook = git.0.join(".git/hooks/reference-transaction");
    let script = fs::read_to_string(&hook)?;
    for (phase, token) in [(Phase::Preparing, "preparing"), (Phase::Prepared, "prepared")] {
        veto.0 = phase;
        fs::write(&hook, format!("{script}\ntest \"$1\" != {token}\n"))?;
        let output = git.command(&["update-ref", "-m", "refuse", "HEAD", first.hex().as_str()]).output()?;
        assert!(!output.status.success());
        assert!(
            backend
                .prepare(Transaction { edits: &edits, committer: WHO, logs: LogPolicy::Normal, hook: Some(&mut veto) })
                .is_err()
        );
        assert_eq!(before, backend.resolve(name)?);
        assert_eq!(String::from_utf8_lossy(&veto.1.0), fs::read_to_string(git.0.join(".git/events"))?);
    }
    let prepared = backend.prepare(Transaction {
        edits: &edits,
        committer: WHO,
        logs: LogPolicy::Normal,
        hook: Some(&mut veto.1),
    })?;
    drop(prepared);
    assert_eq!(before, backend.resolve(name)?);
    assert!(String::from_utf8_lossy(&veto.1.0).lines().rev().nth(1) == Some("aborted"));
    Ok(())
}

fn interleave<H: HashKind>(algo: &str, tables: bool) -> Test {
    let ours = super::fixture(algo, tables, "mixed")?;
    let git = super::fixture(algo, tables, "upstream-only")?;
    assert_ne!(ours.0, git.0);
    let dir = ours.0.join(".git");
    let files = fori_refs::Files::<H>::new(&dir, &dir);
    let stack = fori_refs::Reftable::<H>::new(&dir);
    let backend: &dyn RefStore<H> = if tables { &stack } else { &files };
    let first = Id::<H>::parse(git.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let second = Id::<H>::parse(git.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let seed = if tables { 0x7654_3210_u32 } else { 0x2718_2818_u32 };
    let mut state = seed;
    let mut creations = 0;
    let mut updates = 0;
    let mut deletions = 0;
    let count = if std::env::var_os("FORI_REFS_STRESS").is_some() { 256 } else { 16 };
    for step in 0..count {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let name = format!("refs/heads/random/{}", state % 3);
        let key = RefName::new(name.as_bytes())?;
        let previous = backend.resolve(key)?.id;
        let next = if previous.is_some() && state & 8 != 0 {
            None
        } else if state & 16 != 0 {
            Some(first)
        } else {
            Some(second)
        };
        match (previous, next) {
            (None, Some(_)) => creations += 1,
            (Some(old), Some(new)) if old != new => updates += 1,
            (Some(_), None) => deletions += 1,
            _ => (),
        }
        let message = format!("random step {step}");
        let old = previous.unwrap_or_else(Id::null).hex();
        let new = next.unwrap_or_else(Id::null).hex();
        let args = ["update-ref", "-m", &message, &name, new.as_str(), old.as_str()];
        if step % 2 == 0 {
            let edits = [Edit {
                name: key,
                expected: previous.map_or(Expected::Missing, Expected::Id),
                change: next.map_or(Change::Delete, Change::Set),
                follow: Follow::Dereference,
                message: message.as_bytes(),
            }];
            backend
                .prepare(Transaction { edits: &edits, logs: LogPolicy::Normal, committer: WHO, hook: None })?
                .commit()?;
        } else {
            ours.git(&args);
        }
        git.git(&args);
        assert_eq!(backend.resolve(key)?.id, next);
        if ours.0.join(".git/reftable/tables.list").exists() {
            let ranges = |repo: &Repo| -> std::io::Result<Vec<String>> {
                Ok(fs::read_to_string(repo.0.join(".git/reftable/tables.list"))?
                    .lines()
                    .filter_map(|line| line.rsplit_once('-').map(|(range, _)| range.to_owned()))
                    .collect())
            };
            assert_eq!(ranges(&ours)?, ranges(&git)?, "compaction at step {step}");
        }
        for args in [&["for-each-ref"][..], &["reflog", "show", "--all", "--format=%gD %H %gn %ge %gs"]] {
            assert_eq!(ours.git(args), git.git(args), "step {step}: {name}");
        }
    }
    assert!(
        creations > 0 && updates > 0 && deletions > 0,
        "{creations} creates, {updates} updates, {deletions} deletes"
    );
    for args in [["refs", "verify"].as_slice(), &["fsck"]] {
        assert_eq!(ours.git(args), git.git(args));
    }
    let fmt = if tables { "reftable" } else { "files" };
    eprintln!(
        "{algo}-{fmt} seed={seed:#x}: {count} alternating fori/Git transactions vs separate Git-only repository; {creations} creates, {updates} changes, {deletions} deletes; refs and reflogs equal at every step, refs verify and fsck equal"
    );
    Ok(())
}

#[test]
fn randomized_alternating_writers_vs_git_only_repo() -> Test {
    for tables in [false, true] {
        interleave::<fori_core::Sha1>("sha1", tables)?;
        interleave::<fori_core::Sha256>("sha256", tables)?;
    }
    Ok(())
}

pub(super) fn race<H: HashKind>(backend: &dyn RefStore<H>, repo: &Repo, first: Id<H>, second: Id<H>) -> Test {
    let name = RefName::new(b"refs/heads/race")?;
    let edits = [Edit {
        name,
        change: Change::Set(first),
        expected: Expected::Missing,
        follow: Follow::Dereference,
        message: b"race",
    }];
    let barrier = Barrier::new(2);
    let (ours, theirs) = thread::scope(|scope| {
        let git = scope.spawn(|| {
            let mut command = repo.command(&[
                "update-ref",
                "-m",
                "race",
                "refs/heads/race",
                second.hex().as_str(),
                Id::<H>::null().hex().as_str(),
            ]);
            barrier.wait();
            command.output()
        });
        barrier.wait();
        let result = backend
            .prepare(Transaction { edits: &edits, logs: LogPolicy::Normal, committer: WHO, hook: None })
            .and_then(|tx| tx.commit());
        (result, git.join())
    });
    let theirs = theirs.map_err(|_| "writer panicked")??;
    assert_ne!(ours.is_ok(), theirs.status.success());
    let winner = if ours.is_ok() { first } else { second };
    assert_eq!(backend.resolve(name)?.id, Some(winner));
    assert_eq!(backend.reflog(name)?.entries().count(), 1);
    assert_eq!(repo.git(&["rev-parse", "refs/heads/race"]).trim_ascii(), winner.hex().as_bytes());
    // Also require both writers to succeed on distinct names. Upstream may have
    // to wait for our tables.list lock before it can re-read the stack.
    let left = RefName::new(b"refs/heads/left")?;
    let right = RefName::new(b"refs/heads/right")?;
    let edits = [Edit {
        name: left,
        change: Change::Set(first),
        expected: Expected::Missing,
        follow: Follow::Dereference,
        message: b"left",
    }];
    let prepared =
        backend.prepare(Transaction { edits: &edits, logs: LogPolicy::Normal, committer: WHO, hook: None })?;
    let writer = repo
        .command(&[
            "-c",
            "reftable.lockTimeout=5000",
            "update-ref",
            "-m",
            "right",
            "refs/heads/right",
            second.hex().as_str(),
        ])
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    prepared.commit()?;
    let result = writer.wait_with_output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    for (key, value) in [(left, first), (right, second)] {
        assert_eq!(backend.resolve(key)?.id, Some(value));
        assert_eq!(backend.reflog(key)?.at_index(0), Some(value));
    }
    repo.git(&["refs", "verify"]);
    repo.git(&["fsck"]);
    Ok(())
}
