use super::*;
use std::collections::BTreeSet;

pub(super) fn validate<H: HashKind>(pack: &[u8], sum: Id<H>, ids: &[Id<H>], depth: usize) -> Test {
    let repo = Repo::new::<H>(&format!("readback-{sum}"))?;
    repo.git(&["index-pack", "--strict", "--stdin"], pack);
    let name = format!(".git/objects/pack/pack-{sum}.idx");
    let listing = repo.git(&["verify-pack", "-v", &name], b"");
    let mut seen = BTreeSet::new();
    for line in std::str::from_utf8(&listing)?.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(hex) = fields.next().filter(|v| v.len() == 2 * H::LEN) else { continue };
        assert!(seen.insert(Id::<H>::parse(hex.as_bytes())?));
        if let Some(level) = fields.nth(4) {
            assert!(level.parse::<usize>()? <= depth);
        }
    }
    assert_eq!(seen, ids.iter().copied().collect());
    repo.git(&["fsck", "--full", "--strict", "--no-dangling"], b"");
    Ok(())
}

fn round_trip<H: HashKind>() -> Test {
    let source = Repo::new::<H>("random-pack")?;
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let mut state = 7329u32;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    };
    let mut bodies = Vec::new();
    for size in [0, 1, 15, 16, 49, 50, 127, 128, 65535, 65536, 65537] {
        bodies.push(vec![next(); size]);
    }
    for i in 0..1024u32 {
        let mut bytes = match i % 3 {
            0 => vec![0; 170],
            1 => (0..170).map(|_| next()).collect(),
            _ => (0..=16u8).cycle().take(170).collect(),
        };
        bytes.splice(83..87, i.to_le_bytes());
        bodies.push(bytes);
    }
    let objects: Vec<_> = bodies.iter().map(|v| (ObjectKind::Blob, v.as_slice())).collect();
    let ids =
        objects.iter().map(|&(kind, data)| hash_object::<H>(kind, data)).collect::<fori_core::Result<Vec<_>>>()?;
    for threads in 1..=8 {
        let opts = PackOptions {
            threads,
            depth: if threads == 8 { usize::MAX } else { threads % 4 },
            window: if threads == 1 { usize::MAX } else { 10 },
            delta_base_offset: threads % 2 == 0,
            ..Default::default()
        };
        let mut pack = Vec::new();
        let sum = store.pack_new(&objects, &opts, &mut pack)?;
        validate(&pack, sum, &ids, opts.depth)?;
        if threads == 2 {
            // Reject the first run after accepting the PACK header. Other
            // workers may already be waiting to deliver their results.
            let mut header = [0; 12];
            assert!(store.pack_new(&objects, &opts, &mut header[..]).is_err());
            assert_eq!(Some(header.as_slice()), pack.get(..12));
        }
    }
    Ok(())
}

fn repetitive_cost<H: HashKind>() -> Test {
    let source = Repo::new::<H>("repetitive-cost")?;
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let mut ids = Vec::new();
    for suffix in *b"abc" {
        let mut data = b"abc".repeat(512);
        data.push(suffix);
        ids.push(store.write(ObjectKind::Blob, &data)?);
    }
    let mut whole = Vec::new();
    let no_search = PackOptions { window: 0, ..Default::default() };
    let sum = store.write_pack(&ids, &[], &no_search, &mut whole)?;
    validate(&whole, sum, &ids, 0)?;
    let mut actual = Vec::new();
    let sum = store.write_pack(&ids, &[], &PackOptions::default(), &mut actual)?;
    validate(&actual, sum, &ids, 50)?;
    assert!(actual.len() <= whole.len(), "a reference can cost more than a whole object");
    Ok(())
}

#[test]
fn compare_whole_cost_on_repetitive_data() -> Test {
    repetitive_cost::<Sha1>()?;
    repetitive_cost::<Sha256>()
}

