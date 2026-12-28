//! watchd SOCKET: one watcher for all worktrees of a user (macOS). A request names a worktree, its git directory and a token; the
//! answer has what changed since, or says that everything has to be looked at.
#![cfg_attr(not(target_os = "macos"), allow(unused))]
#[cfg(not(target_os = "macos"))]
fn main() {}
#[cfg(target_os = "macos")]
fn main() { mac::main() }
#[cfg(target_os = "macos")]
mod mac {
    use proto::journal::{Journal, Token};
    use std::{collections::HashMap, ffi::{c_char, c_void, CStr, CString}, fs, io::{BufRead, BufReader, Write}, os::unix::{ffi::OsStrExt, net::{UnixListener, UnixStream}}, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*}, Arc, Condvar, Mutex}, time::{Duration, Instant}};
    #[repr(C)] struct Ctx { version: isize, info: *const c_void, retain: *const c_void, release: *const c_void, describe: *const c_void }
    type Cb = extern "C" fn(*const c_void, *mut c_void, usize, *const *const c_char, *const u32, *const u64);
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(a: *const c_void, cb: Cb, c: *const Ctx, paths: *const c_void, since: u64, latency: f64, flags: u32) -> *mut c_void;
        fn FSEventStreamSetDispatchQueue(s: *mut c_void, q: *mut c_void); fn FSEventStreamStart(s: *mut c_void) -> u8; fn FSEventStreamStop(s: *mut c_void); fn FSEventStreamInvalidate(s: *mut c_void); fn FSEventStreamRelease(s: *mut c_void);
        fn dispatch_queue_create(l: *const c_char, a: *const c_void) -> *mut c_void;
        fn CFStringCreateWithCString(a: *const c_void, s: *const c_char, e: u32) -> *const c_void; fn CFArrayCreate(a: *const c_void, v: *const *const c_void, n: isize, c: *const c_void) -> *const c_void;
        static kCFTypeArrayCallBacks: c_void;
    }
    /// Must scan subdirectories, dropped by user or kernel, ids wrapped, root changed, mounted, unmounted.
    const LOST: u32 = 0xEF & !0x10;
    const LIMIT: usize = 200_000;
    struct Seen { journal: Journal, cookie: u64 }
    struct Root { work: Vec<u8>, git: Vec<u8>, m: Mutex<Seen>, cv: Condvar, stream: Mutex<usize>, sick: AtomicBool }
    /// The process that delivers the events.
    static SERVER: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    fn alive() -> bool { let p = SERVER.load(SeqCst); p != 0 && (unsafe { libc::kill(p, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)) }
    static EVENTS: AtomicUsize = AtomicUsize::new(0); static COOKIE: AtomicU64 = AtomicU64::new(1); static LOSSES: AtomicUsize = AtomicUsize::new(0);
    impl Seen { fn lost(&mut self) { LOSSES.fetch_add(1, Relaxed); self.journal.lost() } }
    extern "C" fn cb(_: *const c_void, info: *mut c_void, n: usize, paths: *const *const c_char, flags: *const u32, _: *const u64) {
        let r = unsafe { &*(info as *const Root) }; EVENTS.fetch_add(n, Relaxed); let mut g = r.m.lock().unwrap();
        for i in 0..n {
            let (p, f) = unsafe { (CStr::from_ptr(*paths.add(i)).to_bytes(), *flags.add(i)) };
            if f & LOST != 0 { g.lost(); continue }
            if let Some(x) = p.strip_prefix(&r.git[..]).filter(|x| x.is_empty() || x[0] == b'/') { if let Some(k) = x.strip_prefix(b"/ori-cookie-") { if let Some(k) = std::str::from_utf8(k).ok().and_then(|k| k.parse().ok()) { g.cookie = g.cookie.max(k) } } continue }
            let Some(x) = p.strip_prefix(&r.work[..]) else { g.lost(); continue };
            let x = x.strip_prefix(b"/").unwrap_or(x); if x == b".git" || x.starts_with(b".git/") { continue }
            if g.journal.log.len() >= LIMIT { g.lost() } else { g.journal.change(x.to_vec()) }
        }
        r.cv.notify_all();
    }
    impl Root {
        /// Start watching, or start again. Whatever happened until the new stream runs is not known.
        fn start(self: &Arc<Self>) {
            let mut s = self.stream.lock().unwrap();
            unsafe {
                if *s != 0 { let s = *s as *mut c_void; FSEventStreamStop(s); FSEventStreamInvalidate(s); FSEventStreamRelease(s) }
                let c = |p: &[u8]| { let p = CString::new(p).unwrap(); CFStringCreateWithCString(std::ptr::null(), p.as_ptr(), 0x0800_0100) };
                let a = [c(&self.work), c(&self.git)]; let a = CFArrayCreate(std::ptr::null(), a.as_ptr(), 2, &raw const kCFTypeArrayCallBacks);
                // the root is never freed, so the callback may always look at it
                let ctx = Ctx { version: 0, info: Arc::as_ptr(self).cast(), retain: std::ptr::null(), release: std::ptr::null(), describe: std::ptr::null() };
                // no defer, watch the root itself, single files
                let n = FSEventStreamCreate(std::ptr::null(), cb, &ctx, a, u64::MAX, 0.001, 0x2 | 0x4 | 0x10);
                FSEventStreamSetDispatchQueue(n, dispatch_queue_create(c"w".as_ptr(), std::ptr::null())); assert!(FSEventStreamStart(n) != 0); *s = n as usize;
            }
            self.sick.store(false, SeqCst); self.m.lock().unwrap().lost();
        }
        /// True if everything that happened before this call has been seen.
        fn sync(&self) -> bool {
            if std::env::var_os("ORI_BREAK_SYNC").is_some() { return true }
            let k = COOKIE.fetch_add(1, SeqCst); let p = Path::new(std::ffi::OsStr::from_bytes(&self.git)).join(format!("ori-cookie-{k}"));
            if fs::write(&p, b"").is_err() { return false }
            let g = self.m.lock().unwrap(); let (g, t) = self.cv.wait_timeout_while(g, Duration::from_secs(1), |g| g.cookie < k).unwrap(); drop(g); let _ = fs::remove_file(&p); !t.timed_out()
        }
    }
    type Roots = Arc<Mutex<HashMap<PathBuf, Arc<Root>>>>;
    fn serve(s: UnixStream, roots: Roots, life: u64) -> std::io::Result<()> {
        let mut r = BufReader::new(&s); let mut f = vec![]; for _ in 0..4 { let mut b = vec![]; r.read_until(0, &mut b)?; b.pop(); f.push(b) }
        let num = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|x| x.parse().ok()).unwrap_or(0u64); let token = Token { life: num(&f[2]), at: num(&f[3]) };
        let mut w = &s;
        if f[0] == b"stats" { let n = roots.lock().unwrap().len(); return write!(w, "{n} roots, {} events, {} losses", EVENTS.load(Relaxed), LOSSES.load(Relaxed)) }
        if f[0] == b"break" { for r in roots.lock().unwrap().values() { unsafe { FSEventStreamStop(*r.stream.lock().unwrap() as *mut c_void) } } return Ok(()) }
        if f[0] == b"lose" { for r in roots.lock().unwrap().values() { r.m.lock().unwrap().lost() } return Ok(()) }
        let key = PathBuf::from(std::ffi::OsStr::from_bytes(&f[0]));
        let root = { let mut g = roots.lock().unwrap(); match g.get(&key) { Some(r) => r.clone(), None => {
            let r = Arc::new(Root { work: f[0].clone(), git: f[1].clone(), m: Mutex::new(Seen { journal: Journal::new(life), cookie: 0 }), cv: Condvar::new(), stream: Mutex::new(0), sick: false.into() }); r.start(); g.insert(key, r.clone()); r } } };
        if root.sick.load(SeqCst) { root.start() }
        if !root.sync() || !alive() { root.start(); if !root.sync() { return w.write_all(b"unknown\0") } }
        let g = root.m.lock().unwrap(); let now = g.journal.now();
        let mut o = vec![];
        match g.journal.since(token) { None => o.extend(format!("all\0{}\0{}\0", now.life, now.at).bytes()), Some(k) => { o.extend(format!("some\0{}\0{}\0", now.life, now.at).bytes()); for p in &g.journal.log[k..] { o.extend(p); o.push(0) } } }
        drop(g); w.write_all(&o)
    }
    pub fn main() {
        let sock = std::env::args().nth(1).unwrap(); let _ = fs::remove_file(&sock); let l = UnixListener::bind(&sock).unwrap();
        // a new life for each start of the daemon, so that tokens of another one are refused
        let mut life = [0u8; 8]; unsafe { libc::arc4random_buf(life.as_mut_ptr().cast(), 8) }; let life = u64::from_ne_bytes(life) | 1;
        let roots = Roots::default();
        // when fseventsd ends, events may be missing without any mark
        let r2 = roots.clone(); std::thread::spawn(move || loop {
            let pid = unsafe { let mut b = vec![0i32; 8192]; let n = libc::proc_listallpids(b.as_mut_ptr().cast(), 32768); b.truncate(n.max(0) as usize); b.into_iter().find(|p| { let mut s = [0u8; 4096]; let k = libc::proc_pidpath(*p, s.as_mut_ptr().cast(), 4096); k > 0 && s[..k as usize].ends_with(b"/fseventsd") }) };
            let Some(pid) = pid else { std::thread::sleep(Duration::from_millis(50)); continue }; SERVER.store(pid, SeqCst); eprintln!("fseventsd is {pid}");
            let ok = unsafe { let q = libc::kqueue(); let e = libc::kevent { ident: pid as usize, filter: libc::EVFILT_PROC, flags: libc::EV_ADD, fflags: libc::NOTE_EXIT, data: 0, udata: std::ptr::null_mut() }; let mut o = e; let a = libc::kevent(q, &e, 1, std::ptr::null_mut(), 0, std::ptr::null()); let b = if a == 0 { libc::kevent(q, std::ptr::null(), 0, &mut o, 1, std::ptr::null()) } else { eprintln!("cannot watch fseventsd: {}", std::io::Error::last_os_error()); -1 }; libc::close(q); b == 1 };
            if !ok { return } eprintln!("fseventsd ended"); for r in r2.lock().unwrap().values() { r.m.lock().unwrap().lost(); r.sick.store(true, SeqCst) }
        });
        let _ = Instant::now(); eprintln!("ready");
        for s in l.incoming().flatten() { let r = roots.clone(); std::thread::spawn(move || { let _ = serve(s, r, life); }); }
    }
}
