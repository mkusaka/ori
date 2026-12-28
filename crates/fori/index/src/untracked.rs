//! UNTR stores a preorder tree, then parallel bitmaps, stats and ignore IDs.
//! Keep names in the image and use a single child index for the whole tree.
use crate::{
    Index, StatData, Timestamp, bitmap,
    decode::{bad, take, varint, word},
};
use fori_core::{HashKind, Id, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UntrackedHeader<'a, H: HashKind> {
    pub ident: &'a [u8],
    pub exclude_per_dir: &'a [u8],
    pub dir_flags: u32,
    pub info_exclude: (StatData, Id<H>),
    pub excludes_file: (StatData, Id<H>),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UntrackedDir<'a, H: HashKind> {
    pub name: &'a [u8],
    /// Number of immediate children in the preorder stream.
    pub children: usize,
    /// None means the directory listing has been invalidated.
    pub stat: Option<StatData>,
    pub check_only: bool,
    pub ignore: Option<Id<H>>,
    /// Concatenated NUL-terminated names (including trailing slash when present).
    pub untracked: &'a [u8],
}
impl<'a, H: HashKind> UntrackedDir<'a, H> {
    pub fn names(&self) -> impl Iterator<Item = &'a [u8]> + use<'a, H> {
        self.untracked.split(|&b| b == 0).filter(|name| !name.is_empty())
    }
    fn clear(&mut self) {
        self.stat = None;
        self.check_only = false;
        self.untracked = b"";
    }
}
#[derive(Debug)]
pub struct UntrackedCache<'a, H: HashKind> {
    pub header: UntrackedHeader<'a, H>,
    /// Root at position zero, or empty before the first scan.
    pub directories: Vec<UntrackedDir<'a, H>>,
    edges: Vec<(usize, &'a [u8], usize)>,
}
// Replayed directory entries must be components, never paths relative to
// some other directory. Git marks collapsed untracked names with one '/'.
pub(super) fn component(name: &[u8]) -> Result<()> {
    if name.is_empty() || matches!(name, b"." | b"..") || memchr::memchr2(b'/', 0, name).is_some() {
        return Err(bad());
    }
    Ok(())
}
pub(super) fn listing_name(name: &[u8]) -> Result<()> {
    component(name.strip_suffix(b"/").unwrap_or(name))
}
fn string<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8]> {
    let len = memchr::memchr(0, rest).ok_or_else(bad)?;
    let s = take(rest, len)?;
    take(rest, 1)?;
    Ok(s)
}
fn stat(rest: &mut &[u8]) -> Result<StatData> {
    Ok(StatData {
        ctime: Timestamp { sec: word(rest)?, nsec: word(rest)? },
        mtime: Timestamp { sec: word(rest)?, nsec: word(rest)? },
        dev: word(rest)?,
        ino: word(rest)?,
        uid: word(rest)?,
        gid: word(rest)?,
        size: word(rest)?,
    })
}
fn oid<H: HashKind>(rest: &mut &[u8]) -> Result<Id<H>> {
    Id::from_bytes(take(rest, H::LEN)?).ok_or_else(bad)
}

