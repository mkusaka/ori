//! Pin a short graph in memory or keep its descriptor across replacement.
//! Overlap page ends so even a crossing SHA-256 CDAT row can be borrowed.
use std::{fs::File, ops::Range, os::unix::fs::FileExt, path::Path, sync::OnceLock};

pub(super) const PAGE: usize = 4096;
const OVERLAP: usize = 64;
const GROUP: usize = 512;
type Page = OnceLock<Option<Box<[u8]>>>;
type Group = OnceLock<Box<[Page]>>;

// Opening needs the header and trailer. Read at most one intervening
// page speculatively, without keeping a page table or descriptor per layer.
const COMPACT: usize = 3 * PAGE;

pub(super) enum Pages {
    Compact(Box<[u8]>),
    Lazy { file: File, len: usize, groups: Box<[Group]> },
}

impl Pages {
    pub(super) fn open(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if len <= COMPACT {
            let mut bytes = vec![0; len].into_boxed_slice();
            file.read_exact_at(&mut bytes, 0).ok()?;
            return Some(Self::Compact(bytes));
        }
        // Bound the directory even for a malicious sparse file. Each slot
        // describes 2 MiB; no page table is populated before its first hit.
        let count = len.div_ceil(PAGE * GROUP);
        if count > 1 << 18 {
            return None;
        }
        Some(Self::Lazy { file, len, groups: std::iter::repeat_with(Group::new).take(count).collect() })
    }

    pub(super) fn bytes_read(&self) -> usize {
        match self {
            Self::Compact(bytes) => bytes.len(),
            Self::Lazy { groups, .. } => groups
                .iter()
                .filter_map(Group::get)
                .flat_map(|group| group.iter())
                .filter_map(Page::get)
                .flatten()
                .map(|page| page.len())
                .sum(),
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Compact(bytes) => bytes.len(),
            Self::Lazy { len, .. } => *len,
        }
    }

    pub(super) fn record_limit(start: usize) -> usize {
        PAGE + OVERLAP - start % PAGE
    }

    pub(super) fn get(&self, range: Range<usize>) -> Option<&[u8]> {
        let len = self.len();
        if range.end > len || range.start > range.end {
            return None;
        }
        if range.is_empty() {
            return Some(&[]);
        }
        let page = range.start / PAGE;
        let offset = range.start % PAGE;
        let end = offset.checked_add(range.len())?;
        if range.len() > Self::record_limit(range.start) {
            return None;
        }
        // Keep the same record limit for optional Bloom filters and extra
        // edges, even when the whole file happens to be resident.
        let (file, groups) = match self {
            Self::Compact(bytes) => return bytes.get(range),
            Self::Lazy { file, groups, .. } => (file, groups),
        };
        let group = groups.get(page / GROUP)?.get_or_init(|| {
            let count = len.div_ceil(PAGE).saturating_sub(page / GROUP * GROUP).min(GROUP);
            std::iter::repeat_with(Page::new).take(count).collect()
        });
        let data = group.get(page % GROUP)?.get_or_init(|| {
            let start = page.checked_mul(PAGE)?;
            let len = len.checked_sub(start)?.min(PAGE + OVERLAP);
            let mut bytes = vec![0; len].into_boxed_slice();
            file.read_exact_at(&mut bytes, start as u64).ok()?;
            Some(bytes)
        });
        data.as_deref()?.get(offset..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_and_lazy_layers_accept_the_same_crossing_records() -> Result<(), Box<dyn std::error::Error>> {
        use fori_core::{FileMode, TempFile};
        let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let bytes: Vec<_> = (0..=COMPACT).map(|i| (i % 251) as u8).collect();
        for len in [0, 1, PAGE - 1, PAGE, PAGE + 1, PAGE + OVERLAP, COMPACT - 1, COMPACT + 1, COMPACT] {
            // Restore the original image before testing a longer extent.
            file.file().write_all_at(&bytes, 0)?;
            file.file().set_len(len as u64)?;
            let pages = Pages::open(file.path()).ok_or("open pages")?;
            assert_eq!(pages.len(), len);
            assert_eq!(pages.bytes_read(), if len <= COMPACT { len } else { 0 });
            for start in [0, 1, PAGE - 1, PAGE, 2 * PAGE - 32, len.saturating_sub(1), len, len + 1] {
                for width in
                    [0, 1, 4, 20, 32, 48, OVERLAP, OVERLAP + 1, OVERLAP + 2, PAGE, PAGE + OVERLAP, PAGE + OVERLAP + 1]
                {
                    let range = start..start + width;
                    let expected = bytes[..len].get(range.clone()).filter(|_| start % PAGE + width <= PAGE + OVERLAP);
                    assert_eq!(pages.get(range), expected, "{len} {start} {width}");
                }
            }
            assert!(pages.get(usize::MAX..usize::MAX).is_none());
            if len > 0 {
                assert!(pages.get(len..len - 1).is_none());
            }
            if len <= COMPACT {
                file.file().set_len(0)?;
                assert_eq!(pages.get(0..len.min(PAGE)), Some(&bytes[..len.min(PAGE)]));
                assert_eq!(pages.bytes_read(), len);
            }
        }
        Ok(())
    }

    #[test]
    fn overlapping_records_and_repeated_reads() -> std::io::Result<()> {
        let file = std::env::temp_dir().join(format!("fori-history-pages-{}", std::process::id()));
        let f = File::options().write(true).create_new(true).open(&file)?;
        f.set_len(32 << 20)?;
        f.write_all_at(b"cross-page", (PAGE - 3) as u64)?;
        let pages = Pages::open(&file);
        std::fs::remove_file(file)?;
        let pages = pages.ok_or_else(|| std::io::Error::other("opening pages"))?;
        for _ in 0..10 {
            assert_eq!(pages.get(PAGE - 3..PAGE + 7), Some(b"cross-page".as_slice()));
            assert_eq!(pages.get(pages.len() - 1..pages.len()), Some(&[0][..]));
        }
        assert!(pages.get(pages.len()..usize::MAX).is_none());
        assert_eq!(pages.bytes_read(), 2 * PAGE + OVERLAP);
        Ok(())
    }
}
