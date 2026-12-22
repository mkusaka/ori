//! Detecting changed files by their stat data. Ported from statinfo.c.

use crate::object::{S_IFMT, S_IFREG};
use crate::repository::the_repository;
use libc::stat as Stat;

/// `struct stat_data`: only the low 32 bits of every value are kept.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct StatData {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
}

pub const MTIME_CHANGED: u32 = 0x0001;
pub const CTIME_CHANGED: u32 = 0x0002;
pub const OWNER_CHANGED: u32 = 0x0004;
pub const MODE_CHANGED: u32 = 0x0008;
pub const INODE_CHANGED: u32 = 0x0010;
pub const DATA_CHANGED: u32 = 0x0020;
pub const TYPE_CHANGED: u32 = 0x0040;

fn munge_st_size(st_size: libc::off_t) -> u32 {
    // If the file is an exact multiple of 4 GiB, modify the value so it
    // doesn't get marked as racily clean (zero).
    let size = st_size as u32;
    if size == 0 && st_size != 0 { 0x8000_0000 } else { size }
}

/// The configuration of [`StatData::compare`], which is bound to the main
/// thread; pass a copy to other threads.
#[derive(Clone, Copy, Debug)]
pub struct StatConfig {
    pub trust_ctime: bool,
    pub check_stat: bool,
    pub use_nanosec: bool,
}

impl StatConfig {
    pub fn current() -> StatConfig {
        let cfg = the_repository().cfg();
        StatConfig {
            trust_ctime: cfg.trust_ctime.get(),
            check_stat: cfg.check_stat.get(),
            use_nanosec: cfg.use_nanosec.get(),
        }
    }
}

impl StatData {
    /// `fill_stat_data()`
    pub fn new(st: &Stat) -> StatData {
        StatData {
            ctime_sec: st.st_ctime as u32,
            ctime_nsec: st.st_ctime_nsec as u32,
            mtime_sec: st.st_mtime as u32,
            mtime_nsec: st.st_mtime_nsec as u32,
            dev: st.st_dev as u32,
            ino: st.st_ino as u32,
            uid: st.st_uid,
            gid: st.st_gid,
            size: munge_st_size(st.st_size),
        }
    }

    /// `fake_lstat_data()`: the inverse of [`StatData::new`], as far as needed
    /// to fool `ie_match_stat()`.
    pub fn fake_lstat(&self, st: &mut Stat) {
        st.st_ctime = self.ctime_sec.into();
        st.st_mtime = self.mtime_sec.into();
        st.st_ctime_nsec = self.ctime_nsec.into();
        st.st_mtime_nsec = self.mtime_nsec.into();
        st.st_dev = self.dev as _;
        st.st_ino = self.ino.into();
        st.st_uid = self.uid;
        st.st_gid = self.gid;
        st.st_size = self.size.into();
    }

    /// `match_stat_data()`: how the file has changed since `self` was filled.
    pub fn compare(&self, st: &Stat) -> u32 {
        self.compare_with(st, StatConfig::current())
    }

    pub fn compare_with(&self, st: &Stat, cfg: StatConfig) -> u32 {
        let new = StatData::new(st);
        let StatConfig { trust_ctime, check_stat, use_nanosec } = cfg;
        let mut changed = 0;
        if self.mtime_sec != new.mtime_sec {
            changed |= MTIME_CHANGED;
        }
        if trust_ctime && check_stat && self.ctime_sec != new.ctime_sec {
            changed |= CTIME_CHANGED;
        }
        if use_nanosec {
            if check_stat && self.mtime_nsec != new.mtime_nsec {
                changed |= MTIME_CHANGED;
            }
            if trust_ctime && check_stat && self.ctime_nsec != new.ctime_nsec {
                changed |= CTIME_CHANGED;
            }
        }
        // The device is not compared: it is not stable on network filesystems.
        if check_stat {
            if self.uid != new.uid || self.gid != new.gid {
                changed |= OWNER_CHANGED;
            }
            if self.ino != new.ino {
                changed |= INODE_CHANGED;
            }
        }
        if self.size != new.size {
            changed |= DATA_CHANGED;
        }
        changed
    }
}

/// `struct stat_validity`: whether a file has changed since last checked. A
/// missing or inaccessible file matches the initial state.
#[derive(Default, Debug)]
pub struct StatValidity(Option<StatData>);

impl StatValidity {
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// `stat_validity_check()`
    pub fn check(&self, path: &[u8]) -> bool {
        match (crate::wrapper::stat(path), &self.0) {
            (None, sd) => sd.is_none(),
            (Some(_), None) => false,
            (Some(st), Some(sd)) => u32::from(st.st_mode) & S_IFMT == S_IFREG && sd.compare(&st) == 0,
        }
    }

    /// `stat_validity_update()`
    pub fn update(&mut self, fd: i32) {
        self.0 = crate::wrapper::fstat(fd)
            .filter(|st| u32::from(st.st_mode) & S_IFMT == S_IFREG)
            .map(|st| StatData::new(&st));
    }
}
