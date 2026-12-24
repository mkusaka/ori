//! Applies patches in core, after checking that they fit what is there.

use super::image::Image;
use super::{ApplyState, BinaryMethod, Patch, PathState, VERBOSITY_NORMAL, VERBOSITY_SILENT, or_null};
use crate::cache_entry::CeRef;
use crate::convert::{CONV_EOL_KEEP_CRLF, CONV_EOL_RENORMALIZE, convert_to_git};
use crate::entry::{Checkout, checkout_entry};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::merge_ll::{LlMergeFile, LlMergeOptions, LlMergeResult, ll_merge};
use crate::object::{ObjectType, S_IFLNK, S_IFMT, S_IFREG, s_isgitlink};
use crate::object_file::hash_object_file;
use crate::object_name::repo_get_oid;
use crate::patch_delta::patch_delta;
use crate::read_cache::{
    CE_MATCH_IGNORE_SKIP_WORKTREE, CE_MATCH_IGNORE_VALID, IndexState, ce_mode_from_stat, verify_path,
};
use crate::repository::the_repository;
use crate::strbuf;
use crate::symlinks::has_symlink_leading_path;
use crate::usage::{b, errno};
use crate::wrapper::{Stat, is_missing_file_error, lstat, s_isdir, s_islnk, s_isreg};
use crate::xdiff_interface::read_mmblob;
use std::rc::Rc;

/// What `check_to_create()` finds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Exists {
    InIndex,
    InWorktree,
    InIndexAsIta,
    /// The error has been reported.
    Unknown,
}

fn read_old_data(st: &Stat, patch: &Patch<'_>, path: &[u8]) -> Option<Vec<u8>> {
    if s_islnk(st.st_mode) {
        let target = strbuf::readlink(path);
        if target.is_none() {
            error!("unable to read symlink {}", b(path));
        }
        return target;
    }
    if !s_isreg(st.st_mode) {
        return None;
    }
    let mut buf = Vec::new();
    if strbuf::read_file(&mut buf, path) as i64 != st.st_size {
        error!("unable to open or read {}", b(path));
        return None;
    }
    // "git apply" without "--index/--cached" should never look
    // at the index; the target file may not have been added to
    // the index yet, and we may not even be in any Git repository.
    // Pass None to convert_to_git() to stress this; the function
    // should never look at the index when explicit crlf option
    // is given.
    let conv_flags = if patch.crlf_in_old { CONV_EOL_KEEP_CRLF } else { CONV_EOL_RENORMALIZE };
    Some(convert_to_git(None, path, &buf, conv_flags).unwrap_or(buf))
}

fn read_blob_object(oid: &ObjectId, mode: u32) -> Option<Vec<u8>> {
    if s_isgitlink(mode) {
        return Some(xstrfmt!("Subproject commit {oid}\n"));
    }
    the_repository().objects().read_object(oid).map(|(_, buf)| buf)
}

fn read_file_or_gitlink(ce: Option<&CeRef>) -> Option<Vec<u8>> {
    ce.map_or(Some(Vec::new()), |ce| read_blob_object(&ce.oid(), ce.mode()))
}

fn checkout_target(istate: &Rc<IndexState>, ce: &CeRef) -> Option<Stat> {
    let costate = Checkout { refresh_cache: true, istate: Some(istate.clone()), ..Checkout::default() };
    let st = if checkout_entry(ce, &costate, None, None) == 0 { lstat(ce.name()) } else { None };
    if st.is_none() {
        error!("cannot checkout {}", b(ce.name()));
    }
    st
}