impl<H: HashKind> Index<H> {
    /// Lazily open the cache. The caller must check its identity, flags and
    /// exclude sources before trusting even a valid directory.
    pub fn untracked(&self) -> Result<Option<UntrackedCache<'_, H>>> {
        self.extension(b"UNTR").map(UntrackedCache::parse).transpose()
    }
}
impl<'a, H: HashKind> UntrackedCache<'a, H> {
    /// Immediate children ordered by name, without walking subtrees.
    pub fn children(&self, parent: usize) -> impl Iterator<Item = usize> + '_ {
        let start = self.edges.partition_point(|&(p, _, _)| p < parent);
        self.edges.iter().skip(start).take_while(move |e| e.0 == parent).map(|e| e.2)
    }
    pub fn child(&self, parent: usize, name: &[u8]) -> Option<usize> {
        let i = self.edges.binary_search_by(|&(p, n, _)| (p, n).cmp(&(parent, name))).ok()?;
        self.edges.get(i).map(|e| e.2)
    }
    pub(super) fn parse(mut rest: &'a [u8]) -> Result<Self> {
        let size = varint(&mut rest)?;
        let ident = take(&mut rest, size)?;
        let info = stat(&mut rest)?;
        let global = stat(&mut rest)?;
        let header = UntrackedHeader {
            ident,
            dir_flags: word(&mut rest)?,
            info_exclude: (info, oid(&mut rest)?),
            excludes_file: (global, oid(&mut rest)?),
            exclude_per_dir: string(&mut rest)?,
        };
        let count = varint(&mut rest)?;
        let mut cache = Self { header, directories: Vec::new(), edges: Vec::new() };
        if count == 0 {
            return if rest.is_empty() { Ok(cache) } else { Err(bad()) };
        }
        if count > rest.len() / 3 {
            return Err(bad());
        }
        let mut parents = Vec::<(usize, usize)>::new();
        for i in 0..count {
            let nr = varint(&mut rest)?;
            let children = varint(&mut rest)?;
            let name = string(&mut rest)?;
            if i != 0 {
                component(name)?;
                let (parent, left) = parents.last_mut().ok_or_else(bad)?;
                cache.edges.push((*parent, name, i));
                *left = left.checked_sub(1).ok_or_else(bad)?;
            } else if !name.is_empty() {
                return Err(bad());
            }
            if children != 0 {
                if children >= count - i || parents.len() >= 128 {
                    return Err(bad());
                }
                parents.push((i, children));
            } else {
                while parents.last().is_some_and(|&(_, left)| left == 0) {
                    parents.pop();
                }
            }
            let start = rest;
            for _ in 0..nr {
                listing_name(string(&mut rest)?)?;
            }
            let untracked = start.get(..start.len() - rest.len()).ok_or_else(bad)?;
            cache.directories.push(UntrackedDir {
                name,
                children,
                untracked,
                stat: None,
                check_only: false,
                ignore: None,
            });
        }
        if !parents.is_empty() {
            return Err(bad());
        }
        cache.edges.sort_unstable();
        if cache.edges.windows(2).any(|pair| matches!(pair,[(a,b,_),(c,d,_)] if a==c && b==d)) {
            return Err(bad());
        }
        let valid = bitmap::bitmap(&mut rest, count)?;
        let check = bitmap::bitmap(&mut rest, count)?;
        let hashes = bitmap::bitmap(&mut rest, count)?;
        for (i, d) in cache.directories.iter_mut().enumerate() {
            if bitmap::set(&valid, i) {
                d.stat = Some(stat(&mut rest)?);
                d.check_only = bitmap::set(&check, i);
            } else {
                d.clear();
            }
        }
        for (i, d) in cache.directories.iter_mut().enumerate() {
            if bitmap::set(&hashes, i) {
                d.ignore = Some(oid(&mut rest)?);
            }
        }
        if rest != [0] {
            return Err(bad());
        }
        Ok(cache)
    }
    // With collapsed untracked directories a change can affect every
    // ancestor, even if the path itself wasn't recorded in the cache.
    pub fn invalidate(&mut self, mut path: &[u8]) {
        const SHOW_OTHER_DIRECTORIES: u32 = 1 << 1;
        let mut pos = 0;
        while let Some(slash) = memchr::memchr(b'/', path) {
            if self.header.dir_flags & SHOW_OTHER_DIRECTORIES != 0
                && let Some(dir) = self.directories.get_mut(pos)
            {
                dir.clear();
            }
            let Some((name, tail)) = path.split_at_checked(slash) else { return };
            let Some(next) = self.child(pos, name) else { return };
            pos = next;
            let Some(next_path) = tail.get(1..) else { return };
            path = next_path;
        }
        if let Some(dir) = self.directories.get_mut(pos) {
            dir.clear();
        }
    }
}
