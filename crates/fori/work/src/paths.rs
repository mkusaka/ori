use std::ops::Range;
#[derive(Default, Debug)]
pub struct Paths {
    bytes: Vec<u8>,
    offsets: Vec<Range<usize>>,
}
impl Paths {
    pub fn len(&self) -> usize {
        self.offsets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u8]> + DoubleEndedIterator {
        self.offsets.iter().map(|r| &self.bytes[r.clone()])
    }
    pub(crate) fn page(&self, range: Range<usize>) -> impl ExactSizeIterator<Item = &[u8]> {
        self.offsets[range].iter().map(|r| &self.bytes[r.clone()])
    }
    pub(crate) fn push(&mut self, path: &[u8], directory: bool) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(path);
        if directory {
            self.bytes.push(b'/')
        }
        self.offsets.push(start..self.bytes.len())
    }
    pub(crate) fn truncate(&mut self, len: usize) {
        if let Some(r) = self.offsets.get(len) {
            self.bytes.truncate(r.start);
            self.offsets.truncate(len)
        }
    }
    pub(crate) fn append(&mut self, other: Self) {
        if self.is_empty() {
            *self = other;
            return;
        }
        let offset = self.bytes.len();
        self.bytes.extend_from_slice(&other.bytes);
        self.offsets.extend(other.offsets.into_iter().map(|r| r.start + offset..r.end + offset))
    }
    pub(crate) fn sort(&mut self) {
        self.offsets.sort_unstable_by(|a, b| self.bytes[a.clone()].cmp(&self.bytes[b.clone()]))
    }
}
