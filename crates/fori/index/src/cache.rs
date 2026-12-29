//! TREE is a preorder stream; children use length-first component ordering.
use super::{
    Index,
    decode::{bad, take},
};
use fori_core::{Error, HashKind, Id, Result};

#[derive(Debug)]
pub struct CacheTree<'a, H: HashKind> {
    pub name: &'a [u8],
    pub valid: Option<(usize, Id<H>)>,
    pub children: Vec<Self>,
}
fn field<'a>(data: &mut &'a [u8], sep: u8) -> Result<&'a [u8]> {
    let bytes = take(data, memchr::memchr(sep, data).ok_or_else(bad)?)?;
    take(data, 1)?;
    Ok(bytes)
}
fn number(data: &mut &[u8], sep: u8) -> Result<i32> {
    std::str::from_utf8(field(data, sep)?).map_err(|_| bad())?.parse().map_err(|_| bad())
}
impl<'a, H: HashKind> CacheTree<'a, H> {
    fn parse(data: &mut &'a [u8], depth: usize) -> Result<Self> {
        if depth >= 128 {
            return Err(Error::unsupported("cache-tree nesting exceeds 128 levels"));
        }
        let name = field(data, 0)?;
        if (depth == 0) != name.is_empty() || name.contains(&b'/') {
            return Err(bad());
        }
        let count = number(data, b' ')?;
        let n = number(data, b'\n')?;
        if n < 0 {
            return Err(bad());
        }
        let valid =
            if count < 0 { None } else { Some((count as usize, Id::from_bytes(take(data, H::LEN)?).ok_or_else(bad)?)) };
        let mut children = Vec::new();
        for _ in 0..n {
            children.push(Self::parse(data, depth + 1)?);
        }
        if !children.is_sorted_by(|a, b| (a.name.len(), a.name) < (b.name.len(), b.name)) {
            return Err(bad());
        }
        Ok(Self { name, valid, children })
    }
    pub fn invalidate(&mut self, path: &[u8]) {
        self.valid = None;
        let mut components = path.splitn(2, |&c| c == b'/');
        let Some(name) = components.next() else { return };
        if let Ok(i) = self.children.binary_search_by_key(&(name.len(), name), |e| (e.name.len(), e.name)) {
            if let Some(rest) = components.next() {
                if let Some(child) = self.children.get_mut(i) {
                    child.invalidate(rest);
                }
            } else {
                self.children.remove(i);
            }
        }
    }
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        use std::io::Write;
        out.extend_from_slice(self.name);
        out.push(0);
        let count = self.valid.map_or(-1, |(n, _)| n as i64);
        writeln!(out, "{count} {}", self.children.len()).map_err(|_| bad())?;
        if let Some((_, id)) = self.valid {
            out.extend_from_slice(id.as_bytes());
        }
        for c in &self.children {
            c.encode(out)?;
        }
        Ok(())
    }
    pub fn child(&self, name: &[u8]) -> Option<&Self> {
        let i = self.children.binary_search_by_key(&(name.len(), name), |e| (e.name.len(), e.name)).ok()?;
        self.children.get(i)
    }
}
impl<H: HashKind> Index<H> {
    pub fn cache_tree(&self) -> Result<Option<CacheTree<'_, H>>> {
        self.extension(b"TREE").map(|data| Self::decode_cache(data, self.len())).transpose()
    }
    /// Decode the cache from a full tree checkout before replacing marker
    /// entries by unmerged stages. It must describe that exact checkout.
    pub fn checkout_cache(data: &[u8], count: usize, target: Id<H>) -> Result<CacheTree<'_, H>> {
        let tree = Self::decode_cache(data, count)?;
        if tree.valid != Some((count, target)) {
            return Err(bad());
        }
        Ok(tree)
    }
    pub(super) fn decode_cache(mut data: &[u8], count: usize) -> Result<CacheTree<'_, H>> {
        let root = CacheTree::parse(&mut data, 0)?;
        if !data.is_empty() || root.valid.is_some_and(|(n, _)| n != count) {
            return Err(bad());
        }
        Ok(root)
    }
}
