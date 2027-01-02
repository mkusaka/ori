#![forbid(unsafe_code)]
use super::{Recorder, Repo, Test, fixture, recording_hook};
use fori_core::{HashKind, Id, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Files, Follow, LogPolicy, RefName, RefStore, Reftable, Transaction};
use std::{fs, io::Write, process::Stdio};

const IDENT: &[u8] = b"Test <test@example.org> 1700000000 +0000";
fn open<H: HashKind>(repo: &Repo, tables: bool) -> Box<dyn RefStore<H>> {
    let dir = repo.0.join(".git");
    if tables { Box::new(Reftable::new(&dir)) } else { Box::new(Files::new(&dir, &dir)) }
}
#[test]
fn ordered_pages_and_dwim_against_git() -> Test {
    for tables in [false, true] {
        pages::<Sha1>("sha1", tables)?;
        pages::<Sha256>("sha256", tables)?;
    }
    Ok(())
}
fn pages<H: HashKind>(algo: &str, tables: bool) -> Test {
    use fori_refs::{Next, Query, RefPage};
    let repo = fixture(algo, tables, "pages")?;
    let store = open::<H>(&repo, tables);
    let mut child = repo.command(&["update-ref", "--stdin"]).stdin(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take().ok_or("missing stdin")?;
    for i in 0..520 {
        writeln!(input, "create refs/heads/p{i:04} HEAD")?;
    }
    drop(input);
    assert!(child.wait()?.success());
    repo.git(&["pack-refs", "--all"]);
    repo.git(&["update-ref", "refs/heads/p0001", "HEAD^"]);
    repo.git(&["symbolic-ref", "refs/heads/p0000-alias", "refs/heads/p0001"]);
    let mut page = RefPage::default();
    let keys: Vec<_> = (0..513).rev().map(|i| format!("refs/heads/p{i:04}")).collect();
    let candidates = keys.iter().map(|key| RefName::new(key.as_bytes())).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(store.read_batch(Query::Candidates(&candidates), &mut page)?, Next::Done);
    assert!(page.rows().map(|row| row.name).eq(keys.iter().map(String::as_bytes)));
    let mut out = Vec::new();
    let mut after = None;
    for expected in [Next::More, Next::Done] {
        let next = store.read_batch(Query::Prefix { prefix: b"refs/heads/p", after: after.as_deref() }, &mut page)?;
        assert_eq!(next, expected);
        if next == Next::More {
            assert_eq!(page.rows().count(), 512);
        }
        for row in page.rows() {
            out.extend_from_slice(row.name);
            writeln!(out, " {}", row.id.hex().as_str())?;
        }
        after = page.rows().next_back().map(|row| row.name.to_vec());
    }
    assert_eq!(out, repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/p*"]));
    let names = [RefName::new(b"refs/tags/missing")?, RefName::new(b"refs/heads/p0000-alias")?, RefName::new(b"HEAD")?];
    assert_eq!(store.read_batch(Query::Candidates(&names), &mut page)?, Next::Done);
    let mut rows = page.rows();
    for (name, target) in [("refs/heads/p0000-alias", "refs/heads/p0001"), ("HEAD", "refs/heads/main")] {
        let row = rows.next().ok_or("missing resolved row")?;
        assert_eq!(row.name, name.as_bytes());
        assert_eq!(row.symbolic, Some(target.as_bytes()));
        assert_eq!(row.id.hex().as_bytes(), repo.git(&["rev-parse", name]).trim_ascii());
    }
    assert!(rows.next().is_none());
    if tables {
        // Unrelated blocks need not be readable to seek the last branch.
        repo.git(&["pack-refs", "--all"]);
        let dir = repo.0.join(".git/reftable");
        let list = fs::read_to_string(dir.join("tables.list"))?;
        let path = dir.join(list.lines().next().ok_or("no table")?);
        let mut data = fs::read(&path)?;
        let fields = data.last_chunk::<44>().ok_or("no footer")?;
        let index = u64::from_be_bytes(fields.get(..8).ok_or("missing index")?.try_into()?);
        let logs = u64::from_be_bytes(fields.get(24..32).ok_or("missing logs")?.try_into()?);
        assert!(logs > 0 && index > 0);
        *data.get_mut(usize::try_from(logs)?.checked_add(4).ok_or("offset")?).ok_or("log block")? = 0;
        *data.get_mut(if H::LEN == 20 { 24 } else { 28 }).ok_or("first block")? = b'x';
        fs::write(&path, data)?;
        let fresh = open::<H>(&repo, true);
        let last = RefName::new(b"refs/heads/p0519")?;
        let mut selected = RefPage::default();
        fresh.read_batch(Query::Candidates(&[last]), &mut selected)?;
        assert_eq!(selected.rows().next().ok_or("last branch")?.name, last.as_bytes());
        assert!(fresh.reflog(last).is_err());
        eprintln!("{algo}: selected indexed final branch without decoding damaged first reference or log block");
    }
    Ok(())
}
#[test]
fn display_scan_keeps_the_selected_tips_until_the_next_listing() -> Test {
    for tables in [false, true] {
        let repo = fixture("sha1", tables, "display-scan")?;
        let store = open::<Sha1>(&repo, tables);
        let mut input = Vec::new();
        for i in 0..513 {
            writeln!(input, "create refs/tags/p{i:03} HEAD")?;
        }
        let mut child = repo.command(&["update-ref", "--stdin"]).stdin(Stdio::piped()).spawn()?;
        child.stdin.take().ok_or("missing stdin")?.write_all(&input)?;
        assert!(child.wait()?.success());
        repo.git(&["pack-refs", "--all"]);
        let tip = repo.git(&["rev-parse", "HEAD"]);
        let mut counts = Vec::new();
        store.display_pages(b"refs/tags/p", &mut |page| {
            assert!(page.rows().all(|row| row.id.hex().as_bytes() == tip.trim_ascii()));
            counts.push(page.rows().count());
            if counts.len() == 1 {
                repo.git(&["update-ref", "refs/tags/p512", "HEAD^"]);
            }
            Ok(())
        })?;
        assert_eq!(counts, [512, 1]);
        let parent = repo.git(&["rev-parse", "HEAD^"]);
        let mut seen = false;
        store.display_pages(b"refs/tags/p512", &mut |page| {
            seen = page.rows().any(|row| row.id.hex().as_bytes() == parent.trim_ascii());
            Ok(())
        })?;
        assert!(seen);
    }
    Ok(())
}

#[test]
fn indexed_points_follow_loose_shadows_and_packed_generations() -> Test {
    indexed_points::<Sha1>("sha1")?;
    indexed_points::<Sha256>("sha256")
}

fn indexed_points<H: HashKind>(algo: &str) -> Test {
    let repo = fixture(algo, false, "packed-points")?;
    let git = repo.0.join(".git");
    let packed = git.join("packed-refs");
    let view = Files::<H>::new(&git, &git).for_display();
    let key = RefName::new(b"refs/heads/probe")?;
    let alias = RefName::new(b"refs/heads/link")?;
    let tip = Id::<H>::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let base = Id::<H>::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    assert!(view.read(key)?.is_none());
    repo.git(&["branch", "probe", "HEAD^"]);
    repo.git(&["symbolic-ref", "refs/heads/link", "refs/heads/probe"]);
    repo.git(&["pack-refs", "--all"]);
    assert_eq!(view.resolve(alias)?.id, Some(base));
    repo.git(&["update-ref", "refs/heads/probe", "HEAD"]);
    assert_eq!(view.resolve(key)?.id, Some(tip));
    repo.git(&["pack-refs", "--all"]);
    assert_eq!(view.resolve(alias)?.id, Some(tip));

    let replace = |contents: &[u8]| {
        let draft = git.join("replacement");
        fs::write(&draft, contents)?;
        fs::rename(draft, &packed)
    };
    let literal = RefName::new(b"topic")?;
    for id in [base, tip] {
        replace(format!("{id} topic\n{id} refs/heads/probe\n").as_bytes())?;
        assert_eq!(view.resolve(literal)?.id, Some(id));
        assert_eq!(view.resolve(alias)?.id, Some(id));
    }
    // A failed validation must not install a partial index or fall back to an old one.
    replace(format!("# pack-refs with: sorted\n{tip} refs/heads/probe\nbad tail\n").as_bytes())?;
    assert!(view.read(key).is_err());
    assert!(view.read(literal).is_err());
    fs::remove_file(&packed)?;
    assert!(view.resolve(alias)?.id.is_none());
    assert!(view.read(literal)?.is_none());
    replace(format!("{base} refs/heads/probe\n").as_bytes())?;
    assert_eq!(view.resolve(alias)?.id, Some(base));
    Ok(())
}

#[test]
fn packed_origin_stays_with_the_observed_id() -> Test {
    use fori_refs::{Next, Query, RefPage};
    let repo = fixture("sha1", false, "packed-origin")?;
    let store = open::<Sha1>(&repo, false);
    let mut page = RefPage::default();
    let alias = "refs/heads/origin-alias";
    let direct = "refs/heads/origin-direct";
    repo.git(&["update-ref", direct, "HEAD"]);
    repo.git(&["symbolic-ref", alias, direct]);
    let names = [RefName::new(direct.as_bytes())?, RefName::new(alias.as_bytes())?];
    for request in [Query::Prefix { prefix: b"refs/heads/origin-", after: None }, Query::Candidates(&names)] {
        assert_eq!(store.read_batch(request, &mut page)?, Next::Done);
        repo.git(&["pack-refs", "--all"]);
        assert_eq!(page.display_rows().map(|row| row.packed).collect::<Vec<_>>(), [false, false]);
        assert_eq!(store.read_batch(request, &mut page)?, Next::Done);
        let tip = page.rows().next().ok_or("missing tip")?.id;
        // Restore a loose shadow with the same ID before consuming the packed page.
        repo.git(&["update-ref", direct, "HEAD^"]);
        repo.git(&["update-ref", direct, "HEAD"]);
        assert_eq!(page.rows().map(|row| (row.id, row.packed)).collect::<Vec<_>>(), [(tip, true); 2]);
        assert_eq!(store.read_batch(request, &mut page)?, Next::Done);
        assert_eq!(page.display_rows().map(|row| (row.id, row.packed)).collect::<Vec<_>>(), [(tip, false); 2]);
    }
    Ok(())
}

#[test]
fn display_referents_keep_the_immediate_hop_for_plumbing() -> Test {
    for tables in [false, true] {
        alias_pages::<Sha1>("sha1", tables)?;
        alias_pages::<Sha256>("sha256", tables)?;
    }
    Ok(())
}

fn alias_pages<H: HashKind>(algo: &str, tables: bool) -> Test {
    use fori_refs::{Next, Query, RefPage};
    let repo = fixture(algo, tables, "display-hops")?;
    let store = open::<H>(&repo, tables);
    let mut page = RefPage::default();
    let middle = "refs/heads/middle";
    let alias = "refs/heads/link-one";
    let other = "refs/heads/link-two";
    let start = "refs/heads/start";
    let end = "refs/heads/end";
    repo.git(&["branch", "start"]);
    repo.git(&["branch", "end"]);
    repo.git(&["symbolic-ref", middle, start]);
    repo.git(&["symbolic-ref", alias, middle]);
    repo.git(&["symbolic-ref", other, middle]);
    let names = [RefName::new(other.as_bytes())?, RefName::new(alias.as_bytes())?, RefName::new(other.as_bytes())?];
    let query = Query::Prefix { prefix: b"refs/heads/link-", after: None };
    for packed in [false, true] {
        if packed {
            repo.git(&["pack-refs", "--all"]);
        }
        repo.git(&["symbolic-ref", middle, start]);
        for request in [query, Query::Candidates(&names)] {
            assert_eq!(store.read_batch(request, &mut page)?, Next::Done);
            assert_eq!(page.rows().count(), if matches!(request, Query::Prefix { .. }) { 2 } else { 3 });
            if matches!(request, Query::Candidates(_)) {
                assert!(page.rows().map(|r| r.name).eq(names.iter().map(|n| n.as_bytes())));
            }
            // A same-ID redirect after enumeration must not change the name attached to this page.
            repo.git(&["symbolic-ref", middle, end]);
            for (raw, display) in page.rows().zip(page.display_rows()) {
                assert_eq!(raw.symbolic, Some(middle.as_bytes()));
                assert_eq!(display.symbolic, Some(start.as_bytes()));
                assert_eq!((raw.name, raw.id, raw.peel), (display.name, display.id, display.peel));
            }
            assert_eq!(store.read_batch(request, &mut page)?, Next::Done);
            assert!(page.display_rows().all(|row| row.symbolic == Some(end.as_bytes())));
            repo.git(&["symbolic-ref", middle, start]);
        }
    }
    repo.git(&["update-ref", "--no-deref", "-d", middle]);
    assert_eq!(store.read_batch(query, &mut page)?, Next::Done);
    assert!(page.rows().next().is_none() && page.display_rows().next().is_none());
    assert!(page.dangling().eq([alias.as_bytes(), other.as_bytes()]));
    assert_eq!(store.read_batch(Query::Candidates(&names), &mut page)?, Next::Done);
    assert!(page.dangling().eq(names.iter().map(|n| n.as_bytes())));
    repo.git(&["symbolic-ref", middle, middle]);
    assert_eq!(store.read_batch(query, &mut page)?, Next::Done);
    assert!(page.dangling().eq([alias.as_bytes(), other.as_bytes()]));
    if !tables {
        assert!(page.broken().eq([alias.as_bytes(), other.as_bytes()]));
    }
    repo.git(&["symbolic-ref", middle, end]);
    assert!(page.dangling().eq([alias.as_bytes(), other.as_bytes()]));
    assert_eq!(store.read_batch(query, &mut page)?, Next::Done);
    assert!(page.dangling().next().is_none() && page.broken().next().is_none());
    assert_eq!(page.rows().count(), 2);
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn multi_block_root_keeps_late_creates_updates_and_tombstones() -> Test {
    indexed_tail::<Sha1>("sha1", 0)?;
    indexed_tail::<Sha256>("sha256", 9)
}

fn indexed_tail<H: HashKind>(algo: &str, padding: usize) -> Test {
    use fori_refs::{Next, Query, RefPage};
    let repo = fixture(algo, true, "indexed-tail")?;
    let root = repo.0.join(".git");
    let dir = root.join("reftable");
    let id = repo.git(&["rev-parse", "main"]);
    let tip = std::str::from_utf8(id.trim_ascii())?;
    repo.git(&["branch", "topic-9998", "side"]);
    repo.git(&["branch", "topic-9999", "side"]);
    repo.git(&["symbolic-ref", "refs/heads/moved", "refs/heads/topic-9998"]);
    repo.git(&["pack-refs", "--all"]);
    let mut child = repo
        .command(&["-c", "reftable.blockSize=256", "update-ref", "--stdin"])
        .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    for i in 0..padding {
        writeln!(input, "start\ncreate refs/heads/pad{i} {tip}\ncommit")?;
    }
    writeln!(input, "start")?;
    for i in 0..360 {
        writeln!(input, "create refs/heads/topic-{i:04} {tip}")?;
    }
    writeln!(input, "update refs/heads/topic-9998 {tip}\ndelete refs/heads/topic-9999\ncommit")?;
    drop(input);
    assert!(child.wait()?.success());
    let list = fs::read_to_string(dir.join("tables.list"))?;
    assert_eq!(list.lines().count(), padding + 2);
    let bytes = fs::read(dir.join(list.lines().last().ok_or("layer")?))?;
    let footer = bytes.last_chunk::<44>().ok_or("footer")?;
    let pos = usize::try_from(u64::from_be_bytes(*footer.first_chunk::<8>().ok_or("index")?))?;
    assert_eq!((bytes.get(pos), bytes.get(pos + 256)), (Some(&b'i'), Some(&b'i')));
    let view = Reftable::<H>::new(&root).for_display()?;
    let names = ["refs/heads/topic-0359", "refs/heads/topic-9998", "refs/heads/topic-9999", "refs/heads/moved"];
    let names = names.iter().map(|n| RefName::new(n.as_bytes())).collect::<Result<Vec<_>, _>>()?;
    let mut page = RefPage::default();
    assert_eq!(view.read_batch(Query::Candidates(&names), &mut page)?, Next::Done);
    let expected = Id::<H>::parse(tip.as_bytes())?;
    assert!(page.rows().map(|r| (r.name, r.id)).eq([0, 1, 3].map(|i| (names[i].as_bytes(), expected))));
    assert!(view.resolve(names[2])?.id.is_none());
    assert_eq!(view.resolve(names[3])?.id, Some(expected));
    assert_eq!(
        super::listing(&view, b"refs/heads/topic-99", true)?,
        repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/topic-99*"])
    );
    assert!(super::listing(&view, b"refs/heads/z", true)?.is_empty());
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn expiry_and_writes_require_ordered_table_ranges() -> Test {
    table_ranges::<Sha1>("sha1")?;
    table_ranges::<Sha256>("sha256")
}

fn table_ranges<H: HashKind>(algo: &str) -> Test {
    use fori_refs::{LogCut, Query, RefPage};
    let repo = fixture(algo, true, "table-ranges")?;
    let root = repo.0.join(".git");
    let dir = root.join("reftable");
    let list = dir.join("tables.list");
    repo.git(&["pack-refs", "--all"]);
    for (message, tip) in [("first", "HEAD^"), ("second", "HEAD")] {
        assert!(
            repo.command(&["update-ref", "-m", message, "refs/heads/topic", tip])
                .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0")
                .status()?
                .success()
        );
    }
    let original = fs::read_to_string(&list)?;
    let names: Vec<_> = original.lines().collect();
    let [base, first, second] = names.as_slice() else { return Err("expected three tables".into()) };
    let name = RefName::new(b"refs/heads/topic")?;
    let id = Id::<H>::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let edits =
        [Edit { name, change: Change::Set(id), expected: Expected::Any, follow: Follow::NoDeref, message: b"third" }];
    let store = || Reftable::<H>::new(&root);
    let last = dir.join(second);
    let saved = fs::read(&last)?;
    for case in ["reverse", "repeat", "copy"] {
        match case {
            "reverse" => fs::write(&list, format!("{base}\n{second}\n{first}\n"))?,
            "repeat" => fs::write(&list, format!("{original}{first}\n"))?,
            // Distinct inodes, canonical names, identical embedded range.
            _ => fs::write(&last, fs::read(dir.join(first))?)?,
        }
        let before = super::table_image(&[&dir], None)?;
        let backend = store();
        assert!(backend.verify(std::path::Path::new(""), |_| {}).is_err(), "{case}");
        assert!(backend.resolve(name).is_err());
        assert!(backend.read_batch(Query::Candidates(&[name]), &mut RefPage::default()).is_err());
        assert!(store().for_display().is_err());
        assert!(
            backend
                .prepare(Transaction { edits: &edits, committer: IDENT, logs: LogPolicy::Normal, hook: None })
                .is_err()
        );
        assert!(backend.prune_log(name, LogCut::All, false).is_err());
        assert!(backend.prune_log_update(name, LogCut::Before(0), true).is_err());
        assert!(backend.pack_refs().is_err());
        assert_eq!(super::table_image(&[&dir], None)?, before, "{case}");
        assert!(!dir.join("tables.list.lock").exists());
        fs::write(&list, &original)?;
        fs::write(&last, &saved)?;
    }
    // A gap is valid. Restore the full history before testing compaction and expiry.
    let held = repo.0.join("held");
    fs::rename(dir.join(first), &held)?;
    fs::write(&list, format!("{base}\n{second}\n"))?;
    let backend = store();
    backend.verify(std::path::Path::new(""), |_| {})?;
    assert_eq!(store().for_display()?.resolve(name)?.id, Some(id));
    assert_eq!(backend.reflog(name)?.entries().count(), 1);
    fs::rename(held, dir.join(first))?;
    fs::write(&list, original)?;
    assert_eq!(backend.reflog(name)?.entries().count(), 2);
    backend.pack_refs()?;
    assert_eq!(backend.reflog(name)?.entries().count(), 2);
    backend.prune_log(name, LogCut::All, false)?;
    assert!(backend.reflog_exists(name)? && backend.reflog(name)?.entries().next().is_none());
    assert_eq!(backend.resolve(name)?.id, Some(id));
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn unordered_keys_cannot_be_published_or_compacted_away() -> Test {
    for restart in [1, 16] {
        key_order::<Sha1>("sha1", restart)?;
        key_order::<Sha256>("sha256", restart)?;
    }
    Ok(())
}

fn key_order<H: HashKind>(algo: &str, restart: usize) -> Test {
    use fori_refs::{LogCut, Query, RefPage};
    let repo = fixture(algo, true, "key-order")?;
    let root = repo.0.join(".git");
    let dir = root.join("reftable");
    repo.git(&["pack-refs", "--all"]);
    let mut child = repo
        .command(&[
            "-c",
            &format!("reftable.restartInterval={restart}"),
            "-c",
            "core.logAllRefUpdates=false",
            "update-ref",
            "--stdin",
        ])
        .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0")
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    writeln!(input, "create refs/heads/za HEAD^\ncreate refs/heads/zb HEAD")?;
    drop(input);
    assert!(child.wait()?.success());
    let manifest = fs::read_to_string(dir.join("tables.list"))?;
    assert_eq!(manifest.lines().count(), 2);
    let path = dir.join(manifest.lines().last().ok_or("second table")?);
    let bytes = fs::read(&path)?;
    let expected = repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/z*"]);
    let backend = || Reftable::<H>::new(&root);
    assert_eq!(super::listing(&backend(), b"refs/heads/z", true)?, expected);
    let name = RefName::new(b"refs/heads/main")?;
    let id = Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let edits =
        [Edit { name, change: Change::Set(id), expected: Expected::Any, follow: Follow::NoDeref, message: b"move" }];
    // Both records are direct. The second key ends immediately before its
    // update delta and ID, followed by the restart offsets and count.
    let count = if restart == 1 { 2 } else { 1 };
    let end = bytes.len() - (if H::LEN == 20 { 68 } else { 72 });
    let last = end - (3 * count + 2) - H::LEN - 2;
    assert_eq!(bytes[last], b'b');
    assert_eq!(bytes.windows(b"refs/heads/zb".len()).any(|s| s == b"refs/heads/zb"), restart == 1);
    for replacement in *b"a0" {
        let mut damaged = bytes.clone();
        damaged[last] = replacement;
        fs::write(&path, &damaged)?;
        let before = super::table_image(&[&dir], None)?;
        let store = backend();
        let error = store.verify(std::path::Path::new(""), |_| {}).expect_err("accepted key order");
        assert!(error.to_string().contains("reftable key"), "{error}");
        let mut page = RefPage::default();
        let view = backend().for_display()?;
        assert!(view.read_batch(Query::Prefix { prefix: b"refs/heads/z", after: None }, &mut page).is_err());
        assert!(
            store
                .prepare(Transaction { edits: &edits, committer: IDENT, logs: LogPolicy::Normal, hook: None })
                .is_err()
        );
        assert!(store.prune_log(name, LogCut::All, false).is_err());
        assert!(store.pack_refs().is_err());
        assert_eq!(super::table_image(&[&dir], None)?, before);
        assert!(!dir.join("tables.list.lock").exists());
        drop(view);
        fs::write(&path, &bytes)?;
    }
    backend().pack_refs()?;
    assert_eq!(super::listing(&backend(), b"refs/heads/z", true)?, expected);
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

fn log_creation<H: HashKind>(algo: &str, tables: bool) -> Test {
    let ours = fixture(algo, tables, "logs")?;
    let git = fixture(algo, tables, "logs-control")?;
    let store = open::<H>(&ours, tables);
    let id = Id::<H>::parse(git.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let old = Id::<H>::parse(git.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    for (name, policy, config, value, expected_count) in [
        ("refs/heads/no-log", LogPolicy::Existing, "false", id, 0),
        ("refs/heads/normal", LogPolicy::Normal, "true", id, 1),
        ("refs/heads/normal", LogPolicy::Existing, "false", old, 2),
        ("refs/remotes/o/topic", LogPolicy::Normal, "true", id, 1),
        ("refs/notes/topic", LogPolicy::Normal, "true", id, 1),
        ("refs/tags/normal", LogPolicy::Normal, "true", id, 0),
        ("refs/custom/forced", LogPolicy::Always, "always", id, 1),
    ] {
        let key = RefName::new(name.as_bytes())?;
        let edits = [Edit {
            name: key,
            expected: Expected::Any,
            change: Change::Set(value),
            follow: Follow::Dereference,
            message: b"  clean\tthis\n  message ",
        }];
        store.prepare(Transaction { edits: &edits, committer: IDENT, logs: policy, hook: None })?.commit()?;
        git.git(&[
            "-c",
            &format!("core.logAllRefUpdates={config}"),
            "update-ref",
            "-m",
            "  clean\tthis\n  message ",
            name,
            value.hex().as_str(),
        ]);
        for r in [&ours, &git] {
            let exists = r.command(&["reflog", "exists", name]).status()?.success();
            assert_eq!(exists, expected_count != 0, "{config} {name}");
        }
        if expected_count > 0 {
            let log = store.reflog(key)?;
            assert_eq!(log.entries().count(), expected_count);
            let expected: Vec<_> = log.entries().map(|entry| entry.new).collect();
            assert_eq!(store.reflog_tail_mismatch(key, &expected)?, None);
            assert_eq!(store.reflog_tail_mismatch(key, &[Id::null()])?, Some(Id::null()));
            assert!(
                log.entries().all(
                    |entry| entry.committer == b"Test <test@example.org>" && entry.message == b"clean this message"
                )
            );
            let args = ["reflog", "show", "--format=%H %gn %ge %gs", name];
            assert_eq!(ours.git(&args), git.git(&args));
        }
    }
    eprintln!(
        "{algo}-{}: reflog exists matched Git: false skips creation and appends existing; true creates heads/remotes/notes but not tags; always creates custom; ident and normalized messages matched",
        if tables { "reftable" } else { "files" }
    );
    Ok(())
}
#[test]
fn symbolic_log_read_failure_precedes_every_loose_publication() -> Test {
    let repo = fixture("sha1", false, "symbolic-log-error")?;
    let store = open::<Sha1>(&repo, false);
    let id = Id::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let direct = Edit {
        name: RefName::new(b"refs/heads/first")?,
        expected: Expected::Missing,
        change: Change::Set(id),
        follow: Follow::NoDeref,
        message: b"first",
    };
    let link = Edit {
        name: RefName::new(b"refs/heads/link")?,
        change: Change::Symbolic(RefName::new(b"refs/heads/peer")?),
        ..direct
    };
    let edits = [direct, link];
    let mut hook = Recorder::default();
    let prepared = store.prepare(Transaction {
        edits: &edits,
        committer: IDENT,
        logs: LogPolicy::Normal,
        hook: Some(&mut hook),
    })?;
    let git = repo.0.join(".git");
    let packed = git.join("packed-refs");
    if packed.try_exists()? {
        fs::rename(&packed, git.join("saved-packed"))?;
    }
    fs::create_dir(&packed)?;
    assert!(prepared.commit().is_err());
    assert!(packed.is_dir());
    assert!(hook.0.split(|&c| c == b'\n').any(|line| line == b"aborted"));
    for name in ["first", "link"] {
        for prefix in ["refs/heads", "logs/refs/heads"] {
            let path = git.join(prefix).join(name);
            assert!(!path.try_exists()? && !path.with_extension("lock").try_exists()?);
        }
    }
    Ok(())
}

#[test]
fn core_log_all_ref_updates_creation_policy_against_git() -> Test {
    for tables in [false, true] {
        log_creation::<Sha1>("sha1", tables)?;
        log_creation::<Sha256>("sha256", tables)?;
    }
    Ok(())
}

#[test]
fn deletion_keeps_namespace_and_prunes_nested_directories_like_git() -> Test {
    for algo in ["sha1", "sha256"] {
        let ours = fixture(algo, false, "prune")?;
        let git = fixture(algo, false, "prune-control")?;
        for name in ["refs/tags/test", "refs/tags/topic/refs/deep"] {
            for repo in [&ours, &git] {
                repo.git(&["update-ref", "--create-reflog", "-m", "tag", name, "HEAD"]);
            }
            git.git(&["update-ref", "-d", name, "HEAD"]);
            if algo == "sha1" {
                delete::<Sha1>(&ours, name)?;
            } else {
                delete::<Sha256>(&ours, name)?;
            }
            for root in [".git/refs/tags", ".git/logs/refs/tags"] {
                for repo in [&ours, &git] {
                    let dir = repo.0.join(root);
                    assert!(dir.is_dir());
                    assert!(fs::read_dir(dir)?.next().is_none());
                }
            }
        }
    }
    Ok(())
}
fn delete<H: HashKind>(repo: &Repo, name: &str) -> Test {
    let store = open::<H>(repo, false);
    let id = Id::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let edits = [Edit {
        name: RefName::new(name.as_bytes())?,
        expected: Expected::Id(id),
        change: Change::Delete,
        follow: Follow::Dereference,
        message: b"",
    }];
    store.prepare(Transaction { edits: &edits, committer: IDENT, logs: LogPolicy::Normal, hook: None })?.commit()?;
    Ok(())
}

fn drop_prepared<H: HashKind>(algo: &str, tables: bool) -> Test {
    let ours = fixture(algo, tables, "drop")?;
    let git = fixture(algo, tables, "abort-control")?;
    recording_hook(&git)?;
    let store = open::<H>(&ours, tables);
    let head = RefName::new(b"HEAD")?;
    let old = store.resolve(head)?.id.ok_or("missing HEAD")?;
    let next = Id::<H>::parse(git.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let mut child = git.command(&["update-ref", "--stdin"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    writeln!(
        child.stdin.take().ok_or("missing stdin")?,
        "start\nupdate HEAD {} {}\nprepare\nabort",
        next.hex().as_str(),
        old.hex().as_str()
    )?;
    let control = child.wait_with_output()?;
    assert!(control.status.success());
    let mut recorder = Recorder::default();
    let edits = [Edit {
        name: head,
        expected: Expected::Id(old),
        change: Change::Set(next),
        follow: Follow::Dereference,
        message: b"abort",
    }];
    let lock = ours.0.join(if tables { ".git/reftable/tables.list.lock" } else { ".git/refs/heads/main.lock" });
    let tx = store.prepare(Transaction {
        edits: &edits,
        committer: IDENT,
        logs: LogPolicy::Normal,
        hook: Some(&mut recorder),
    })?;
    assert!(lock.is_file());
    assert_eq!(store.resolve(head)?.id, Some(old));
    drop(tx);
    assert!(!lock.exists());
    assert!(!ours.0.join(".git/HEAD.lock").exists());
    assert_eq!(recorder.0, fs::read(git.0.join(".git/events"))?);
    let phases = std::str::from_utf8(&recorder.0)?.lines().step_by(2).collect::<Vec<_>>();
    assert_eq!(phases, ["preparing", "prepared", "aborted"]);
    for args in [&["for-each-ref"][..], &["reflog", "show", "--all", "--format=%gD %H %gs"]] {
        assert_eq!(ours.git(args), git.git(args));
    }
    ours.git(&["update-ref", "HEAD", next.hex().as_str(), old.hex().as_str()]);
    assert_eq!(store.resolve(head)?.id, Some(next));
    eprintln!(
        "{algo}-{}: dropped prepared transaction matched git update-ref --stdin abort: {phases:?}; locks removed, refs and logs unchanged, upstream CAS succeeded",
        if tables { "reftable" } else { "files" }
    );
    Ok(())
}
#[test]
fn dropping_prepared_matches_git_explicit_abort() -> Test {
    for tables in [false, true] {
        drop_prepared::<Sha1>("sha1", tables)?;
        drop_prepared::<Sha256>("sha256", tables)?;
    }
    Ok(())
}
