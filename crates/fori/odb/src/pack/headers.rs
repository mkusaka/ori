use fori_core::ObjectKind;

// A pack slot identifies one pinned descriptor only within a reader's catalog.
#[derive(Default)]
pub(super) struct Headers {
    probes: usize,
    entries: Vec<Option<Whole>>,
}

#[derive(Clone, Copy)]
struct Whole {
    slot: usize,
    offset: u64,
    kind: ObjectKind,
    size: u64,
}

fn bucket(offset: u64) -> usize {
    (offset ^ (offset >> 8) ^ (offset >> 16)) as u8 as usize
}

impl Headers {
    pub(super) fn get(&self, slot: usize, offset: u64) -> Option<(ObjectKind, u64)> {
        let header = self.entries.get(bucket(offset))?.as_ref()?;
        (header.slot == slot && header.offset == offset).then_some((header.kind, header.size))
    }

    pub(super) fn remember(&mut self, slot: usize, offset: u64, kind: ObjectKind, size: u64) {
        // Short commands usually stay in the two existing byte windows.
        if self.entries.is_empty() {
            self.probes += 1;
            if self.probes < 16 {
                return;
            }
            self.entries.resize(256, None);
        }
        self.entries[bucket(offset)] = Some(Whole { slot, offset, kind, size });
    }
}

#[test]
fn whole_headers_require_the_exact_slot_and_offset() {
    let mut headers = Headers::default();
    for i in 0..15 {
        headers.remember(0, i + 12, ObjectKind::Tree, 10);
    }
    assert_eq!(headers.entries.capacity(), 0);
    headers.remember(1, 100, ObjectKind::Blob, 7);
    assert_eq!(headers.get(1, 100), Some((ObjectKind::Blob, 7)));
    assert_eq!(headers.get(0, 100), None);
    let other = 100 + (1 << 32);
    assert_eq!(bucket(100), bucket(other));
    headers.remember(1, other, ObjectKind::Commit, 5);
    assert_eq!(headers.get(1, 100), None);
    assert_eq!(headers.get(1, other), Some((ObjectKind::Commit, 5)));
    assert_eq!(headers.entries.len(), 256);
}