fn three_way_merge(
    state: &ApplyState,
    path: &[u8],
    base: &ObjectId,
    ours: &ObjectId,
    theirs: &ObjectId,
) -> (LlMergeResult, Vec<u8>) {
    let odb = the_repository().objects();
    // resolve trivial cases first
    let resolved = if base == ours {
        Some(theirs)
    } else if base == theirs || ours == theirs {
        Some(ours)
    } else {
        None
    };
    if let Some(oid) = resolved {
        match odb.read_object(oid) {
            Some((ObjectType::Blob, data)) => return (LlMergeResult::Ok, data),
            _ => die!("unable to read blob object {oid}"),
        }
    }

    let file = |oid, label| LlMergeFile { content: read_mmblob(odb, oid), label: Some(label) };
    let opts = LlMergeOptions { variant: state.merge_variant, ..LlMergeOptions::default() };
    let index = state.repo.index();
    let (base, ours, theirs) = (file(base, &b"base"[..]), file(ours, b"ours"), file(theirs, b"theirs"));
    let merged = ll_merge(path, base, ours, theirs, Some(&index), &opts);
    if merged.0 == LlMergeResult::BinaryConflict {
        warning!(raw "Cannot merge binary files: {} ({} vs. {})", b(path), "ours", "theirs");
    }
    merged
}

fn check_unsafe_path(patch: &Patch<'_>) -> bool {
    let old_name = patch.old_name.as_ref().filter(|_| patch.is_delete != 0 || patch.is_new == 0 && !patch.is_copy);
    let new_name = patch.new_name.as_ref().filter(|_| patch.is_delete == 0);
    for (name, mode) in [(old_name, patch.old_mode), (new_name, patch.new_mode)] {
        if let Some(name) = name.filter(|name| !verify_path(name, mode)) {
            error!("invalid path '{}'", b(name));
            return false;
        }
    }
    true
}

impl ApplyState {
    fn apply_binary_fragment(&self, img: &mut Image, patch: &Patch<'_>) -> bool {
        let Some(mut fragment) = patch.fragments.first() else {
            error!("missing binary patch data for '{}'", b(patch.name()));
            return false;
        };

        // Binary patch is irreversible without the optional second hunk
        if self.apply_in_reverse {
            let Some(reverse) = patch.fragments.get(1) else {
                error!("cannot reverse-apply a binary patch without the reverse hunk to '{}'", b(patch.name()));
                return false;
            };
            fragment = reverse;
        }
        match fragment.method {
            Some(BinaryMethod::DeltaDeflated) => {
                let Some(dst) = patch_delta(&img.buf, &fragment.patch) else { return false };
                img.buf = dst;
                true
            }
            Some(BinaryMethod::LiteralDeflated) => {
                img.buf = fragment.patch.to_vec();
                true
            }
            None => false,
        }
    }

    /// Replace `img` with the result of applying the binary patch.
    fn apply_binary(&self, img: &mut Image, patch: &Patch<'_>) -> bool {
        let r = the_repository();
        let algo = r.hash_algo();
        let name = patch.any_old_name();

        // For safety, we require patch index line to contain
        // full hex textual object ID for old and new, at least for now.
        let full = |hex: &[u8]| get_oid_hex(hex, algo).filter(|_| hex.len() == algo.hexsz());
        let (Some(_), Some(new_oid)) = (full(&patch.old_oid_prefix), full(&patch.new_oid_prefix)) else {
            error!("cannot apply binary patch to '{}' without full index line", b(name));
            return false;
        };

        if patch.old_name.is_some() {
            // See if the old one matches what the patch
            // applies to.
            let oid = hash_object_file(algo, &img.buf, ObjectType::Blob);
            if oid.to_string().as_bytes() != patch.old_oid_prefix {
                error!("the patch applies to '{}' ({oid}), which does not match the current contents.", b(name));
                return false;
            }
        } else if !img.buf.is_empty() {
            // Otherwise, the old one must be empty.
            error!("the patch applies to an empty '{}' but it is not empty", b(name));
            return false;
        }

        if new_oid.is_null() {
            img.buf.clear();
            return true; // deletion patch
        }

        if r.objects().has_object(&new_oid, 0) {
            // We already have the postimage
            let Some((_, result)) = r.objects().read_object(&new_oid) else {
                error!("the necessary postimage {} for '{}' cannot be read", b(&patch.new_oid_prefix), b(name));
                return false;
            };
            img.buf = result;
            return true;
        }

        // We have verified buf matches the preimage;
        // apply the patch data to it.
        if !self.apply_binary_fragment(img, patch) {
            error!("binary patch does not apply to '{}'", b(name));
            return false;
        }

        // verify that the result matches
        let oid = hash_object_file(algo, &img.buf, ObjectType::Blob);
        if oid.to_string().as_bytes() != patch.new_oid_prefix {
            error!(
                "binary patch to '{}' creates incorrect result (expecting {}, got {oid})",
                b(name),
                b(&patch.new_oid_prefix)
            );
            return false;
        }
        true
    }

