//! files thread|uring N WORKTREE: open, read and close every file of the index
use proto::*;
use std::{ffi::CString, io::Read, os::{fd::FromRawFd, unix::ffi::OsStrExt}, path::Path, sync::atomic::{AtomicUsize, Ordering::Relaxed}, time::Instant};
fn main() {
    let a: Vec<String> = std::env::args().collect(); let n: usize = a[2].parse().unwrap(); let w = Path::new(&a[3]);
    let ix = Index::open(&Repo::open(w).git.join("index")); let c = CString::new(w.as_os_str().as_bytes()).unwrap();
    let root = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    let names: Vec<CString> = (0..ix.at.len()).map(|k| ix.e(k)).filter(|e| e.mode() >> 12 == 8).map(|e| CString::new(e.path).unwrap()).collect();
    let (next, total) = (AtomicUsize::new(0), AtomicUsize::new(0)); let t = Instant::now();
    if a[1] == "thread" { std::thread::scope(|s| for _ in 0..n { s.spawn(|| { let mut b = vec![0u8; 1 << 20]; loop {
        let i = next.fetch_add(32, Relaxed); if i >= names.len() { break }
        for p in &names[i..(i + 32).min(names.len())] { let fd = unsafe { libc::openat(root, p.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW) }; if fd < 0 { continue } let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
            loop { let k = f.read(&mut b).unwrap(); if k == 0 { break } total.fetch_add(k, Relaxed); if k < b.len() { break } } } } }); }) }
    else { #[cfg(target_os = "linux")] {
        // open, read, close linked for each file; the three steps cost one entry to the kernel for a whole batch
        use io_uring::{opcode, types, IoUring, squeue::Flags}; const B: usize = 256 << 10;
        let mut r = IoUring::new(4 * n as u32).unwrap(); r.submitter().register_files_sparse(n as u32).unwrap(); let mut buf = vec![0u8; B * n];
        for c in names.chunks(n) {
            for (i, p) in c.iter().enumerate() { let s = types::DestinationSlot::try_from_slot_target(i as u32).unwrap(); let q = [
                opcode::OpenAt::new(types::Fd(root), p.as_ptr()).flags(libc::O_RDONLY | libc::O_NOFOLLOW).file_index(Some(s)).build().flags(Flags::IO_LINK).user_data(1),
                opcode::Read::new(types::Fixed(i as u32), buf[i * B..].as_mut_ptr(), B as u32).build().flags(Flags::IO_HARDLINK).user_data(2),
                opcode::Close::new(types::Fixed(i as u32)).build().user_data(3)]; unsafe { r.submission().push_multiple(&q).unwrap() } }
            r.submit_and_wait(3 * c.len()).unwrap();
            for e in r.completion() { if e.user_data() == 2 && e.result() > 0 { total.fetch_add(e.result() as usize, Relaxed); } }
        } } }
    println!("{} {n}: {} files {} MB {:.0} ms", a[1], names.len(), total.into_inner() >> 20, t.elapsed().as_secs_f64() * 1e3);
}
