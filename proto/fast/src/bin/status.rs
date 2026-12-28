//! status MODE THREADS WORKTREE   MODE: bulk | stat
//! bulk: getattrlistbulk for each directory gives names and attributes in one step.
//! stat: lstat of each entry and readdir of each directory, as Git without its cache.
use proto::*;
use sha1::{Digest, Sha1};
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, sync::{atomic::{AtomicUsize, Ordering::Relaxed}, Mutex}, time::Instant};

struct Item { name: (u32, u32), st: Stat }
#[repr(C, align(8))] struct Buf([u8; 256 << 10]);
#[cfg(not(target_os = "macos"))]
fn list_bulk(_: libc::c_int, _: &mut Vec<u8>, _: &mut Vec<Item>, _: &mut Buf) { unimplemented!() }
#[cfg(target_os = "macos")]
fn list_bulk(dir: libc::c_int, names: &mut Vec<u8>, out: &mut Vec<Item>, buf: &mut Buf) {
    use libc::*;
    let mut a: attrlist = unsafe { std::mem::zeroed() };
    a.bitmapcount = ATTR_BIT_MAP_COUNT;
    a.commonattr = ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_MODTIME | ATTR_CMN_CHGTIME | ATTR_CMN_OWNERID | ATTR_CMN_GRPID | ATTR_CMN_ACCESSMASK | ATTR_CMN_FILEID;
    a.fileattr = ATTR_FILE_DATALENGTH;
    loop {
        let n = unsafe { getattrlistbulk(dir, (&raw mut a).cast(), buf.0.as_mut_ptr().cast(), buf.0.len(), 0) };
        assert!(n >= 0); if n == 0 { return }
        let mut p = 0;
        for _ in 0..n {
            let b = &buf.0[p..];
            let u = |i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().unwrap());
            let l = |i: usize| i64::from_ne_bytes(b[i..i + 8].try_into().unwrap());
            let ret_file = u(4 + 12);
            // length, returned set (20), name ref (8), objtype(4), mtime(16), ctime(16), uid, gid, mask, fileid(8), datalength(8)
            let (no, nl) = (24 + u(24) as usize, u(28) as usize - 1);
            let at = names.len() as u32; names.extend_from_slice(&b[no..no + nl]);
            let ty = match u(32) { 1 => 0o100000, 2 => 0o040000, 5 => 0o120000, _ => 0 };
            let st = Stat { mtime: (l(36), l(44)), ctime: (l(52), l(60)), uid: u(68), gid: u(72), mode: ty | (u(76) & 0o7777), ino: l(80) as u64, size: if ret_file != 0 { l(88) as u64 } else { 0 } };
            out.push(Item { name: (at, nl as u32), st });
            p += u(0) as usize;
        }
    }
}
fn list_stat(dir: libc::c_int, names: &mut Vec<u8>, out: &mut Vec<Item>) {
    unsafe {
        let d = libc::fdopendir(libc::dup(dir));
        loop {
            let e = libc::readdir(d); if e.is_null() { break }
            let c = std::ffi::CStr::from_ptr((*e).d_name.as_ptr()); let n = c.to_bytes();
            if n == b"." || n == b".." { continue }
            let mut s: libc::stat = std::mem::zeroed();
            assert_eq!(libc::fstatat(dir, c.as_ptr(), &mut s, libc::AT_SYMLINK_NOFOLLOW), 0);
            let at = names.len() as u32; names.extend_from_slice(n);
            out.push(Item { name: (at, n.len() as u32), st: (&s).into() });
        }
        libc::closedir(d);
    }
}
struct Ctx<'a> { ix: &'a Index, root: libc::c_int, bulk: bool, work: &'a Path }
enum Found { Untracked(Vec<u8>), Entry(usize, bool) }
/// Entries of the index in this directory: positions lo..hi share the prefix.
fn one(c: &Ctx, dir: Vec<u8>, lo: usize, hi: usize, todo: &mut Vec<(Vec<u8>, usize, usize)>, out: &mut Vec<Found>, buf: &mut Buf) {
    let p = CString::new(if dir.is_empty() { b".".to_vec() } else { dir[..dir.len() - 1].to_vec() }).unwrap();
    let fd = unsafe { libc::openat(c.root, p.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW) };
    if fd < 0 { return }
    let (mut names, mut it) = (vec![], vec![]);
    if c.bulk { list_bulk(fd, &mut names, &mut it, buf) } else { list_stat(fd, &mut names, &mut it) }
    unsafe { libc::close(fd) };
    let l = dir.len();
    for x in &it {
        let n = &names[x.name.0 as usize..(x.name.0 + x.name.1) as usize];
        if l == 0 && n == b".git" { continue }
        let isdir = x.st.mode & 0o170000 == 0o040000;
        // first entry with path >= name (or name/)
        let mut key = n.to_vec(); if isdir { key.push(b'/') }
        let (mut a, mut b) = (lo, hi);
        while a < b { let m = (a + b) / 2; if c.ix.e(m).path[l..] < key[..] { a = m + 1 } else { b = m } }
        if isdir {
            let mut e = a; let mut h = hi;
            while e < h { let m = (e + h) / 2; if c.ix.e(m).path[l..].starts_with(&key) { e = m + 1 } else { h = m } }
            let mut d = dir.clone(); d.extend_from_slice(&key);
            if e > a { todo.push((d, a, e)) } else { out.push(Found::Untracked(d)) }
        } else if a < hi && c.ix.e(a).path[l..] == key[..] {
            let e = c.ix.e(a);
            let racy = e.mtime() >= c.ix.mtime;
            let same = if e.same(&x.st) && !racy { true } else {
                let f = c.work.join(std::ffi::OsStr::from_bytes(e.path));
                let v = if e.mode() == 0o120000 { std::fs::read_link(f).unwrap().as_os_str().as_bytes().to_vec() } else { std::fs::read(f).unwrap() };
                let mut h = Sha1::new(); h.update(format!("blob {}\0", v.len())); h.update(&v);
                h.finalize()[..] == e.oid[..] && (e.mode() & 0o100 == x.st.mode & 0o100 || e.mode() == 0o120000)
            };
            out.push(Found::Entry(a, same));
        } else { let mut d = dir.clone(); d.extend_from_slice(n); out.push(Found::Untracked(d)) }
    }
}
/// Compare a tree with the index; equal subtrees are skipped by the tree cache in the index.
fn staged(r: &Repo, ix: &Index, tree: &Oid, pre: &[u8], lo: usize, hi: usize, out: &mut Vec<String>) {
    if ix.trees.get(pre).is_some_and(|t| t.0 >= 0 && t.1 == *tree) { return }
    let (_, d) = r.read(tree);
    let (mut i, mut k, l) = (0, lo, pre.len());
    let add = |k: usize, out: &mut Vec<String>| out.push(format!("A  {}", String::from_utf8_lossy(ix.e(k).path)));
    while i < d.len() {
        let z = i + d[i..].iter().position(|b| *b == 0).unwrap();
        let sp = i + d[i..].iter().position(|b| *b == b' ').unwrap();
        let mode = u32::from_str_radix(std::str::from_utf8(&d[i..sp]).unwrap(), 8).unwrap();
        let mut n = d[sp + 1..z].to_vec(); let o: &Oid = d[z + 1..z + 21].try_into().unwrap(); i = z + 21;
        if mode == 0o40000 { n.push(b'/') }
        while k < hi && ix.e(k).path[l..] < n[..] { add(k, out); k += 1 }
        let full = [pre, &n].concat();
        if mode == 0o40000 {
            let s = k; while k < hi && ix.e(k).path[l..].starts_with(&n) { k += 1 }
            staged(r, ix, o, &full, s, k, out)
        } else if k < hi && ix.e(k).path[l..] == n[..] {
            if ix.e(k).oid != o || ix.e(k).mode() != mode { out.push(format!("M  {}", String::from_utf8_lossy(&full))) }
            k += 1
        } else { out.push(format!("D  {}", String::from_utf8_lossy(&full))) }
    }
    while k < hi { add(k, out); k += 1 }
}
/// First position whose path is not below KEY.
fn lower(ix: &Index, key: &[u8]) -> usize { let (mut a, mut b) = (0, ix.at.len()); while a < b { let m = (a + b) / 2; if ix.e(m).path < key { a = m + 1 } else { b = m } } a }
fn below(ix: &Index, dir: &[u8]) -> std::ops::Range<usize> { let a = lower(ix, dir); let mut b = ix.at.len(); let mut l = a; while l < b { let m = (l + b) / 2; if ix.e(m).path.starts_with(dir) { l = m + 1 } else { b = m } } a..b }
fn os(p: &[u8]) -> &std::ffi::OsStr { std::ffi::OsStr::from_bytes(p) }
fn plain(root: libc::c_int, p: &[u8]) -> Option<Stat> { let c = CString::new(if p.is_empty() { b"." } else { p }).ok()?; let mut s: libc::stat = unsafe { std::mem::zeroed() }; (unsafe { libc::fstatat(root, c.as_ptr(), &mut s, libc::AT_SYMLINK_NOFOLLOW) } == 0).then(|| (&s).into()) }
/// As lstat, but nothing is found behind a symlink in the middle of the path. Only called for few paths, or once for each directory.
fn lstat(root: libc::c_int, p: &[u8]) -> Option<Stat> {
    thread_local! { static LAST: std::cell::RefCell<(Vec<u8>, bool)> = Default::default(); }
    if let Some(z) = p.iter().rposition(|b| *b == b'/') { let d = &p[..z];
        let real = LAST.with_borrow_mut(|l| { if l.0 != d { let r = (1..=z).filter(|i| p[*i] == b'/').all(|i| plain(root, &p[..i]).is_some_and(|s| s.mode & 0o170000 == 0o040000)); *l = (d.to_vec(), r) } l.1 }); if !real { return None } }
    plain(root, p)
}
/// Files and directories of the index that differ from P at most in the case of ASCII letters: (path, is a directory).
fn alike(ix: &Index, p: &[u8]) -> Vec<(Vec<u8>, bool)> {
    let mut at: Vec<Vec<u8>> = vec![vec![]]; let n = p.split(|b| *b == b'/').count(); let mut out = vec![];
    for (i, part) in p.split(|b| *b == b'/').enumerate() { let mut next = vec![];
        for d in &at { let r = below(ix, d);
            // the usual case first: the very same name, and no search for others if letters have no case
            let mut k = r.start; while k < r.end { let q = &ix.e(k).path[d.len()..]; let z = q.iter().position(|b| *b == b'/'); let name = &q[..z.unwrap_or(q.len())];
                let full = [&d[..], name].concat();
                if name.eq_ignore_ascii_case(part) { if z.is_some() { next.push([&full[..], b"/"].concat()) } if i + 1 == n { out.push((full.clone(), z.is_some())) } }
                k = if z.is_some() { below(ix, &[&full[..], b"/"].concat()).end } else { k + 1 } } }
        at = next; if at.is_empty() { break } }
    out
}
/// Is there something that may not be looked at?
fn denied(root: libc::c_int, p: &[u8]) -> bool { for i in (0..=p.len()).filter(|i| *i == p.len() || p[*i] == b'/') { match plain(root, &p[..i]) { Some(s) if i < p.len() && s.mode & 0o170000 != 0o040000 => return false, None => return std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES), _ => {} } } false }
struct Tree<'a> { ix: &'a Index, work: &'a Path, rules: std::cell::RefCell<proto::ignore::Rules>, case: bool }
impl Tree<'_> {
    fn dir(&self, d: &[u8]) -> bool { d.is_empty() || !below(self.ix, d).is_empty() || self.case && alike(self.ix, &d[..d.len() - 1]).iter().any(|a| a.1) }
    fn file(&self, p: &[u8]) -> bool { let k = lower(self.ix, p); k < self.ix.at.len() && self.ix.e(k).path == p || self.case && alike(self.ix, p).iter().any(|a| !a.1) }
    fn ignored(&self, p: &[u8], dir: bool) -> bool { self.rules.borrow_mut().ignored(self.work, p, dir) }
    /// The name that status shows for something that is not tracked: the highest directory without tracked files.
    fn top(&self, p: &[u8]) -> Vec<u8> { for (i, b) in p.iter().enumerate() { if *b == b'/' && !self.dir(&p[..=i]) { return p[..=i].to_vec() } } p.to_vec() }
    fn list(&self, d: &[u8]) -> Vec<(Vec<u8>, bool)> { std::fs::read_dir(self.work.join(os(d))).into_iter().flatten().flatten().map(|e| ([d, &proto::ignore::composed(e.file_name().as_bytes())].concat(), e.file_type().is_ok_and(|t| t.is_dir()))).collect() }
    /// Is there a file that Git would show if DIR, which has nothing tracked, were added?
    fn shown(&self, dir: &[u8]) -> bool { if self.ignored(&dir[..dir.len() - 1], true) { return false } let l = self.list(dir);
        l.iter().any(|(p, d)| !*d && !self.ignored(p, false)) || l.iter().any(|(p, d)| *d && self.shown(&[p, &b"/"[..]].concat())) }
    /// Everything that is not tracked below DIR, which is empty or ends with a slash.
    fn untracked(&self, dir: &[u8], out: &mut Vec<Vec<u8>>) {
        if !dir.is_empty() { let t = self.top(dir); if t.ends_with(b"/") && !self.dir(&t) { if self.shown(&t) { out.push(t) } return } if self.ignored(&dir[..dir.len() - 1], true) { return } }
        for (mut p, d) in self.list(dir) { if dir.is_empty() && p == b".git" { continue }
            if d { let k = lower(self.ix, &p); if k < self.ix.at.len() && self.ix.e(k).path == p && self.ix.e(k).mode() == 0o160000 { continue } p.push(b'/'); self.untracked(&p, out) }
            else if !self.file(&p) && !self.ignored(&p, false) { out.push(p) } }
    }
}
/// Is the file the one of the entry? Reads it if the times do not tell.
fn clean(ix: &Index, k: usize, root: libc::c_int, work: &Path) -> bool {
    let e = ix.e(k); let Some(s) = lstat(root, e.path) else { return denied(root, e.path) };
    if e.mode() == 0o160000 { return true } if e.same(&s) && e.mtime() < ix.mtime { return true }
    let f = work.join(os(e.path)); let v = match s.mode & 0o170000 { 0o120000 => std::fs::read_link(f).map(|l| l.as_os_str().as_bytes().to_vec()), 0o100000 => std::fs::read(f), _ => return false }; let Ok(v) = v else { return false };
    let mut h = Sha1::new(); h.update(format!("blob {}\0", v.len())); h.update(&v); h.finalize()[..] == e.oid[..] && e.mode() & 0o170000 == s.mode & 0o170000 && (e.mode() & 0o170000 == 0o120000 || e.mode() & 0o100 == s.mode & 0o100)
}
/// Ask the watcher, look only at what it names, at what was not clean before, and at what is new in the index.
fn watched(ix: &Index, r: &Repo, work: &Path, root: libc::c_int, th: usize, say: bool) -> Vec<Found> {
    use std::{collections::BTreeSet, io::{Read, Write}, os::unix::net::UnixStream};
    let t = Instant::now(); let git = std::fs::canonicalize(&r.git).unwrap(); let work = std::fs::canonicalize(work).unwrap(); let (seen, copy) = (git.join("ori-seen"), git.join("ori-seen-index"));
    // the last answer: life, moment, checksum of the index it belongs to, then paths that were not clean
    let old: Vec<Vec<u8>> = std::fs::read(&seen).map(|b| b.split(|c| *c == 0).map(|p| p.to_vec()).collect()).unwrap_or_default();
    let common = std::fs::canonicalize(&r.common).unwrap(); let (rules, sign) = proto::ignore::Rules::new(&common);
    let tree = Tree { ix, work: &work, rules: rules.into(), case: cfg!(target_os = "macos") };
    let id = &ix.d[ix.d.len() - 20..]; let hx = |b: &[u8]| -> Vec<u8> { b.iter().flat_map(|c| format!("{c:02x}").into_bytes()).collect() }; let id = [hx(id), b"-".to_vec(), sign.into_bytes()].concat(); let half = |b: &[u8]| b[..40.min(b.len())].to_vec();
    let z = b"0".to_vec(); let (life, at) = if old.len() > 3 { (&old[0], &old[1]) } else { (&z, &z) };
    let ask = || -> std::io::Result<Vec<u8>> { let mut s = UnixStream::connect(std::env::var("ORI_SOCK").unwrap())?; let mut q = work.as_os_str().as_bytes().to_vec(); q.push(0); q.extend(git.as_os_str().as_bytes()); q.push(0); q.extend(life); q.push(0); q.extend(at); q.push(0); s.write_all(&q)?; let mut b = vec![]; s.read_to_end(&mut b)?; Ok(b) };
    let ans = ask().unwrap_or_default(); let t1 = t.elapsed(); let f: Vec<&[u8]> = ans.split(|c| *c == 0).collect();
    let mut look: BTreeSet<Vec<u8>> = BTreeSet::new(); let mut full = f[0] != b"some" || old.len() > 3 && old[2].get(40..) != id.get(40..); let same = old.len() > 3 && old[2] == id;
    if !full { for p in f[3..f.len() - 1].iter().skip(std::env::var_os("ORI_BREAK_SKIP").is_some() as usize) { look.insert(p.to_vec()); } for p in &old[3..old.len() - 1] { look.insert(p.clone()); }
        if !same { let c = copy.exists().then(|| Index::open(&copy)).filter(|c| hx(&c.d[c.d.len() - 20..]) == half(&old[2]));
            if let Some(o) = c { let (mut i, mut j) = (0, 0); while i < o.at.len() || j < ix.at.len() {
                let c = if i == o.at.len() { std::cmp::Ordering::Greater } else if j == ix.at.len() { std::cmp::Ordering::Less } else { let (a, b) = (o.e(i), ix.e(j)); if a.raw() == b.raw() && a.path == b.path { i += 1; j += 1; continue } a.path.cmp(b.path) };
                if c.is_le() { look.insert(o.e(i).path.to_vec()); i += 1 } if c.is_ge() { look.insert(ix.e(j).path.to_vec()); j += 1 } } } else { full = true } } }
    let n = ix.at.len(); let mut ok = vec![true; n]; let mut un = vec![];
    if full {
        let next = AtomicUsize::new(0); let bad = Mutex::new(vec![]);
        std::thread::scope(|s| for _ in 0..th { s.spawn(|| loop { let i = next.fetch_add(256, Relaxed); if i >= n { break } for k in i..(i + 256).min(n) { if !clean(ix, k, root, &work) { bad.lock().unwrap().push(k) } } }); });
        for k in bad.into_inner().unwrap() { ok[k] = false } tree.untracked(b"", &mut un);
    } else { let mut done = vec![false; if look.is_empty() { 0 } else { n }]; let mut check = |k: usize, ok: &mut Vec<bool>| if !done[k] { done[k] = true; ok[k] = clean(ix, k, root, &work) };
        for p in &look {
            let p = &proto::ignore::composed(p.strip_suffix(b"/").unwrap_or(p))[..]; let s = lstat(root, p); let isdir = s.is_some_and(|s| s.mode & 0o170000 == 0o040000);
            let k = lower(ix, p); if k < n && ix.e(k).path == p { check(k, &mut ok) }
            let mut d = p.to_vec(); if !d.is_empty() { d.push(b'/') }
            // a directory that came, went, was renamed or replaced is named alone
            for k in below(ix, &d) { check(k, &mut ok) }
            // the index may have several names for this one file
            if tree.case { for (q, dir) in alike(ix, p) { if dir { for k in below(ix, &[&q[..], b"/"].concat()) { check(k, &mut ok) } } else { check(lower(ix, &q), &mut ok) } } }
            let up = p.iter().rposition(|b| *b == b'/').map_or(0, |z| z + 1); let real = up == 0 || lstat(root, &p[..up - 1]).is_some_and(|s| s.mode & 0o170000 == 0o040000);
            if isdir { tree.untracked(&d, &mut un) }
            // other rules, or a change of the index: what is beside it may have to be shown now
            if real && (s.is_none() && denied(root, p) || !same || p[up..].eq_ignore_ascii_case(b".gitignore")) { tree.untracked(&p[..up], &mut un) }
            else if s.is_some() && !isdir && !tree.file(p) { let t = tree.top(p); if t.ends_with(b"/") { if tree.shown(&t) { un.push(t) } } else if !tree.ignored(p, false) { un.push(t) } }
        } }
    // events and the index may have the name in other letters than the directory
    #[cfg(target_os = "macos")]
    for p in &mut un { let dir = p.last() == Some(&b'/'); let c = CString::new(work.join(os(p.strip_suffix(b"/").unwrap_or(p))).as_os_str().as_bytes()).unwrap(); let mut b = [0u8; 4096];
        // the full path as it is on the disk, without opening the file: length, offset and size of the name, name
        let ok = unsafe { let mut a: libc::attrlist = std::mem::zeroed(); a.bitmapcount = libc::ATTR_BIT_MAP_COUNT; a.commonattr = 0x0800_0000; libc::getattrlist(c.as_ptr(), (&raw mut a).cast(), b.as_mut_ptr().cast(), 4096, 1) == 0 };
        if ok { let at = 4 + u32::from_ne_bytes(b[4..8].try_into().unwrap()) as usize; b.copy_within(at.., 0) }
        if ok { let q = &b[..b.iter().position(|c| *c == 0).unwrap()]; if let Some(q) = q.strip_prefix(work.as_os_str().as_bytes()) { *p = proto::ignore::composed(&q[1..]); if dir { p.push(b'/') } } } }
    un.sort(); un.dedup();
    // what a directory that cannot be listed has inside is known from the events, but Git cannot see it
    let mut open = std::collections::HashMap::new();
    un.retain(|p| (0..p.len()).filter(|i| *i == 0 || p[*i] == b'/' && i + 1 < p.len()).all(|i| *open.entry(p[..i].to_vec()).or_insert_with(|| { let c = CString::new(if i == 0 { b"." } else { &p[..i] }).unwrap(); unsafe { libc::faccessat(root, c.as_ptr(), libc::R_OK, 0) == 0 } })));
    // Git does not show a directory that has taken the place of a tracked file
    un.retain(|p| p.strip_suffix(b"/").is_none_or(|q| { let k = lower(ix, q); !(k < n && ix.e(k).path == q) }));
    if f.len() > 2 && (full || !same || f.len() > 4 || !look.is_empty()) {
        let mut b = [f[1], f[2], &id].join(&0); b.push(0); for k in 0..n { if !ok[k] || !look.is_empty() && denied(root, ix.e(k).path) && false { b.extend(ix.e(k).path); b.push(0) } } for p in &un { b.extend(p); b.push(0) }
        let put = |to: &Path, w: &dyn Fn(&Path)| { let t = to.with_extension(format!("{}", std::process::id())); w(&t); std::fs::rename(&t, to).unwrap() };
        if !same { put(&copy, &|t| std::fs::write(t, &ix.d[..]).unwrap()) } put(&seen, &|t| std::fs::write(t, &b).unwrap());
    }
    if say { eprintln!("asked {t1:?} full {full} looked at {} all {:?}", look.len(), t.elapsed()) }
    let mut out: Vec<Found> = ok.iter().enumerate().map(|(k, c)| Found::Entry(k, *c)).collect();
    out.extend(un.into_iter().map(Found::Untracked)); out
}
/// lstat of every entry and directory by io_uring, DEPTH at a time, from one thread.
#[cfg(target_os = "linux")]
fn uring(ix: &Index, root: libc::c_int, depth: usize) -> Vec<Found> {
    use io_uring::{opcode, types, IoUring};
    let n = ix.at.len(); let mut names: Vec<Vec<u8>> = (0..n).map(|k| [ix.e(k).path, b"\0"].concat()).collect();
    let mut dirs: Vec<&[u8]> = (0..n).filter_map(|k| { let p = ix.e(k).path; p.iter().rposition(|b| *b == b'/').map(|z| &p[..z]) }).collect(); dirs.sort(); dirs.dedup();
    names.extend(dirs.iter().map(|d| [d, &b"\0"[..]].concat()));
    let mut ring = IoUring::new(depth as u32).unwrap(); let mut st: Vec<libc::statx> = vec![unsafe { std::mem::zeroed() }; depth]; let mut out = Vec::with_capacity(n);
    for (b, chunk) in names.chunks(depth).enumerate() {
        for (i, p) in chunk.iter().enumerate() {
            let e = opcode::Statx::new(types::Fd(root), p.as_ptr().cast(), (&raw mut st[i]).cast()).flags(libc::AT_SYMLINK_NOFOLLOW).mask(libc::STATX_BASIC_STATS).build().user_data(i as u64);
            unsafe { ring.submission().push(&e).unwrap() }
        }
        ring.submit_and_wait(chunk.len()).unwrap();
        let done: Vec<_> = ring.completion().map(|c| (c.user_data() as usize, c.result())).collect(); assert_eq!(done.len(), chunk.len());
        for (i, r) in done { let k = b * depth + i; if k < n && r == 0 {
            let s = &st[i]; let e = ix.e(k);
            let s = Stat { ctime: (s.stx_ctime.tv_sec, s.stx_ctime.tv_nsec as i64), mtime: (s.stx_mtime.tv_sec, s.stx_mtime.tv_nsec as i64), ino: s.stx_ino, mode: s.stx_mode as u32, uid: s.stx_uid, gid: s.stx_gid, size: s.stx_size };
            out.push(Found::Entry(k, e.mode() == 0o160000 || e.same(&s) && e.mtime() < ix.mtime)) } }
    }
    out
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a[1] != "many" { return print!("{}", answer(&a)) }
    // many THREADS DIR...: branch, HEAD, last commits and status of several worktrees from one process
    let (th, dirs) = (a[2].parse::<usize>().unwrap(), &a[3..]); let next = AtomicUsize::new(0); let out = Mutex::new(vec![String::new(); dirs.len()]);
    std::thread::scope(|s| for _ in 0..th.min(dirs.len()) { s.spawn(|| loop { let i = next.fetch_add(1, Relaxed); let Some(d) = dirs.get(i) else { break };
        let r = Repo::open(Path::new(d)); let h = std::fs::read_to_string(r.git.join("HEAD")).unwrap(); let mut o = format!("worktree {d}\nbranch {}\n", h.trim().strip_prefix("ref: refs/heads/").unwrap_or("(none)"));
        let mut c = Some(r.head()); for _ in 0..10 { let Some(x) = c else { break }; let b = r.read(&x).1; let t = String::from_utf8_lossy(&b); let (hd, msg) = t.split_once("\n\n").unwrap_or((&t, "")); o += &format!("commit {} {}\n", x.iter().map(|b| format!("{b:02x}")).collect::<String>(), msg.lines().next().unwrap_or("")); c = hd.lines().find_map(|l| l.strip_prefix("parent ")).and_then(|p| hex(p.as_bytes())) }
        o += &answer(&["".into(), "watch".into(), "1".into(), d.clone()]); out.lock().unwrap()[i] = o; }); });
    for o in out.into_inner().unwrap() { print!("{o}") }
}
fn answer(a: &[String]) -> String {
    let (bulk, th, work) = (a[1] == "bulk", a[2].parse::<usize>().unwrap(), Path::new(&a[3]));
    let t0 = Instant::now();
    let r = Repo::open(work);
    let ix = Index::open(&r.git.join("index"));
    let t1 = t0.elapsed();
    let c = r.read(&r.head()).1;
    let tree = hex(&c[5..]).unwrap();
    let mut st = vec![];
    staged(&r, &ix, &tree, b"", 0, ix.at.len(), &mut st);
    let t2 = t0.elapsed();
    let root = CString::new(work.as_os_str().as_bytes()).unwrap();
    let root = unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    let cx = Ctx { ix: &ix, root, bulk, work };
    let mut out = vec![];
    let mut buf: Box<Buf> = unsafe { Box::new_uninit().assume_init() };
    let mut todo = vec![(vec![], 0, ix.at.len())];
    if a[1] == "watch" { out = watched(&ix, &r, work, root, th, a.len() > 4);
    } else if a[1] == "none" {
        // As if a watcher had said that nothing changed.
        out = (0..ix.at.len()).map(|k| Found::Entry(k, true)).collect();
    } else if a[1] == "uring" {
        #[cfg(target_os = "linux")] { out = uring(&ix, root, th); }
    } else if a[1] == "cached" {
        // What a valid untracked cache leaves to do: lstat of every entry and of every directory.
        let mut dirs: Vec<&[u8]> = vec![]; 
        for k in 0..ix.at.len() { let p = ix.e(k).path; if let Some(z) = p.iter().rposition(|b| *b == b'/') { if dirs.last() != Some(&&p[..z]) { dirs.push(&p[..z]) } } }
        dirs.sort(); dirs.dedup();
        let n = ix.at.len(); let next = AtomicUsize::new(0); let all = Mutex::new(vec![]);
        let run = || { let mut o = vec![]; let mut c = vec![]; loop {
            let i = next.fetch_add(256, Relaxed); if i >= n + dirs.len() { break }
            for k in i..(i + 256).min(n + dirs.len()) {
                let p = if k < n { ix.e(k).path } else { dirs[k - n] };
                c.clear(); c.extend_from_slice(p); c.push(0);
                let mut s: libc::stat = unsafe { std::mem::zeroed() };
                let r = unsafe { libc::fstatat(root, c.as_ptr().cast(), &mut s, libc::AT_SYMLINK_NOFOLLOW) };
                if k < n && r == 0 { let e = ix.e(k); o.push(Found::Entry(k, e.mode() == 0o160000 || e.same(&(&s).into()) && e.mtime() < ix.mtime)) }
            } } all.lock().unwrap().append(&mut o); };
        if th == 1 { run() } else { std::thread::scope(|s| for _ in 0..th { s.spawn(run); }) }
        out = all.into_inner().unwrap();
    } else if th == 1 { while let Some((d, a, b)) = todo.pop() { one(&cx, d, a, b, &mut todo, &mut out, &mut buf) } }
    else {
        let q = Mutex::new(todo); let left = AtomicUsize::new(1); let all = Mutex::new(vec![]);
        std::thread::scope(|s| for _ in 0..th { s.spawn(|| {
            let mut buf: Box<Buf> = unsafe { Box::new_uninit().assume_init() };
            let (mut mine, mut out) = (vec![], vec![]);
            while left.load(Relaxed) > 0 {
                let Some((d, a, b)) = q.lock().unwrap().pop() else { std::thread::yield_now(); continue };
                one(&cx, d, a, b, &mut mine, &mut out, &mut buf);
                left.fetch_add(mine.len(), Relaxed);
                q.lock().unwrap().append(&mut mine);
                left.fetch_sub(1, Relaxed);
            }
            all.lock().unwrap().append(&mut out);
        }); });
        out = all.into_inner().unwrap();
    }
    let t3 = t0.elapsed();
    let mut seen = vec![false; ix.at.len()]; let mut un = vec![];
    for f in out { match f { Found::Entry(k, same) => { seen[k] = same || lstat(root, ix.e(k).path).is_some_and(|s| s.mode & 0o170000 != 0o040000); if !same && seen[k] { st.push(format!(" M {}", String::from_utf8_lossy(ix.e(k).path))) } } Found::Untracked(p) => un.push(format!("?? {}", String::from_utf8_lossy(&p))) } }
    for (k, s) in seen.iter().enumerate() { if !s { st.push(format!(" D {}", String::from_utf8_lossy(ix.e(k).path))) } }
    st.sort_by(|a, b| a[3..].cmp(&b[3..])); un.sort();
    let text: String = st.iter().chain(&un).flat_map(|l| [l.as_str(), "\n"]).collect();
    if a.len() > 4 { eprintln!("index {t1:?} head {t2:?} scan {t3:?} all {:?}", t0.elapsed()) }
    text
}
