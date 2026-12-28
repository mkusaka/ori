//! idx INDEX: what reading, copying and hashing an index costs
use sha1::Digest;
use std::time::Instant;
#[cfg(target_os = "macos")]
extern "C" { fn CC_SHA1(d: *const u8, n: u32, o: *mut u8) -> *mut u8; }
fn main() {
    let p = std::env::args().nth(1).unwrap(); let d = std::fs::read(&p).unwrap(); let b = &d[..d.len() - 20];
    let best = |f: &dyn Fn()| (0..7).map(|_| { let t = Instant::now(); f(); t.elapsed().as_secs_f64() * 1e3 }).fold(f64::MAX, f64::min);
    println!("{:.1} MB, best of 7, ms", d.len() as f64 / 1e6);
    println!("SHA-1 of the crate sha1            {:.1}", best(&|| { std::hint::black_box(sha1::Sha1::digest(b)); }));
    #[cfg(target_os = "macos")]
    println!("SHA-1 of the system (CommonCrypto)  {:.1}", best(&|| { let mut o = [0u8; 20]; unsafe { CC_SHA1(b.as_ptr(), b.len() as u32, o.as_mut_ptr()) }; std::hint::black_box(o); }));
    println!("SHA-1 that finds collisions        {:.1}", best(&|| { std::hint::black_box(sha1_checked::Sha1::digest(b)); }));
    let t = std::env::temp_dir().join("ori-idx-probe");
    println!("write a file of this size          {:.1}", best(&|| std::fs::write(&t, &d).unwrap())); std::fs::remove_file(&t).unwrap();
    println!("offsets of entries and tree cache  {:.1}", best(&|| { std::hint::black_box(proto::Index::open(p.as_ref())); }));
}
