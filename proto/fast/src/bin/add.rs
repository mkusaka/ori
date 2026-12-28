//! add WORKTREE FILE...: read, hash and store before the lock; under it read the index anew, check the files again and splice.
//! Plain files, SHA-1 and index version 2 only; no filters, and the extensions of the index are left out.
use proto::{splice::{splice, Take}, *};
use sha1::{Digest, Sha1};
use std::{fs, io::Write, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::Path, time::{Duration, Instant}};
fn sha(b: &[u8]) -> Oid { #[cfg(target_os = "macos")] { extern "C" { fn CC_SHA1(d: *const u8, n: u32, o: *mut u8) -> *mut u8; } let mut o = [0; 20]; unsafe { CC_SHA1(b.as_ptr(), b.len() as u32, o.as_mut_ptr()) }; o } #[cfg(not(target_os = "macos"))] { Sha1::digest(b).into() } }
type Sign = (i64, i64, i64, i64, u64, u64, u32);
fn sign(m: &fs::Metadata) -> Sign { (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.ino(), m.size(), m.mode()) }
/// Store the file. The attributes are from before the reading, so that a later change is noticed.
fn store(r: &Repo, f: &Path) -> (Sign, fs::Metadata, Oid) {
    let m = fs::symlink_metadata(f).unwrap(); assert!(m.is_file()); let d = fs::read(f).unwrap(); let head = format!("blob {}\0", d.len());
    let mut h = sha1_checked::Sha1::new(); h.update(&head); h.update(&d); let o: Oid = h.finalize().into(); let x: String = o.iter().map(|b| format!("{b:02x}")).collect();
    let dir = r.common.join("objects").join(&x[..2]); let to = dir.join(&x[2..]);
    if !to.exists() { fs::create_dir_all(&dir).unwrap(); let t = dir.join(format!("tmp_obj_{}", std::process::id())); let mut z = flate2::write::ZlibEncoder::new(fs::OpenOptions::new().write(true).create_new(true).mode(0o444).open(&t).unwrap(), flate2::Compression::fast()); z.write_all(head.as_bytes()).unwrap(); z.write_all(&d).unwrap(); z.finish().unwrap(); fs::rename(t, to).unwrap() }
    (sign(&m), m, o)
}
fn main() {
    let a: Vec<String> = std::env::args().collect(); let w = Path::new(&a[1]); let r = Repo::open(w); let mut names: Vec<&String> = a[2..].iter().collect(); names.sort(); names.dedup();
    let mut got: Vec<_> = names.iter().map(|n| store(&r, &w.join(n))).collect();
    let (path, lock) = (r.git.join("index"), r.git.join("index.lock")); let t = Instant::now();
    let mut f = loop { match fs::OpenOptions::new().write(true).create_new(true).open(&lock) { Ok(f) => break f, Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && t.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_micros(500)), Err(e) => panic!("index.lock: {e}") } };
    let held = Instant::now(); let mut again = 0;
    for (n, g) in names.iter().zip(&mut got) { if fs::symlink_metadata(w.join(n)).map(|m| sign(&m)).ok() != Some(g.0) { *g = store(&r, &w.join(n)); again += 1 } }
    let ix = Index::open(&path); let n = ix.at.len(); let cur: Vec<&[u8]> = (0..n).map(|k| ix.e(k).path).collect(); let new: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
    let take = splice(&cur, &new); let mut o = Vec::with_capacity(ix.d.len() + 100 * new.len()); o.extend(b"DIRC\0\0\0\x02"); o.extend((take.len() as u32).to_be_bytes());
    for t in take { match t {
        Take::Current(k) => { let i = ix.at[k] as usize; let len = (62 + cur[k].len() + 8) & !7; let s = o.len(); o.extend(&ix.d[i..i + len]);
            // as Git does: a file changed in the same moment as the old index would look clean beside a newer one
            let e = ix.e(k); if e.mtime() >= ix.mtime && e.mode() >> 12 == 8 { let d = fs::read(w.join(std::str::from_utf8(cur[k]).unwrap())).unwrap_or_default(); let mut h = Sha1::new(); h.update(format!("blob {}\0", d.len())); h.update(&d); if h.finalize()[..] != e.oid[..] { o[s + 36..s + 40].fill(0) } } }
        Take::New(j) => { let (_, m, oid) = &got[j]; for v in [m.ctime() as u32, m.ctime_nsec() as u32, m.mtime() as u32, m.mtime_nsec() as u32, m.dev() as u32, m.ino() as u32, if m.mode() & 0o100 != 0 { 0o100755 } else { 0o100644 }, m.uid(), m.gid(), m.size() as u32] { o.extend(v.to_be_bytes()) } o.extend(oid); let p = new[j]; o.extend((p.len().min(0xfff) as u16).to_be_bytes()); o.extend(p); let pad = 8 - (62 + p.len()) % 8; o.extend(&[0u8; 8][..pad]) } } }
    let h = sha(&o); o.extend(h); f.write_all(&o).unwrap(); drop(f); fs::rename(&lock, &path).unwrap();
    if std::env::var_os("V").is_some() { eprintln!("held {:?} waited {:?} read again {again}", held.elapsed(), held - t) }
}
