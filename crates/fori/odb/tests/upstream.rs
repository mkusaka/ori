#![forbid(unsafe_code)]
mod midx;
mod produce;
mod strict;
use fori_core::{HashKind, Id, ObjectKind, Sha1, Sha256};
use fori_odb::{ObjectStore, Prefix, StoreOptions};
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

type Test = Result<(), Box<dyn std::error::Error>>;
struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn new<H: HashKind>(label: &str) -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("fori-odb-{}-{}-{label}", std::process::id(), H::FORMAT.name()));
        fs::create_dir(&dir)?;
        let repo = Self(dir);
        repo.git(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], &[]);
        Ok(repo)
    }
    fn git(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        self.command(git, args, input)
    }
    fn command(&self, program: PathBuf, args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_CONFIG_KEY_1", "gc.auto")
            .env("GIT_CONFIG_VALUE_1", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("set FORI_GIT to the upstream Git executable");
        child.stdin.take().expect("piped stdin").write_all(input).expect("feed upstream");
        let out = child.wait_with_output().expect("wait for upstream");
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }
    fn compare_all<H: HashKind>(&self, store: &ObjectStore<H>, label: &str) -> Test {
        let names = self.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"], &[]);
        let expected = self.git(&["cat-file", "--batch"], &names);
        let ids = store.all_ids()?;
        let mut actual = Vec::new();
        let mut data = Vec::new();
        for id in &ids {
            let kind = store.read(id, &mut data)?;
            writeln!(actual, "{id} {} {}", kind.name(), data.len())?;
            actual.extend_from_slice(&data);
            actual.push(b'\n');
        }
        assert!(actual == expected, "ObjectStore differs for {label}");
        if let Some(bin) = std::env::var_os("FORI_BIN") {
            let cli = self.command(bin.into(), &["cat-file", "--batch"], &names);
            assert!(cli == expected, "cat-file differs for {label}");
            eprintln!(
                "{} {label}: ObjectStore and cat-file --batch match upstream for all {} objects",
                H::FORMAT.name(),
                ids.len()
            );
        }
        Ok(())
    }
    fn objects(&self) -> PathBuf {
        self.0.join(".git/objects")
    }
}

#[test]
fn a_tree_batch_rechecks_a_retired_pack_before_publication() -> Test {
    let repo = Repo::new::<Sha1>("tree-presence")?;
    let name = repo.git(&["hash-object", "-w", "--stdin"], b"packed leaf");
    let leaf = Id::<Sha1>::parse(name.trim_ascii())?;
    let checksum = repo.git(&["pack-objects", ".git/objects/pack/pack"], &name);
    repo.git(&["prune-packed"], &[]);
    let store = ObjectStore::<Sha1>::open(repo.objects(), &StoreOptions::default())?;
    let mut presence = store.tree_presence();
    let mut found = Vec::new();
    presence.probe(&[leaf], &mut found)?;
    assert_eq!(found, [true]);
    let mut drafts = fori_odb::TreeDrafts::default();
    let mut bytes = b"100644 leaf\0".to_vec();
    bytes.extend_from_slice(leaf.as_bytes());
    let tree = drafts.push(&bytes)?;
    let mut batch = store.transaction();
    batch.write_trees(drafts, presence)?;

    let packs = repo.objects().join("pack");
    let digest = std::str::from_utf8(checksum.trim_ascii())?;
    fs::rename(packs.join(format!("pack-{digest}.pack")), repo.0.join("retired.pack"))?;
    fs::File::open(&packs)?.set_modified(std::time::UNIX_EPOCH)?;
    let error = batch.commit().expect_err("must not publish a tree with a missing leaf");
    assert!(matches!(error.reason(), fori_core::Reason::Missing(id) if *id == leaf.to_string()));
    assert!(!store.stored(&tree)?);
    Ok(())
}

#[test]
fn oidset_rows_match_negotiated_ack_output() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("ack-order")?;
        let tree = Id::<H>::parse(repo.git(&["mktree"], &[]).trim_ascii())?;
        // Independent roots fit in one negotiation round. Distinct dates
        // give a known newest-first ACK stream without relying on ref order.
        let mut ids = Vec::new();
        for i in 0..16 {
            let ident = format!("x <x@example.org> {} +0000", 1_700_000_000 + i);
            let body = format!("tree {tree}\nauthor {ident}\ncommitter {ident}\n\nx\n");
            let name = repo.git(&["hash-object", "-w", "-t", "commit", "--stdin"], body.as_bytes());
            let id = Id::<H>::parse(name.trim_ascii())?;
            repo.git(&["update-ref", &format!("refs/heads/t{i}"), &id.to_string()], &[]);
            ids.push(id);
            // Exercise both sides of each of the first three resizes.
            if !matches!(ids.len(), 3 | 4 | 6 | 7 | 12 | 13 | 16) {
                continue;
            }
            let output = repo.git(
                &["-c", "protocol.version=2", "fetch", "--negotiate-only", "--negotiation-tip=refs/heads/*", "."],
                &[],
            );
            let mut order = fori_odb::OidSetOrder::default();
            for (row, id) in ids.iter().enumerate().rev() {
                order = order.insert(row, id.as_bytes()).ok_or("ACK layout unavailable")?;
            }
            let mut expected = Vec::new();
            for row in order.rows() {
                writeln!(expected, "{}", ids[row])?;
            }
            assert_eq!(output, expected, "{} tips", ids.len());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn alternate_boundary_does_not_require_a_readable_seventh_link() -> Test {
    let repo = Repo::new::<Sha1>("alternate-boundary")?;
    let root = repo.objects().canonicalize()?;
    let mut parent = root.clone();
    for n in 1..=6 {
        let child = root.join(format!("store-{n}"));
        fs::create_dir_all(child.join("info"))?;
        fs::write(parent.join("info/alternates"), child.as_os_str().as_encoded_bytes())?;
        parent = child;
    }
    fs::create_dir(parent.join("info/alternates"))?;
    let store = ObjectStore::<Sha1>::open(&root, &StoreOptions::default())?;
    assert_eq!(store.dirs().count(), 7);
    assert_eq!(store.dirs().last(), Some(parent.as_path()));
    // The same file is required when this directory is itself the primary store.
    assert!(ObjectStore::<Sha1>::open(&parent, &StoreOptions::default()).is_err());
    Ok(())
}

#[test]
fn pack_selection_visits_stores_in_order_and_rejects_a_changed_listing() -> Test {
    fn check<H: HashKind>() -> Test {
        let local = Repo::new::<H>("selection-local")?;
        let other = Repo::new::<H>("selection-borrowed")?;
        let name = local.git(&["hash-object", "-w", "--stdin"], b"shared");
        let id = Id::<H>::parse(name.trim_ascii())?;
        other.git(&["hash-object", "-w", "--stdin"], b"shared");
        for repo in [&local, &other] {
            repo.git(&["pack-objects", ".git/objects/pack/pack"], &name);
            repo.git(&["prune-packed"], &[]);
        }
        let dir = local.objects().join("pack");
        let store = ObjectStore::<H>::open(
            local.objects(),
            &StoreOptions { alternates: vec![other.objects()], ..Default::default() },
        )?;
        assert!(store.stored(&id)?);
        let expected = [local.objects().canonicalize()?, other.objects().canonicalize()?];
        let mut seen = Vec::new();
        assert!(store.visit_pack_indexes(|root, index| {
            assert!(index.find(&id)?.is_some());
            seen.push(root.to_owned());
            Ok(())
        })?);
        assert_eq!(seen, expected);

        // Publish a second real index during the visit. Set both directory
        // times explicitly, including on filesystems with coarse timestamps.
        let directory = fs::File::open(&dir)?;
        directory.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))?;
        let mut changed = false;
        assert!(!store.visit_pack_indexes(|_, _| {
            if !changed {
                changed = true;
                let next = local.git(&["hash-object", "-w", "--stdin"], b"next");
                local.git(&["pack-objects", ".git/objects/pack/pack"], &next);
                directory
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(200))
                    .expect("directory time");
            }
            Ok(())
        })?);
        // A staging pair does not own the lookup, even if its index is not ready.
        fs::write(dir.join(".tmp-1-pending.pack"), [])?;
        fs::write(dir.join(".tmp-1-pending.idx"), [])?;
        seen.clear();
        assert!(store.visit_pack_indexes(|root, _| {
            seen.push(root.to_owned());
            Ok(())
        })?);
        assert_eq!(seen, [&expected[0], &expected[0], &expected[1]].map(Clone::clone));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn prefix_matches_loose_and_packed_alternates() -> Test {
    let repo = Repo::new::<Sha1>("prefix")?;
    let other = Repo::new::<Sha1>("prefix-alt")?;
    let first = other.git(&["hash-object", "-w", "--stdin"], b"1071");
    other.git(&["pack-objects", ".git/objects/pack/pack"], &first);
    other.git(&["prune-packed"], &[]);
    let second = repo.git(&["hash-object", "-w", "--stdin"], b"1251");
    other.git(&["hash-object", "-w", "--stdin"], b"1251");
    let store = ObjectStore::<Sha1>::open(
        repo.objects(),
        &StoreOptions { alternates: vec![other.objects()], ..Default::default() },
    )?;
    let a = Id::parse(first.trim_ascii())?;
    let b = Id::parse(second.trim_ascii())?;
    assert_eq!(store.prefix_ids(b"F0ACB")?, [a, b]);
    assert_eq!(store.find_prefix(b"f0acb")?, Prefix::Ambiguous);
    assert_eq!(store.prefix_ids(b"f0acbc")?, [b]);
    assert_eq!(store.find_prefix(b"f0acbc")?, Prefix::One(b));
    assert_eq!(store.prefix_ids(first.trim_ascii())?, [a]);
    assert!(store.prefix_ids(b"f0a")?.is_empty());
    assert!(store.prefix_ids(b"f0ag")?.is_empty());
    Ok(())
}

