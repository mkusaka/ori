//! Writes the results to the working tree and the index.

use super::{ApplyState, Patch, VERBOSITY_NORMAL, VERBOSITY_SILENT, or_null};
use crate::cache_entry::{CE_INTENT_TO_ADD, create_ce_flags};
use crate::convert::convert_to_working_tree;
use crate::cstdlib::{at, c_str};
use crate::dir::remove_path;
use crate::entry::remove_or_warn;
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::lockfile::{LOCK_DIE_ON_ERROR, LockFile};
use crate::object::{ObjectType, S_IFLNK, S_IFMT, S_IFREG, create_ce_mode, s_isgitlink};
use crate::object_name::repo_get_oid_blob;
use crate::path::{cleanup_path, safe_create_leading_directories};
use crate::read_cache::{ADD_CACHE_OK_TO_ADD, COMMIT_LOCK, IndexState, set_object_name_for_intent_to_add_entry};
use crate::repository::the_repository;
use crate::rerere::repo_rerere;
use crate::stdio::Stream;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{
    close, lstat, mkdir, open, rename, rmdir, s_isdir, symlink, unlink, unlink_or_warn, write_in_full,
};

/// How `try_create_file()` failed.
enum CreateError {
    /// The error has been reported.
    Fatal,
    /// `errno` may tell how to go on.
    Retry,
}

fn preimage_oid_in_gitlink_patch(p: &Patch<'_>) -> Option<ObjectId> {
    // A usable gitlink patch has only one fragment (hunk) that looks like:
    // @@ -1 +1 @@
    // -Subproject commit <old sha1>
    // +Subproject commit <new sha1>
    // or
    // @@ -1 +0,0 @@
    // -Subproject commit <old sha1>
    // for a removal patch.
    let algo = the_repository().hash_algo();
    let textual = || {
        // does the patch have only one hunk?
        let [hunk] = &p.fragments[..] else { return None };
        // is its preimage one line?
        if hunk.oldpos != 1 || hunk.oldlines != 1 {
            return None;
        }
        // does preimage begin with the heading?
        let newline = hunk.patch.iter().position(|&c| c == b'\n')?;
        let hex = hunk.patch[newline + 1..].strip_prefix(b"-Subproject commit ")?;
        // does it record full SHA-1?
        let oid = get_oid_hex(hex, algo)?;
        // does the abbreviated name on the index line agree with it?
        (at(hex, algo.hexsz()) == b'\n' && hex.starts_with(&p.old_oid_prefix)).then_some(oid)
    };
    // we may have full object name on the index line
    textual().or_else(|| get_oid_hex(&p.old_oid_prefix, algo))
}

impl ApplyState {
    /// This function tries to read the object name from the current index
    fn get_current_oid(&self, path: &[u8]) -> Option<ObjectId> {
        self.read_apply_cache();
        let index = self.repo.index();
        Some(index.ce(index.name_pos(path).ok()?).oid())
    }

