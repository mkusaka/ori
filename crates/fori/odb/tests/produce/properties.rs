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
    }
    Ok(())
}

#[test]
fn random_and_repetitive_packs_across_threads() -> Test {
    round_trip::<Sha1>()?;
    round_trip::<Sha256>()
}
