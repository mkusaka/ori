//! U10: nullable time conversions.
#![allow(dead_code, reason = "Kani stubs")]
use super::*;

static mut EXPECT: *mut tm = std::ptr::null_mut();
static mut INPUT: i64 = 0;
static mut FILLED: bool = false;
static mut DISPLAY: bool = false;
static mut CALLS: usize = 0;

pub unsafe fn convert(input: *const i64, out: *mut tm) -> *mut tm {
    unsafe {
        assert!(!out.is_null() && out == EXPECT, "conversion destination");
        CALLS += 1;
        if CALLS == 2 {
            // UTC conversion of the epoch succeeds on both supported targets.
            assert!(DISPLAY && !FILLED && *input == 0, "retry only at epoch");
            let mut epoch = zero_tm();
            epoch.tm_year = 70;
            epoch.tm_mday = 1;
            out.write(epoch);
            FILLED = true;
            return out;
        }
        assert!(CALLS == 1 && *input == INPUT, "conversion arguments");
        if kani::any() {
            let mut value = zero_tm();
            value.tm_year = 125;
            value.tm_mday = 7;
            out.write(value);
            FILLED = true;
            out
        } else {
            std::ptr::null_mut()
        }
    }
}

crate::proofs::reporting! {
    fn u10_display() {
        let local = kani::any();
        let time = u64::from(kani::any::<u32>()) + 1;
        let mut dest = zero_tm();
        unsafe {
            EXPECT = &raw mut dest;
            INPUT = time as i64 + if local { 0 } else { 3600 };
            DISPLAY = true;
        }
        let calendar = display_calendar(time, 100, local, &mut dest);
        assert!(unsafe { FILLED }, "display uses filled calendar");
        let retry = unsafe { CALLS == 2 };
        assert!(calendar == if retry { (0, 1970, 1, 1) } else { (100, 2025, 1, 7) });
        kani::cover!(retry);
        kani::cover!(!retry);
        kani::cover!(true, "the end is reached");
    }
}

#[kani::proof]
fn u10_calendar() {
    let mut dest = zero_tm();
    let time = kani::any();
    unsafe {
        EXPECT = &raw mut dest;
        INPUT = time;
    }
    let local = kani::any();
    let ok = if local { localtime(time, &mut dest) } else { gmtime(time, &mut dest) };
    assert!(ok == unsafe { FILLED }, "conversion succeeds iff filled");
    if ok {
        assert!(dest.tm_year == 125 && dest.tm_mday == 7);
    }
    if local {
        kani::cover!(ok, "local success");
        kani::cover!(!ok, "local failure");
    } else {
        kani::cover!(ok, "UTC success");
        kani::cover!(!ok, "UTC failure");
    }
    kani::cover!(true, "the end is reached");
}