#[test]
fn loose_reads_and_probes_follow_replacements_across_stores() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("loose-refresh")?;
        let other = Repo::new::<H>("loose-refresh-longer-alternate")?;
        let first = repo.git(&["hash-object", "-w", "--stdin"], b"packed");
        repo.git(&["pack-objects", ".git/objects/pack/pack"], &first);
        repo.git(&["prune-packed"], &[]);
        let second = other.git(&["hash-object", "-w", "--stdin"], b"alternate");
        let third = repo.git(&["hash-object", "-w", "--stdin"], b"local");
        let store = ObjectStore::<H>::open(
            repo.objects(),
            &StoreOptions { alternates: vec![other.objects()], ..Default::default() },
        )?;
        let a = Id::parse(first.trim_ascii())?;
        let b = Id::parse(second.trim_ascii())?;
        let c = Id::parse(third.trim_ascii())?;
        let mut reader = store.reader();
        let mut body = Vec::new();
        let mut hits = Vec::new();
        let ids = [a, b, c, Id::null()].repeat(10);
        store.probe(&ids, &mut hits)?;
        assert_eq!(hits, [true, true, true, false].repeat(10));
        assert_eq!(reader.header(&b)?, (ObjectKind::Blob, 9));
        let name = b.to_string();
        let path = other.objects().join(&name[..2]).join(&name[2..]);
        let saved = other.objects().join("saved");
        fs::rename(&path, &saved)?;
        assert!(reader.read(&b, &mut body).is_err());
        assert!(!store.stored(&b)?);
        store.probe(&ids, &mut hits)?;
        assert_eq!(hits, [true, false, true, false].repeat(10));
        fs::write(&path, b"bad")?;
        assert!(reader.read(&b, &mut body).is_err());
        fs::rename(saved, path)?;
        for (id, expected) in [(c, b"local".as_slice()), (a, b"packed"), (b, b"alternate"), (a, b"packed")] {
            assert_eq!(reader.read(&id, &mut body)?, ObjectKind::Blob);
            assert_eq!(body, expected);
        }
        assert!(store.stored(&b)?);
        store.probe(&[b, c, a], &mut hits)?;
        assert_eq!(hits, [true; 3]);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn patch_reuse_is_display_only_and_respects_page_limits() -> Test {
    let repo = Repo::new::<Sha1>("patch-reuse")?;
    let name = repo.git(&["hash-object", "-w", "--stdin"], b"body");
    let id = Id::<Sha1>::parse(name.trim_ascii())?;
    let mut store = ObjectStore::open(repo.objects(), &Default::default())?;
    store.reuse_display_bodies();
    let mut buf = Vec::new();
    store.reader().read_display(&id, &mut buf)?;
    repo.git(&["prune", "--expire=now"], b"");
    let mut reader = store.reader();
    let mut small = fori_odb::Batch::new(3);
    assert!(matches!(reader.display_into(&[id], &mut small).next(), Some(Ok(fori_odb::Body::Stream(_)))));
    let mut page = fori_odb::Batch::new(4);
    let mut copies = reader.display_into(&[id, id], &mut page);
    assert_eq!(copies.len(), 2);
    assert!(copies.all(|r| matches!(r, Ok(fori_odb::Body::Bytes(ObjectKind::Blob, b"body")))));
    assert!(reader.read(&id, &mut buf).is_err());
    assert!(reader.display(&id, &mut buf, |_, _, _| Ok(())).is_err());
    Ok(())
}

#[test]
fn a_filling_page_reads_nothing_once_full() -> Test {
    let repo = Repo::new::<Sha1>("filling-page")?;
    let name = repo.git(&["hash-object", "-w", "--stdin"], b"body");
    let id = Id::<Sha1>::parse(name.trim_ascii())?;
    let store = ObjectStore::open(repo.objects(), &Default::default())?;
    // Reading the missing second object would be an error.
    let missing = Id::<Sha1>::parse("11".repeat(20).as_bytes())?;
    let mut page = fori_odb::Batch::filling(3);
    let rows: Vec<_> = store.reader().read_into(&[id, missing], &mut page).collect();
    assert!(matches!(rows[0], Ok(fori_odb::Body::Stream(_))));
    assert!(rows[1].is_err());
    let mut page = fori_odb::Batch::filling(4);
    let rows: Vec<_> = store.reader().read_into(&[id, missing], &mut page).collect();
    assert!(matches!(rows[0], Ok(fori_odb::Body::Bytes(ObjectKind::Blob, b"body"))));
    assert!(matches!(rows[1], Ok(fori_odb::Body::Stream(_))));
    Ok(())
}

#[test]
fn display_pack_hint_falls_back_across_packs() -> Test {
    let repo = Repo::new::<Sha1>("display-hint")?;
    let mut blobs = Vec::new();
    for data in [b"first".as_slice(), b"second"] {
        let name = repo.git(&["hash-object", "-w", "--stdin"], data);
        repo.git(&["pack-objects", ".git/objects/pack/pack"], &name);
        blobs.push((Id::<Sha1>::parse(name.trim_ascii())?, data));
    }
    repo.git(&["prune-packed"], b"");
    let store = ObjectStore::open(repo.objects(), &Default::default())?;
    let mut reader = store.reader();
    let mut buf = Vec::new();
    // Small display pairs spend the page budget in request order, not pack order.
    let mut page = fori_odb::Batch::new(6);
    for (a, b) in [(0, 1), (1, 0)] {
        let mut pair = reader.display_into(&[blobs[a].0, blobs[b].0], &mut page);
        assert!(matches!(pair.next(), Some(Ok(fori_odb::Body::Bytes(ObjectKind::Blob, body))) if body == blobs[a].1));
        assert!(matches!(pair.next(), Some(Ok(fori_odb::Body::Stream(id))) if id == blobs[b].0));
    }
    for (id, data) in blobs.iter().chain(blobs.iter().rev()) {
        assert_eq!(reader.read_display(id, &mut buf)?, ObjectKind::Blob);
        assert_eq!(buf, *data);
    }
    Ok(())
}

#[test]
fn compatibility_mapping_checks_both_directions() -> Test {
    fn check<H: HashKind, C: HashKind>() -> Test {
        let repo = Repo::new::<H>("compat")?;
        repo.git(&["config", "core.repositoryformatversion", "1"], b"");
        repo.git(&["config", "extensions.compatObjectFormat", C::FORMAT.name()], b"");
        let blob = repo.git(&["hash-object", "-w", "--stdin"], b"content");
        let tree =
            repo.git(&["mktree"], format!("100644 blob {}\tfile\n", std::str::from_utf8(&blob)?.trim()).as_bytes());
        let commit = repo.git(
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit-tree",
                std::str::from_utf8(&tree)?.trim(),
            ],
            b"subject\n",
        );
        let store = ObjectStore::<H>::open(repo.objects(), &StoreOptions::default())?;
        let map = fori_odb::CompatMap::<H, C>::open(&store)?;
        for name in [&blob, &tree, &commit] {
            let id = Id::parse(name.trim_ascii())?;
            let other = repo
                .git(&["rev-parse", &format!("--output-object-format={}", C::FORMAT.name()), id.hex().as_str()], b"");
            let expected = Id::parse(other.trim_ascii())?;
            assert_eq!(map.convert(id)?.0, expected);
            assert_eq!(map.storage(expected)?, id);
        }
        assert!(map.storage(Id::null()).is_err());
        let path = repo.objects().join("loose-object-idx");
        let mut rows = fs::read(&path)?;
        let digit = b"# loose-object-idx\n".len() + 2 * H::LEN + 1;
        rows[digit] = if rows[digit] == b'1' { b'2' } else { b'1' };
        fs::write(path, rows)?;
        let damaged = fori_odb::CompatMap::<H, C>::open(&store)?;
        assert!(damaged.convert(Id::parse(commit.trim_ascii())?).is_err());
        Ok(())
    }
    check::<Sha1, Sha256>()?;
    check::<Sha256, Sha1>()
}

