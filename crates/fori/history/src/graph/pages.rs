//! Hold the file open across replacement. Overlap page ends so even a
//! SHA-256 CDAT record crossing a boundary can be returned by reference.
use std::{fs::File, ops::Range, os::unix::fs::FileExt, path::Path, sync::OnceLock};

const PAGE: usize = 4096;
const OVERLAP: usize = 64;
const GROUP: usize = 512;
type Page = OnceLock<Option<Box<[u8]>>>;
type Group = OnceLock<Box<[Page]>>;

pub(super) struct Pages {
    file: File,
    len: usize,
    groups: Box<[Group]>,
}

impl Pages {
    pub(super) fn open(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        // Bound the directory even for a malicious sparse file. Each slot
        // describes 2 MiB; no page table is populated before its first hit.
        let count = len.div_ceil(PAGE * GROUP);
        if count > 1 << 18 {
            return None;
        }
        Some(Self { file, len, groups: std::iter::repeat_with(Group::new).take(count).collect() })
    }

    pub(super) fn bytes_read(&self) -> usize {
        self.groups
            .iter()
            .filter_map(Group::get)
            .flat_map(|group| group.iter())
            .filter_map(Page::get)
            .flatten()
            .map(|page| page.len())
            .sum()
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn get(&self, range: Range<usize>) -> Option<&[u8]> {
        if range.end > self.len || range.start > range.end {
            return None;
        }
        if range.is_empty() {
            return Some(&[]);
        }
        let page = range.start / PAGE;
        let offset = range.start % PAGE;
        let end = offset.checked_add(range.len())?;
        if end > PAGE + OVERLAP {
            return None;
        }
        let group = self.groups.get(page / GROUP)?.get_or_init(|| {
            let count = self.len.div_ceil(PAGE).saturating_sub(page / GROUP * GROUP).min(GROUP);
            std::iter::repeat_with(Page::new).take(count).collect()
        });
        let data = group.get(page % GROUP)?.get_or_init(|| {
            let start = page.checked_mul(PAGE)?;
            let len = self.len.checked_sub(start)?.min(PAGE + OVERLAP);
            let mut bytes = vec![0; len].into_boxed_slice();
            self.file.read_exact_at(&mut bytes, start as u64).ok()?;
            Some(bytes)
        });
        data.as_deref()?.get(offset..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
