//! Archives of information about a repository. Ported from diagnose.c and
//! compat/disk.h.

use crate::abspath::{absolute_path, realpath};
use crate::archive::{archive_zip::init_zip_archiver, write_archive};
use crate::dir::{get_dtype, read_dir};
use crate::help::get_version_info;
use crate::hex::hex_to_bytes;
use crate::odb::source_files::OdbFilesDir;
use crate::packfile::for_each_file_in_pack_dir;
use crate::parse_options::Opt;
use crate::repository::Repository;
use crate::setup::have_repository;
use crate::strbuf;
use crate::usage::{b, errno};
use crate::wrapper::{close, cstr, stat, xopen};
use crate::write_or_die::write_or_die;
use std::cell::Cell;

/// `enum diagnose_mode`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiagnoseMode {
    None,
    Stats,
    All,
}

/// The callback of an option that takes a mode.
pub fn option_parse_diagnose(diagnose: &Cell<DiagnoseMode>, opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> i32 {
    diagnose.set(match arg {
        None if unset => DiagnoseMode::None,
        None | Some(b"stats") => DiagnoseMode::Stats,
        Some(b"all") => DiagnoseMode::All,
        Some(arg) => return error!("invalid --{} value '{}'", b(opt.long()), b(arg)),
    });
    0
}

/// `get_disk_info()`
fn get_disk_info(out: &mut Vec<u8>) {
    let path = realpath(b".");
    // SAFETY: all zeros is a valid value, which the call fills; the path ends
    // in a NUL.
    let (res, stat) = unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(cstr(&path).as_ptr(), &mut stat), stat)
    };
    if res < 0 {
        error_errno!("could not determine free disk size for '{}'", b(&path));
        return;
    }
    addf!(*out, "Available space on '{}': ", b(&path));
    strbuf::add_humanised_bytes(out, (stat.f_bsize as i64).wrapping_mul(stat.f_bavail as i64), false);
    addf!(*out, " (mount flags 0x{:x})\n", stat.f_flag);
}

fn dir_file_stats(source: &OdbFilesDir, buf: &mut Vec<u8>) {
    addf!(*buf, "Contents of {}:\n", b(source.abspath()));
    for_each_file_in_pack_dir(source.abspath(), &mut |full_path, file_name| {
        if let Some(st) = stat(full_path) {
            buf.extend_from_slice(file_name);
            buf.resize(buf.len() + 70usize.saturating_sub(file_name.len()), b' ');
            addf!(*buf, " {:16}\n", st.st_size);
        }
    });
}

fn count_files(path: &[u8]) -> i32 {
    let Some(dir) = read_dir(path) else { return 0 };
    dir.filter(|e| get_dtype(e, path, false) == libc::DT_REG).count() as i32
}

fn loose_objs_stats(buf: &mut Vec<u8>, path: &[u8]) {
    let Some(dir) = read_dir(path) else { return };
    let mut path = absolute_path(path);
    addf!(*buf, "Object directory stats for {}:\n", b(&path));
    path.push(b'/');
    let base_path_len = path.len();
    let mut total = 0;
    for e in dir {
        // As in C, the path is reset only after the entry was looked at.
        if get_dtype(&e, &path, false) == libc::DT_DIR && e.name.len() == 2 && hex_to_bytes(&mut [0], &e.name) {
            path.truncate(base_path_len);
            path.extend_from_slice(&e.name);
            path.push(b'/');
            let count = count_files(&path);
            total += count;
            addf!(*buf, "{} : {:7} files\n", b(&e.name), count);
        }
    }
    addf!(*buf, "Total: {} loose objects", total);
}