#[test]
fn repack_split_counts_trailers_and_bounds_live_pins_before_install() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("repack-split")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut ids = Vec::new();
        for byte in 0..17 {
            let name = repo.git(&["hash-object", "-w", "--stdin"], &[byte]);
            ids.push(Id::<H>::parse(name.trim_ascii())?);
        }
        let tuning = fori_odb::PackOptions { window: 0, ..Default::default() };
        let mut pair = Vec::new();
        store.write_pack(&ids[..2], &[], &tuning, &mut pair)?;
        let size = pair.len() as u64;
        let split = |count, limit| store.split_repack(&ids[..count], &tuning, (&[], None, None), limit);
        assert_eq!(split(4, size)?, [&ids[..2], &ids[2..4]]);
        assert_eq!(split(4, size - 1)?.len(), 4);
        let parts = split(16, 1)?;
        assert_eq!(parts.len(), 16);
        assert_eq!(parts.concat(), ids[..16]);
        assert!(matches!(split(17, 1), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
        // Collection plans the whole primary before ref packing or log expiry,
        // without first trying an install or creating a receipt.
        let primary = |count, limit| store.indexed_parts(&ids[..count], &tuning, (&[], None, None), limit);
        assert_eq!(primary(2, size)?, [&ids[..2]]);
        assert_eq!(primary(2, size - 1)?, [&ids[..1], &ids[1..2]]);
        assert_eq!(primary(16, 1)?, parts);
        assert!(matches!(primary(17, 1), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
        let leaves = store.repack_blobs(ids.iter().copied())?;
        assert_eq!(leaves.ids().count(), ids.len());
        let cruft = |count, limit| store.indexed_parts(&ids[..count], &tuning, (&[], Some(&leaves), None), limit);
        assert_eq!(cruft(2, size)?, [&ids[..2]]);
        assert_eq!(cruft(2, size - 1)?, [&ids[..1], &ids[1..2]]);
        assert_eq!(cruft(16, 1)?, parts);
        assert!(matches!(cruft(17, 1), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
        for prior in [None, Some([].as_slice())] {
            let plan = |count, limit| store.filtered_parts(&ids[..count], &tuning, prior, limit);
            assert_eq!(plan(0, size)?, [&ids[..0]]);
            assert_eq!(plan(17, 0)?, [ids.as_slice()]);
            assert_eq!(plan(2, size)?, [&ids[..2]]);
            assert_eq!(plan(2, size - 1)?, [&ids[..1], &ids[1..2]]);
            assert_eq!(plan(16, 1)?, parts);
            assert!(matches!(plan(17, 1), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
        }
        assert_eq!(fs::read_dir(repo.objects().join("pack"))?.count(), 0);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn repack_streams_a_large_loose_blob_and_checks_its_input() -> Test {
    let repo = Repo::new::<Sha1>("repack-large-loose")?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let data = vec![b'x'; (32 << 20) + 1];
    let id = store.write(ObjectKind::Blob, &data)?;
    let hex = id.to_string();
    let path = repo.objects().join(&hex[..2]).join(&hex[2..]);
    let compressed = fs::read(&path)?;
    fs::remove_file(&path)?;
    fs::write(&path, &compressed[..compressed.len() - 1])?;
    let install = || store.install_repack(&[id], &Default::default(), &Default::default());
    assert!(install().is_err());
    assert_eq!(fs::read_dir(repo.objects().join("pack"))?.count(), 0);
    fs::write(&path, compressed)?;
    let _pack = install()?;
    fs::remove_file(path)?;
    assert_eq!(repo.git(&["cat-file", "blob", &hex], b""), data);
    Ok(())
}

#[test]
fn protection_rechecks_the_verified_source_before_publishing() -> Test {
    fn check<H: HashKind>() -> Test {
        use fori_odb::ReceiveOptions;
        use std::collections::BTreeMap;
        let repo = Repo::new::<H>("protection-source")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let source = repo.0.join("source.pack");
        let encode = |body: &[u8]| -> fori_core::Result<Vec<u8>> {
            let mut data = Vec::new();
            store.pack_new(&[(ObjectKind::Blob, body)], &Default::default(), &mut data)?;
            Ok(data)
        };
        let first = encode(b"a")?;
        let second = encode(b"b")?;
        assert_eq!(first.len(), second.len());
        fs::write(&source, &first)?;
        let input = ReceiveOptions { pack_path: Some(source.clone()), ..Default::default() };
        let verified = store.receive_file(&input)?.verify(&mut &store)?;
        let options = ReceiveOptions { keep: Some(Vec::new()), promisor: Some(Vec::new()), ..Default::default() };
        let id = fori_core::hash_object::<H>(ObjectKind::Blob, b"a")?;
        let other = fori_core::hash_object::<H>(ObjectKind::Blob, b"b")?;
        let install =
            |name, kind| store.install_protection(&[name], &options, &verified, &BTreeMap::from([(name, kind)]));
        assert!(install(other, ObjectKind::Blob).is_err());
        assert!(install(id, ObjectKind::Commit).is_err());
        // Same inode, valid zlib stream, different bytes from the verified row.
        fs::write(&source, second)?;
        assert!(install(id, ObjectKind::Blob).is_err());
        assert_eq!(fs::read_dir(repo.objects().join("pack"))?.count(), 0);
        fs::write(&source, first)?;
        let _guard = install(id, ObjectKind::Blob)?;
        assert_eq!(repo.git(&["cat-file", "blob", &id.to_string()], b""), b"a");
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn staging_pack_is_readable_but_not_a_stored_copy() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("staged-pack")?;
        let data = b"staged member\n";
        let name = repo.git(&["hash-object", "-w", "--stdin"], data);
        let id = Id::<H>::parse(name.trim_ascii())?;
        let pack = repo.git(&["pack-objects", "--stdout"], &name);
        repo.git(&["pack-objects", ".git/objects/pack/.tmp-123-pack"], &name);
        let hex = id.to_string();
        let loose = repo.objects().join(&hex[..2]).join(&hex[2..]);
        fs::remove_file(&loose)?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut bytes = Vec::new();
        assert!(store.contains(&id)?);
        assert_eq!(store.read(&id, &mut bytes)?, ObjectKind::Blob);
        assert_eq!(bytes, data);
        assert!(!store.stored(&id)?);
        assert!(!store.pack_membership()?(&id)?);
        assert_eq!(store.packed_blob_headers(&[id])?, None);
        assert!(store.reader().stored_header(&id).is_err());
        let mut found = Vec::new();
        store.probe(&[id], &mut found)?;
        assert_eq!(found, [false]);
        let verify = || -> Test {
            assert!(store.stored(&id)?);
            assert_eq!(store.packed_blob_headers(&[id])?, None);
            assert_eq!(repo.git(&["cat-file", "blob", &hex], b""), data);
            fs::remove_file(&loose)?;
            Ok(())
        };
        assert_eq!(store.write(ObjectKind::Blob, data)?, id);
        verify()?;
        assert_eq!(store.write_stream(ObjectKind::Blob, data.len() as u64, data.as_slice())?, id);
        verify()?;
        let mut tx = store.transaction();
        assert_eq!(tx.write(ObjectKind::Blob, data)?, id);
        tx.commit()?;
        verify()?;
        store.receive(pack.as_slice(), &Default::default())?.verify(&mut &store)?.install_loose()?;
        verify()?;
        let mut open = store.open_pack(&Default::default(), 1024)?;
        assert_eq!(open.append(ObjectKind::Blob, data)?, id);
        open.finish(&Default::default())?;
        let fresh = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        assert!(fresh.pack_membership()?(&id)?);
        assert_eq!(fresh.packed_blob_headers(&[id, id])?, Some(1));
        assert_eq!(fresh.packed_blob_headers(&[id, Id::null()])?, None);
        assert!(fresh.stored(&id)?);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn packed_tree_header_never_authorizes_the_body() -> Test {
    use fori_core::FileDigest;

    fn check<H: HashKind>(version: u8) -> Test {
        let repo = Repo::new::<H>(&format!("tree-location-{version}"))?;
        let blob = repo.git(&["hash-object", "-w", "--stdin"], b"contents");
        let entry = format!("100644 blob {}\tfile\n", std::str::from_utf8(&blob)?.trim());
        let tree = repo.git(&["mktree"], entry.as_bytes());
        let pack = repo.git(&["pack-objects", &format!("--index-version={version}"), ".git/objects/pack/pack"], &tree);
        repo.git(&["prune-packed"], &[]);
        let path = repo.objects().join(format!("pack/pack-{}.idx", std::str::from_utf8(&pack)?.trim()));
        let mut bytes = fs::read(&path)?;
        // A valid index checksum and unchanged fanout do not prove that the
        // object at this offset hashes to the name in the index.
        let start = if version == 1 { 1028 } else { 1032 };
        let name = &mut bytes[start..start + H::LEN];
        assert_eq!(name, Id::<H>::parse(tree.trim_ascii())?.as_bytes());
        name[H::LEN - 1] ^= 1;
        let wrong = Id::<H>::from_bytes(name).ok_or("bad name")?;
        bytes.truncate(bytes.len() - H::LEN);
        let mut digest = H::File::default();
        digest.update(&bytes);
        bytes.extend_from_slice(digest.finish().as_bytes());
        fs::remove_file(&path)?;
        fs::write(path, bytes)?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut reader = store.reader();
        let mut out = Vec::new();
        for _ in 0..2 {
            assert_eq!(reader.stored_header(&wrong)?.0, ObjectKind::Tree);
            assert!(reader.read_links(&wrong, &mut out).is_err());
            assert!(reader.read(&wrong, &mut out).is_err());
            assert!(out.is_empty());
        }
        Ok(())
    }
    for version in [1, 2] {
        check::<Sha1>(version)?;
        check::<Sha256>(version)?;
    }
    Ok(())
}

#[test]
fn fsck_diagnostic_rows_require_one_pack_generation() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("fsck-rows")?;
        let mut names = repo.git(&["hash-object", "-w", "--stdin"], b"first");
        names.extend(repo.git(&["hash-object", "-w", "--stdin"], b"second"));
        let sum = repo.git(&["pack-objects", "--window=0", ".git/objects/pack/pack"], &names);
        let path = repo.objects().join(format!("pack/pack-{}.pack", std::str::from_utf8(&sum)?.trim()));
        let raw = fs::read(path.with_extension("idx"))?;
        let index = fori_odb::PackIndex::<H>::parse(path.clone(), raw.clone())?;
        let order = index.reverse()?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let old = fori_odb::open_pack_file(&path)?;
        let mut bytes = fs::read(&path)?;
        fs::rename(&path, path.with_extension("old"))?;
        let second = usize::try_from(order[1].0)?;
        bytes[second + 1] ^= 1;
        fs::write(&path, &bytes)?;
        let mut rows = Vec::new();
        let mut visit = |id, kind: fori_core::Result<ObjectKind>| rows.push((id, kind.ok()));
        assert!(store.fsck_entries(&index, old, &mut visit).is_err());
        let mut bad = raw;
        *bad.last_mut().ok_or("empty index")? ^= 1;
        let broken = fori_odb::PackIndex::<H>::parse(path.clone(), bad)?;
        assert!(store.fsck_entries(&broken, fori_odb::open_pack_file(&path)?, &mut visit).is_err());
        // A delta with a non-entry base must not expose the prefix as a complete scan.
        let header = bytes[second];
        bytes[second] = 0x61;
        fs::write(&path, &bytes)?;
        store.fsck_entries(&index, fori_odb::open_pack_file(&path)?, &mut visit)?;
        bytes[second] = header;
        fs::write(&path, &bytes)?;
        store.fsck_entries(&index, fori_odb::open_pack_file(&path)?, visit)?;
        assert_eq!(rows, [(index.id(order[0].1)?, Some(ObjectKind::Blob)), (index.id(order[1].1)?, None)]);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn fsck_frame_rejection_is_local_to_one_lookup() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("fsck-frames")?;
        let name = repo.git(&["hash-object", "-w", "--stdin"], b"content");
        let id = Id::<H>::parse(name.trim_ascii())?;
        let absent = repo.git(&["hash-object", "--stdin"], b"absent");
        let sum = repo.git(&["pack-objects", ".git/objects/pack/pack"], &name);
        repo.git(&["prune-packed"], &[]);
        let pack = repo.objects().join(format!("pack/pack-{}.pack", std::str::from_utf8(&sum)?.trim()));
        let saved = pack.with_extension("saved");
        fs::rename(&pack, &saved)?;
        fs::write(&pack, b"short")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut reader = store.fsck_reader();
        assert!(reader.header(&id).is_err_and(|err| reader.missing_frame(&err)));
        assert!(reader.header(&Id::parse(absent.trim_ascii())?).is_err_and(|err| !reader.missing_frame(&err)));
        assert!(store.header(&id).is_err_and(|err| matches!(err.reason(), fori_core::Reason::Corrupt(_))));
        fs::rename(saved, pack)?;
        assert_eq!(reader.header(&id)?, (ObjectKind::Blob, 7));
        reader.verify_blob(&id, &b"content"[..])?;
        for bad in [b"conten".as_slice(), b"content!", b"changed"] {
            assert!(reader.verify_blob(&id, bad).is_err());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn pinned_header_marks_do_not_cross_catalog_refresh() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("header-refresh")?;
        let replace = |data: &[u8]| -> Result<Id<H>, Box<dyn std::error::Error>> {
            let oid = repo.git(&["hash-object", "-w", "--stdin"], data);
            repo.git(&["update-ref", "refs/tags/only", std::str::from_utf8(&oid)?.trim()], &[]);
            repo.git(&["repack", "-adq"], &[]);
            repo.git(&["prune-packed"], &[]);
            Ok(Id::parse(oid.trim_ascii())?)
        };
        let old = replace(b"first")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut reader = store.reader();
        for _ in 0..32 {
            assert_eq!(reader.stored_header(&old)?, (ObjectKind::Blob, 5));
        }
        // Both single-object packs use slot zero and offset 12. The old descriptor
        // remains readable until a miss forces the reader to take a new catalog.
        assert_eq!(store.packed_blob_headers(&[old])?, Some(1));
        let new = replace(b"replacement")?;
        assert_eq!(reader.stored_header(&old)?, (ObjectKind::Blob, 5));
        assert_eq!(store.packed_blob_headers(&[old]).ok().flatten(), None);
        assert_eq!(reader.stored_header(&new)?, (ObjectKind::Blob, 11));
        let mut bytes = Vec::new();
        assert_eq!(reader.read(&new, &mut bytes)?, ObjectKind::Blob);
        assert_eq!(bytes, b"replacement");
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn redundant_loose_base_recovers_pack() -> Test {
    recover::<Sha1>()?;
    recover::<Sha256>()
}

fn recover<H: HashKind>() -> Test {
    for ofs in [true, false] {
        let repo = Repo::new::<H>("recover")?;
        let base = b"a shared prefix of the two test files\n".repeat(500);
        let child = base.get(..base.len() - 100).ok_or("short fixture")?;
        let first = repo.git(&["hash-object", "-w", "--stdin"], &base);
        let second = repo.git(&["hash-object", "-w", "--stdin"], child);
        let ids = [first.as_slice(), second.as_slice()].concat();
        let option = if ofs { "--delta-base-offset" } else { "--no-delta-base-offset" };
        let pack = repo.git(&["pack-objects", option, ".git/objects/pack/pack"], &ids);
        let path = repo.objects().join(format!("pack/pack-{}.pack", std::str::from_utf8(&pack)?.trim()));
        let original = fs::read(&path)?;
        let hex = std::str::from_utf8(&second)?.trim();
        let (dir, name) = hex.split_at(2);
        fs::remove_file(repo.objects().join(dir).join(name))?;
        let listing = repo.git(&["verify-pack", "-v", path.to_str().ok_or("invalid pack path")?], &[]);
        let row = std::str::from_utf8(&listing)?.lines().find(|line| line.starts_with(hex)).ok_or("missing child")?;
        assert_eq!(row.split_whitespace().last(), Some(std::str::from_utf8(&first)?.trim()));
        // A display walk can ask for a just-expanded delta base next.
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut reader = store.reader();
        // A cached whole base must not supply the size of an OFS or REF delta.
        let base_id = Id::parse(first.trim_ascii())?;
        let child_id = Id::parse(second.trim_ascii())?;
        for _ in 0..32 {
            assert_eq!(reader.header(&base_id)?, (ObjectKind::Blob, base.len() as u64));
        }
        assert_eq!(reader.header(&child_id)?, (ObjectKind::Blob, child.len() as u64));
        let mut bytes = Vec::new();
        reader.read_display(&child_id, &mut bytes)?;
        assert_eq!(bytes, child);
        let id = Id::parse(first.trim_ascii())?;
        reader.read_display(&id, &mut bytes)?;
        assert_eq!(bytes, base);
        reader.read(&id, &mut bytes)?;
        assert_eq!(bytes, base);
        for offset in [12, 16] {
            let mut bytes = original.clone();
            *bytes.get_mut(offset).ok_or("short pack")? ^= if offset == 12 { 0x30 } else { 0xff };
            fs::remove_file(&path)?;
            fs::write(&path, bytes)?;
            let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
            for (line, expected) in [(&first, base.as_slice()), (&second, child)] {
                let id = Id::parse(line.trim_ascii())?;
                assert_eq!(store.header(&id)?, (ObjectKind::Blob, expected.len() as u64));
                let mut actual = Vec::new();
                store.stream(&id, &mut actual)?;
                assert!(actual == expected);
            }
            let expected = repo.git(&["cat-file", "--batch"], &ids);
            let mut actual = Vec::new();
            let mut reader = store.reader();
            for line in [&first, &second] {
                let id = Id::parse(line.trim_ascii())?;
                reader.display(&id, &mut actual, |out, kind, size| {
                    writeln!(out, "{id} {} {size}", kind.name()).map_err(|e| fori_core::Error::io("write", "batch", e))
                })?;
                actual.push(b'\n');
            }
            assert!(expected == actual);
        }
    }
    Ok(())
}

// Reuse Git's compressed payload for small literal entries with a one-byte header.
fn payload(source: &Repo, width: usize, bytes: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let id = source.git(&["hash-object", "-w", "--stdin"], bytes);
    let pack = source.git(&["pack-objects", "--stdout"], &id);
    Ok(pack.get(13..pack.len() - width).ok_or("short pack")?.to_vec())
}

#[test]
fn reopened_pack_does_not_inherit_bytes_from_the_same_trailer() -> Test {
    fn check<H: HashKind>() -> Test {
        use fori_core::{FileDigest, hash_object};
        let source = Repo::new::<H>("reopen-source")?;
        let repo = Repo::new::<H>("reopen")?;
        let base = hash_object::<H>(ObjectKind::Blob, b"a")?;
        let tip = hash_object::<H>(ObjectKind::Blob, b"ab")?;
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x02\x31".to_vec();
        pack.extend(payload(&source, H::LEN, b"a")?);
        let base_end = pack.len();
        pack.extend([0x66, u8::try_from(base_end - 12)?]);
        pack.extend(payload(&source, H::LEN, &[1, 2, 0x90, 1, 1, b'b'])?);
        let mut hash = H::File::default();
        hash.update(&pack);
        let checksum = hash.finish();
        pack.extend_from_slice(checksum.as_bytes());
        repo.git(&["index-pack", "--strict", "--stdin"], &pack);
        let path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut pinned = store.reader();
        let mut sequential = store.sequential_reader();
        let mut out = Vec::new();
        assert_eq!(sequential.read(&tip, &mut out)?, ObjectKind::Blob);
        assert_eq!(out, b"ab");
        assert_eq!(pinned.read(&tip, &mut out)?, ObjectKind::Blob);
        assert_eq!(out, b"ab");
        assert_eq!(store.read(&base, &mut out)?, ObjectKind::Blob);
        assert_eq!(out, b"a");

        // Keep the index, pack length and trailer. Only the base stream in
        // the new file is invalid. The old descriptor is still readable.
        let mut broken = pack.clone();
        broken[13] = 0;
        let replace = |bytes: &[u8]| -> Test {
            let next = repo.0.join("next.pack");
            fs::write(&next, bytes)?;
            fs::rename(next, &path)?;
            Ok(())
        };
        replace(&broken)?;
        assert_eq!(pinned.read(&base, &mut out)?, ObjectKind::Blob);
        assert_eq!(out, b"a");
        let refused = |result: fori_core::Result<ObjectKind>, bytes: &[u8]| {
            let err = result.expect_err("accepted a damaged replacement");
            assert!(matches!(err.reason(), fori_core::Reason::Corrupt(_)), "{err}");
            assert!(bytes.is_empty());
        };
        refused(store.read(&base, &mut out), &out);
        refused(store.read(&tip, &mut out), &out);
        refused(sequential.read(&base, &mut out), &out);
        refused(sequential.read(&tip, &mut out), &out);
        // A missing name causes the pinned reader to replace its catalog.
        assert!(pinned.header(&Id::null()).is_err());
        refused(pinned.read(&tip, &mut out), &out);
        let fresh = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        refused(fresh.read(&base, &mut out), &out);
        refused(fresh.read(&tip, &mut out), &out);

        // A decodable but incorrect base can enter the delta cache before
        // the final ID check fails. It must not poison a repaired pack.
        let wrong = payload(&source, H::LEN, b"x")?;
        broken[13..base_end].copy_from_slice(&wrong);
        replace(&broken)?;
        refused(store.read(&tip, &mut out), &out);
        replace(&pack)?;
        assert_eq!(store.read(&tip, &mut out)?, ObjectKind::Blob);
        assert_eq!(out, b"ab");
        repo.git(&["fsck", "--strict", "--no-dangling"], &[]);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn boundary_delta_prefix_can_extend_past_read_ahead() -> Test {
    fn check<H: HashKind>(forward: bool) -> Test {
        use fori_core::{FileDigest, hash_object};
        let source = Repo::new::<H>("prefix-source")?;
        let repo = Repo::new::<H>("prefix-target")?;
        let tip = hash_object::<H>(ObjectKind::Blob, b"ab")?;
        let child = hash_object::<H>(ObjectKind::Blob, b"abc")?;
        let mut pack = b"PACK\0\0\0\x02\0\0\0".to_vec();
        if forward {
            // Reach the requested delta through a forward REF before its
            // ordered turn. Its prefix starts in the borrowed buffer.
            pack.extend([3, 0x76]);
            pack.extend_from_slice(tip.as_bytes());
            pack.extend(payload(&source, H::LEN, &[2, 3, 0x90, 2, 1, b'c'])?);
        } else {
            pack.push(2);
        }
        let base = pack.len();
        pack.push(0x31);
        pack.extend(payload(&source, H::LEN, b"a")?);
        let distance = u8::try_from(pack.len() - base)?;
        pack.extend([0x66, distance]);
        let compressed = payload(&source, H::LEN, &[1, 2, 0x90, 1, 1, b'b'])?;
        let (zlib, body) = compressed.split_at(2);
        pack.extend_from_slice(zlib);
        // Empty non-final stored blocks postpone the first size byte.
        pack.extend([0, 0, 0, 255, 255].repeat(900));
        let delayed = pack.len();
        pack.extend_from_slice(body);
        let mut hash = H::File::default();
        hash.update(&pack);
        let checksum = hash.finish();
        pack.extend_from_slice(checksum.as_bytes());
        repo.git(&["index-pack", "--strict", "--stdin"], &pack);
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        if forward {
            assert_eq!(store.packed_blob_headers(&[child, tip])?, Some(3));
        }
        assert_eq!(store.packed_blob_headers(&[tip])?, Some(2));
        assert_eq!(store.reader().stored_header(&tip)?, (ObjectKind::Blob, 2));
        drop(store);

        // Reserved block type after both the first prefix and a continuation.
        let path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        *pack.get_mut(delayed).ok_or("missing delayed block")? = 7;
        fs::remove_file(&path)?;
        fs::write(path, pack)?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        if forward {
            assert_eq!(store.packed_blob_headers(&[child])?, Some(3));
            assert!(store.packed_blob_headers(&[child, tip]).is_err());
        }
        assert!(store.packed_blob_headers(&[tip]).is_err());
        assert!(store.reader().stored_header(&tip).is_err());
        Ok(())
    }
    for forward in [false, true] {
        check::<Sha1>(forward)?;
        check::<Sha256>(forward)?;
    }
    Ok(())
}

#[test]
fn intermediate_delta_links_never_supply_target_headers() -> Test {
    fn check<H: HashKind>() -> Test {
        use fori_core::{FileDigest, hash_object};
        let source = Repo::new::<H>("link-source")?;
        let repo = Repo::new::<H>("link-target")?;
        let middle = hash_object::<H>(ObjectKind::Blob, b"ab")?;
        let tip = hash_object::<H>(ObjectKind::Blob, b"abc")?;
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x03\x31".to_vec();
        pack.extend(payload(&source, H::LEN, b"a")?);
        let distance = u8::try_from(pack.len() - 12)?;
        pack.extend([0x66, distance]);
        let compressed = pack.len();
        pack.extend(payload(&source, H::LEN, &[1, 2, 0x90, 1, 1, b'b'])?);
        pack.push(0x76);
        pack.extend_from_slice(middle.as_bytes());
        pack.extend(payload(&source, H::LEN, &[2, 3, 0x90, 2, 1, b'c'])?);
        let mut digest = H::File::default();
        digest.update(&pack);
        let checksum = digest.finish();
        pack.extend_from_slice(checksum.as_bytes());
        repo.git(&["index-pack", "--strict", "--stdin"], &pack);
        let path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        for damaged in [false, true] {
            if damaged {
                *pack.get_mut(compressed).ok_or("short entry")? = 0;
                fs::remove_file(&path)?;
                fs::write(&path, &pack)?;
            }
            let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
            let mut reader = store.reader();
            for _ in 0..32 {
                assert_eq!(reader.stored_header(&tip)?, (ObjectKind::Blob, 3));
            }
            assert_eq!(store.packed_blob_headers(&[tip])?, Some(3));
            if damaged {
                assert!(store.packed_blob_headers(&[tip, middle]).is_err());
            } else {
                assert_eq!(store.packed_blob_headers(&[tip, middle])?, Some(3));
            }
            // An intermediate's payload is not needed to type its child. A
            // direct probe must still inflate it, even after warming that link.
            assert_eq!(reader.link_kind(&middle)?, ObjectKind::Blob);
            assert_eq!(reader.link_kind(&tip)?, ObjectKind::Blob);
            let mut bytes = Vec::new();
            assert_eq!(reader.read_links(&middle, &mut bytes)?, ObjectKind::Blob);
            assert_eq!(reader.read_links(&tip, &mut bytes)?, ObjectKind::Blob);
            assert!(bytes.is_empty());
            if damaged {
                assert!(reader.header(&middle).is_err());
                assert!(reader.read(&tip, &mut bytes).is_err());
                assert!(bytes.is_empty());
            } else {
                assert_eq!(reader.header(&middle)?, (ObjectKind::Blob, 2));
                assert_eq!(reader.read(&tip, &mut bytes)?, ObjectKind::Blob);
                assert_eq!(bytes, b"abc");
            }
        }
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut reader = store.reader();
        reader.prepare_links(true, false)?;
        let mut links = Vec::new();
        assert_eq!(reader.read_links(&tip, &mut links)?, ObjectKind::Blob);
        assert!(reader.completed_link_pack().is_none());
        for id in [middle, hash_object::<H>(ObjectKind::Blob, b"a")?] {
            assert_eq!(reader.read_links(&id, &mut links)?, ObjectKind::Blob);
        }
        let proof = reader.completed_link_pack().ok_or("complete blob walk lost its receipt")?;
        assert!(proof.current());
        let loose = store.write(ObjectKind::Blob, b"off-pack dependency")?;
        assert_eq!(reader.read_links(&loose, &mut links)?, ObjectKind::Blob);
        assert!(reader.completed_link_pack().is_none());
        fs::rename(&path, path.with_extension("saved"))?;
        fs::write(&path, &pack)?;
        assert!(!proof.current());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn prepared_links_only_use_a_disjoint_large_pack() -> Test {
    let repo = Repo::new::<Sha1>("disjoint-links")?;
    repo.git(&["config", "core.ignorecase", "false"], &[]);
    let mut blobs = Vec::new();
    for n in 0..8192u32 {
        blobs.extend_from_slice(b"blob\ndata 4\n");
        blobs.extend_from_slice(&n.to_be_bytes());
        blobs.push(b'\n');
    }
    blobs.extend_from_slice(
        b"commit refs/heads/main\ncommitter Author <author@example.invalid> 1600000000 +0000\ndata 4\nroot\n\n",
    );
    repo.git(&["fast-import", "--quiet"], &blobs);
    let tip =
        Id::<Sha1>::from_hex(repo.git(&["rev-parse", "refs/heads/main"], &[]).trim_ascii()).ok_or("missing tip")?;
    let store = ObjectStore::<Sha1>::open(repo.objects(), &Default::default())?;
    let pack = |ids: &[u8]| repo.git(&["pack-objects", "--window=0", ".git/objects/pack/pack"], ids);
    let first = fori_core::hash_object::<Sha1>(ObjectKind::Blob, &[0; 4])?;
    let other = store.write(ObjectKind::Blob, b"other pack")?;
    pack(format!("{other}\n").as_bytes());
    let mut reader = store.reader();
    reader.prepare_links(false, true)?;
    assert_eq!(reader.packed_link_kind(&first), Some(ObjectKind::Blob));
    assert_eq!(reader.packed_link_state(&tip), Some((ObjectKind::Commit, false)));
    let mut links = Vec::new();
    assert_eq!(reader.read_links(&tip, &mut links)?, ObjectKind::Commit);
    assert_eq!(reader.packed_link_state(&tip), Some((ObjectKind::Commit, true)));
    assert_eq!(links, repo.git(&["cat-file", "commit", "refs/heads/main"], &[]));
    assert!(reader.packed_link_kind(&other).is_none());
    assert!(reader.completed_link_pack().is_none());
    // A writer that uses an object again refreshes the time of its pack only.
    let largest = fs::read_dir(repo.objects().join("pack"))?
        .filter_map(|entry| Some(entry.ok()?.path()).filter(|path| path.extension().is_some_and(|ext| ext == "pack")))
        .max_by_key(|path| fs::metadata(path).map_or(0, |m| m.len()))
        .ok_or("missing large pack")?;
    fs::File::open(&largest)?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
    reader.check_link_pack()?;
    let overlapping = store.write(ObjectKind::Blob, b"overlapping pack")?;
    pack(format!("{first}\n{overlapping}\n").as_bytes());
    assert!(reader.check_link_pack().is_err());
    let mut reader = store.reader();
    reader.prepare_links(false, true)?;
    assert!(reader.packed_link_kind(&first).is_none());
    Ok(())
}

#[test]
fn forward_ref_can_return_to_an_earlier_delta() -> Test {
    fn check<H: HashKind>() -> Test {
        use fori_core::{FileDigest, hash_object};
        let source = Repo::new::<H>("turn-source")?;
        let repo = Repo::new::<H>("turn-target")?;
        let blob = |data| hash_object::<H>(ObjectKind::Blob, data);
        let append = |n, byte| payload(&source, H::LEN, &[n, n + 1, 0x90, n, 1, byte]);
        // Physical order C D A B E. E -> D -> C is descending, C -> B
        // jumps forward, and B -> A goes backward across the turn.
        let mut pack = b"PACK\0\0\0\x02\0\0\0\x05\x76".to_vec();
        pack.extend_from_slice(blob(b"ab")?.as_bytes());
        pack.extend(append(2, b'c')?);
        let d = pack.len();
        pack.extend([0x66, u8::try_from(d - 12)?]);
        pack.extend(append(3, b'd')?);
        let a = pack.len();
        pack.push(0x31);
        pack.extend(payload(&source, H::LEN, b"a")?);
        let b = pack.len();
        pack.extend([0x66, u8::try_from(b - a)?]);
        pack.extend(append(1, b'b')?);
        pack.push(0x76);
        pack.extend_from_slice(blob(b"abcd")?.as_bytes());
        pack.extend(append(4, b'e')?);
        let mut digest = H::File::default();
        digest.update(&pack);
        let checksum = digest.finish();
        pack.extend_from_slice(checksum.as_bytes());
        repo.git(&["index-pack", "--strict", "--stdin"], &pack);
        let tip = blob(b"abcde")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let mut data = Vec::new();
        // Unordered requests share B and its base. Count each header once,
        // even when the REF jump reaches a later requested entry first.
        let requests = [tip, blob(b"abc")?, blob(b"ab")?, tip];
        assert_eq!(store.packed_blob_headers(&requests)?, Some(5));
        // Cover every split between requested headers and incidental bases.
        // Each nonempty subset reaches exactly the longest member's chain.
        let chain = [blob(b"a")?, blob(b"ab")?, blob(b"abc")?, blob(b"abcd")?, tip];
        let subsets = || {
            (0..1usize << chain.len()).map(|mask| {
                let ids = chain.iter().enumerate().rev().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, &id)| id);
                (ids.collect::<Vec<_>>(), mask.checked_ilog2().map_or(0, |n| n as usize + 1))
            })
        };
        for (ids, count) in subsets() {
            assert_eq!(store.packed_blob_headers(&ids)?, Some(count));
        }
        assert_eq!(store.read(&tip, &mut data)?, ObjectKind::Blob);
        assert_eq!(data, b"abcde");
        drop(store);

        // C reaches B by a forward REF. B needs a valid delta size prefix
        // when requested itself, even if its kind was first needed by C.
        let path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        let index = fori_odb::PackIndex::<H>::parse(path.clone(), fs::read(path.with_extension("idx"))?)?;
        let inspect = || -> Result<_, Box<dyn std::error::Error>> {
            let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
            let mut rows = Vec::new();
            store.fsck_entries(&index, fori_odb::open_pack_file(&path)?, |id, result| {
                rows.push((id, result.map_err(|e| e.is_hash_path_mismatch())));
            })?;
            Ok(rows)
        };
        let good = Ok(ObjectKind::Blob);
        let physical = [chain[2], chain[3], chain[0], chain[1], chain[4]];
        assert_eq!(inspect()?, physical.map(|id| (id, good)));
        // B decodes under the wrong name. Its descendants must not reuse its bytes.
        let mut wrong = pack.clone();
        let replacement = append(1, b'z')?;
        wrong[b + 2..b + 2 + replacement.len()].copy_from_slice(&replacement);
        fs::remove_file(&path)?;
        fs::write(&path, wrong)?;
        let mut expected = physical.map(|id| (id, Err(false)));
        expected[2].1 = good;
        expected[3].1 = Err(true);
        assert_eq!(inspect()?, expected);
        let mut damaged = pack.clone();
        *damaged.get_mut(b + 2).ok_or("missing prefix")? = 0;
        fs::remove_file(&path)?;
        fs::write(&path, damaged)?;
        expected[3].1 = Err(false);
        assert_eq!(inspect()?, expected);
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        assert_eq!(store.packed_blob_headers(&[tip])?, Some(5));
        assert!(store.packed_blob_headers(&requests).is_err());
        assert!(store.reader().stored_header(&blob(b"ab")?).is_err());
        drop(store);

        // A six-byte instruction stream claiming a 128 MiB result exhausts the
        // diagnostic budget before allocation or any partial callback.
        let mut oversized = pack.clone();
        let instructions = payload(&source, H::LEN, &[1, 128, 128, 128, 64, 0])?;
        assert_eq!(instructions.len(), replacement.len());
        oversized[b + 2..b + 2 + instructions.len()].copy_from_slice(&instructions);
        fs::remove_file(&path)?;
        fs::write(&path, oversized)?;
        let mut emitted = false;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let result = store.fsck_entries(&index, fori_odb::open_pack_file(&path)?, |_, _| emitted = true);
        assert!(result.is_err_and(|e| e.to_string().contains("diagnostic budget")));
        assert!(!emitted);

        // Redirect B to D. Reopen so no verified body survives the change.
        *pack.get_mut(b + 1).ok_or("missing distance")? = u8::try_from(b - d)?;
        fs::remove_file(&path)?;
        fs::write(&path, &pack)?;
        assert!(inspect()?.is_empty());
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        assert_eq!(store.packed_blob_headers(&requests)?, None);
        for (ids, count) in subsets() {
            // A is intact. Every other start cycles, even when all three
            // cycle members are incidental bases of the only request E.
            assert_eq!(store.packed_blob_headers(&ids)?, (count <= 1).then_some(count));
        }
        let mut reader = store.reader();
        for _ in 0..20 {
            assert!(reader.stored_header(&tip).is_err());
        }
        data.clear();
        assert!(reader.read(&tip, &mut data).is_err());
        assert!(data.is_empty());
        assert_eq!(reader.read(&blob(b"a")?, &mut data)?, ObjectKind::Blob);
        assert_eq!(data, b"a");
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn repeated_base_breaks_ref_delta_cycle() -> Test {
    cycle::<Sha1>()?;
    cycle::<Sha256>()
}

fn cycle<H: HashKind>() -> Test {
    use fori_core::{FileDigest, hash_object};
    let source = Repo::new::<H>("cycle-source")?;
    let a = hash_object::<H>(ObjectKind::Blob, b"A")?;
    let b = hash_object::<H>(ObjectKind::Blob, b"B")?;
    let payload = |bytes: &[u8]| payload(&source, H::LEN, bytes);
    for external in [true, false] {
        let target = Repo::new::<H>("cycle-target")?;
        let reference = Repo::new::<H>("cycle-reference")?;
        let mut pack = b"PACK\0\0\0\x02\0\0\0".to_vec();
        pack.push(if external { 2 } else { 3 });
        for (parent, byte) in [(b, b'A'), (a, b'B')] {
            pack.push(0x74);
            pack.extend_from_slice(parent.as_bytes());
            pack.extend(payload(&[1, 1, 1, byte])?);
        }
        if !external {
            pack.push(0x31);
            pack.extend(payload(b"A")?);
        }
        let mut digest = H::File::default();
        digest.update(&pack);
        pack.extend_from_slice(digest.finish().as_bytes());
        let store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
        let opts = fori_odb::ReceiveOptions { fix_thin: true, ..Default::default() };
        if external {
            assert!(store.receive_pack(pack.as_slice(), &opts).is_err());
            for repo in [&target, &reference] {
                repo.git(&["hash-object", "-w", "--stdin"], b"A");
            }
        }
        reference.git(&["index-pack", "--fix-thin", "--stdin"], &pack);
        let strict = fori_odb::ReceiveOptions { strict: true, ..opts.clone() };
        assert!(store.receive_pack(pack.as_slice(), &strict).is_err());
        store.receive_pack(pack.as_slice(), &opts)?;
        for (id, expected) in [(a, b"A"), (b, b"B")] {
            let mut data = Vec::new();
            assert_eq!(store.read(&id, &mut data)?, ObjectKind::Blob);
            assert_eq!(&data, expected);
        }
    }
    Ok(())
}

fn thin<H: HashKind>() -> Test {
    let source = Repo::new::<H>("thin-source")?;
    let target = Repo::new::<H>("thin-target")?;
    let mut data = b"shared long data for testing delta resolution\n".repeat(700);
    let commit = |bytes: &[u8]| -> Test {
        fs::write(source.0.join("f"), bytes)?;
        source.git(&["add", "f"], &[]);
        source.git(&["-c", "user.name=test", "-c", "user.email=test@example.org", "commit", "-qm", "test"], &[]);
        Ok(())
    };
    commit(&data)?;
    let base = source.git(&["pack-objects", "--stdout", "--revs"], b"HEAD\n");
    target.git(&["index-pack", "--stdin"], &base);
    data.extend_from_slice(b"small change\n");
    commit(&data)?;
    let pack = source.git(&["pack-objects", "--stdout", "--revs", "--thin"], b"HEAD\n^HEAD~1\n");
    let fixed = source.git(&["index-pack", "--stdin", "--fix-thin", "--rev-index"], &pack);
    if let Some(bin) = std::env::var_os("FORI_BIN") {
        let cli = Repo::new::<H>("thin-cli")?;
        cli.git(&["index-pack", "--stdin"], &base);
        cli.command(bin.into(), &["index-pack", "--stdin", "--fix-thin"], &pack);
        cli.git(&["fsck", "--full"], &[]);
        cli.compare_all(&ObjectStore::<H>::open(cli.objects(), &Default::default())?, "CLI --fix-thin")?;
    }
    let store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
    assert!(store.receive_pack(pack.as_slice(), &Default::default()).is_err());
    let result = store.receive_pack(One(&pack), &fori_odb::ReceiveOptions { fix_thin: true, ..Default::default() })?;
    assert_eq!(result.count, 4);
    let fixed = std::str::from_utf8(&fixed)?.split_whitespace().next_back().ok_or("no pack id")?;
    let listing = |repo: &Repo, id: &str| {
        let report = repo.git(&["verify-pack", "-v", &format!(".git/objects/pack/pack-{id}.idx")], &[]);
        let mut ids: Vec<_> = report
            .split(|b| *b == b'\n')
            .filter_map(|line| Id::<H>::from_hex(line.split(|b| *b == b' ').next()?))
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(listing(&source, fixed), listing(&target, &result.checksum.to_string()));
    // The appended base can have different compressed bytes. Compare indexes for the same repaired pack.
    let repaired = fs::read(target.objects().join(format!("pack/pack-{}.pack", result.checksum)))?;
    source.git(&["index-pack", "--stdin", "--rev-index"], &repaired);
    for ext in ["pack", "idx", "rev"] {
        let path = format!("pack/pack-{}.{ext}", result.checksum);
        assert_eq!(fs::read(target.objects().join(&path))?, fs::read(source.objects().join(path))?);
    }
    let name = source.git(&["rev-parse", "HEAD:f"], &[]);
    let mut out = Vec::new();
    store.read(&Id::parse(name.trim_ascii())?, &mut out)?;
    assert_eq!(data, out);
    target.git(&["fsck", "--full"], &[]);
    target.compare_all(&store, "repaired thin")?;
    Ok(())
}
#[test]
fn thin_sha1() -> Test {
    thin::<Sha1>()
}
#[test]
fn thin_sha256() -> Test {
    thin::<Sha256>()
}

#[derive(Default)]
struct Chunks {
    bytes: usize,
    max: usize,
    calls: usize,
}
impl Write for Chunks {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes += buf.len();
        self.calls += 1;
        self.max = self.max.max(buf.len());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn loose<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("loose")?;
    let opts =
        StoreOptions { shared_repository: -0o660, fsync_loose: true, compression: Some(9), ..Default::default() };
    let store = ObjectStore::<H>::open(repo.objects(), &opts)?;
    let empty = fori_core::hash_object::<H>(ObjectKind::Tree, b"")?;
    assert!(store.contains(&empty)?);
    assert_eq!(store.header(&empty)?, (ObjectKind::Tree, 0));
    let mut body = vec![1];
    assert_eq!(store.reader().read(&empty, &mut body)?, ObjectKind::Tree);
    assert!(body.is_empty());
    assert_eq!(store.storage(&empty)?, (0, Id::null()));
    assert!(store.all_ids()?.is_empty());
    let answer = repo.git(
        &["cat-file", "--batch-check=%(objecttype) %(objectsize) %(objectsize:disk)"],
        format!("{empty}\n").as_bytes(),
    );
    assert_eq!(answer, b"tree 0 0\n");
    // Privileged runners may still be able to write the directory.
    let root = repo.objects().canonicalize()?;
    let permissions = fs::metadata(&root)?.permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&root, readonly)?;
    let attempted = store.transaction().write(ObjectKind::Blob, b"filtered");
    fs::set_permissions(&root, permissions)?;
    if let Err(error) = attempted {
        assert!(matches!(error.reason(), fori_core::Reason::Io {
            action: "create temporary object directory", path, source
        } if path == &root && source.kind() == std::io::ErrorKind::PermissionDenied));
    }
    let mut tx = store.transaction();
    let staged = tx.write(ObjectKind::Blob, b"filtered")?;
    assert!(!store.contains(&staged)?);
    drop(tx);
    assert!(!store.contains(&staged)?);
    assert_eq!(fs::read_dir(repo.objects())?.count(), 2);
    let (mut tx, sibling) = std::thread::scope(|scope| {
        let task = || {
            let mut tx = store.transaction();
            assert_eq!(tx.write(ObjectKind::Blob, b"filtered")?, staged);
            tx.write(ObjectKind::Blob, b"")?;
            tx.write(ObjectKind::Blob, b"another")?;
            Ok::<_, fori_core::Error>(tx)
        };
        let first = scope.spawn(task);
        let second = scope.spawn(task);
        let failed = |_| fori_core::Error::invalid("writer stopped");
        Ok::<_, fori_core::Error>((first.join().map_err(failed)??, second.join().map_err(failed)??))
    })?;
    assert!(!store.contains(&staged)?);
    assert_eq!(tx.write(ObjectKind::Blob, b"filtered")?, staged);
    assert_eq!(tx.write(ObjectKind::Blob, b"filtered")?, staged);
    tx.commit()?;
    sibling.commit()?;
    assert_eq!(repo.git(&["cat-file", "blob", &staged.to_string()], &[]), b"filtered");
    let data: Vec<_> = (0..=255u8).cycle().take(160001).collect();
    let name = repo.git(&["hash-object", "-w", "--stdin"], &data);
    let id = Id::<H>::parse(name.trim_ascii())?;
    let mut out = Vec::new();
    assert_eq!(store.header(&id)?, (ObjectKind::Blob, data.len() as u64));
    let mut chunks = Chunks::default();
    assert_eq!(store.stream(&id, &mut chunks)?, ObjectKind::Blob);
    assert_eq!(chunks.bytes, data.len());
    assert!(chunks.max <= 32768 && chunks.calls >= 5);
    eprintln!(
        "{} streamed {} loose bytes in {} writes, maximum {} bytes",
        H::FORMAT.name(),
        chunks.bytes,
        chunks.calls,
        chunks.max
    );
    assert_eq!(store.read(&id, &mut out)?, ObjectKind::Blob);
    assert_eq!(out, data);
    assert_eq!(store.find_prefix(&name[..7])?, Prefix::One(id));
    let broken = Repo::new::<H>("existing-corrupt")?;
    let wrong = broken.git(&["hash-object", "-w", "--stdin"], b"not this object");
    let wrong = std::str::from_utf8(wrong.trim_ascii())?;
    let hex = id.to_string();
    let misplaced = broken.objects().join(&hex[..2]);
    fs::create_dir_all(&misplaced)?;
    fs::rename(broken.objects().join(&wrong[..2]).join(&wrong[2..]), misplaced.join(&hex[2..]))?;
    let db = ObjectStore::<H>::open(broken.objects(), &Default::default())?;
    let pack = repo.git(&["pack-objects", "--stdout"], &name);
    assert!(db.receive_pack(pack.as_slice(), &Default::default()).is_err());
    assert_eq!(fs::read_dir(broken.objects().join("pack"))?.count(), 0);
    eprintln!("{} conflicting existing loose object rejected before publication", H::FORMAT.name());
    let other = Repo::new::<H>("alternate")?;
    let mut quoted = b"\"".to_vec();
    quoted.extend_from_slice(repo.objects().as_os_str().as_encoded_bytes());
    quoted.extend_from_slice(b"\"\n");
    let env_store = ObjectStore::<H>::open(
        other.objects(),
        &StoreOptions { alternates: vec![repo.objects()], ..Default::default() },
    )?;
    assert_eq!(env_store.read(&id, &mut out)?, ObjectKind::Blob);
    assert_eq!(out, data);
    fs::write(other.objects().join("info/alternates"), quoted)?;
    let alt = ObjectStore::<H>::open(other.objects(), &opts)?;
    assert_eq!(alt.write(ObjectKind::Blob, &data)?, id);
    assert!(!other.objects().join(&id.to_string()[..2]).exists());
    assert_eq!(alt.read(&id, &mut out)?, ObjectKind::Blob);
    assert_eq!(out, data);
    for bytes in [b"".as_slice(), b"hello\n", &data[..150000]] {
        let id = store.write_stream(ObjectKind::Blob, bytes.len() as u64, bytes)?;
        let hex = id.to_string();
        let path = repo.objects().join(&hex[..2]).join(&hex[2..]);
        let before = fs::metadata(&path)?;
        assert_eq!(before.mode() & 0o777, 0o440);
        assert_eq!(repo.git(&["cat-file", "blob", &hex], &[]), bytes);
        fs::File::open(&path)?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        assert_eq!(store.write(ObjectKind::Blob, bytes)?, id);
        assert!(fs::metadata(&path)?.modified()? > std::time::SystemTime::UNIX_EPOCH);
        assert_eq!(before.ino(), fs::metadata(path)?.ino());
    }
    let id = store.write(ObjectKind::Blob, b"new blob")?;
    assert_eq!(repo.git(&["cat-file", "blob", &id.to_string()], &[]), b"new blob");
    let occupied = fori_core::hash_object::<H>(ObjectKind::Commit, b"not a directory")?.to_string();
    let path = repo.objects().join(&occupied[..2]).join(&occupied[2..]);
    fs::create_dir_all(&path)?;
    assert!(store.write(ObjectKind::Commit, b"not a directory").is_err());
    assert!(path.is_dir());
    fs::remove_dir(path)?;
    repo.compare_all(&store, "loose")?;
    other.compare_all(&alt, "alternate")?;
    Ok(())
}
#[test]
fn loose_sha1() -> Test {
    loose::<Sha1>()
}
#[test]
fn loose_sha256() -> Test {
    loose::<Sha256>()
}

struct One<'a>(&'a [u8]);
impl std::io::Read for One<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(1);
        self.0.read(&mut buf[..n])
    }
}
fn competing_receivers<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("competing-receivers")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let pack = repo.git(&["pack-objects", "--stdout"], b"");
    let opts = fori_odb::ReceiveOptions { keep: Some(b"transport".to_vec()), ..Default::default() };
    for _ in 0..32 {
        let gate = std::sync::Barrier::new(2);
        let (left, right) = std::thread::scope(|scope| {
            let install = || {
                let input = store.receive(pack.as_slice(), &opts)?;
                let verified = input.verify(&mut &store)?;
                gate.wait();
                verified.install()
            };
            let peer = scope.spawn(install);
            let local = install();
            (local, peer.join())
        });
        let left = left?;
        let right = right.map_err(|_| "receiver stopped")??;
        assert_eq!(left.checksum, right.checksum);
        assert_ne!(left.kept, right.kept);
        let path = repo.objects().join(format!("pack/pack-{}.pack", left.checksum));
        let marker = path.with_extension("keep");
        assert_eq!(fs::read(&marker)?, b"transport\n");
        drop((left, right));
        assert!(!marker.exists());
        let reused = store.receive_pack(pack.as_slice(), &opts)?;
        assert!(!reused.kept && !marker.exists());
        for ext in ["idx", "rev", "pack"] {
            fs::remove_file(path.with_extension(ext))?;
        }
    }
    Ok(())
}
#[test]
fn simultaneous_keep_publication() -> Test {
    competing_receivers::<Sha1>()?;
    competing_receivers::<Sha256>()
}

fn receive<H: HashKind>(pack: &[u8]) -> Test {
    let oracle = Repo::new::<H>("oracle")?;
    fs::remove_dir(oracle.objects().join("pack"))?;
    oracle.git(&["index-pack", "--stdin", "--rev-index"], pack);
    let unpacked = Repo::new::<H>("unpacked")?;
    let loose = ObjectStore::<H>::open(unpacked.objects(), &Default::default())?;
    let stream = [pack, b"tail"].concat();
    let options = fori_odb::ReceiveOptions { pipe: true, strict: true, ..Default::default() };
    assert_eq!(ObjectStore::<H>::check_pack_stream(stream.as_slice())?, b"tail");
    let verified = loose.receive(stream.as_slice(), &options)?.verify(&mut &loose)?;
    assert_eq!(verified.install_loose()?, b"tail");
    assert_eq!(fs::read_dir(unpacked.objects().join("pack"))?.count(), 0);
    assert_eq!(
        oracle.git(&["cat-file", "--batch-all-objects", "--batch-check"], &[]),
        unpacked.git(&["cat-file", "--batch-all-objects", "--batch-check"], &[])
    );
    let target = Repo::new::<H>("receive")?;
    let dir = target.objects().join("pack");
    let store =
        ObjectStore::<H>::open(target.objects(), &StoreOptions { delta_cache_bytes: Some(0), ..Default::default() })?;
    let opts = fori_odb::ReceiveOptions::default();
    let strict = fori_odb::ReceiveOptions { strict: true, ..Default::default() };
    fs::remove_dir(&dir)?;
    let received = store.receive(One(pack), &strict)?;
    let verified = received.verify(&mut &store)?;
    assert!(fs::read_dir(&dir)?.flatten().all(|e| e.path().extension().is_none()));
    drop(verified);
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    let mut flipped = pack.to_vec();
    flipped[15] ^= 1;
    let mut extra = pack.to_vec();
    extra.push(1);
    for bad in [&pack[..pack.len() - 1], &flipped, &extra] {
        assert!(store.receive_pack(One(bad), &opts).is_err());
        assert_eq!(fs::read_dir(&dir)?.count(), 0);
    }
    let checksum = Id::<H>::from_bytes(&pack[pack.len() - H::LEN..]).ok_or("no trailer")?;
    let existing = dir.join(format!("pack-{checksum}.pack"));
    fs::write(&existing, b"old")?;
    assert!(store.receive_pack(One(pack), &opts).is_err());
    assert_eq!(fs::read_dir(&dir)?.count(), 1);
    assert_eq!(fs::read(&existing)?, b"old");
    fs::remove_file(&existing)?;
    // A dangling link passes an existence preflight but prevents the final hard link.
    let keep = fori_odb::ReceiveOptions { keep: Some(b"late".to_vec()), ..Default::default() };
    for ext in ["pack", "rev", "idx"] {
        let occupied = existing.with_extension(ext);
        std::os::unix::fs::symlink("absent", &occupied)?;
        assert!(store.receive_pack(pack, &keep).is_err());
        assert_eq!(fs::read_link(&occupied)?, PathBuf::from("absent"));
        fs::remove_file(occupied)?;
        assert_eq!(fs::read_dir(&dir)?.count(), 0, "left files after failure publishing {ext}");
    }
    let marker = existing.with_extension("keep");
    let owned = store.receive_pack(One(pack), &fori_odb::ReceiveOptions { strict: true, ..keep.clone() })?;
    assert!(owned.guard.is_some() && marker.is_file());
    let peer = store.receive_pack(pack, &keep)?;
    assert!(peer.guard.is_none());
    drop(peer);
    assert!(marker.is_file());
    drop(owned);
    assert!(!marker.exists());
    // Existing packs can already be in another repacker's deletion set.
    // A late keep would exclude them from that repacker's replacement.
    let result = store.receive_pack(pack, &keep)?;
    assert!(!result.kept && result.guard.is_none() && !marker.exists());
    let user = fori_odb::ReceiveOptions { explicit_keep: true, ..keep };
    let requested = store.receive_pack(pack, &user)?;
    assert!(requested.kept && marker.is_file());
    drop(requested);
    assert!(!marker.exists());
    let explicit = fori_odb::ReceiveOptions { pack_path: Some(existing.clone()), ..Default::default() };
    assert!(store.receive_pack(pack, &explicit).is_err());
    let stale = target.0.join("old.idx");
    fs::write(&stale, b"stale")?;
    let v1 = fori_odb::ReceiveOptions { output: Some(stale.clone()), index_v1: true, ..explicit };
    store.index_file(&v1)?;
    let upstream_v1 = oracle.0.join("expected.idx");
    oracle.git(
        &[
            "-c",
            "pack.indexVersion=1",
            "index-pack",
            "-o",
            "expected.idx",
            &format!(".git/objects/pack/pack-{checksum}.pack"),
        ],
        &[],
    );
    assert_eq!(fs::read(stale)?, fs::read(upstream_v1)?);
    eprintln!(
        "{} stale explicit .idx replaced byte-identically to Git v1; --stdin existing pack refused",
        H::FORMAT.name()
    );
    eprintln!(
        "{} one-byte input: {} objects, delta cache disabled; truncated/flipped/extra rejected, no residue",
        H::FORMAT.name(),
        result.count
    );
    let piped = store.receive_pack(extra.as_slice(), &fori_odb::ReceiveOptions { pipe: true, ..Default::default() })?;
    assert_eq!(piped.tail, [1]);
    let name = format!("pack-{}", result.checksum);
    for ext in ["idx", "rev", "pack"] {
        let file = format!("{name}.{ext}");
        assert_eq!(fs::read(dir.join(&file))?, fs::read(oracle.objects().join("pack").join(file))?);
    }
    if let Some(bin) = std::env::var_os("FORI_BIN") {
        let cli = Repo::new::<H>("index-cli")?;
        let report = cli.command(bin.into(), &["index-pack", "--stdin", "--rev-index"], pack);
        assert_eq!(report, format!("pack\t{}\n", result.checksum).as_bytes());
        for ext in ["idx", "rev", "pack"] {
            let path = format!("pack/{name}.{ext}");
            assert!(fs::read(cli.objects().join(&path))? == fs::read(oracle.objects().join(path))?);
        }
        cli.git(&["verify-pack", &format!(".git/objects/pack/{name}.idx")], &[]);
        cli.git(&["fsck", "--full"], &[]);
        eprintln!("{} CLI index-pack: .idx .rev .pack byte-identical; verify-pack and fsck passed", H::FORMAT.name());
    }
    // A conflicting custom output must not remove an already indexed peer pack.
    let custom = dir.join("custom.idx");
    std::os::unix::fs::symlink("absent", &custom)?;
    let conflict = fori_odb::ReceiveOptions { output: Some(custom.clone()), ..Default::default() };
    assert!(store.receive_pack(pack, &conflict).is_err());
    fs::remove_file(&custom)?;
    assert!(!custom.with_extension("rev").exists());
    target.git(&["verify-pack", &format!(".git/objects/pack/{name}.idx")], &[]);
    target.git(&["fsck", "--full"], &[]);
    Ok(())
}
#[test]
fn verified_blob_rows() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::new::<H>("blob-rows")?;
        let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
        let bodies: Vec<_> = (0..135).map(|n| format!("{}{n}", "body".repeat(100))).collect();
        let mut input = vec![(ObjectKind::Tree, b"".as_slice())];
        input.extend(bodies.iter().map(|s| (ObjectKind::Blob, s.as_bytes())));
        let mut bytes = Vec::new();
        let checksum = store.pack_new(&input, &Default::default(), &mut bytes)?;
        store.receive_pack(bytes.as_slice(), &Default::default())?;
        let path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        let data = fs::read(path.with_extension("idx"))?;
        let index = fori_odb::PackIndex::<H>::parse(path, data)?;
        for &(kind, data) in &input {
            assert!(!index.verified_blob(&fori_core::hash_object(kind, data)?)?);
        }
        index.verify_contents()?;
        for &(kind, data) in &input {
            assert_eq!(index.verified_blob(&fori_core::hash_object(kind, data)?)?, kind == ObjectKind::Blob);
        }
        assert!(!index.verified_blob(&Id::null())?);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

fn packed<H: HashKind>() -> Test {
    let source = Repo::new::<H>("source")?;
    let mut names = Vec::new();
    let mut objects = Vec::new();
    let mut data: Vec<u8> =
        (0..900).flat_map(|i| format!("line {i:04} random {:08x}\n", i * 17389).into_bytes()).collect();
    for i in 0..40 {
        data.splice(i * 420..i * 420 + 63, (0..64).map(|j| ((i * 19 + j * 31) % 251) as u8));
        let name = source.git(&["hash-object", "-w", "--stdin"], &data);
        names.extend_from_slice(&name);
        objects.push((Id::<H>::parse(name.trim_ascii())?, data.clone()));
    }
    let wide = source.git(&["pack-objects", "--stdout", "--window=40", "--depth=1", "--threads=1"], &names);
    let parallel = Repo::new::<H>("parallel")?;
    let db = ObjectStore::<H>::open(
        parallel.objects(),
        &StoreOptions { delta_cache_bytes: Some(32768), ..Default::default() },
    )?;
    assert!(db.all_ids()?.is_empty());
    let options = fori_odb::ReceiveOptions { workers: Some(3), ..Default::default() };
    db.receive_pack(One(&wide), &options)?;
    let (id, bytes) = &objects[0];
    assert_eq!(db.write(ObjectKind::Blob, bytes)?, *id);
    assert!(!parallel.objects().join(&id.to_string()[..2]).exists());
    let delta_count = objects
        .iter()
        .map(|(id, _)| db.storage(id))
        .collect::<fori_core::Result<Vec<_>>>()?
        .iter()
        .filter(|(_, base)| !base.is_null())
        .count();
    assert!(delta_count >= 3);
    eprintln!("{} parallel receive: {delta_count} independent deltas, 32 KiB cache", H::FORMAT.name());
    parallel.compare_all(&db, "parallel receive")?;
    for (kind, version) in
        [("--delta-base-offset", "--index-version=2"), ("--no-delta-base-offset", "--index-version=1")]
    {
        let repo = Repo::new::<H>("packed")?;
        let pack = source.git(&["pack-objects", "--stdout", kind, "--window=8", "--depth=100", "--threads=1"], &names);
        let report = repo.git(&["index-pack", "--stdin", version], &pack);
        let checksum = std::str::from_utf8(&report)?.split_whitespace().next_back().ok_or("missing checksum")?;
        let index_path = repo.objects().join(format!("pack/pack-{checksum}.idx"));
        let idx = fs::read(index_path)?;
        if version == "--index-version=1" {
            assert!(!idx.starts_with(b"\xfftOc"));
            assert_eq!(idx.len(), 1024 + objects.len() * (4 + H::LEN) + 2 * H::LEN);
        } else {
            assert!(idx.starts_with(b"\xfftOc\0\0\0\x02"));
        }
        eprintln!("{} upstream {version}: verified file layout ({} bytes)", H::FORMAT.name(), idx.len());
        let verify = repo.git(&["verify-pack", "-v", &format!(".git/objects/pack/pack-{checksum}.idx")], &[]);
        let depth = std::str::from_utf8(&verify)?
            .lines()
            .filter_map(|l| l.split_whitespace().nth(5)?.parse::<usize>().ok())
            .max()
            .unwrap_or(0);
        eprintln!("{} {kind} depth={depth}", H::FORMAT.name());
        assert!(depth >= 12);
        receive::<H>(&pack)?;
        if kind == "--delta-base-offset" {
            let large = Repo::new::<H>("big-offsets")?;
            large.git(&["index-pack", "--stdin", "--index-version=2,8192"], &pack);
            let idx = large.objects().join(format!("pack/pack-{checksum}.idx"));
            let bytes = fs::metadata(idx)?.len() as usize;
            assert!(bytes > 1032 + objects.len() * (H::LEN + 8) + 2 * H::LEN);
            let large_store = ObjectStore::<H>::open(large.objects(), &Default::default())?;
            large.compare_all(&large_store, "64-bit offset table")?;
        }
        repo.git(&["multi-pack-index", "write"], &[]);
        assert!(repo.objects().join("pack/multi-pack-index").is_file());
        let store = ObjectStore::<H>::open(
            repo.objects(),
            &StoreOptions { delta_cache_bytes: Some(12000), ..Default::default() },
        )?;
        repo.compare_all(&store, kind)?;
        let alternate = Repo::new::<H>("pack-alt")?;
        fs::write(alternate.objects().join("info/alternates"), repo.objects().as_os_str().as_encoded_bytes())?;
        let alt = ObjectStore::<H>::open(alternate.objects(), &Default::default())?;
        assert_eq!(store.approximate_count()?, objects.len());
        assert_eq!(alt.approximate_count()?, objects.len());
        alternate.compare_all(&alt, "packed alternate + MIDX")?;
        let pack_path = repo.objects().join(format!("pack/pack-{checksum}.pack"));
        let index = fori_odb::PackIndex::parse(pack_path.clone(), idx)?;
        let opts = fori_odb::ReceiveOptions { pack_path: Some(pack_path.clone()), ..Default::default() };
        let stats = store.receive_file(&opts)?.verify(&mut &store)?.verify_index(&index)?;
        assert_eq!(stats.len(), objects.len());
        assert_eq!(stats.iter().map(|row| row.depth).max(), Some(depth));
        assert_eq!(stats.iter().map(|row| row.packed_size).sum::<u64>(), (pack.len() - H::LEN - 12) as u64);
        fs::File::open(&pack_path)?.set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        let mut out = Vec::new();
        for (id, data) in &objects {
            assert_eq!(store.read(id, &mut out)?, ObjectKind::Blob);
            assert_eq!(&out, data);
            assert_eq!(store.write(ObjectKind::Blob, data)?, *id);
            assert!(!repo.objects().join(&id.to_string()[..2]).exists());
        }
        assert!(fs::metadata(&pack_path)?.modified()? > std::time::SystemTime::UNIX_EPOCH);
        let mut ids = objects.iter().map(|p| p.0).collect::<Vec<_>>();
        let mut storage = Vec::new();
        for id in &ids {
            let (size, base) = store.storage(id)?;
            writeln!(storage, "{size} {base}")?;
        }
        assert_eq!(storage, repo.git(&["cat-file", "--batch-check=%(objectsize:disk) %(deltabase)"], &names));
        ids.reverse();
        let mut reader = store.reader();
        let mut page = fori_odb::Batch::new(usize::MAX);
        let mut header_ids = ids.clone();
        header_ids.push(Id::null());
        let mut headers = reader.headers_in_pack_order(&header_ids)?;
        for (_, expected) in objects.iter().rev() {
            assert_eq!(headers.next().transpose()?, Some((ObjectKind::Blob, expected.len() as u64)));
        }
        assert!(matches!(headers.next(), Some(Err(e)) if matches!(e.reason(), fori_core::Reason::Missing(_))));
        assert!(headers.next().is_none());
        for (result, (_, expected)) in reader.read_into(&ids, &mut page).zip(objects.iter().rev()) {
            let fori_odb::Body::Bytes(kind, data) = result? else { panic!("unbounded page") };
            assert_eq!(kind, ObjectKind::Blob);
            assert_eq!(data, expected);
        }
        for (result, (_, expected)) in reader.display_into(&ids, &mut page).zip(objects.iter().rev()) {
            let fori_odb::Body::Bytes(kind, data) = result? else { panic!("unbounded display page") };
            assert_eq!(kind, ObjectKind::Blob);
            assert_eq!(data, expected);
        }
        let mut displayed = Vec::new();
        assert_eq!(reader.read_display(&objects[0].0, &mut displayed)?, ObjectKind::Blob);
        assert_eq!(displayed, objects[0].1);
        let requests = [ids[0], Id::null(), ids[0]];
        let mut present = Vec::new();
        store.probe(&requests, &mut present)?;
        assert_eq!(present, [true, false, true]);
        let mut small = fori_odb::Batch::new(0);
        let mut results = reader.read_into(&requests, &mut small);
        assert!(matches!(results.next(),Some(Ok(fori_odb::Body::Stream(id))) if id == ids[0]));
        assert!(matches!(results.next(),Some(Err(e)) if matches!(e.reason(),fori_core::Reason::Missing(_))));
        assert!(matches!(results.next(),Some(Ok(fori_odb::Body::Stream(id))) if id == ids[0]));
        assert!(results.next().is_none());
        ids.sort();
        assert_eq!(store.all_ids()?, ids);
        let id = objects[0].0;
        let hex = id.to_string();
        let loose = repo.objects().join(&hex[..2]);
        fs::create_dir(&loose)?;
        // A second loose name shares exactly five digits with a packed object.
        let mut other = hex.as_bytes().to_vec();
        other[5] = if other[5] == b'0' { b'1' } else { b'0' };
        let other = Id::<H>::parse(&other)?;
        let collision = loose.join(&other.to_string()[2..]);
        fs::write(&collision, [])?;
        let mut widths = [0; 3];
        store.abbreviations(&[id, Id::null(), other], 4, &mut widths)?;
        assert_eq!(widths, [6, 4, 6]);
        let mut pages = store.abbreviation_reader();
        pages.widths(&[id, Id::null(), other], 4, &mut widths)?;
        assert_eq!(widths, [6, 4, 6]);
        pages.widths(&[other, id, Id::null()], 4, &mut widths)?;
        assert_eq!(widths, [6, 6, 4]);
        assert_eq!(repo.git(&["rev-parse", "--short=4", &hex], b""), format!("{}\n", &hex[..6]).as_bytes());
        fs::remove_file(collision)?;
        fs::write(loose.join(&hex[2..]), [])?;
        store.read(&id, &mut out)?;
        assert_eq!(out, objects[0].1);
        assert_eq!(store.find_prefix(&id.to_string().as_bytes()[..11])?, Prefix::One(id));
        let retired = repo.0.join("retired.pack");
        fs::rename(&pack_path, &retired)?;
        fs::write(&pack_path, b"PACK")?;
        let missing = Id::null();
        let mut results = reader.read_into(&[missing, objects[1].0], &mut page);
        assert!(matches!(results.next(), Some(Err(e)) if matches!(e.reason(),fori_core::Reason::Missing(_))));
        assert!(matches!(results.next(), Some(Err(e)) if matches!(e.reason(),fori_core::Reason::Corrupt(_))));
        fs::remove_file(&pack_path)?;
        // A repack can remove a pack known to this store and make its objects loose.
        fs::remove_file(loose.join(&hex[2..]))?;
        fs::copy(source.objects().join(&hex[..2]).join(&hex[2..]), loose.join(&hex[2..]))?;
        store.read(&id, &mut out)?;
        assert_eq!(out, objects[0].1);
        let replacement = source.git(&["pack-objects", "--stdout", "--window=0"], &names);
        repo.git(&["index-pack", "--stdin"], &replacement);
        store.read(&objects[1].0, &mut out)?;
        assert_eq!(out, objects[1].1);
    }
    Ok(())
}
#[test]
fn packed_sha1() -> Test {
    packed::<Sha1>()
}
#[test]
fn packed_sha256() -> Test {
    packed::<Sha256>()
}