    /// Build an index that contains just the files needed for a 3way merge
    pub(super) fn build_fake_ancestor(&self, list: &[Patch<'_>]) -> bool {
        let Some(fake_ancestor) = &self.fake_ancestor else { return true };
        let result = IndexState::new(self.repo);

        // Once we start supporting the reverse patch, it may be
        // worth showing the new sha1 prefix, but until then...
        for patch in list.iter().filter(|patch| patch.is_new <= 0) {
            let name = patch.any_old_name();
            let oid = if s_isgitlink(patch.old_mode) {
                // ok if the textual part looks sane
                let Some(oid) = preimage_oid_in_gitlink_patch(patch) else {
                    error!("sha1 information is lacking or useless for submodule {}", b(name));
                    return false;
                };
                oid
            } else if let Some(oid) = repo_get_oid_blob(the_repository(), &patch.old_oid_prefix) {
                oid
            } else if patch.lines_added == 0 && patch.lines_deleted == 0 {
                // mode-only change: update the current
                let Some(oid) = self.get_current_oid(name) else {
                    error!("mode change for {}, which is not in current HEAD", b(name));
                    return false;
                };
                oid
            } else {
                error!("sha1 information is lacking or useless ({}).", b(name));
                return false;
            };

            let Some(ce) = result.make_entry(patch.old_mode, &oid, name, 0, 0) else {
                error!("make_cache_entry failed for path '{}'", b(name));
                return false;
            };
            if !result.add_entry(ce, ADD_CACHE_OK_TO_ADD) {
                error!("could not add {} to temporary index", b(name));
                return false;
            }
        }

        let mut lock = LockFile::new();
        lock.hold(self.repo, fake_ancestor, LOCK_DIE_ON_ERROR);
        if !result.write_locked(&mut lock, COMMIT_LOCK) {
            error!("could not write temporary index to {}", b(fake_ancestor));
            return false;
        }
        true
    }

    fn remove_file(&self, patch: &Patch<'_>, rmdir_empty: bool) {
        let Some(old_name) = &patch.old_name else { return };
        if self.update_index && !self.ita_only {
            self.repo.index().remove_file(old_name);
        }
        if !self.cached && remove_or_warn(patch.old_mode, old_name) == 0 && rmdir_empty {
            remove_path(old_name);
        }
    }

    fn add_index_file(&self, path: &[u8], mode: u32, buf: &[u8]) -> bool {
        let index = self.repo.index();
        let ce = index.make_empty_entry(path);
        ce.set_mode(create_ce_mode(mode));
        ce.set_flags(create_ce_flags(0));
        if self.ita_only {
            ce.set_flags(CE_INTENT_TO_ADD);
            set_object_name_for_intent_to_add_entry(&ce);
        } else if s_isgitlink(mode) {
            let hex = buf.strip_prefix(b"Subproject commit ");
            let Some(oid) = hex.and_then(|hex| get_oid_hex(hex, the_repository().hash_algo())) else {
                error!("corrupt patch for submodule {}", b(path));
                return false;
            };
            ce.set_oid(&oid);
        } else {
            if !self.cached {
                let Some(st) = lstat(path) else {
                    error_errno!("unable to stat newly created file '{}'", b(path));
                    return false;
                };
                index.fill_stat_cache_info(&ce, &st);
            }
            let Some(oid) = the_repository().objects().write_object(buf, ObjectType::Blob) else {
                error!("unable to create backing store for newly created file {}", b(path));
                return false;
            };
            ce.set_oid(&oid);
        }
        if !index.add_entry(ce, ADD_CACHE_OK_TO_ADD) {
            error!("unable to add cache entry for {}", b(path));
            return false;
        }
        true
    }

    fn try_create_file(&self, path: &[u8], mode: u32, buf: &[u8]) -> Result<(), CreateError> {
        let or_retry = |ok: bool| if ok { Ok(()) } else { Err(CreateError::Retry) };
        if s_isgitlink(mode) {
            return or_retry(lstat(path).is_some_and(|st| s_isdir(st.st_mode)) || mkdir(path, 0o777) == 0);
        }
        if self.repo.has_symlinks() && mode & S_IFMT == S_IFLNK {
            return or_retry(symlink(c_str(buf), path) == 0);
        }

        let perm = if mode & 0o100 != 0 { 0o777 } else { 0o666 };
        let fd = open(path, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, perm);
        or_retry(fd >= 0)?;

        let converted = convert_to_working_tree(Some(&self.repo.index()), path, buf, None);
        let written = write_in_full(fd, converted.as_deref().unwrap_or(buf));
        if !written {
            error_errno!("failed to write to '{}'", b(path));
        }
        if close(fd) < 0 && written {
            error_errno!("closing file '{}'", b(path));
            return Err(CreateError::Fatal);
        }
        if written { Ok(()) } else { Err(CreateError::Fatal) }
    }

    /// We optimistically assume that the directories exist,
    /// which is true 99% of the time anyway. If they don't,
    /// we create them and try again.
    fn create_one_file(&self, path: &[u8], mode: u32, buf: &[u8]) -> bool {
        if self.cached {
            return true;
        }

        // We already try to detect whether files are beyond a symlink in our
        // up-front checks. But in the case where symlinks are created by any
        // of the intermediate hunks it can happen that our up-front checks
        // didn't yet see the symlink, but at the point of arriving here there
        // in fact is one. We thus repeat the check for symlinks here.
        //
        // Note that this does not make the up-front check obsolete as the
        // failure mode is different:
        //
        // - The up-front checks cause us to abort before we have written
        //   anything into the working directory. So when we exit this way the
        //   working directory remains clean.
        //
        // - The checks here happen in the middle of the action where we have
        //   already started to apply the patch. The end result will be a dirty
        //   working directory.
        //
        // Ideally, we should update the up-front checks to catch what would
        // happen when we apply the patch before we damage the working tree.
        // We have all the information necessary to do so.  But for now, as a
        // part of embargoed security work, having this check would serve as a
        // reasonable first step.
        if self.path_is_beyond_symlink(path) {
            error!("affected file '{}' is beyond a symbolic link", b(path));
            return false;
        }

        match self.try_create_file(path, mode, buf) {
            Ok(()) => return true,
            Err(CreateError::Fatal) => return false,
            Err(CreateError::Retry) => {}
        }

        if errno() == libc::ENOENT {
            if safe_create_leading_directories(None, path).is_err() {
                return true; // sic
            }
            match self.try_create_file(path, mode, buf) {
                Ok(()) => return true,
                Err(CreateError::Fatal) => return false,
                Err(CreateError::Retry) => {}
            }
        }

        if errno() == libc::EEXIST || errno() == libc::EACCES {
            // We may be trying to create a file where a directory
            // used to be.
            if lstat(path).is_some_and(|st| !s_isdir(st.st_mode) || rmdir(path) == 0) {
                set_errno(libc::EEXIST);
            }
        }

        if errno() == libc::EEXIST {
            let mut nr = std::process::id();
            loop {
                let mut newpath = xstrfmt!("{}~{nr}", b(path));
                cleanup_path(&mut newpath);
                match self.try_create_file(&newpath, mode, buf) {
                    Ok(()) if rename(&newpath, path) == 0 => return true,
                    Ok(()) => {
                        unlink_or_warn(&newpath);
                        break;
                    }
                    Err(CreateError::Fatal) => return false,
                    Err(CreateError::Retry) if errno() != libc::EEXIST => break,
                    Err(CreateError::Retry) => nr = nr.wrapping_add(1),
                }
            }
        }
        error_errno!("unable to write file '{}' mode {mode:o}", b(path));
        false
    }

    fn add_conflicted_stages_file(&self, path: &[u8], mode: u32, patch: &Patch<'_>) -> bool {
        if !self.update_index {
            return true;
        }
        let index = self.repo.index();
        index.remove_file(path);
        for (stage, oid) in (1..).zip(&patch.threeway_stage) {
            let Some(oid) = oid.filter(|oid| !oid.is_null()) else { continue };
            let ce = index.make_empty_entry(path);
            ce.set_mode(create_ce_mode(mode));
            ce.set_flags(create_ce_flags(stage));
            ce.set_oid(&oid);
            if !index.add_entry(ce, ADD_CACHE_OK_TO_ADD) {
                error!("unable to add cache entry for {}", b(path));
                return false;
            }
        }
        true
    }

    fn create_file(&self, patch: &Patch<'_>) -> bool {
        let Some(path) = &patch.new_name else { return true };
        let mode = if patch.new_mode != 0 { patch.new_mode } else { S_IFREG | 0o644 };
        if !self.create_one_file(path, mode, &patch.result) {
            return false;
        }

        if patch.conflicted_threeway {
            self.add_conflicted_stages_file(path, mode, patch)
        } else if self.check_index || (self.ita_only && patch.is_new > 0) {
            self.add_index_file(path, mode, &patch.result)
        } else {
            true
        }
    }

    /// phase zero is to remove, phase one is to create
    fn write_out_one_result(&self, patch: &Patch<'_>, phase: i32) -> bool {
        // Rename or modification boils down to the same
        // thing: remove the old, write the new
        if phase == 0 {
            if patch.is_delete > 0 {
                self.remove_file(patch, true);
            } else if patch.is_new <= 0 && !patch.is_copy {
                self.remove_file(patch, patch.is_rename);
            }
            return true;
        }
        patch.is_delete > 0 || self.create_file(patch)
    }

    /// Returns whether there was nothing to reject.
    fn write_out_one_reject(&self, patch: &Patch<'_>) -> bool {
        let loud = self.apply_verbosity > VERBOSITY_SILENT;
        let cnt = patch.fragments.iter().filter(|frag| frag.rejected).count();
        if cnt == 0 {
            if self.apply_verbosity > VERBOSITY_NORMAL {
                eprintf!("{}\n", tr!("Applied patch {} cleanly.", b(&patch.display_name())));
            }
            return true;
        }

        // This should not happen, because a removal patch that leaves
        // contents are marked "rejected" at the patch level.
        let Some(new_name) = &patch.new_name else { die!("internal error") };

        // Say this even without --verbose
        if loud {
            let name = patch.display_name();
            let line =
                trn!(cnt as u64, "Applying patch %s with {} reject...", "Applying patch %s with {} rejects...", cnt);
            // The rest of say_patch_name(): the name is an argument of the translation.
            let at = line.0.windows(2).position(|w| w == b"%s").unwrap_or(line.0.len());
            let (before, after) = line.0.split_at(at);
            eprintf!("{}{}{}\n", b(before), b(&name), b(after.get(2..).unwrap_or_default()));
        }

        let namebuf = [&new_name[..], b".rej"].concat();
        let create = || open(&namebuf, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o666);
        let mut fd = create();
        if fd < 0 && errno() == libc::EEXIST {
            if unlink(&namebuf) != 0 {
                error_errno!("cannot unlink '{}'", b(&namebuf));
                return false;
            }
            fd = create();
        }
        if fd < 0 {
            error_errno!("cannot open {}", b(&namebuf));
            return false;
        }
        let mut rej = Stream::from_fd(fd);

        // Normal git tools never deal with .rej, so do not pretend
        // this is a git patch by saying --git or giving extended
        // headers.  While at it, maybe please "kompare" that wants
        // the trailing TAB and some garbage at the end of line ;-).
        rej.printf(format_args!("diff a/{} b/{}\t(rejected hunks)\n", b(new_name), b(new_name)));
        for (cnt, frag) in (1..).zip(&patch.fragments) {
            if !frag.rejected {
                if loud {
                    eprintf!("{}\n", tr!("Hunk #{cnt} applied cleanly."));
                }
                continue;
            }
            if loud {
                eprintf!("{}\n", tr!("Rejected hunk #{cnt}."));
            }
            rej.write(c_str(&frag.patch));
            if frag.patch.last() != Some(&b'\n') {
                rej.putc(b'\n');
            }
        }
        rej.close();
        false
    }

    /// Returns whether the patch applied cleanly, or `None` if an error
    /// happened.
    pub(super) fn write_out_results(&self, list: &[Patch<'_>]) -> Option<bool> {
        let mut clean = true;
        let mut cpath = Vec::new();

        for phase in 0..2 {
            for patch in list {
                if patch.rejected {
                    clean = false;
                    continue;
                }
                if !self.write_out_one_result(patch, phase) {
                    return None;
                }
                if phase == 1 {
                    clean &= self.write_out_one_reject(patch);
                    if patch.conflicted_threeway {
                        cpath.push(or_null(&patch.new_name));
                        clean = false;
                    }
                }
            }
        }

        if !cpath.is_empty() {
            cpath.sort();
            if self.apply_verbosity > VERBOSITY_SILENT {
                for path in cpath {
                    eprintf!("U {}\n", b(path));
                }
            }

            // rerere relies on the partially merged result being in the working
            // tree with conflict markers, but that isn't written with --cached.
            if !self.cached {
                repo_rerere(self.repo, 0);
            }
        }
        Some(clean)
    }
}
