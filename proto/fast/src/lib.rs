//! Prototype for measuring only: SHA-1, index v2/v3, regular files and symlinks.
use std::{collections::HashMap, fs, io::Read, path::{Path, PathBuf}};
pub mod ctype;
pub mod ignore;
pub mod journal;
pub mod splice;
pub mod wildmatch;
pub type Oid = [u8; 20];
pub fn hex(s: &[u8]) -> Option<Oid> {
    let mut o = [0; 20];
    if s.len() < 40 { return None }
    for i in 0..20 { o[i] = u8::from_str_radix(std::str::from_utf8(&s[2 * i..2 * i + 2]).ok()?, 16).ok()? }
    Some(o)
}
pub fn be32(b: &[u8]) -> u32 { u32::from_be_bytes(b[..4].try_into().unwrap()) }
pub fn map(p: &Path) -> std::io::Result<memmap2::Mmap> { unsafe { memmap2::Mmap::map(&fs::File::open(p)?) } }

pub struct Pack { pub idx: memmap2::Mmap, pub path: PathBuf, pub pack: std::sync::OnceLock<memmap2::Mmap> }
pub struct Repo { pub git: PathBuf, pub common: PathBuf, dirs: Vec<PathBuf>, packs: std::sync::OnceLock<Vec<Pack>> }
impl Repo {
    pub fn open(work: &Path) -> Repo {
        let dot = work.join(".git");
        let git = match fs::read_to_string(&dot) {
            Ok(s) => PathBuf::from(s.trim().strip_prefix("gitdir: ").unwrap()),
            Err(_) => dot,
        };
        let common = match fs::read_to_string(git.join("commondir")) { Ok(s) => git.join(s.trim()), Err(_) => git.clone() };
        let mut dirs = vec![common.join("objects")];
        if let Ok(a) = fs::read_to_string(common.join("objects/info/alternates")) { dirs.extend(a.lines().map(PathBuf::from)) }
        Repo { git, common, dirs, packs: Default::default() }
    }
    pub fn head(&self) -> Oid {
        let h = fs::read(self.git.join("HEAD")).unwrap();
        let Some(r) = h.strip_prefix(b"ref: ") else { return hex(&h).unwrap() };
        let r = std::str::from_utf8(r).unwrap().trim();
        if let Ok(v) = fs::read(self.common.join(r)) { return hex(&v).unwrap() }
        let p = fs::read_to_string(self.common.join("packed-refs")).unwrap();
        hex(p.lines().find(|l| l.ends_with(r)).unwrap().as_bytes()).unwrap()
    }
    fn packs(&self) -> &[Pack] {
        self.packs.get_or_init(|| {
            let mut v = vec![];
            for d in &self.dirs {
                for e in fs::read_dir(d.join("pack")).into_iter().flatten().flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "idx") { v.push(Pack { idx: map(&p).unwrap(), path: p.with_extension("pack"), pack: Default::default() }) }
                }
            }
            v
        })
    }
    pub fn read(&self, o: &Oid) -> (u8, Vec<u8>) {
        for p in self.packs() { if let Some(off) = p.find(o) { return self.at(p, off) } }
        let h: String = o.iter().map(|b| format!("{b:02x}")).collect();
        for d in &self.dirs {
            if let Ok(z) = fs::read(d.join(&h[..2]).join(&h[2..])) {
                let mut v = vec![];
                flate2::read::ZlibDecoder::new(&z[..]).read_to_end(&mut v).unwrap();
                let n = v.iter().position(|b| *b == 0).unwrap();
                let t = match &v[..3] { b"com" => 1, b"tre" => 2, b"blo" => 3, _ => 4 };
                return (t, v.split_off(n + 1));
            }
        }
        panic!("no object {h}")
    }
    fn at(&self, p: &Pack, off: usize) -> (u8, Vec<u8>) {
        let d = p.pack.get_or_init(|| map(&p.path).unwrap());
        let (t, n, mut i) = header(&d[off..]);
        i += off;
        let base = match t {
            6 => { let (r, k) = ofs(&d[i..]); i += k; Some(self.at(p, off - r)) }
            7 => { let o: Oid = d[i..i + 20].try_into().unwrap(); i += 20; Some(self.read(&o)) }
            _ => None,
        };
        let mut v = Vec::with_capacity(n);
        flate2::read::ZlibDecoder::new(&d[i..]).take(n as u64).read_to_end(&mut v).unwrap();
        match base { None => (t, v), Some((t, b)) => (t, delta(&b, &v)) }
    }
}
impl Pack {
    fn find(&self, o: &Oid) -> Option<usize> {
        let d = &self.idx[..];
        let f = |i: usize| be32(&d[8 + 4 * i..]) as usize;
        let n = f(255);
        let (mut a, mut b) = (if o[0] == 0 { 0 } else { f(o[0] as usize - 1) }, f(o[0] as usize));
        while a < b {
            let m = (a + b) / 2;
            match d[1032 + 20 * m..1052 + 20 * m].cmp(&o[..]) {
                std::cmp::Ordering::Less => a = m + 1,
                std::cmp::Ordering::Greater => b = m,
                _ => {
                    let x = be32(&d[1032 + 24 * n + 4 * m..]);
                    if x >> 31 == 0 { return Some(x as usize) }
                    let k = 1032 + 28 * n + 8 * (x & 0x7fffffff) as usize;
                    return Some(u64::from_be_bytes(d[k..k + 8].try_into().unwrap()) as usize);
                }
            }
        }
        None
    }
}
pub fn header(d: &[u8]) -> (u8, usize, usize) {
    let (t, mut n, mut s, mut i) = (d[0] >> 4 & 7, (d[0] & 15) as usize, 4, 1);
    if d[0] & 128 != 0 { loop { let c = d[i]; i += 1; n |= ((c & 127) as usize) << s; s += 7; if c & 128 == 0 { break } } }
    (t, n, i)
}
pub fn ofs(d: &[u8]) -> (usize, usize) {
    let (mut r, mut i) = ((d[0] & 127) as usize, 1);
    while d[i - 1] & 128 != 0 { r = (r + 1) << 7 | (d[i] & 127) as usize; i += 1 }
    (r, i)
}
pub fn delta(b: &[u8], d: &[u8]) -> Vec<u8> {
    let mut i = 0;
    let mut var = || { let (mut n, mut s) = (0usize, 0); loop { let c = d[i]; i += 1; n |= ((c & 127) as usize) << s; s += 7; if c & 128 == 0 { return (n, i) } } };
    let (bn, _) = var();
    assert_eq!(bn, b.len());
    let (n, mut i) = var();
    let mut o = Vec::with_capacity(n);
    while i < d.len() {
        let c = d[i]; i += 1;
        if c & 128 != 0 {
            let (mut p, mut z) = (0usize, 0usize);
            for k in 0..4 { if c >> k & 1 != 0 { p |= (d[i] as usize) << (8 * k); i += 1 } }
            for k in 0..3 { if c >> (4 + k) & 1 != 0 { z |= (d[i] as usize) << (8 * k); i += 1 } }
            if z == 0 { z = 0x10000 }
            o.extend_from_slice(&b[p..p + z]);
        } else { o.extend_from_slice(&d[i..i + c as usize]); i += c as usize }
    }
    assert_eq!(o.len(), n);
    o
}

