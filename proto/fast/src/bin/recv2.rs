//! recv2 WORKERS MB PACKDIR < pack: pack and index, with at most about MB of inflated data in memory.
//! Data beyond the limit is dropped and made again from the pack, which stays in the page cache.
use proto::*;
use sha1_checked::{Digest, Sha1};
use std::{collections::{BTreeMap, HashMap, VecDeque}, fs, io::{Read, Write}, os::fd::AsRawFd, path::PathBuf, sync::{atomic::{AtomicUsize, Ordering::*}, Arc, Condvar, Mutex}, time::Instant};
type Data = Arc<Vec<u8>>;
#[derive(Clone, Copy)] struct Obj { off: usize, size: usize, base: u32, crc: u32, oid: Oid, ty: u8, done: bool }
const NONE: u32 = u32::MAX;
/// Jobs: whole objects carry their data; deltas are only named, newest first, so that a chain stays in the cache.
#[derive(Default)] struct St { objs: Vec<Obj>, kids: HashMap<u32, Vec<u32>>, by: HashMap<usize, u32>, whole: VecDeque<(u32, Data)>, waiting: usize, delta: Vec<u32>, hashed: usize, total: usize }
#[derive(Default)] struct Cache { m: HashMap<u32, (Data, u64)>, order: BTreeMap<u64, u32>, tick: u64, bytes: usize, peak: usize }
impl Cache {
    fn get(&mut self, k: u32) -> Option<Data> { self.tick += 1; let t = self.tick; let (d, o) = self.m.get_mut(&k)?; self.order.remove(o); *o = t; self.order.insert(t, k); Some(d.clone()) }
    fn put(&mut self, k: u32, d: &Data, max: usize) {
        if d.len() > max / 2 || self.m.contains_key(&k) { return }
        self.tick += 1; self.bytes += d.len(); self.m.insert(k, (d.clone(), self.tick)); self.order.insert(self.tick, k);
        while self.bytes > max { let (_, v) = self.order.pop_first().unwrap(); self.bytes -= self.m.remove(&v).unwrap().0.len() }
        self.peak = self.peak.max(self.bytes);
    }
}
struct In { p: *mut u8, len: AtomicUsize, m: Mutex<bool>, c: Condvar }
unsafe impl Sync for In {}
impl In {
    fn get(&self) -> &[u8] { unsafe { std::slice::from_raw_parts(self.p, self.len.load(Acquire)) } }
    fn more(&self, had: usize) { let mut g = self.m.lock().unwrap(); while self.len.load(Acquire) <= had && !*g { g = self.c.wait(g).unwrap() } assert!(self.len.load(Acquire) > had, "input ends early") }
}
struct Z(*mut libdeflate_sys::libdeflate_decompressor, flate2::Decompress);
impl Z {
    /// Inflate SIZE bytes at I. None: more input is needed.
    fn at(&mut self, d: &[u8], i: usize, size: usize) -> Option<(Vec<u8>, usize)> {
        let mut v: Vec<u8> = Vec::with_capacity(size + 8);
        let (mut ni, mut no) = (0, 0);
        if unsafe { libdeflate_sys::libdeflate_zlib_decompress_ex(self.0, d[i..].as_ptr().cast(), d.len() - i, v.as_mut_ptr().cast(), size, &mut ni, &mut no) } == 0 && no == size { unsafe { v.set_len(size) }; return Some((v, ni)) }
        self.1.reset(true); let r = self.1.decompress_vec(&d[i..], &mut v, flate2::FlushDecompress::None);
        (matches!(r, Ok(flate2::Status::StreamEnd)) && v.len() == size).then(|| (v, self.1.total_in() as usize))
    }
    fn new() -> Z { Z(unsafe { libdeflate_sys::libdeflate_alloc_decompressor() }, flate2::Decompress::new(true)) }
}
fn main() {
    let a: Vec<String> = std::env::args().collect(); let (w, max, dir) = (a[1].parse::<usize>().unwrap(), a[2].parse::<usize>().unwrap() << 20, PathBuf::from(&a[3]));
    let t0 = Instant::now(); fs::create_dir_all(&dir).unwrap(); let tmp = dir.join("tmp_pack");
    let f = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&tmp).unwrap(); let cap = 8usize << 30; f.set_len(cap as u64).unwrap();
    let p = unsafe { libc::mmap(std::ptr::null_mut(), cap, libc::PROT_READ, libc::MAP_SHARED, f.as_raw_fd(), 0) }; assert!(p != libc::MAP_FAILED);
    let inp = In { p: p.cast(), len: 0.into(), m: false.into(), c: Condvar::new() };
    let st = Mutex::new(St { total: usize::MAX, ..Default::default() }); let (cv, room) = (Condvar::new(), Condvar::new()); let cache = Mutex::new(Cache::default());
    let (again, count) = (AtomicUsize::new(0), AtomicUsize::new(0)); let mut sum = [0u8; 20]; let mut size = 0;
    let (hold, keep) = (max / 4, max / 4 * 3);
    std::thread::scope(|s| {
        let rx = s.spawn(|| { let mut h = Sha1::new(); let mut tail: Vec<u8> = vec![]; let mut n = 0; let mut si = std::io::stdin().lock(); let mut b = vec![0u8; 1 << 20]; let mut o = &f;
            loop { let k = si.read(&mut b).unwrap(); if k == 0 { break } o.write_all(&b[..k]).unwrap(); n += k; inp.len.store(n, Release); drop(inp.m.lock().unwrap()); inp.c.notify_one();
                tail.extend_from_slice(&b[..k]); if tail.len() > 20 { let c = tail.len() - 20; h.update(&tail[..c]); tail.drain(..c); } }
            *inp.m.lock().unwrap() = true; inp.c.notify_one(); let o: Oid = h.finalize().into(); assert!(o[..] == tail[..], "pack checksum"); (o, n) });
        for _ in 0..w { s.spawn(|| { let mut z = Z::new();
            // the object K, from the cache or made again; the chain is walked without recursion
            let mut make = |k: u32| -> Data {
                let mut todo = vec![]; let mut c = k;
                let mut d = loop { if let Some(d) = cache.lock().unwrap().get(c) { break Some(d) } let o = st.lock().unwrap().objs[c as usize]; todo.push((c, o)); if o.base == NONE { break None } c = o.base };
                while let Some((c, o)) = todo.pop() {
                    let i = inp.get(); let (t, n, l) = header(&i[o.off..]); let mut at = o.off + l; if t == 6 { at += ofs(&i[at..]).1 }
                    let v = z.at(i, at, n).expect("read before").0; again.fetch_add(v.len(), Relaxed); count.fetch_add(1, Relaxed);
                    let v = Arc::new(match &d { Some(b) if o.base != NONE => delta(b, &v), _ => v }); cache.lock().unwrap().put(c, &v, keep); d = Some(v);
                } d.unwrap() };
            loop {
                let (k, d) = { let mut g = st.lock().unwrap(); loop {
                    if let Some(k) = g.delta.pop() { break (k, None) }
                    if let Some((k, d)) = g.whole.pop_front() { g.waiting -= d.len(); room.notify_one(); break (k, Some(d)) }
                    if g.hashed == g.total { cv.notify_all(); return } g = cv.wait(g).unwrap() } };
                let (d, ty) = match d { Some(d) => { let t = st.lock().unwrap().objs[k as usize].ty; (d, t) } None => { let b = { let g = st.lock().unwrap(); let b = g.objs[k as usize].base; (b, g.objs[b as usize].ty) }; make(b.0); (make(k), b.1) } };
                let mut h = Sha1::new(); h.update(format!("{} {}\0", ["", "commit", "tree", "blob", "tag"][ty as usize], d.len())); h.update(&d[..]); let r = h.try_finalize(); assert!(!r.has_collision());
                cache.lock().unwrap().put(k, &d, keep); drop(d);
                let mut g = st.lock().unwrap(); g.hashed += 1; let o = &mut g.objs[k as usize]; o.oid = (*r.hash()).into(); o.ty = ty; o.done = true;
                if let Some(c) = g.kids.remove(&k) { g.delta.extend(c); cv.notify_all() } if g.hashed == g.total { cv.notify_all() }
            } }); }
        let mut z = Z::new(); while inp.get().len() < 12 { inp.more(inp.get().len()) }
        let n = be32(&inp.get()[8..]) as usize; let mut off = 12;
        for k in 0..n as u32 {
            while inp.get().len() < off + 32 { inp.more(inp.get().len()) }
            let (ty, len, l) = header(&inp.get()[off..]); let mut i = off + l; let mut base = None;
            if ty == 6 { let (r, l) = ofs(&inp.get()[i..]); i += l; base = Some(off - r) } else { assert!(ty < 5, "ref delta") }
            let at = i;
            // all there: at once. Otherwise piece by piece as it arrives.
            let whole = if inp.get().len() >= i + len + len / 1000 + 64 { z.at(inp.get(), i, len) } else { None };
            let (v, end) = whole.map_or_else(|| { let mut v: Vec<u8> = Vec::with_capacity(len + 8); z.1.reset(true); loop {
                let have = inp.get().len(); let b = z.1.total_in(); let r = z.1.decompress_vec(&inp.get()[i..], &mut v, flate2::FlushDecompress::None).unwrap(); i += (z.1.total_in() - b) as usize;
                if matches!(r, flate2::Status::StreamEnd) { assert_eq!(v.len(), len); break (v, i) } if i == have || inp.get().len() == have { inp.more(have) } } }, |(v, l)| (v, at + l));
            let crc = crc32fast::hash(&inp.get()[off..end]); let v = Arc::new(v);
            let mut g = st.lock().unwrap();
            let b = base.map_or(NONE, |b| g.by[&b]); g.by.insert(off, k); g.objs.push(Obj { off, size: len, base: b, crc, oid: [0; 20], ty, done: false });
            if b == NONE { while g.waiting > hold { g = room.wait(g).unwrap() } g.waiting += v.len(); g.whole.push_back((k, v)) } else if g.objs[b as usize].done { g.delta.push(k) } else { g.kids.entry(b).or_default().push(k) }
            drop(g); cv.notify_one(); off = end;
        }
        { st.lock().unwrap().total = n } cv.notify_all(); (sum, size) = rx.join().unwrap();
    });
    let _ = st.lock().unwrap().objs.first().map(|o| o.size);
    f.set_len(size as u64).unwrap(); let g = st.into_inner().unwrap(); let mut o: Vec<&Obj> = g.objs.iter().collect(); o.sort_by_key(|o| o.oid);
    let mut x = vec![0xff, 0x74, 0x4f, 0x63, 0, 0, 0, 2]; let mut c = 0;
    for b in 0..=255u8 { while c < o.len() && o[c].oid[0] == b { c += 1 } x.extend((c as u32).to_be_bytes()) }
    for e in &o { x.extend(e.oid) } for e in &o { x.extend(e.crc.to_be_bytes()) } for e in &o { assert!(e.off < 1 << 31); x.extend((e.off as u32).to_be_bytes()) }
    x.extend(sum); let h: Oid = { let mut h = Sha1::new(); h.update(&x); h.finalize().into() }; x.extend(h);
    let name: String = sum.iter().map(|b| format!("{b:02x}")).collect(); f.sync_all().unwrap(); fs::rename(&tmp, dir.join(format!("pack-{name}.pack"))).unwrap();
    let i = dir.join(format!("pack-{name}.idx")); fs::write(&i, x).unwrap(); fs::File::open(&i).unwrap().sync_all().unwrap();
    println!("limit {} MB: {:.1} s, {} objects, cache at most {} MB, made again {} objects {} MB", max >> 20, t0.elapsed().as_secs_f64(), o.len(), cache.into_inner().unwrap().peak >> 20, count.into_inner(), again.into_inner() >> 20);
}
