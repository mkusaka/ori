//! Stat cache policy, independent of worktree I/O.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Timestamp {
    pub sec: u32,
    pub nsec: u32,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StatData {
    pub ctime: Timestamp,
    pub mtime: Timestamp,
    pub dev: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug)]
pub struct StatOptions {
    pub check_stat: bool,
    pub trust_ctime: bool,
    pub file_mode: bool,
    pub symlinks: bool,
    pub nanoseconds: bool,
    pub check_device: bool,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    Clean,
    CheckContent,
    TypeChanged,
    ModeChanged,
    DataChanged,
}

#[cfg(verus_only)]
verus! {
    pub open spec fn agrees(a: StatData, b: StatData, opts: StatOptions) -> bool {
        &&& a.size == b.size
        &&& a.mtime.sec == b.mtime.sec
        &&& opts.check_stat ==> {
            &&& a.uid == b.uid && a.gid == b.gid && a.ino == b.ino
            &&& opts.check_device ==> a.dev == b.dev
            &&& opts.nanoseconds ==> a.mtime.nsec == b.mtime.nsec
            &&& opts.trust_ctime ==> a.ctime.sec == b.ctime.sec
            &&& opts.trust_ctime && opts.nanoseconds ==> a.ctime.nsec == b.ctime.nsec
        }
    }

    pub open spec fn decision(a: StatData, b: StatData, mode: u32, disk: u32,
        opts: StatOptions, empty: bool, changed: bool) -> Comparison {
        let kind = mode & 0o170000u32;
        let actual = disk & 0o170000u32;
        let regular = kind == 0o100000 && actual == 0o100000;
        let link = kind == 0o120000 && (actual == 0o120000 || !opts.symlinks && actual == 0o100000);
        if kind == 0o160000 && actual == 0o040000 {
            if changed { Comparison::DataChanged } else { Comparison::Clean }
        } else if !regular && !link { Comparison::TypeChanged }
        else if regular && opts.file_mode && (mode & 0o100) != (disk & 0o100) { Comparison::ModeChanged }
        else if a.size == 0 && !empty { Comparison::DataChanged }
        else if !agrees(a, b, opts) { Comparison::CheckContent }
        else { Comparison::Clean }
    }
}

impl StatData {
    // Zero is reserved for empty files and smudged entries.
    #[cfg_attr(verus_only, verus_verify)]
    pub fn stored_size(bytes: u64) -> u32 {
        let size = match bytes as u32 {
            0 if bytes != 0 => 1 << 31,
            low => low,
        };
        #[cfg(verus_only)]
        proof! {
            assert(bytes as u32 == (bytes % 0x100000000u64) as u32) by (bit_vector);
            assert(1u32 << 31 == 0x80000000u32) by (bit_vector);
            assert((size == 0) == (bytes == 0));
            assert(size == if bytes != 0 && bytes % 0x100000000 == 0 { 0x80000000u64 } else { bytes % 0x100000000 });
        }
        size
    }

    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures ret == (mode & 0o170000 != 0o160000 && index.sec != 0 &&
            (self.mtime.sec > index.sec || self.mtime.sec == index.sec && (!nanos || self.mtime.nsec >= index.nsec))),
    ))]
    #[inline]
    pub fn is_racy(&self, mode: u32, index: Timestamp, nanos: bool) -> bool {
        mode & 0o170000 != 0o160000
            && index.sec != 0
            && if nanos && self.mtime.sec == index.sec {
                self.mtime.nsec >= index.nsec
            } else {
                self.mtime.sec >= index.sec
            }
    }

    #[cfg_attr(verus_only, verus_spec(ret => ensures ret == agrees(*self, *actual, opts)))]
    pub fn matches(&self, actual: &Self, opts: StatOptions) -> bool {
        self.size == actual.size
            && self.mtime.sec == actual.mtime.sec
            && (!opts.check_stat
                || ((!opts.nanoseconds | (self.mtime.nsec == actual.mtime.nsec))
                    && (!opts.trust_ctime
                        || (self.ctime.sec == actual.ctime.sec
                            && (!opts.nanoseconds | (self.ctime.nsec == actual.ctime.nsec))))
                    && self.uid == actual.uid
                    && self.gid == actual.gid
                    && self.ino == actual.ino
                    && (!opts.check_device || self.dev == actual.dev)))
    }

    /// `gitlink_changed` compares the submodule HEAD, not directory metadata.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures ret == decision(*self, *actual, mode, disk_mode, opts, empty_blob, gitlink_changed),
    ))]
    pub fn compare(
        &self,
        mode: u32,
        actual: &Self,
        disk_mode: u32,
        opts: StatOptions,
        empty_blob: bool,
        gitlink_changed: bool,
    ) -> Comparison {
        use Comparison::{CheckContent, Clean, DataChanged, ModeChanged, TypeChanged};
        #[cfg(verus_only)]
        proof! {
            assert(((mode ^ disk_mode) & 0o100 != 0) == ((mode & 0o100) != (disk_mode & 0o100))) by (bit_vector);
        }
        match (mode & 0o170000, disk_mode & 0o170000) {
            (0o160000, 0o040000) => return if gitlink_changed { DataChanged } else { Clean },
            (0o100000, 0o100000) => {
                if opts.file_mode && (mode ^ disk_mode) & 0o100 != 0 {
                    return ModeChanged;
                }
            }
            (0o120000, 0o120000) => (),
            (0o120000, 0o100000) if !opts.symlinks => (),
            _ => return TypeChanged,
        }
        if self.size == 0 && !empty_blob {
            DataChanged
        } else if self.matches(actual, opts) {
            Clean
        } else {
            CheckContent
        }
    }
}