/// The index as it is in the file. Only offsets of the entries are computed.
pub struct Index { pub d: memmap2::Mmap, pub at: Vec<u32>, pub mtime: (i64, i64), pub trees: HashMap<Vec<u8>, (i64, Oid)>, pub root: Option<Oid> }
impl Index {
    pub fn open(p: &Path) -> Index {
        use std::os::unix::fs::MetadataExt;
        let f = fs::File::open(p).unwrap();
        let m = f.metadata().unwrap();
        let d = unsafe { memmap2::Mmap::map(&f).unwrap() };
        assert!(&d[..4] == b"DIRC" && be32(&d[4..]) < 4);
        let n = be32(&d[8..]) as usize;
        let mut at = Vec::with_capacity(n);
        let mut i = 12;
        for _ in 0..n {
            at.push(i as u32);
            let fl = u16::from_be_bytes([d[i + 60], d[i + 61]]);
            let h = if fl & 0x4000 != 0 { 64 } else { 62 };
            let l = match (fl & 0xfff) as usize { 0xfff => d[i + h..].iter().position(|b| *b == 0).unwrap(), l => l };
            i += (h + l + 8) & !7;
        }
        let (mut trees, mut root) = (HashMap::new(), None);
        while i + 28 <= d.len() {
            let l = be32(&d[i + 4..]) as usize;
            if &d[i..i + 4] == b"TREE" { let mut x = &d[i + 8..i + 8 + l]; cache_tree(&mut x, vec![], &mut trees); root = trees.get(&vec![]).filter(|t| t.0 >= 0).map(|t| t.1) }
            i += 8 + l;
        }
        Index { d, at, mtime: (m.mtime(), m.mtime_nsec()), trees, root }
    }
    pub fn e(&self, k: usize) -> Entry<'_> {
        let i = self.at[k] as usize; let d = &self.d[i..];
        let fl = u16::from_be_bytes([d[60], d[61]]);
        let h = if fl & 0x4000 != 0 { 64 } else { 62 };
        let l = match (fl & 0xfff) as usize { 0xfff => d[h..].iter().position(|b| *b == 0).unwrap(), l => l };
        Entry { s: &d[..62], oid: d[40..60].try_into().unwrap(), flags: fl, path: &d[h..h + l] }
    }
}
pub struct Entry<'a> { s: &'a [u8], pub oid: &'a Oid, pub flags: u16, pub path: &'a [u8] }
impl Entry<'_> {
    pub fn raw(&self) -> &[u8] { &self.s[..] }
    pub fn mode(&self) -> u32 { be32(&self.s[24..]) }
    pub fn mtime(&self) -> (i64, i64) { (be32(&self.s[8..]) as i64, be32(&self.s[12..]) as i64) }
    pub fn same(&self, s: &Stat) -> bool {
        let f = |i: usize| be32(&self.s[4 * i..]);
        f(0) == s.ctime.0 as u32 && f(1) == s.ctime.1 as u32 && f(2) == s.mtime.0 as u32 && f(3) == s.mtime.1 as u32
            && f(5) == s.ino as u32 && f(7) == s.uid && f(8) == s.gid && f(9) == s.size as u32
            && (f(6) & 0o170000 == s.mode & 0o170000) && (f(6) & 0o170000 != 0o100000 || (f(6) ^ s.mode) & 0o100 == 0)
    }
}
#[derive(Clone, Copy, Default)]
pub struct Stat { pub ctime: (i64, i64), pub mtime: (i64, i64), pub ino: u64, pub mode: u32, pub uid: u32, pub gid: u32, pub size: u64 }
impl From<&libc::stat> for Stat {
    fn from(s: &libc::stat) -> Stat { Stat { ctime: (s.st_ctime, s.st_ctime_nsec), mtime: (s.st_mtime, s.st_mtime_nsec), ino: s.st_ino, mode: s.st_mode as u32, uid: s.st_uid, gid: s.st_gid, size: s.st_size as u64 } }
}
fn cache_tree(d: &mut &[u8], path: Vec<u8>, out: &mut HashMap<Vec<u8>, (i64, Oid)>) {
    let z = d.iter().position(|b| *b == 0).unwrap();
    let mut p = path; if !d[..z].is_empty() { p.extend_from_slice(&d[..z]); p.push(b'/') }
    *d = &d[z + 1..];
    let nl = d.iter().position(|b| *b == b'\n').unwrap();
    let mut it = std::str::from_utf8(&d[..nl]).unwrap().split(' ').map(|x| x.parse::<i64>().unwrap());
    let (n, sub) = (it.next().unwrap(), it.next().unwrap());
    *d = &d[nl + 1..];
    let mut o = [0; 20];
    if n >= 0 { o = d[..20].try_into().unwrap(); *d = &d[20..] }
    out.insert(p.clone(), (n, o));
    for _ in 0..sub { cache_tree(d, p.clone(), out) }
}