fn hostile_size<H: HashKind>() -> Test {
    use zlib_rs::{Deflate, DeflateFlush, Status};
    let source = Repo::new::<H>("hostile-size")?;
    let store = ObjectStore::<H>::open(source.objects(), &Default::default())?;
    let id = store.write(ObjectKind::Blob, b"short")?;
    let name = id.hex();
    let (dir, tail) = name.as_str().split_at(2);
    let path = source.objects().join(dir).join(tail);
    for size in [u128::from(u64::MAX), u128::from(u64::MAX) + 1] {
        let body = format!("blob {size}\0short");
        let mut z = Deflate::new(1, true, 15);
        let mut bytes = [0; 128];
        let status = z.compress(body.as_bytes(), &mut bytes, DeflateFlush::Finish).map_err(|_| "deflate")?;
        assert_eq!(status, Status::StreamEnd);
        std::fs::remove_file(&path)?;
        std::fs::write(&path, bytes.get(..z.total_out() as usize).ok_or("short fixture")?)?;
        let header = store.reader().header(&id);
        if size == u128::from(u64::MAX) {
            // A valid header is not permission to reserve the advertised size.
            assert_eq!(header?, (ObjectKind::Blob, u64::MAX));
        } else {
            assert!(header.is_err());
        }
        let opts = PackOptions { threads: 8, window: usize::MAX, depth: usize::MAX, ..Default::default() };
        assert!(store.write_pack(&[id], &[], &opts, std::io::sink()).is_err());
    }
    Ok(())
}

#[test]
fn declared_size_cannot_drive_allocation() -> Test {
    hostile_size::<Sha1>()?;
    hostile_size::<Sha256>()
}

fn named_pairs<H: HashKind>() -> Test {
    let repo = Repo::new::<H>("named-pairs")?;
    let store = ObjectStore::<H>::open(repo.objects(), &Default::default())?;
    let mut ids = Vec::new();
    let mut names = std::collections::HashMap::new();
    for version in 0..2 {
        for name in 1..=80u32 {
            let mut data: Vec<_> = (0..96u32).flat_map(|n| (name * 1024 + n).to_le_bytes()).collect();
            data.push(version);
            let id = store.write(ObjectKind::Blob, &data)?;
            ids.push(id);
            names.insert(id, name);
        }
    }
    // An oversized name run in between smaller jobs should keep a
    // single shared base, without buffering the whole run on a worker.
    let mut seed = 1741u32;
    let mut body: Vec<_> = (0..16384)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    for version in 0..66u8 {
        *body.get_mut(8211).ok_or("short fixture")? = version;
        let id = store.write(ObjectKind::Blob, &body)?;
        ids.push(id);
        names.insert(id, 40);
    }
    let ordinary = ids.len();
    // The first job starts with an object larger than the output buffer.
    // It must advance past the whole family while other jobs can proceed.
    let mut large = body.repeat(65);
    for version in 0..2u8 {
        *large.last_mut().ok_or("empty large body")? = version;
        let id = store.write(ObjectKind::Blob, &large)?;
        ids.push(id);
        names.insert(id, 81);
    }
    let options = PackOptions { threads: 2, depth: 1, window: 1, delta_base_offset: true, ..Default::default() };
    let mut pack = Vec::new();
    let (sum, stats) = store.write_named_pack_stats(&ids, &[], &names, &options, &mut pack)?;
    assert_eq!(stats.deltas, 80 + 65 + 1);
    validate(&pack, sum, &ids, 1)?;
    ids.truncate(ordinary);
    // Installation also concatenates runs, rebasing both offsets and
    // the reverse index's order numbers rather than the OFS payloads.
    let installed = store.install_repack(&ids, &options, &Default::default())?;
    let idx = format!(".git/objects/pack/pack-{}.idx", installed.checksum);
    repo.git(&["verify-pack", "-v", &idx], b"");
    repo.git(&["fsck", "--strict", "--full", "--no-dangling"], b"");
    let path = repo.objects().join(format!("pack/pack-{}.pack", installed.checksum));
    validate(&std::fs::read(path)?, installed.checksum, &ids, 1)
}

#[test]
fn name_runs_and_installed_offsets_across_workers() -> Test {
    named_pairs::<Sha1>()?;
    named_pairs::<Sha256>()
}

#[test]
fn random_and_repetitive_packs_across_threads() -> Test {
    round_trip::<Sha1>()?;
    round_trip::<Sha256>()
}