    /// With `--reject`, failures are only recorded.
    fn apply_fragments(&mut self, img: &mut Image, patch: &mut Patch<'_>) -> bool {
        if patch.is_binary {
            return self.apply_binary(img, patch);
        }
        for i in 0..patch.fragments.len() {
            let frag = &patch.fragments[i];
            if !self.apply_one_fragment(img, frag, patch.inaccurate_eof, patch.ws_rule, i as i32 + 1) {
                error!("patch failed: {}:{}", b(patch.any_old_name()), frag.oldpos);
                if !self.apply_with_reject {
                    return false;
                }
                patch.fragments[i].rejected = true;
            }
        }
        true
    }

    fn in_fn_table(&self, name: Option<&Vec<u8>>) -> Option<PathState> {
        self.fn_table.get(name?).copied()
    }

    fn add_to_fn_table(&mut self, patch: &Patch<'_>, i: usize) {
        // Always add new_name unless patch is a deletion
        // This should cover the cases for normal diffs,
        // file creations and copies
        if let Some(name) = &patch.new_name {
            self.fn_table.insert(name.clone(), PathState::Patched(i));
        }

        // store a failure on rename/deletion cases because
        // later chunks shouldn't patch old names
        self.mark_deleted(patch, PathState::WasDeleted);
    }

    fn mark_deleted(&mut self, patch: &Patch<'_>, state: PathState) {
        if patch.new_name.is_none() || patch.is_rename {
            if let Some(name) = &patch.old_name {
                self.fn_table.insert(name.clone(), state);
            }
        }
    }

    /// What an earlier patch did to the preimage: `Patched` or `WasDeleted`.
    fn previous_patch(&self, patch: &Patch<'_>) -> Option<PathState> {
        if patch.is_copy || patch.is_rename {
            return None; // "git" patches do not depend on the order
        }
        // If it is to be deleted, the deletion hasn't happened yet
        self.in_fn_table(patch.old_name.as_ref()).filter(|state| *state != PathState::ToBeDeleted)
    }

    fn verify_index_match(&self, ce: &CeRef, st: &Stat) -> bool {
        if ce.is_gitlink() {
            return s_isdir(st.st_mode);
        }
        self.repo.index().ie_match_stat(ce, st, CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE) == 0
    }

    /// Returns `Ok(None)` for `SUBMODULE_PATCH_WITHOUT_INDEX`.
    fn load_patch_target(
        &self,
        ce: Option<&CeRef>,
        st: Option<&Stat>,
        patch: &Patch<'_>,
        name: Option<&[u8]>,
        expected_mode: u32,
    ) -> Result<Option<Vec<u8>>, ()> {
        let data = if self.cached || self.check_index {
            read_file_or_gitlink(ce)
        } else {
            let Some(name) = name else { return Ok(Some(Vec::new())) };
            if s_isgitlink(expected_mode) {
                return if ce.is_some() { read_file_or_gitlink(ce).map(Some).ok_or(()) } else { Ok(None) };
            }
            if has_symlink_leading_path(name) {
                error!("reading from '{}' beyond a symbolic link", b(name));
                return Err(());
            }
            st.and_then(|st| read_old_data(st, patch, name))
        };
        if data.is_none() {
            error!("failed to read {}", b(name.unwrap_or(b"(null)")));
        }
        data.map(Some).ok_or(())
    }

