use fori_core::ObjectKind;

// A pack slot identifies one pinned descriptor only within a reader's catalog.
#[derive(Default)]
pub(super) struct Headers {
    probes: usize,
    entries: Vec<Option<(usize, u64, Header)>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Header {
    Whole(ObjectKind, u64),
    Base(u64),
    Delta { base: u64, size: u64 },
    Blob,
}

fn bucket(offset: u64) -> usize {
    (offset ^ (offset >> 8) ^ (offset >> 16)) as u8 as usize
}

impl Headers {
    pub(super) fn get(&self, slot: usize, offset: u64) -> Option<Header> {
        let &(pack, pos, header) = self.entries.get(bucket(offset))?.as_ref()?;
        (pack == slot && pos == offset).then_some(header)
    }

    pub(super) fn forget(&mut self, slot: usize) {
        for entry in &mut self.entries {
            if entry.is_some_and(|(pack, _, _)| pack == slot) {
                *entry = None;
            }
        }
    }

    pub(super) fn remember_blob(&mut self, slot: usize, base: u64, stack: &[(u64, u64, u64)]) {
        self.remember(slot, base, Header::Blob);
        for &(offset, _, _) in stack.iter().rev() {
            self.remember(slot, offset, Header::Blob);
        }
    }

    pub(super) fn remember(&mut self, slot: usize, offset: u64, header: Header) {
        // Short commands usually stay in the two existing byte windows.
        if self.entries.is_empty() {
            self.probes += 1;
            if self.probes < 16 {
                return;
            }
            self.entries.resize(256, None);
        }
        self.entries[bucket(offset)] = Some((slot, offset, header));
    }
}

#[test]
fn whole_headers_require_the_exact_slot_and_offset() {
    let mut headers = Headers::default();
    for i in 0..15 {
        headers.remember(0, i + 12, Header::Whole(ObjectKind::Tree, 10));
    }
    assert_eq!(headers.entries.capacity(), 0);
    headers.remember(1, 100, Header::Whole(ObjectKind::Blob, 7));
    assert_eq!(headers.get(1, 100), Some(Header::Whole(ObjectKind::Blob, 7)));
    assert_eq!(headers.get(0, 100), None);
    let other = 100 + (1 << 32);
    assert_eq!(bucket(100), bucket(other));
    headers.remember(1, other, Header::Whole(ObjectKind::Commit, 5));
    assert_eq!(headers.get(1, 100), None);
    assert_eq!(headers.get(1, other), Some(Header::Whole(ObjectKind::Commit, 5)));
    headers.remember(1, other, Header::Base(12));
    assert_eq!(headers.get(1, 100), None);
    assert_eq!(headers.get(1, other), Some(Header::Base(12)));
    assert_eq!(headers.get(0, other), None);
    headers.remember(1, other, Header::Delta { base: 12, size: 30 });
    headers.remember(0, 12, Header::Blob);
    assert_eq!(headers.get(1, other), Some(Header::Delta { base: 12, size: 30 }));
    headers.forget(1);
    assert_eq!(headers.get(1, other), None);
    assert_eq!(headers.get(0, 12), Some(Header::Blob));
    assert_eq!(headers.entries.len(), 256);
}
