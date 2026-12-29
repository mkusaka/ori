use fori_core::{HashKind, Result};
use fori_index::Image;
use std::cmp::Ordering;

/// Like Git's adjust_dirname_case: read the spelling on disk but stage the
/// longest directory prefix already present in the index. Avoid building a
/// folded lookup for the common case of a file in an existing directory.
pub(super) struct Directories<'a, H: HashKind> {
    index: &'a Image<H>,
    folded: Option<Vec<&'a [u8]>>,
    scratch: Vec<u8>,
}

fn compare(a: &[u8], b: &[u8]) -> Ordering {
    a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase))
}

impl<'a, H: HashKind> Directories<'a, H> {
    pub(super) fn new(index: &'a Image<H>) -> Self {
        Self { index, folded: None, scratch: Vec::new() }
    }

    fn collect(&self) -> Result<Vec<&'a [u8]>> {
        let mut dirs = Vec::new();
        let mut previous: &[u8] = b"";
        for slot in self.index.slots() {
            let name = self.index.path(slot)?;
            for slash in memchr::memchr_iter(b'/', name) {
                if let Some(dir) = name.get(..=slash)
                    && !previous.starts_with(dir)
                {
                    dirs.push(dir);
                }
            }
            previous = name;
        }
        dirs.sort_unstable_by(|a, b| compare(a, b).then_with(|| a.cmp(b)));
        Ok(dirs)
    }

    pub(super) fn spelling<'p>(&'p mut self, path: &'p [u8]) -> Result<&'p [u8]> {
        for slash in memchr::memrchr_iter(b'/', path) {
            let Some(dir) = path.get(..=slash) else { continue };
            if !self.index.directory(dir).is_empty() {
                break;
            }
            if self.folded.is_none() {
                self.folded = Some(self.collect()?);
            }
            if let Some(dirs) = &self.folded
                && let Some(found) = dirs.get(dirs.partition_point(|d| compare(d, dir).is_lt()))
                && found.eq_ignore_ascii_case(dir)
                && let Some(rest) = path.get(dir.len()..)
            {
                self.scratch.clear();
                self.scratch.extend_from_slice(found);
                self.scratch.extend_from_slice(rest);
                return Ok(&self.scratch);
            }
        }
        Ok(path)
    }
}
