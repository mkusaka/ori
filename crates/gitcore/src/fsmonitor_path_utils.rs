//! What is known about the file system of a path. Ported from
//! compat/fsmonitor/fsm-path-utils-darwin.c and fsm-path-utils-linux.c.

use crate::fsmonitor::TRACE_FSMONITOR;

use crate::usage::{b, errno, set_errno, strerror};
use crate::wrapper::cstr;

/// `struct fs_info`
pub struct FsInfo {
    pub is_remote: bool,
    pub typename: Vec<u8>,
}

/// `struct alias_info`; empty if there is no alias.
#[derive(Default, Clone, Debug)]
pub struct AliasInfo {
    pub alias: Vec<u8>,
    pub points_to: Vec<u8>,
}

fn statfs(path: &[u8]) -> Option<libc::statfs> {
    // SAFETY: the structure consists of integers and arrays of them.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is NUL-terminated and the structure outlives the call.
    (unsafe { libc::statfs(cstr(path).as_ptr(), &mut fs) } == 0).then_some(fs)
}

/// `fsmonitor__get_fs_info()`
pub fn get_fs_info(path: &[u8]) -> Option<FsInfo> {
    let Some(fs) = statfs(path) else {
        let saved_errno = errno();
        trace_printf_key!(&TRACE_FSMONITOR, "statfs('{}') failed: {}", b(path), strerror(saved_errno));
        set_errno(saved_errno);
        return None;
    };
    Some(os::fs_info(path, &fs))
}

/// `fsmonitor__is_fs_remote()`; `None` on error.
pub fn is_fs_remote(path: &[u8]) -> Option<bool> {
    get_fs_info(path).map(|fs| fs.is_remote)
}

pub use os::{get_alias, resolve_alias};

