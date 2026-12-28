//! recv WORKERS zlib|fast PACKDIR [WORKTREE TIP] < pack
//! Receive, inflate in order, hash and resolve deltas on workers, write files of the tree of commit TIP.
use proto::*;
use sha1_checked::{Digest, Sha1};
use std::{collections::{HashMap, VecDeque}, fs, io::{Read, Write}, path::{Path, PathBuf}, sync::{atomic::{AtomicUsize, Ordering::*}, Arc, Condvar, Mutex}, time::Instant};
type Data = Arc<Vec<u8>>;
struct Obj { off: usize, crc: u32, oid: Oid, ty: u8, data: Option<Data>, kids: Vec<(u32, Data)> }
#[derive(Default)]
struct St { objs: Vec<Obj>, by: HashMap<usize, u32>, jobs: VecDeque<(u32, u8, Option<Data>, Data)>, hashed: usize, total: usize, bytes: usize }
#[derive(Default)]
struct Tree { want: HashMap<Oid, Vec<(PathBuf, u32)>>, have: HashMap<Oid, (u8, Data)>, tip: Oid, files: usize }
struct In { p: *mut u8, len: AtomicUsize, m: Mutex<bool>, c: Condvar }
unsafe impl Sync for In {}
impl In {
    fn get(&self) -> &[u8] { unsafe { std::slice::from_raw_parts(self.p, self.len.load(Acquire)) } }
    fn more(&self, had: usize) { let mut g = self.m.lock().unwrap(); while self.len.load(Acquire) <= had && !*g { g = self.c.wait(g).unwrap() } assert!(self.len.load(Acquire) > had, "input ends early") }
}
fn put(t: &Mutex<Tree>, root: &Path, oid: Oid, ty: u8, data: Data) {
    // Files are written outside the lock.
    let mut todo = vec![(oid, ty, data)];
    { let mut g = t.lock().unwrap();
      if oid == g.tip { let r = hex(&todo[0].2[5..]).unwrap(); g.want.insert(r, vec![(root.into(), 0o40000)]); if let Some((ty, d)) = g.have.get(&r).cloned() { todo.push((r, ty, d)) } } 
      g.have.insert(oid, (ty, todo[0].2.clone())); }
    while let Some((o, ty, d)) = todo.pop() {
        let Some(places) = t.lock().unwrap().want.remove(&o) else { continue };
        for (p, mode) in places {
            if ty == 2 {
                fs::create_dir_all(&p).unwrap();
                let mut i = 0; let mut g = t.lock().unwrap();
                while i < d.len() {
                    let sp = i + d[i..].iter().position(|b| *b == b' ').unwrap(); let z = sp + d[sp..].iter().position(|b| *b == 0).unwrap();
                    let m = u32::from_str_radix(std::str::from_utf8(&d[i..sp]).unwrap(), 8).unwrap();
                    let c: Oid = d[z + 1..z + 21].try_into().unwrap(); i = z + 21;
                    g.want.entry(c).or_default().push((p.join(std::str::from_utf8(&d[sp + 1..z]).unwrap()), m));
                    if let Some((ty, d)) = g.have.get(&c).cloned() { todo.push((c, ty, d)) }
                }
            } else {
                use std::os::unix::fs::OpenOptionsExt;
                if mode == 0o120000 { std::os::unix::fs::symlink(std::str::from_utf8(&d).unwrap(), &p).unwrap() }
                else { fs::OpenOptions::new().write(true).create_new(true).mode(if mode & 0o100 != 0 { 0o777 } else { 0o666 }).open(&p).unwrap().write_all(&d).unwrap() }
                t.lock().unwrap().files += 1;
            }
        }
    }
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (w, fast, dir, wt) = (a[1].parse::<usize>().unwrap(), a[2] == "fast", PathBuf::from(&a[3]), a.get(4).map(PathBuf::from));
    let t0 = Instant::now();
    let cap = 8usize << 30;
    let p = unsafe { libc::mmap(std::ptr::null_mut(), cap, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) }; assert!(p != libc::MAP_FAILED);
    let inp = In { p: p.cast(), len: 0.into(), m: false.into(), c: Condvar::new() };
    let st = Mutex::new(St { total: usize::MAX, ..Default::default() }); let cv = Condvar::new(); let tree = Mutex::new(Tree { tip: a.get(5).map_or([0; 20], |h| hex(h.as_bytes()).unwrap()), ..Default::default() });
    fs::create_dir_all(&dir).unwrap(); let tmp = dir.join("tmp_pack");
    let (mut t_recv, mut t_inf) = (0., 0.);
    let mut sum = [0u8; 20];
    std::thread::scope(|s| {
        let rx = s.spawn(|| {
            let mut f = fs::File::create(&tmp).unwrap(); let mut h = Sha1::new(); let mut done = 0; let mut n = 0; let mut si = std::io::stdin().lock();
            loop {
                let b = unsafe { std::slice::from_raw_parts_mut(inp.p.add(n), 1 << 20) };
                let k = si.read(b).unwrap(); if k == 0 { break }
                n += k; inp.len.store(n, Release); drop(inp.m.lock().unwrap()); inp.c.notify_one();
                f.write_all(&inp.get()[n - k..n]).unwrap();
                if n > done + 20 { h.update(&inp.get()[done..n - 20]); done = n - 20 }
            }
            *inp.m.lock().unwrap() = true; inp.c.notify_one();
            let o: Oid = h.finalize().into(); assert!(o[..] == inp.get()[n - 20..], "pack checksum");
            (t0.elapsed().as_secs_f64(), o)
        });
        for _ in 0..w { s.spawn(|| loop {
            let (i, ty, base, d) = { let mut g = st.lock().unwrap(); loop { if let Some(j) = g.jobs.pop_front() { break j } if g.hashed == g.total { cv.notify_all(); return } g = cv.wait(g).unwrap() } };
            let d = match base { None => d, Some(b) => Arc::new(delta(&b, &d)) };
            let mut h = Sha1::new(); h.update(format!("{} {}\0", ["", "commit", "tree", "blob", "tag"][ty as usize], d.len())); h.update(&d[..]);
            let r = h.try_finalize(); assert!(!r.has_collision()); let oid: Oid = (*r.hash()).into();
            let last = { let mut g = st.lock().unwrap(); g.hashed += 1; g.bytes += d.len();
                let o = &mut g.objs[i as usize]; o.oid = oid; o.ty = ty; o.data = Some(d.clone());
                let kids = std::mem::take(&mut o.kids); let k = kids.len();
                for (c, x) in kids { g.jobs.push_back((c, ty, Some(d.clone()), x)) }
                if k > 1 { cv.notify_all() } else if k == 1 { cv.notify_one() }
                g.hashed == g.total };
            if last { cv.notify_all() }
            if let Some(r) = &wt { put(&tree, r, oid, ty, d) }
        }); }
        // in order: find and inflate
        let dc = unsafe { libdeflate_sys::libdeflate_alloc_decompressor() };
        while inp.get().len() < 12 { inp.more(inp.get().len()) }
        let n = be32(&inp.get()[8..]) as usize; st.lock().unwrap().objs.reserve(n);
        let mut z = flate2::Decompress::new(true); let mut off = 12;
        for k in 0..n {
            while inp.get().len() < off + 32 { inp.more(inp.get().len()) }
            let (ty, size, hl) = header(&inp.get()[off..]); let mut i = off + hl;
            let mut base = None;
            if ty == 6 { let (r, l) = ofs(&inp.get()[i..]); i += l; base = Some(off - r) } else { assert!(ty < 5, "ref delta") }
            let mut v: Vec<u8> = Vec::with_capacity(size + 8); let mut ok = false;
            if fast && inp.get().len() >= i + size + size / 1000 + 64 {
                let (mut ni, mut no) = (0, 0); let b = &inp.get()[i..];
                ok = unsafe { libdeflate_sys::libdeflate_zlib_decompress_ex(dc, b.as_ptr().cast(), b.len(), v.as_mut_ptr().cast(), size, &mut ni, &mut no) } == 0 && no == size;
                if ok { unsafe { v.set_len(size) }; i += ni }
            }
            if !ok { z.reset(true); loop {
                let have = inp.get().len(); let b0 = z.total_in();
                let r = z.decompress_vec(&inp.get()[i..], &mut v, flate2::FlushDecompress::None).unwrap(); i += (z.total_in() - b0) as usize;
                if r == flate2::Status::StreamEnd { break } if i == have || inp.get().len() == have { inp.more(have) }
            } assert_eq!(v.len(), size) }
            let crc = crc32fast::hash(&inp.get()[off..i]); let v = Arc::new(v);
            let mut g = st.lock().unwrap(); g.by.insert(off, k as u32);
            g.objs.push(Obj { off, crc, oid: [0; 20], ty, data: None, kids: vec![] });
            match base { None => g.jobs.push_back((k as u32, ty, None, v)), Some(b) => {
                let b = g.by[&b]; let o = &mut g.objs[b as usize]; let t = o.ty;
                match o.data.clone() { Some(d) => g.jobs.push_back((k as u32, t, Some(d), v)), None => o.kids.push((k as u32, v)) } } }
            drop(g); cv.notify_one(); off = i;
        }
        { let mut g = st.lock().unwrap(); g.total = n; } cv.notify_all(); t_inf = t0.elapsed().as_secs_f64();
        (t_recv, sum) = rx.join().unwrap();
    });
    let g = st.into_inner().unwrap(); let mut o: Vec<&Obj> = g.objs.iter().collect(); o.sort_by_key(|o| o.oid);
    let mut x = vec![0xff, 0x74, 0x4f, 0x63, 0, 0, 0, 2]; let mut c = 0;
    for b in 0..=255u8 { while c < o.len() && o[c].oid[0] == b { c += 1 } x.extend((c as u32).to_be_bytes()) }
    for e in &o { x.extend(e.oid) } for e in &o { x.extend(e.crc.to_be_bytes()) } for e in &o { assert!(e.off < 1 << 31); x.extend((e.off as u32).to_be_bytes()) }
    x.extend(sum); let h: Oid = { let mut h = Sha1::new(); h.update(&x); h.finalize().into() }; x.extend(h);
    let name: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    if std::env::var_os("NOSYNC").is_none() { fs::File::open(&tmp).unwrap().sync_all().unwrap() } // F_FULLFSYNC on macOS
    fs::rename(&tmp, dir.join(format!("pack-{name}.pack"))).unwrap(); let i = dir.join(format!("pack-{name}.idx")); fs::write(&i, x).unwrap();
    if std::env::var_os("NOSYNC").is_none() { fs::File::open(&i).unwrap().sync_all().unwrap() }
    let t = tree.into_inner().unwrap();
    println!("{{\"recv\":{t_recv:.3},\"inflated\":{t_inf:.3},\"all\":{:.3},\"objects\":{},\"mb\":{},\"files\":{},\"unwritten\":{}}}", t0.elapsed().as_secs_f64(), o.len(), g.bytes >> 20, t.files, t.want.len());
}