#[cfg(unix)]
impl From<&std::fs::Metadata> for StatData {
    fn from(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            ctime: Timestamp { sec: m.ctime() as u32, nsec: m.ctime_nsec() as u32 },
            mtime: Timestamp { sec: m.mtime() as u32, nsec: m.mtime_nsec() as u32 },
            dev: m.dev() as u32,
            ino: m.ino() as u32,
            uid: m.uid(),
            gid: m.gid(),
            size: Self::stored_size(m.size()),
        }
    }
}

#[test]
fn matching_metadata_cannot_clear_a_smudged_nonempty_blob() {
    let t = Timestamp { sec: 9, nsec: 12 };
    let saved = StatData { mtime: t, ctime: t, ..Default::default() };
    let actual = StatData { ctime: Timestamp { nsec: 13, ..t }, ..saved };
    let strict = StatOptions {
        check_stat: true,
        trust_ctime: true,
        file_mode: true,
        symlinks: true,
        nanoseconds: true,
        check_device: true,
    };
    let compare = |opts, empty| saved.compare(0o100644, &actual, 0o100644, opts, empty, false);
    assert_eq!(compare(strict, true), Comparison::CheckContent);
    for opts in [
        StatOptions { trust_ctime: false, ..strict },
        StatOptions { nanoseconds: false, ..strict },
        StatOptions { check_stat: false, ..strict },
    ] {
        assert_eq!(compare(opts, true), Comparison::Clean);
        assert_eq!(compare(opts, false), Comparison::DataChanged);
    }
    assert!(saved.is_racy(0o100644, t, true));
    assert!(!saved.is_racy(0o100644, Timestamp::default(), true));
}

#[test]
fn granularity_and_size() {
    assert_eq!(StatData::stored_size(1 << 32), 1 << 31);
    assert_eq!(StatData::stored_size((1 << 32) + 7), 7);
    let t = Timestamp { sec: 1, nsec: 2 };
    let a = StatData { mtime: t, ..StatData::default() };
    let b = StatData { mtime: Timestamp { nsec: 3, ..t }, ..a };
    assert!(a.is_racy(0o100644, t, true));
    assert!(!a.is_racy(0o160000, t, true));
    assert!(!a.is_racy(0o100644, b.mtime, true));
    assert!(a.is_racy(0o100644, b.mtime, false));
    let opts = StatOptions {
        check_stat: true,
        trust_ctime: true,
        file_mode: true,
        symlinks: true,
        nanoseconds: true,
        check_device: false,
    };
    assert!(!a.matches(&b, opts));
    assert!(a.matches(&b, StatOptions { check_stat: false, ..opts }));
}
