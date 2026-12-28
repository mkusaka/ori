//! Stat cache policy, independent of worktree I/O.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Timestamp {
    pub sec: u32,
    pub nsec: u32,
}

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

#[derive(Clone, Copy, Debug)]
pub struct StatOptions {
    pub check_stat: bool,
    pub trust_ctime: bool,
    pub file_mode: bool,
    pub symlinks: bool,
    pub nanoseconds: bool,
    pub check_device: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    Clean,
    CheckContent,
    TypeChanged,
    ModeChanged,
    DataChanged,
}

impl StatData {
    // Zero is reserved for empty files and smudged entries.
    pub fn stored_size(bytes: u64) -> u32 {
        match bytes as u32 {
            0 if bytes != 0 => 1 << 31,
            low => low,
        }
    }

    #[inline]
    pub fn is_racy(&self, mode: u32, index: Timestamp, nanos: bool) -> bool {
        mode & 0o170000 != 0o160000
            && index.sec != 0
            && if nanos { self.mtime >= index } else { self.mtime.sec >= index.sec }
    }

    pub fn matches(&self, actual: &Self, opts: StatOptions) -> bool {
        let same_time = |a: Timestamp, b: Timestamp| a.sec == b.sec && (!opts.nanoseconds || a.nsec == b.nsec);
        self.size == actual.size
            && self.mtime.sec == actual.mtime.sec
            && (!opts.check_stat
                || (same_time(self.mtime, actual.mtime)
                    && (!opts.trust_ctime || same_time(self.ctime, actual.ctime))
                    && self.uid == actual.uid
                    && self.gid == actual.gid
                    && self.ino == actual.ino
                    && (!opts.check_device || self.dev == actual.dev)))
    }

    /// `gitlink_changed` compares the submodule HEAD, not directory metadata.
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
