#![forbid(unsafe_code)]
use super::{Recorder, Repo, Test};
use fori_core::{Error, HashKind, Id, Result};
use fori_refs::{Change, Edit, Expected, Follow, LogPolicy, Phase, RefName, RefStore, Transaction, TransactionHook};
use std::{fs, sync::Barrier, thread};

const WHO: &[u8] = b"Test <test@example.org> 1700000000 +0000";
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

pub(super) fn interleave<H: HashKind>(
    backend: &dyn RefStore<H>,
    ours: &Repo,
    git: &Repo,
    first: Id<H>,
    second: Id<H>,
) -> Test {
    let mut state = 0x7654_3210_u32;
    let count = if std::env::var_os("FORI_REFS_STRESS").is_some() { 256 } else { 8 };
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
        for args in [&["for-each-ref"][..], &["reflog", "show", "--all", "--format=%gD %H %gn %ge %gs"]] {
            assert_eq!(ours.git(args), git.git(args), "step {step}: {name}");
        }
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
