//! Harnesses for putting a file to its name.
#![allow(dead_code, reason = "effects named by Kani stubs")]

use super::*;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

static PUBLISHED: AtomicBool = AtomicBool::new(false);
static REMOVED: AtomicBool = AtomicBool::new(false);
static EXISTS: AtomicBool = AtomicBool::new(false);

fn install(from: &[u8], to: &[u8]) -> i32 {
    assert!(from == b"tmp" && to == b"final", "publish temporary to final only");
    assert!(!REMOVED.load(SeqCst) && !PUBLISHED.load(SeqCst), "one installation");
    if kani::any() {
        return -1;
    }
    PUBLISHED.store(true, SeqCst);
    0
}
fn unlink(name: &[u8]) -> i32 {
    assert!(name == b"tmp" && !REMOVED.swap(true, SeqCst), "never unlink final");
    if kani::any() { -1 } else { 0 }
}
fn stat(name: &[u8]) -> Option<crate::wrapper::Stat> {
    assert!(name == b"final");
    if kani::any() {
        EXISTS.store(true, SeqCst);
        // SAFETY: stat has integer fields and padding; only presence is tested.
        Some(unsafe { std::mem::zeroed() })
    } else {
        None
    }
}
fn last_error() -> i32 {
    if kani::any() {
        EXISTS.store(true, SeqCst);
        libc::EEXIST
    } else {
        libc::EIO
    }
}
fn collision(from: &[u8], to: &[u8]) -> Collision {
    assert!(from == b"tmp" && to == b"final");
    if kani::any() {
        Collision::Same
    } else if kani::any() {
        Collision::Error
    } else {
        EXISTS.store(false, SeqCst);
        Collision::DestVanished
    }
}
crate::proofs::reporting! {
    #[kani::unwind(9)]
    #[kani::stub(crate::wrapper::rename, install)]
    #[kani::stub(crate::wrapper::link, install)]
    #[kani::stub(crate::wrapper::unlink_or_warn, unlink)]
    #[kani::stub(crate::wrapper::stat, stat)]
    #[kani::stub(crate::usage::errno, last_error)]
    #[kani::stub(crate::usage::set_errno, crate::tempfile::publication::set_errno)]
    #[kani::stub(crate::object_file::check_collision, collision)]
    fn s13_target() {
        let use_rename: bool = kani::any();
        let mut adjusted = false;
        let result = place_object(b"tmp", b"final", kani::any(), || use_rename, |name| {
            assert!(name == b"final" && (EXISTS.load(SeqCst) || PUBLISHED.load(SeqCst)), "chmod only installed name");
            adjusted = true;
            if kani::any() { -1 } else { 0 }
        });
        assert!(result != 0 || adjusted, "successful publication adjusts permissions");
        kani::cover!(true, "the end is reached");
    }
}
