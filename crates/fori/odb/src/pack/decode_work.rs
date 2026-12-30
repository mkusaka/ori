//! Attribute successful buffered tree decodes without another pack read.
use std::time::Duration;

pub(super) struct Prefix {
    available: u64,
    first: Option<u8>,
}

impl Prefix {
    pub(super) fn new(span: &[u8]) -> Self {
        // Pack objects are zlib streams without a preset dictionary.
        Self { available: span.len() as u64, first: span.get(2).copied() }
    }
}

#[derive(Default)]
struct Group {
    count: usize,
    bytes: u64,
    compressed: u64,
    decode: Duration,
}

#[derive(Default)]
pub(super) struct Refills {
    pub(super) calls: u64,
    pub(super) bytes: u64,
    pub(super) elapsed: Duration,
}

#[derive(Default)]
pub(super) struct Streams {
    refilled: usize,
    refills: Refills,
    stored: Group,
    fixed: Group,
    dynamic: Group,
    multi: Group,
    split: Group,
}

impl Streams {
    pub(super) fn record(&mut self, prefix: Prefix, size: u64, compressed: u64, elapsed: Duration) {
        // Only classify after StreamEnd and verification. A stream crossing
        // the initial span may still hit another resident span, not the disk.
        let group = match prefix.first.filter(|_| compressed <= prefix.available).map(|b| b & 7) {
            None => &mut self.split,
            Some(1) => &mut self.stored,
            Some(3) => &mut self.fixed,
            Some(5) => &mut self.dynamic,
            _ => &mut self.multi,
        };
        group.count += 1;
        group.bytes = group.bytes.saturating_add(size);
        group.compressed = group.compressed.saturating_add(compressed);
        group.decode += elapsed;
    }

    pub(super) fn add_refills(&mut self, reads: Refills) {
        self.refilled += usize::from(reads.calls != 0);
        self.refills.calls += reads.calls;
        self.refills.bytes += reads.bytes;
        self.refills.elapsed += reads.elapsed;
    }

    pub(super) fn emit(&self) {
        fori_core::trace::number("fetch", "tree_refilled", self.refilled);
        fori_core::trace::number("fetch", "tree_refill_calls", self.refills.calls);
        fori_core::trace::number("fetch", "tree_refill_bytes", self.refills.bytes);
        fori_core::trace::number("fetch", "tree_refill_ns", self.refills.elapsed.as_nanos());
        for (label, group) in [
            ("stored", &self.stored),
            ("fixed", &self.fixed),
            ("dynamic", &self.dynamic),
            ("multi", &self.multi),
            ("split", &self.split),
        ] {
            let emit = |field: &str, value: u128| {
                fori_core::trace::number("fetch", &format!("tree_{label}_{field}"), value);
            };
            emit("count", group.count as u128);
            emit("bytes", group.bytes.into());
            emit("compressed", group.compressed.into());
            emit("decode_ns", group.decode.as_nanos());
        }
    }
}

#[test]
fn consumed_length_excludes_the_next_object() -> std::io::Result<()> {
    use crate::loose::Decoder;

    let mut streams = Streams::default();
    // The same two bytes in one stored block, one fixed block, and
    // a non-final empty stored block followed by a fixed block.
    for blocks in [b"\x01\x02\0\xfd\xffab".as_slice(), b"\x4b\x4c\x02\0", b"\0\0\0\xff\xff\x4b\x4c\x02\0"] {
        let wire = [b"\x78\x9c", blocks, b"\x01\x26\0\xc4"].concat();
        let mut input = wire.clone();
        input.extend_from_slice(b"next");
        let mut decoder = Decoder::new(input.as_slice());
        assert_eq!(decoder.body(&mut [0; 512], 2)?, b"ab");
        let consumed = decoder.state().total_in();
        assert_eq!(consumed, wire.len() as u64);
        streams.record(Prefix::new(&input), 2, consumed, Duration::ZERO);
    }
    assert_eq!(streams.stored.compressed, 13);
    assert_eq!(streams.fixed.compressed, 10);
    assert_eq!(streams.multi.compressed, 15);
    Ok(())
}

#[test]
fn classify_only_streams_wholly_inside_the_original_span() {
    let mut streams = Streams::default();
    for first in [0xf9, 0xfb, 0xfd, 0x00, 0x02, 0x04] {
        let mut span = [0; 32];
        span[2] = first;
        for len in [0, 2, 3, 30, 31, 32] {
            streams.record(Prefix::new(&span[..len]), 20, 31, Duration::from_nanos(9));
        }
    }
    for group in [streams.stored, streams.fixed, streams.dynamic] {
        assert_eq!((group.count, group.bytes, group.compressed, group.decode.as_nanos()), (2, 40, 62, 18));
    }
    assert_eq!(streams.multi.count, 6);
    assert_eq!(streams.split.count, 24);
}