    /// We are about to apply `patch`; return the
    /// current version we have, from the working tree or from the index,
    /// depending on the situation e.g. --cached/--index.  If we are
    /// applying a non-git patch that incrementally updates the tree,
    /// we read from the result of a previous diff, one of `done`.
    fn load_preimage(
        &self,
        done: &[Patch<'_>],
        patch: &mut Patch<'_>,
        st: Option<&Stat>,
        ce: Option<&CeRef>,
    ) -> Option<Image> {
        let buf = match self.previous_patch(patch) {
            Some(PathState::Patched(i)) => done[i].result.clone(), // We have a patched copy in memory; use that.
            Some(_) => {
                error!("path {} has been renamed/deleted", b(or_null(&patch.old_name)));
                return None;
            }
            None => match self.load_patch_target(ce, st, patch, patch.old_name.as_deref(), patch.old_mode).ok()? {
                Some(buf) => buf,
                None => {
                    // There is no way to apply subproject
                    // patch without looking at the index.
                    // NEEDSWORK: shouldn't this be flagged
                    // as an error???
                    patch.fragments.clear();
                    Vec::new()
                }
            },
        };
        Some(Image::new(buf, !patch.is_binary))
    }

    /// When directly falling back to add/add three-way merge, we read from
    /// the current contents of the new_name.  In no cases other than that
    /// this function will be called.
    fn load_current(&self, patch: &Patch<'_>) -> Option<Image> {
        if patch.is_new == 0 {
            BUG!("patch to {} is not a creation", b(or_null(&patch.old_name)));
        }
        let name = patch.new_name.as_deref()?;
        let index = self.repo.index();
        let Ok(pos) = index.name_pos(name) else {
            error!("{}: does not exist in index", b(name));
            return None;
        };
        let ce = index.ce(pos);
        let st = match lstat(name) {
            Some(st) => st,
            None if errno() != libc::ENOENT => {
                error_errno!("{}", b(name));
                return None;
            }
            None => checkout_target(&index, &ce)?,
        };
        if !self.verify_index_match(&ce, &st) {
            error!("{}: does not match index", b(name));
            return None;
        }
        let buf = self.load_patch_target(Some(&ce), Some(&st), patch, Some(name), patch.new_mode).ok()??;
        Some(Image::new(buf, !patch.is_binary))
    }

    /// Replaces `image` if the merge was possible.
    fn try_threeway(
        &mut self,
        image: &mut Image,
        done: &[Patch<'_>],
        patch: &mut Patch<'_>,
        st: Option<&Stat>,
        ce: Option<&CeRef>,
    ) -> Option<()> {
        // No point falling back to 3-way merge in these cases
        if patch.is_delete != 0
            || s_isgitlink(patch.old_mode)
            || s_isgitlink(patch.new_mode)
            || patch.is_new != 0 && !patch.direct_to_threeway
            || patch.is_rename && patch.lines_added == 0 && patch.lines_deleted == 0
        {
            return None;
        }

        // Preimage the patch was prepared for
        // As upstream this goes on if a blob cannot be written, which was
        // reported; the merge then dies because it cannot read it.
        let write_blob = |buf: &[u8]| {
            let oid = the_repository().objects().write_object(buf, ObjectType::Blob);
            oid.unwrap_or_else(|| hash_object_file(the_repository().hash_algo(), buf, ObjectType::Blob))
        };
        let (pre_oid, buf) = if patch.is_new != 0 {
            (write_blob(b""), Vec::new())
        } else {
            let pre = repo_get_oid(the_repository(), &patch.old_oid_prefix)
                .and_then(|oid| Some((oid, read_blob_object(&oid, patch.old_mode)?)));
            if pre.is_none() {
                error!("repository lacks the necessary blob to perform 3-way merge.");
            }
            pre?
        };

        let loud = self.apply_verbosity > VERBOSITY_SILENT;
        if loud && patch.direct_to_threeway {
            eprintf!(_("Performing three-way merge...\n"));
        }

        // Apply the patch to get the post image
        let mut tmp_image = Image::new(buf, true);
        if !self.apply_fragments(&mut tmp_image, patch) {
            return None;
        }
        // post_oid is theirs
        let post_oid = write_blob(&tmp_image.buf);

        // our_oid is ours
        let ours = if patch.is_new != 0 { self.load_current(patch) } else { self.load_preimage(done, patch, st, ce) };
        let Some(ours) = ours else {
            let name = if patch.is_new != 0 { &patch.new_name } else { &patch.old_name };
            error!("cannot read the current contents of '{}'", b(or_null(name)));
            return None;
        };
        let our_oid = write_blob(&ours.buf);

        // in-core three-way merge between post and our using pre as base
        let new_name = patch.new_name.clone()?;
        let (status, merged) = three_way_merge(self, &new_name, &pre_oid, &our_oid, &post_oid);
        if status == LlMergeResult::Error {
            if loud {
                eprintf!(_("Failed to perform three-way merge...\n"));
            }
            return None;
        }
        *image = Image::new(merged, false);

        if status == LlMergeResult::Ok {
            if loud {
                eprintf!(_("Applied patch to '{}' cleanly.\n"), b(&new_name));
            }
        } else {
            patch.conflicted_threeway = true;
            patch.threeway_stage = [(patch.is_new == 0).then_some(pre_oid), Some(our_oid), Some(post_oid)];
            if loud {
                eprintf!(_("Applied patch to '{}' with conflicts.\n"), b(&new_name));
            }
        }
        Some(())
    }

    fn apply_data(&mut self, done: &[Patch<'_>], patch: &mut Patch<'_>, st: Option<&Stat>, ce: Option<&CeRef>) -> bool {
        let Some(mut image) = self.load_preimage(done, patch, st, ce) else { return false };

        if !self.threeway || self.try_threeway(&mut image, done, patch, st, ce).is_none() {
            if self.apply_verbosity > VERBOSITY_SILENT && self.threeway && !patch.direct_to_threeway {
                eprintf!(_("Falling back to direct application...\n"));
            }

            // Note: with --reject, apply_fragments() succeeds
            if patch.direct_to_threeway || !self.apply_fragments(&mut image, patch) {
                return false;
            }
        }
        patch.result = image.buf;
        self.add_to_fn_table(patch, done.len());

        if patch.is_delete > 0 && !patch.result.is_empty() {
            error!("removal patch leaves file contents");
            return false;
        }
        true
    }

    /// If `patch` that we are looking at modifies or deletes what we have,
    /// we would want it not to lose any local modification we have, either
    /// in the working tree or in the index.
    ///
    /// This also decides if a non-git patch is a creation patch or a
    /// modification to an existing empty file.  We do not check the state
    /// of the current tree for a creation patch in this function; the caller
    /// check_patch() separately makes sure (and errors out otherwise) that
    /// the path the patch creates does not exist in the current tree.
    fn check_preimage(
        &self,
        done: &[Patch<'_>],
        patch: &mut Patch<'_>,
        ce: &mut Option<CeRef>,
        st: &mut Option<Stat>,
    ) -> bool {
        let Some(old_name) = patch.old_name.clone() else { return true };
        let old_name = &old_name[..];

        let is_new = |patch: &mut Patch<'_>| {
            patch.is_new = 1;
            patch.is_delete = 0;
            patch.old_name = None;
            true
        };
        let previous = match self.previous_patch(patch) {
            Some(PathState::Patched(i)) => Some(&done[i]),
            Some(_) => {
                error!("path {} has been renamed/deleted", b(old_name));
                return false;
            }
            None => None,
        };
        let mut st_mode = previous.map_or(0, |previous| previous.new_mode);
        let mut missing = false;
        if previous.is_none() && !self.cached {
            *st = lstat(old_name);
            missing = st.is_none();
            if missing && errno() != libc::ENOENT {
                error_errno!("{}", b(old_name));
                return false;
            }
        }

        if self.check_index && previous.is_none() {
            let index = self.repo.index();
            let Ok(pos) = index.name_pos(old_name) else {
                if patch.is_new < 0 {
                    return is_new(patch);
                }
                error!("{}: does not exist in index", b(old_name));
                return false;
            };
            let entry = &*ce.insert(index.ce(pos));
            if missing {
                *st = checkout_target(&index, entry);
                if st.is_none() {
                    return false;
                }
            }
            if self.cached {
                st_mode = entry.mode();
            } else if !st.as_ref().is_some_and(|st| self.verify_index_match(entry, st)) {
                error!("{}: does not match index", b(old_name));
                return false;
            }
        } else if missing {
            if patch.is_new < 0 {
                return is_new(patch);
            }
            error_errno!("{}", b(old_name));
            return false;
        }

        if let Some(st) = st.as_ref().filter(|_| !self.cached && previous.is_none()) {
            if ce.as_ref().is_some_and(|ce| ce.mode() == 0) {
                BUG!("ce_mode == 0 for path '{}'", b(old_name));
            }
            st_mode = if self.repo.trust_executable_bit() || !s_isreg(st.st_mode) {
                ce_mode_from_stat(self.repo, ce.as_deref(), st.st_mode.into())
            } else {
                ce.as_ref().map_or(patch.old_mode, |ce| ce.mode())
            };
        }

        if patch.is_new < 0 {
            patch.is_new = 0;
        }
        if patch.old_mode == 0 {
            patch.old_mode = st_mode;
        }
        if (st_mode ^ patch.old_mode) & S_IFMT != 0 {
            error!("{}: wrong type", b(old_name));
            return false;
        }
        if st_mode != patch.old_mode {
            warning!("{} has type {st_mode:o}, expected {:o}", b(old_name), patch.old_mode);
        }
        if patch.new_mode == 0 && patch.is_delete == 0 {
            patch.new_mode = st_mode;
        }
        true
    }

    fn check_to_create(&self, new_name: &[u8], ok_if_exists: bool) -> Option<Exists> {
        if self.check_index && (!ok_if_exists || !self.cached) {
            let index = self.repo.index();
            if let Ok(pos) = index.name_pos(new_name) {
                let ita = index.ce(pos).intent_to_add();
                // allow ITA, as they do not yet exist in the index
                if !ok_if_exists && !ita {
                    return Some(Exists::InIndex);
                }
                // ITA entries can never match working tree files
                if !self.cached && ita {
                    return Some(Exists::InIndexAsIta);
                }
            }
        }

        if self.cached {
            return None;
        }

        match lstat(new_name) {
            Some(nst) if s_isdir(nst.st_mode) || ok_if_exists => None,
            // A leading component of new_name might be a symlink
            // that is going to be removed with this patch, but
            // still pointing at somewhere that has the path.
            // In such a case, path "new_name" does not exist as
            // far as git is concerned.
            Some(_) => (!has_symlink_leading_path(new_name)).then_some(Exists::InWorktree),
            None if is_missing_file_error(errno()) => None,
            None => {
                error_errno!("{}", b(new_name));
                Some(Exists::Unknown)
            }
        }
    }

    fn prepare_symlink_changes(&mut self, patches: &[Patch<'_>]) {
        let is_link = |mode: u32| mode & S_IFMT == S_IFLNK;
        for patch in patches {
            if let Some(name) = patch.old_name.as_ref().filter(|_| is_link(patch.old_mode)) {
                if patch.is_rename || patch.is_delete != 0 {
                    // the symlink at patch->old_name is removed
                    self.removed_symlinks.insert(name.clone());
                }
            }
            if let Some(name) = patch.new_name.as_ref().filter(|_| is_link(patch.new_mode)) {
                // the symlink at patch->new_name is created or remains
                self.kept_symlinks.insert(name.clone());
            }
        }
    }

    pub(super) fn path_is_beyond_symlink(&self, mut name: &[u8]) -> bool {
        // scan backwards
        while let Some(slash) = name.iter().rposition(|&c| c == b'/').filter(|&slash| slash != 0) {
            name = &name[..slash];
            if self.kept_symlinks.contains(name) {
                return true;
            }
            if self.removed_symlinks.contains(name) {
                // This cannot be "return false", because we may
                // see a new one created at a higher level.
                continue;
            }

            // otherwise, check the preimage
            let is_link = if self.check_index {
                let ce = self.repo.index().file_exists(name, the_repository().ignore_case());
                ce.is_some_and(|ce| ce.mode() & S_IFMT == S_IFLNK)
            } else {
                lstat(name).is_some_and(|st| s_islnk(st.st_mode))
            };
            if is_link {
                return true;
            }
        }
        false
    }

    /// Check and apply the patch in-core; leave the result in `patch.result`
    /// for the caller to write it out to the final destination.
    ///
    /// Fails with -1 or -128.
    fn check_patch(&mut self, done: &[Patch<'_>], patch: &mut Patch<'_>) -> Result<(), i32> {
        let name = patch.any_old_name().to_vec();
        let (mut ce, mut st) = (None, None);

        patch.rejected = true; // we will drop this after we succeed

        if !self.check_preimage(done, patch, &mut ce, &mut st) {
            return Err(-1);
        }

        // A type-change diff is always split into a patch to delete
        // old, immediately followed by a patch to create new (see
        // diff.c::run_diff()); in such a case it is Ok that the entry
        // to be deleted by the previous patch is still in the working
        // tree and in the index.
        //
        // A patch to swap-rename between A and B would first rename A
        // to B and then rename B to A.  While applying the first one,
        // the presence of B should not stop A from getting renamed to
        // B; ask to_be_deleted() about the later rename.  Removal of
        // B and rename from A to B is handled the same way by asking
        // was_deleted().
        let ok_if_exists =
            matches!(self.in_fn_table(patch.new_name.as_ref()), Some(PathState::ToBeDeleted | PathState::WasDeleted));

        if let Some(new_name) = patch.new_name.as_ref() {
            if patch.is_new > 0 || patch.is_rename || patch.is_copy {
                match self.check_to_create(new_name, ok_if_exists) {
                    None => {} // happy
                    Some(_) if self.threeway => patch.direct_to_threeway = true,
                    Some(Exists::InIndex) => return Err(error!("{}: already exists in index", b(new_name))),
                    Some(Exists::InIndexAsIta) => return Err(error!("{}: does not match index", b(new_name))),
                    Some(Exists::InWorktree) => {
                        return Err(error!("{}: already exists in working directory", b(new_name)));
                    }
                    Some(Exists::Unknown) => return Err(-1),
                }
                if patch.new_mode == 0 {
                    patch.new_mode = if patch.is_new > 0 { S_IFREG | 0o644 } else { patch.old_mode };
                }
            }

            if let Some(old_name) = &patch.old_name {
                if patch.new_mode == 0 {
                    patch.new_mode = patch.old_mode;
                }
                if (patch.old_mode ^ patch.new_mode) & S_IFMT != 0 {
                    let (new_mode, old_mode) = (patch.new_mode, patch.old_mode);
                    return Err(if old_name == new_name {
                        error!("new mode ({:o}) of {} does not match old mode ({:o})", new_mode, b(new_name), old_mode)
                    } else {
                        error!(
                            "new mode ({:o}) of {} does not match old mode ({:o}) of {}",
                            new_mode,
                            b(new_name),
                            old_mode,
                            b(old_name)
                        )
                    });
                }
            }
        }

        if !self.unsafe_paths && !check_unsafe_path(patch) {
            return Err(-128);
        }

        // An attempt to read from or delete a path that is beyond a
        // symbolic link will be prevented by load_patch_target() that
        // is called at the beginning of apply_data() so we do not
        // have to worry about a patch marked with "is_delete" bit
        // here.  We however need to make sure that the patch result
        // is not deposited to a path that is beyond a symbolic link
        // here.
        if let Some(new_name) = patch.new_name.as_ref().filter(|_| patch.is_delete == 0) {
            if self.path_is_beyond_symlink(new_name) {
                return Err(error!("affected file '{}' is beyond a symbolic link", b(new_name)));
            }
        }

        if !self.apply_data(done, patch, st.as_ref(), ce.as_ref()) {
            return Err(error!("{}: patch does not apply", b(&name)));
        }
        patch.rejected = false;
        Ok(())
    }

    /// Fails with -1 or -128.
    pub(super) fn check_patch_list(&mut self, patches: &mut [Patch<'_>]) -> Result<(), i32> {
        self.prepare_symlink_changes(patches);
        for patch in &*patches {
            self.mark_deleted(patch, PathState::ToBeDeleted);
        }
        let mut result = Ok(());
        for i in 0..patches.len() {
            let (done, rest) = patches.split_at_mut(i);
            if self.apply_verbosity > VERBOSITY_NORMAL {
                eprintf!("{}\n", tr!("Checking patch {}...", b(&rest[0].display_name())));
            }
            match self.check_patch(done, &mut rest[0]) {
                Err(-128) => return Err(-128),
                Err(_) => result = Err(-1),
                Ok(()) => {}
            }
        }
        result
    }
}