/// False after an error was reported.
fn add_directory_to_archiver(archiver_args: &mut Vec<Vec<u8>>, path: &[u8], recurse: bool) -> bool {
    let at_root = path.is_empty();
    let dir_path: &[u8] = if at_root { b"." } else { path };
    let Some(dir) = read_dir(dir_path) else {
        if errno() == libc::ENOENT {
            warning!("could not archive missing directory '{}'", b(path));
            return true;
        }
        error_errno!("could not open directory '{}'", b(path));
        return false;
    };
    let prefix = if at_root { Vec::new() } else { [path, b"/"].concat() };
    archiver_args.push(xstrfmt!("--prefix={}", b(&prefix)));
    let mut abspath = absolute_path(dir_path);
    abspath.push(b'/');
    for e in dir {
        let path = [&prefix[..], &e.name].concat();
        match get_dtype(&e, &abspath, false) {
            libc::DT_REG => archiver_args.push(xstrfmt!("--add-file={}", b(&path))),
            libc::DT_DIR => {
                if recurse && !add_directory_to_archiver(archiver_args, &path, recurse) {
                    return false;
                }
            }
            _ => warning!("skipping '{}', which is neither file nor directory", b(&path)),
        }
    }
    true
}

const ARCHIVE_DIRS: [(&str, bool); 5] =
    [(".git", false), (".git/hooks", false), (".git/info", false), (".git/logs", true), (".git/objects/info", false)];

fn write_diagnostics(r: &'static Repository, stdout_fd: i32, zip_path: &[u8], mode: DiagnoseMode) -> i32 {
    init_zip_archiver();
    let mut archiver_args = vec![b"git-diagnose".to_vec(), b"--format=zip".to_vec()];

    let mut buf = b"Collecting diagnostic info\n\n".to_vec();
    get_version_info(&mut buf, true);
    addf!(buf, "Repository root: {}\n", b(r.work_tree().unwrap_or(b"(null)")));
    get_disk_info(&mut buf);
    write_or_die(stdout_fd, &buf);
    archiver_args.push([b"--add-virtual-file=diagnostics.log:", &buf[..]].concat());

    // Upstream crashes here without a repository.
    if !have_repository() {
        die!("not a git repository");
    }
    let mut buf = b"--add-virtual-file=packs-local.txt:".to_vec();
    for dir in r.objects().source().files().dirs() {
        dir_file_stats(dir, &mut buf);
    }
    archiver_args.push(buf);

    let mut buf = b"--add-virtual-file=objects-local.txt:".to_vec();
    loose_objs_stats(&mut buf, b".git/objects");
    archiver_args.push(buf);

    // Only include this if explicitly requested
    if mode == DiagnoseMode::All {
        for (path, recursive) in ARCHIVE_DIRS {
            if !add_directory_to_archiver(&mut archiver_args, path.as_bytes(), recursive) {
                return error_errno!("could not add directory '{}' to archiver", path);
            }
        }
    }
    let tree = r.hash_algo().empty_tree().to_string().into_bytes();
    archiver_args.extend([b"--prefix=".to_vec(), tree, b"--".to_vec()]);

    let res = write_archive(archiver_args, None, Some(r), None, false);
    if res != 0 {
        error!("failed to write archive");
        return res;
    }
    eprintf!("\nDiagnostics complete.\nAll of the gathered info is captured in '{}'\n", b(zip_path));
    0
}

/// Returns nonzero after an error was reported.
pub fn create_diagnostics_archive(r: &'static Repository, zip_path: &[u8], mode: DiagnoseMode) -> i32 {
    if mode == DiagnoseMode::None {
        return 0;
    }
    // SAFETY: takes no pointers.
    let dup2 = |from: i32, to: i32| unsafe { libc::dup2(from, to) };
    // SAFETY: takes no pointers.
    let stdout_fd = unsafe { libc::dup(1) };
    if stdout_fd < 0 {
        return error_errno!("could not duplicate stdout");
    }
    let archiver_fd = xopen(zip_path, libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC, 0o666);
    let res = if dup2(archiver_fd, 1) < 0 {
        error_errno!("could not redirect output")
    } else {
        write_diagnostics(r, stdout_fd, zip_path, mode)
    };
    dup2(stdout_fd, 1);
    close(stdout_fd);
    close(archiver_fd);
    res
}
