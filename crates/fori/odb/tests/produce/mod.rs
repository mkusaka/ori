mod family;
mod open;
mod properties;
mod runs;
mod verify_pages;
use super::{Repo, Test};
use fori_core::{HashKind, Id, ObjectKind, Sha1, Sha256, hash_object};
use fori_odb::{ObjectStore, PackOptions};
use std::path::PathBuf;

fn check<H: HashKind>() -> Test {
    let source = Repo::new::<H>("produce")?;
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let data: Vec<_> = (0..260).map(|i| format!("object number {i}\n").into_bytes()).collect();
    let raw: Vec<_> = data.iter().map(|bytes| (ObjectKind::Blob, bytes.as_slice())).collect();
    let mut pack = Vec::new();
    let mut opts = PackOptions { threads: 2, delta_base_offset: true, ..Default::default() };
    let hash = store.pack_new(&raw, &opts, &mut pack)?;
    assert!(store.all_ids()?.is_empty());
    let mut serial = Vec::new();
    opts.threads = 1;
    assert_eq!(store.pack_new(&raw, &opts, &mut serial)?, hash);
    assert_eq!(pack, serial);
    source.git(&["index-pack", "--stdin", "--strict"], &pack);
    source.git(&["verify-pack", &format!(".git/objects/pack/pack-{hash}.idx")], b"");
    let ids = store.all_ids()?;
    assert_eq!(ids.len(), raw.len());
    let mut reused = Vec::new();
    store.write_pack(&ids, &[], &opts, &mut reused)?;
    let target = Repo::new::<H>("output")?;
    target.git(&["index-pack", "--stdin", "--strict"], &reused);
    let target_store = ObjectStore::<H>::open(target.objects(), &Default::default())?;
    assert_eq!(target_store.all_ids()?, ids);
    let mut body: Vec<_> = (0..5000u32).flat_map(u32::to_be_bytes).collect();
    let base = store.write(ObjectKind::Blob, &body)?;
    assert_eq!(target_store.write(ObjectKind::Blob, &body)?, base);
    body.extend_from_slice(b"append");
    let tip = store.write(ObjectKind::Blob, &body)?;
    opts.thin = true;
    let mut thin = Vec::new();
    store.write_pack(&[tip], &[base], &opts, &mut thin)?;
    assert_eq!(thin.get(12).map(|b| (b >> 4) & 7), Some(7));
    target.git(&["index-pack", "--stdin", "--strict", "--fix-thin"], &thin);
    assert_eq!(target.git(&["cat-file", "blob", &tip.to_string()], b""), body);
    if let Some(bin) = std::env::var_os("FORI_BIN") {
        let input = format!("{tip}\n{base}\n{tip}\n");
        let name =
            source.command(PathBuf::from(bin), &["pack-objects", "--delta-base-offset", "export"], input.as_bytes());
        let name = Id::<H>::parse(name.trim_ascii())?;
        source.git(&["verify-pack", &format!("export-{name}.idx")], b"");
    }
    assert_eq!(hash_object::<H>(ObjectKind::Blob, &body)?, tip);
    Ok(())
}
// The last commit in Git t6020 has a small root tree whose first entry
// changes. Even in --thin mode, index-pack without --fix-thin must work.
fn small_boundary<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("small-boundary")?;
    for (name, value) in [("main", "K"), ("topic-1", "D"), ("topic-2", "G"), ("release", "M")] {
        std::fs::write(repo.0.join(format!("{name}.txt")), format!("Commit {value}\n"))?;
    }
    for title in ["Merge commit O", "Commit P"] {
        if title == "Commit P" {
            std::fs::write(repo.0.join("main.txt"), b"Commit P\n")?;
        }
        repo.git(&["add", "."], b"");
        repo.git(&["-c", "user.name=Tester", "-c", "user.email=t@example.com", "commit", "-qm", title], b"");
    }
    let expected =
        repo.git(&["pack-objects", "--stdout", "--thin", "--delta-base-offset", "--revs"], b"HEAD\n^HEAD^\n");
    let ids = |args: &[&str]| -> fori_core::Result<Vec<Id<H>>> {
        repo.git(args, b"").split(|&c| c == b'\n').filter(|line| !line.is_empty()).map(Id::parse).collect()
    };
    let tips = ids(&["rev-parse", "HEAD", "HEAD^{tree}", "HEAD:main.txt"])?;
    let bases = ids(&["rev-parse", "HEAD^", "HEAD^^{tree}", "HEAD^:main.txt"])?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut actual = Vec::new();
    store.write_pack(
        &tips,
        &bases,
        &PackOptions { thin: true, delta_base_offset: true, ..Default::default() },
        &mut actual,
    )?;
    for pack in [expected, actual] {
        let fresh = Repo::new::<H>("small-output")?;
        fresh.git(&["index-pack", "--stdin"], &pack);
        assert_eq!(ObjectStore::<H>::open(fresh.objects(), &Default::default())?.all_ids()?.len(), 3);
    }
    Ok(())
}
// t5332: a short prefix remains a useful delta even with SHA-256 IDs.
fn prefix_base<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("prefix-base")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let sequence = |end| (1..=end).map(|n| format!("{n}\n")).collect::<String>();
    let (short, long) = (sequence(32), sequence(64));
    let id = hash_object::<H>(ObjectKind::Blob, short.as_bytes())?;
    let base = hash_object::<H>(ObjectKind::Blob, long.as_bytes())?;
    let raw = [(ObjectKind::Blob, short.as_bytes()), (ObjectKind::Blob, long.as_bytes())];
    let mut pack = Vec::new();
    store.pack_new(&raw, &PackOptions { delta_base_offset: true, ..Default::default() }, &mut pack)?;
    repo.git(&["index-pack", "--stdin", "--strict"], &pack);
    let answer = repo.git(&["cat-file", "--batch-check=%(deltabase)"], format!("{id}\n").as_bytes());
    assert_eq!(Id::<H>::parse(answer.trim_ascii())?, base);
    Ok(())
}
#[test]
fn short_prefix_delta() -> Test {
    prefix_base::<Sha1>()?;
    prefix_base::<Sha256>()
}
#[test]
fn thin_boundary() -> Test {
    small_boundary::<Sha1>()?;
    small_boundary::<Sha256>()
}
#[test]
fn sha1() -> Test {
    check::<Sha1>()
}
#[test]
fn sha256() -> Test {
    check::<Sha256>()
}
