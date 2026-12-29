use super::*;

fn orphan<H: HashKind>() -> Test {
    let source = Repo::new::<H>("orphan-delta")?;
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let mut bodies = Vec::new();
    let mut base = (0..1024u32).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    for i in 0..5 {
        base.extend_from_slice(&[i; 127]);
        bodies.push(base.clone());
    }
    let objects: Vec<_> = bodies.iter().map(|b| (ObjectKind::Blob, b.as_slice())).collect();
    let ids =
        objects.iter().map(|&(kind, body)| hash_object::<H>(kind, body)).collect::<fori_core::Result<Vec<_>>>()?;
    let opts = PackOptions { window: 1, preserve_order: true, delta_base_offset: true, ..Default::default() };
    let mut original = Vec::new();
    let sum = store.pack_new(&objects, &opts, &mut original)?;
    properties::validate(&original, sum, &ids, 4)?;
    source.git(&["index-pack", "--stdin", "--strict"], &original);
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let selected = ids.get(1..).ok_or("short fixture")?;
    for depth in [0, 1, 2, 3] {
        let mut result = Vec::new();
        let options = PackOptions { depth, delta_base_offset: depth % 2 == 0, ..Default::default() };
        let (sum, stats) = store.write_pack_stats(selected, &[], &options, &mut result)?;
        assert_eq!(stats.reused_deltas, selected.len() - selected.len().div_ceil(depth + 1));
        properties::validate(&result, sum, selected, depth)?;
    }
    Ok(())
}

fn recent_first<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("recent-first")?;
    std::fs::write(repo.0.join("file"), b"base")?;
    repo.git(&["add", "file"], b"");
    let commit = |message| {
        repo.git(
            &["-c", "user.name=Tester", "-c", "user.email=t@example.com", "commit", "--allow-empty", "-qm", message],
            b"",
        );
    };
    commit("first");
    repo.git(&["repack", "-ad"], b"");
    commit("recent");
    let head = Id::<H>::parse(repo.git(&["rev-parse", "HEAD"], b"").trim_ascii())?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let ids = store.all_ids()?;
    let mut pack = Vec::new();
    let (sum, stats) = store.write_pack_stats(&ids, &[], &Default::default(), &mut pack)?;
    assert_eq!(stats.reused + 1, ids.len());
    properties::validate(&pack, sum, &ids, 50)?;
    repo.git(&["index-pack", "--strict", "--stdin"], &pack);
    let listing = repo.git(&["verify-pack", "-v", &format!(".git/objects/pack/pack-{sum}.idx")], b"");
    assert!(listing.starts_with(head.hex().as_bytes()));
    Ok(())
}

#[test]
fn new_commit_precedes_reused_runs() -> Test {
    recent_first::<Sha1>()?;
    recent_first::<Sha256>()
}

#[test]
fn missing_grandparent_only_breaks_one_link() -> Test {
    orphan::<Sha1>()?;
    orphan::<Sha256>()
}
