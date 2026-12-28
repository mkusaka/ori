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
    if a[1] == "none" {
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
    for f in out { match f { Found::Entry(k, same) => { seen[k] = true; if !same { st.push(format!(" M {}", String::from_utf8_lossy(ix.e(k).path))) } } Found::Untracked(p) => un.push(format!("?? {}", String::from_utf8_lossy(&p))) } }
    for (k, s) in seen.iter().enumerate() { if !s { st.push(format!(" D {}", String::from_utf8_lossy(ix.e(k).path))) } }
    st.sort_by(|a, b| a[3..].cmp(&b[3..])); un.sort();
    for l in st.iter().chain(&un) { println!("{l}") }
    if a.len() > 4 { eprintln!("index {t1:?} head {t2:?} scan {t3:?} all {:?}", t0.elapsed()) }
}