#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use crate::dir::read_dir;
    use crate::object::{S_IFLNK, S_IFMT};
    use crate::strbuf::readlink;
    use crate::wrapper::lstat;

    pub(super) fn fs_info(path: &[u8], fs: &libc::statfs) -> FsInfo {
        let typename: Vec<u8> = fs.f_fstypename.iter().map(|&c| c as u8).take_while(|&c| c != 0).collect();
        trace_printf_key!(
            &TRACE_FSMONITOR,
            "statfs('{}') [type 0x{:08x}][flags 0x{:08x}] '{}'",
            b(path),
            fs.f_type,
            fs.f_flags,
            b(&typename)
        );
        let is_remote = fs.f_flags & libc::MNT_LOCAL as u32 == 0;
        trace_printf_key!(&TRACE_FSMONITOR, "'{}' is_remote: {}", b(path), i32::from(is_remote));
        FsInfo { is_remote, typename }
    }

    /// `fsmonitor__get_alias()`; `None` on error.
    ///
    /// Scan the root directory for synthetic firmlinks that when resolved are a
    /// prefix of the path, stopping at the first one found.
    ///
    /// Some information about firmlinks and synthetic firmlinks:
    /// https://eclecticlight.co/2020/01/23/catalina-boot-volumes/
    ///
    /// macOS no longer allows symlinks in the root directory; any link found
    /// there is therefore a synthetic firmlink.
    ///
    /// If this function gets called often, will want to cache all the firmlink
    /// information, but for now there is only one caller of this function.
    ///
    /// If there is more than one alias for the path, that is another matter
    /// altogether.
    pub fn get_alias(path: &[u8]) -> Option<AliasInfo> {
        let Some(dir) = read_dir(b"/") else {
            error_errno!("opendir('{}') failed", "/");
            return None;
        };
        for de in dir {
            let alias = [b"/", de.name.as_slice()].concat();
            let Some(st) = lstat(&alias) else {
                error_errno!("lstat('{}') failed", b(&alias));
                return None;
            };
            if u32::from(st.st_mode) & S_IFMT != S_IFLNK {
                continue;
            }
            let Some(points_to) = readlink(&alias) else {
                error_errno!("strbuf_readlink('{}') failed", b(&alias));
                return None;
            };
            if path.strip_prefix(points_to.as_slice()).is_some_and(|rest| rest.starts_with(b"/")) {
                trace_printf_key!(
                    &TRACE_FSMONITOR,
                    "Found alias for '{}' : '{}' -> '{}'",
                    b(path),
                    b(&alias),
                    b(&points_to)
                );
                return Some(AliasInfo { alias, points_to });
            }
        }
        Some(AliasInfo::default())
    }

    /// `fsmonitor__resolve_alias()`
    pub fn resolve_alias(path: &[u8], info: &AliasInfo) -> Option<Vec<u8>> {
        if info.alias.is_empty() {
            return None;
        }
        let remainder = path.strip_prefix(info.alias.as_slice()).filter(|rest| rest.starts_with(b"/"))?;
        Some([&info.points_to, remainder].concat())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;

    /// The names of the remote file systems in `is_remote_fs()`, by their magic
    /// numbers.
    const REMOTE: [(u64, &str); 7] = [
        (0xff53_4d42, "cifs"),
        (0x517b, "smb"),
        (0xfe53_4d42, "smb2"),
        (0x6969, "nfs"),
        (0x5346_414f, "afs"),
        (0x7375_7245, "coda"),
        (0x6573_5546, "fuse"),
    ];

    /// Find the mount point for a given path by reading /proc/mounts.
    ///
    /// statfs(2) gives us f_type (the magic number) but not the human-readable
    /// filesystem type string.  We scan /proc/mounts to find the mount entry
    /// whose path is the longest prefix of ours and whose f_fsid matches, which
    /// gives us the fstype string (e.g. "nfs", "ext4") for logging.
    fn find_mount(path: &[u8], path_fs: &libc::statfs) -> Option<Vec<u8>> {
        // The type has no public fields; compare it as bytes, like C.
        fn fsid(fs: &libc::statfs) -> [u8; size_of::<libc::fsid_t>()] {
            // SAFETY: the type consists of two integers.
            unsafe { std::mem::transmute(fs.f_fsid) }
        }
        let mounts = std::fs::read("/proc/mounts").ok()?;
        let mut longest = 0;
        let mut found = None;
        for line in mounts.split(|&c| c == b'\n') {
            // Parse mount entry: device mountpoint fstype options dump pass
            let mut fields = line.split(|&c| c == b' ').skip(1);
            let (Some(mountpoint), Some(fstype)) = (fields.next(), fields.next()) else { continue };
            // Check if this mount point is a prefix of our path
            let is_prefix = path.strip_prefix(mountpoint).is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"));
            // Keep the longest matching mount point
            if is_prefix
                && mountpoint.len() > longest
                && statfs(mountpoint).is_some_and(|fs| fsid(&fs) == fsid(path_fs))
            {
                longest = mountpoint.len();
                found = Some(fstype.to_vec());
            }
        }
        found.filter(|fstype| !fstype.is_empty())
    }

    pub(super) fn fs_info(path: &[u8], fs: &libc::statfs) -> FsInfo {
        let f_type = fs.f_type as u64;
        trace_printf_key!(&TRACE_FSMONITOR, "statfs('{}') [type 0x{:08x}]", b(path), f_type);
        let remote = REMOTE.iter().find(|(magic, _)| *magic == f_type);
        // Try to get filesystem type from /proc/mounts for a more descriptive
        // name.
        let typename =
            find_mount(path, fs).unwrap_or_else(|| remote.map_or("unknown", |(_, name)| name).as_bytes().to_vec());
        let is_remote = remote.is_some();
        trace_printf_key!(
            &TRACE_FSMONITOR,
            "'{}' is_remote: {}, typename: {}",
            b(path),
            i32::from(is_remote),
            b(&typename)
        );
        FsInfo { is_remote, typename }
    }

    /// Linux has no firmlinks like macOS.
    pub fn get_alias(_path: &[u8]) -> Option<AliasInfo> {
        Some(AliasInfo::default())
    }

    /// Linux has no firmlinks like macOS.
    pub fn resolve_alias(_path: &[u8], _info: &AliasInfo) -> Option<Vec<u8>> {
        None
    }
}
