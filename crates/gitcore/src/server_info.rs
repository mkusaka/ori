//! Files for clients of dumb servers, which cannot list references and packs
//! themselves. Ported from server-info.c.

use crate::object::ObjectType;
use crate::packfile::{PackedGit, repo_packs};
use crate::path::{adjust_shared_perm, file_exists, repo_git_path, safe_create_leading_directories};
use crate::refs::{Reference, get_main_ref_store};
use crate::repository::Repository;
use crate::stdio::Stream;
use crate::strbuf;
use crate::tag::deref_tag;
use crate::tempfile::mks_tempfile_sm;
use crate::usage::b;
use crate::wrapper::{fopen_or_warn, fstat, unlink_or_warn};

/// `struct update_info_ctx`
struct UpdateInfoCtx<'a> {
    cur_fp: &'a mut Stream,
    cur_len: i64,
    /// Becomes `None` if it differs from `cur_fp`.
    old_fp: Option<Stream>,
}

impl UpdateInfoCtx<'_> {
    /// `uic_printf()`: writes the line and compares it with the old file.
    fn write(&mut self, cur: &[u8]) -> bool {
        if let Some(old_fp) = &mut self.old_fp {
            let mut old = vec![0; cur.len()];
            if old_fp.read(&mut old) != cur.len() || old != cur {
                self.old_fp = None;
            }
        }
        self.cur_fp.write(cur);
        self.cur_len += cur.len() as i64;
        !self.cur_fp.error()
    }
}

/// Creates the file `path` by writing to a temporary file and renaming it into
/// place. The contents of the file come from `generate`, which returns false if
/// it encounters an error.
fn update_info_file(
    r: &'static Repository,
    path: &[u8],
    generate: impl FnOnce(&mut UpdateInfoCtx<'_>) -> bool,
    force: bool,
) -> bool {
    let _ = safe_create_leading_directories(Some(r), path);
    let Some(mut f) = mks_tempfile_sm(&mkpath!("{}_XXXXXX", b(path)), 0, 0o666) else {
        error_errno!(raw "unable to update {}", b(path));
        return false;
    };
    // no problem on ENOENT and old_fp == None, it's stale, now
    let old_fp = if force { None } else { fopen_or_warn(path) };
    let mut uic = UpdateInfoCtx { cur_fp: f.fdopen(), cur_len: 0, old_fp };

    // write() will compare incrementally against old_fp
    // and mark uic as stale if needed
    let ok = generate(&mut uic);
    if ok {
        // new file may be shorter than the old one, check here
        let stale = uic.old_fp.is_none_or(|old| fstat(old.fd()).is_none_or(|st| st.st_size != uic.cur_len));
        if stale {
            // Like upstream, does not report these failures.
            if adjust_shared_perm(r, f.path()) < 0 || !f.rename(path) {
                f.delete();
            }
        } else {
            f.delete();
        }
    }
    if !ok {
        error_errno!(raw "unable to update {}", b(path));
        f.delete();
    }
    ok
}

fn add_info_ref(r: &'static Repository, reference: &Reference<'_>, uic: &mut UpdateInfoCtx<'_>) -> bool {
    let Some(o) = r.parse_object(&reference.oid) else { return false };
    if !uic.write(&xstrfmt!("{}\t{}\n", reference.oid, b(reference.name))) {
        return false;
    }
    if o.type_() == ObjectType::Tag
        && let Some(o) = deref_tag(r, Some(o), Some(reference.name))
    {
        return uic.write(&xstrfmt!("{}\t{}^{{}}\n", o.oid, b(reference.name)));
    }
    true
}

fn update_info_refs(r: &'static Repository, force: bool) -> bool {
    let generate = |uic: &mut UpdateInfoCtx<'_>| {
        get_main_ref_store(r).for_each_ref(&mut |reference| if add_info_ref(r, reference, uic) { 0 } else { -1 }) == 0
    };
    update_info_file(r, &repo_git_path(r, "info/refs"), generate, force)
}

// packs

/// `struct pack_info`
struct PackInfo {
    p: &'static PackedGit,
    /// The position in the old file.
    old_num: Option<usize>,
}

/// Returns false when we detect that the info in the old file is useless.
fn read_pack_info_file(infofile: &[u8], info: &mut [PackInfo]) -> bool {
    let Some(mut fp) = fopen_or_warn(infofile) else {
        return false; // nonexistent is not an error.
    };
    let mut line = Vec::new();
    let mut old_cnt = 0;
    while strbuf::getline(&mut line, &mut fp) {
        if line.is_empty() {
            continue;
        }
        let line = strbuf::until_nul(&line);
        if let Some(name) = line.strip_prefix(b"P ") {
            // P name
            let Some(i) = info.iter_mut().find(|i| i.p.basename() == name) else {
                // The file describes a pack that is no longer here
                return false;
            };
            i.old_num = Some(old_cnt);
            old_cnt += 1;
        } else if matches!(line.first(), Some(b'D' | b'T')) {
            // we used to emit D but that was misguided.
            // we used to emit T but nobody uses it.
            return false;
        } else {
            error!("unrecognized: {}", b(line));
        }
    }
    true
}

fn init_pack_info(r: &'static Repository, infofile: &[u8], force: bool) -> Vec<PackInfo> {
    // we ignore things on alternate path since they are
    // not available to the pullers in general.
    let packs = repo_packs(r).into_iter().filter(|p| p.pack_local.get() && file_exists(&p.pack_name));
    let mut info: Vec<PackInfo> = packs.map(|p| PackInfo { p, old_num: None }).collect();
    if force || !read_pack_info_file(infofile, &mut info) {
        info.iter_mut().for_each(|i| i.old_num = None);
    }
    // Keep the order in the original; packs that were not there are obviously
    // newer. Unlike upstream, which compares addresses, keep those in the order
    // of the list of packs.
    info.sort_by_key(|i| i.old_num.unwrap_or(usize::MAX));
    info
}

fn update_info_packs(r: &'static Repository, force: bool) -> bool {
    let infofile = mkpath!("{}/info/packs", b(r.objects().source_path()));
    let info = init_pack_info(r, &infofile, force);
    let generate = |uic: &mut UpdateInfoCtx<'_>| {
        info.iter().all(|i| uic.write(&xstrfmt!("P {}\n", b(i.p.basename())))) && uic.write(b"\n")
    };
    update_info_file(r, &infofile, generate, force)
}

// public

/// `update_server_info()`: whether both files are up to date.
pub fn update_server_info(r: &'static Repository, force: bool) -> bool {
    // We would add more dumb-server support files later,
    // including index of available pack files and their
    // intended audiences.
    let ok = update_info_refs(r, force) & update_info_packs(r, force);

    // remove leftover rev-cache file if there is any
    unlink_or_warn(&repo_git_path(r, "info/rev-cache"));
    ok
}
