//! The queue of pairs and its output.

use super::*;
use crate::ctype::isspace;
use crate::diffcore::{DiffFilepair, diff_queue};
use crate::diffcore_break::{diffcore_break, diffcore_merge_broken};
use crate::diffcore_order::diffcore_order;
use crate::diffcore_pickaxe::diffcore_pickaxe;
use crate::diffcore_rename::diffcore_rename;
use crate::diffcore_rotate::diffcore_rotate;
use crate::environment::print_sha1_ellipsis;
use crate::hash::HashCtx;
use crate::object::{s_isdir, s_isgitlink};
use crate::promisor_remote::repo_has_promisor_remote;
use crate::qsort::qsort_by;
use crate::quote::{quote_c_style, write_name_quoted};
use crate::repository::the_repository;
use crate::submodule::set_diffopt_flags_from_submodule_config;
use crate::usage::b;
use crate::xdiff::{XDL_EMIT_NO_HUNK_HDR, XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_outf;
use std::collections::HashSet;

pub fn diff_aligned_abbrev(oid: &ObjectId, len: i32) -> String {
    let hex = oid.to_string();

    // Do we want all 40 hex characters?
    if len == hex.len() as i32 {
        return hex;
    }

    // An abbreviated value is fine, possibly followed by an ellipsis.
    let abbrev = diff_abbrev_oid(oid, len);
    if !print_sha1_ellipsis() {
        return abbrev;
    }

    // In well-behaved cases, where the abbreviated result is the
    // same as the requested length, append three dots after the
    // abbreviation (hence the whole logic is limited to the case
    // where abblen < 37); when the actual abbreviated result is a
    // bit longer than the requested length, we reduce the number
    // of dots so that they match the well-behaved ones. However,
    // if the actual abbreviation is longer than the requested
    // length by more than three, we give up on aligning, and add
    // three dots anyway, to indicate that the output is not the
    // full object name. Yes, this may be suboptimal, but this
    // appears only in "diff --raw --abbrev" output and it is not
    // worth the effort to change it now. Note that this would
    // likely to work fine when the automatic sizing of default
    // abbreviation length is used--we would be fed -1 in "len" in
    // that case, and will end up always appending three-dots, but
    // the automatic sizing is supposed to give abblen that ensures
    // uniqueness across all objects (statistically speaking).
    let abblen = abbrev.len() as i32;
    if abblen < hex.len() as i32 - 3 {
        let dots = if len < abblen && abblen <= len + 2 { (len + 3 - abblen) as usize } else { 3 };
        return abbrev + &"..."[..dots];
    }
    hex
}

fn diff_flush_raw(p: &DiffFilepair, opt: &DiffOptions) {
    let line_termination = opt.line_termination;
    let inter_name_termination = if line_termination != 0 { b'\t' } else { 0 };

    let mut line = opt.prefix();
    if opt.output_format & DIFF_FORMAT_NAME_STATUS == 0 {
        let oids = [&p.one, &p.two].map(|spec| diff_aligned_abbrev(&spec.oid.get(), opt.abbrev));
        addf!(line, ":{:06o} {:06o} {} {} ", p.one.mode.get(), p.two.mode.get(), oids[0], oids[1]);
    }
    let status = p.status.get();
    line.push(status);
    if p.score.get() != 0 {
        addf!(line, "{:03}", similarity_index(p));
    }
    line.push(inter_name_termination);

    let (one, two) = (p.one.path(), p.two.path());
    let mut out = opt.out();
    out.write(&line);
    if matches!(status, DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED) {
        write_name_quoted(strip_prefix(opt.prefix_length, &one), &mut out, inter_name_termination);
        write_name_quoted(strip_prefix(opt.prefix_length, &two), &mut out, line_termination);
    } else {
        let name = if p.one.valid() { &one } else { &two };
        write_name_quoted(strip_prefix(opt.prefix_length, name), &mut out, line_termination);
    }
}

/// This function is written stricter than necessary to support
/// the currently implemented transformers, but the idea is to
/// let transformers to produce diff_filepairs any way they want,
/// and filter and clean them up here before producing the output.
pub fn diff_unmodified_pair(p: &DiffFilepair) -> bool {
    let (one, two) = (&p.one, &p.two);
    if p.is_unmerged.get() {
        return false; // unmerged is interesting
    }

    // deletion, addition, mode or type change
    // and rename are all interesting.
    if one.valid() != two.valid() || p.mode_changed() || one.path() != two.path() {
        return false;
    }

    // both are valid and point at the same path. that is, we are
    // dealing with a change.
    if same_valid_oid(one, two) && one.dirty_submodule.get() == 0 && two.dirty_submodule.get() == 0 {
        return true; // no change
    }
    // both look at the same file on the filesystem.
    !one.oid_valid.get() && !two.oid_valid.get()
}

/// Whether either side is a tree.
fn is_tree_diff(p: &DiffFilepair) -> bool {
    s_isdir(p.one.mode.get()) || s_isdir(p.two.mode.get())
}

/// Whether headers for conflicts are to be shown, provided there are any.
fn wants_conflict_headers(o: &DiffOptions) -> bool {
    o.pickaxe_opts == 0 && (o.filter == 0 || filter_bit_tst(DIFF_STATUS_UNMERGED, o))
}

fn diff_flush_patch(p: &DiffFilepair, o: &mut DiffOptions) {
    let include_conflict_headers = additional_headers(o, &p.one.path()).is_some() && wants_conflict_headers(o);

    // Check if we can return early without showing a diff. Note that
    // diff_filepair only stores {oid, path, mode, is_valid}
    // information for each path, and thus diff_unmodified_pair() only
    // considers those bits of info. However, we do not want pairs
    // created by create_filepairs_for_header_only_notifications()
    // (which always look like unmodified pairs) to be ignored, so
    // return early if both p is unmodified AND we don't want to
    // include_conflict_headers.
    if diff_unmodified_pair(p) && !include_conflict_headers {
        return;
    }

    // Actually, we can also return early to avoid showing tree diffs
    if is_tree_diff(p) {
        return;
    }
    run_diff(p, o);
}

/// Returns whether any change is found.
fn diff_flush_patch_quietly(p: &DiffFilepair, o: &mut DiffOptions) -> bool {
    let saved_file = std::mem::replace(&mut o.file, DiffFile::None);
    let saved_found_changes = std::mem::replace(&mut o.found_changes, false);
    diff_flush_patch(p, o);
    let ret = o.found_changes;
    o.file = saved_file;
    o.found_changes |= saved_found_changes;
    ret
}

pub fn diff_queue_is_empty(o: &DiffOptions) -> bool {
    let has_headers = o.additional_path_headers.as_ref().is_some_and(|headers| !headers.is_empty());
    if has_headers && wants_conflict_headers(o) {
        return false;
    }
    o.queue.iter().all(|p| diff_unmodified_pair(p))
}

fn diff_resolve_rename_copy(queue: &DiffQueue) {
    for p in queue {
        let (one, two) = (&p.one, &p.two);
        p.status.set(if p.is_unmerged.get() {
            DIFF_STATUS_UNMERGED
        } else if !one.valid() {
            DIFF_STATUS_ADDED
        } else if !two.valid() {
            DIFF_STATUS_DELETED
        } else if p.type_changed() {
            DIFF_STATUS_TYPE_CHANGED
        } else if p.renamed_pair.get() {
            // from this point on, we are dealing with a pair
            // whose both sides are valid and of the same type, i.e.
            // either in-place edit or rename/copy edit.

            // A rename might have re-connected a broken
            // pair up, causing the pathnames to be the
            // same again. If so, that's not a rename at
            // all, just a modification..
            //
            // Otherwise, see if this source was used for
            // multiple renames, in which case we decrement
            // the count, and call it a copy.
            if one.path() == two.path() {
                DIFF_STATUS_MODIFIED
            } else {
                one.rename_used.set(one.rename_used.get() - 1);
                if one.rename_used.get() > 0 { DIFF_STATUS_COPIED } else { DIFF_STATUS_RENAMED }
            }
        } else if one.oid.get() != two.oid.get()
            || p.mode_changed()
            || one.dirty_submodule.get() != 0
            || two.dirty_submodule.get() != 0
            || one.oid.get().is_null()
        {
            DIFF_STATUS_MODIFIED
        } else {
            // This is a "no-change" entry and should not
            // happen anymore, but prepare for broken callers.
            error!("feeding unmodified {} to diffcore", b(&one.path()));
            DIFF_STATUS_UNKNOWN
        });
    }
}

fn check_pair_status(p: &DiffFilepair) -> bool {
    match p.status.get() {
        DIFF_STATUS_UNKNOWN => false,
        0 => die!("internal error in diff-resolve-rename-copy"),
        _ => true,
    }
}

fn flush_one_pair(p: &DiffFilepair, opt: &mut DiffOptions) {
    let fmt = opt.output_format;
    if fmt & DIFF_FORMAT_CHECKDIFF != 0 {
        if !diff_unmodified_pair(p) && !is_tree_diff(p) {
            run_checkdiff(p, opt);
        }
    } else if fmt & (DIFF_FORMAT_RAW | DIFF_FORMAT_NAME_STATUS) != 0 {
        diff_flush_raw(p, opt);
    } else if fmt & DIFF_FORMAT_NAME != 0 {
        let prefix = opt.prefix();
        let mut out = opt.out();
        out.write(&prefix);
        write_name_quoted(strip_prefix(opt.prefix_length, &p.two.path()), &mut out, opt.line_termination);
    }
    opt.found_changes = true;
}

fn show_file_mode_name(opt: &mut DiffOptions, newdelete: &str, fs: &DiffFilespec) {
    let mut sb = Vec::new();
    if fs.valid() {
        addf!(sb, " {} mode {:06o} ", newdelete, fs.mode.get());
    } else {
        addf!(sb, " {} ", newdelete);
    }
    quote_c_style(&fs.path(), &mut sb, 0);
    sb.push(b'\n');
    opt.emit(DiffSymbol::Summary, &sb, 0);
}

fn show_mode_change(opt: &mut DiffOptions, p: &DiffFilepair, show_name: bool) {
    if p.one.valid() && p.two.valid() && p.mode_changed() {
        let mut sb = Vec::new();
        addf!(sb, " mode change {:06o} => {:06o}", p.one.mode.get(), p.two.mode.get());
        if show_name {
            sb.push(b' ');
            quote_c_style(&p.two.path(), &mut sb, 0);
        }
        sb.push(b'\n');
        opt.emit(DiffSymbol::Summary, &sb, 0);
    }
}

fn show_rename_copy(opt: &mut DiffOptions, renamecopy: &str, p: &DiffFilepair) {
    let mut names = Vec::new();
    pprint_rename(&mut names, &p.one.path(), &p.two.path());
    let mut sb = Vec::new();
    addf!(sb, " {} {} ({}%)\n", renamecopy, b(&names), similarity_index(p));
    opt.emit(DiffSymbol::Summary, &sb, 0);
    show_mode_change(opt, p, false);
}

fn diff_summary(opt: &mut DiffOptions, p: &DiffFilepair) {
    match p.status.get() {
        DIFF_STATUS_DELETED => show_file_mode_name(opt, "delete", &p.one),
        DIFF_STATUS_ADDED => show_file_mode_name(opt, "create", &p.two),
        DIFF_STATUS_COPIED => show_rename_copy(opt, "copy", p),
        DIFF_STATUS_RENAMED => show_rename_copy(opt, "rename", p),
        _ => {
            if p.score.get() != 0 {
                let mut sb = b" rewrite ".to_vec();
                quote_c_style(&p.two.path(), &mut sb, 0);
                addf!(sb, " ({}%)\n", similarity_index(p));
                opt.emit(DiffSymbol::Summary, &sb, 0);
            }
            show_mode_change(opt, p, p.score.get() == 0);
        }
    }
}

fn remove_space(line: &[u8]) -> Vec<u8> {
    line.iter().copied().filter(|&c| !isspace(c)).collect()
}

/// Adds the hash of a part to the sum in `result` and starts the next part.
pub fn flush_one_hunk(result: &mut ObjectId, ctx: &mut HashCtx) {
    let algo = result.algo();
    let hash = std::mem::replace(ctx, HashCtx::new(algo)).finish();
    // 20-byte sum, with carry
    let mut carry = 0u16;
    let sum: Vec<u8> = result
        .raw()
        .iter()
        .zip(hash.raw())
        .map(|(&a, &b)| {
            carry += u16::from(a) + u16::from(b);
            let byte = carry as u8;
            carry >>= 8;
            byte
        })
        .collect();
    *result = ObjectId::from_raw(&sum, algo);
}

/// `diff_get_patch_id()`
fn diff_get_patch_id(options: &DiffOptions, diff_header_only: bool) -> Option<ObjectId> {
    let algo = the_repository().hash_algo();
    let mut ctx = HashCtx::new(algo);
    let mut oid = algo.null_oid();

    for p in &options.queue {
        let (one, two) = (&p.one, &p.two);
        if p.status.get() == 0 {
            error!("internal diff status error");
            return None;
        }
        if p.status.get() == DIFF_STATUS_UNKNOWN || diff_unmodified_pair(p) || is_tree_diff(p) || p.is_unmerged.get() {
            continue;
        }

        diff_fill_oid_info(one);
        diff_fill_oid_info(two);

        // Upstream removes the space in place, which moves the text of the
        // path to its start and leaves the old end in place. A file in the
        // work tree is then looked up by that name.
        let squeeze = |spec: &DiffFilespec| {
            let path = spec.path();
            let squeezed = remove_space(&path);
            if squeezed.len() != path.len() {
                let mangled = [&squeezed, &path[squeezed.len()..]].concat();
                *spec.path.borrow_mut() = mangled.into();
            }
            squeezed
        };
        let name1 = squeeze(one);
        let name2 = if Rc::ptr_eq(one, two) { squeeze(one) } else { squeeze(two) };
        ctx.update(b"diff--gita/");
        ctx.update(&name1);
        ctx.update(b"b/");
        ctx.update(&name2);

        let (mode1, mode2) = (one.mode.get(), two.mode.get());
        if mode1 == 0 {
            ctx.update(format!("newfilemode{mode2:06o}"));
        } else if mode2 == 0 {
            ctx.update(format!("deletedfilemode{mode1:06o}"));
        } else if mode1 != mode2 {
            ctx.update(format!("oldmode{mode1:06o}newmode{mode2:06o}"));
        }

        if diff_header_only {
            // don't do anything since we're only populating header info
        } else if diff_filespec_is_binary(options.repo, one) || diff_filespec_is_binary(options.repo, two) {
            ctx.update(one.oid.get().to_string());
            ctx.update(two.oid.get().to_string());
        } else {
            if mode1 == 0 {
                ctx.update(b"---/dev/null+++b/");
                ctx.update(&name2);
            } else if mode2 == 0 {
                ctx.update(b"---a/");
                ctx.update(&name1);
                ctx.update(b"+++/dev/null");
            } else {
                ctx.update(b"---a/");
                ctx.update(&name1);
                ctx.update(b"+++b/");
                ctx.update(&name2);
            }

            let (Some(mf1), Some(mf2)) = (fill_mmfile(options.repo, one), fill_mmfile(options.repo, two)) else {
                error!("unable to read files to diff");
                return None;
            };
            let xecfg = XdEmitConf { ctxlen: 3, flags: XDL_EMIT_NO_HUNK_HDR, ..Default::default() };
            let consume = |ctx: &mut HashCtx, line: &[u8]| {
                if !(line.len() > 12 && line.starts_with(b"\\ ")) {
                    ctx.update(remove_space(line));
                }
                false
            };
            if xdi_diff_outf(&mf1, &mf2, None, Some(&consume), &mut ctx, &XpParam::default(), &xecfg).is_err() {
                error!("unable to generate patch-id diff for {}", b(&one.path()));
                return None;
            }
        }
        flush_one_hunk(&mut oid, &mut ctx);
    }
    Some(oid)
}

/// Computes the patch ID of the queue and clears it.
pub fn diff_flush_patch_id(options: &mut DiffOptions, diff_header_only: bool) -> Option<ObjectId> {
    let result = diff_get_patch_id(options, diff_header_only);
    options.queue.clear();
    result
}

fn is_summary_empty(q: &DiffQueue) -> bool {
    !q.iter().any(|p| {
        matches!(p.status.get(), DIFF_STATUS_DELETED | DIFF_STATUS_ADDED | DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED)
            || p.score.get() != 0
            || p.one.valid() && p.two.valid() && p.mode_changed()
    })
}

pub fn diff_warn_rename_limit(varname: &str, needed: i32, degraded_cc: bool) {
    crate::stdio::flush_stdout();
    if degraded_cc {
        warning!("only found copies from modified paths due to too many files.");
    } else if needed != 0 {
        warning!("exhaustive rename detection was skipped due to too many files.");
    } else {
        return;
    }
    if needed > 0 {
        warning!("you may want to set your {} variable to at least {} and retry the command.", varname, needed);
    }
}

fn create_filepairs_for_header_only_notifications(o: &mut DiffOptions) {
    let Some(headers) = o.additional_path_headers.clone() else { return };

    // Find out which paths exist in the queue, preferring
    // one->path for any pair that has multiple paths.
    let present: HashSet<Rc<[u8]>> = o.queue.iter().map(|p| p.one.path()).collect();

    // Loop over paths in additional_path_headers; for each NOT already
    // in the queue, create a synthetic filepair and insert that.
    for path in headers.keys().filter(|&path| !present.contains(path)) {
        let p = diff_queue(&mut o.queue, DiffFilespec::new(path.to_vec()), DiffFilespec::new(path.to_vec()));
        p.status.set(DIFF_STATUS_MODIFIED);
    }

    // Re-sort the filepairs
    diffcore_fix_diff_index(&mut o.queue);
}

fn diff_flush_patch_all_file_pairs(o: &mut DiffOptions) {
    if o.color_moved != ColorMoved::No && want_color(o.use_color) {
        o.emitted_symbols = Some(Vec::new());
    }
    if o.additional_path_headers.is_some() {
        create_filepairs_for_header_only_notifications(o);
    }

    for p in o.queue.clone() {
        if check_pair_status(&p) {
            diff_flush_patch(&p, o);
        }
    }

    if let Some(mut symbols) = o.emitted_symbols.take() {
        mark_moved_lines(o, &mut symbols);
        for symbol in &symbols {
            o.emit_buffered(symbol);
        }
    }
}

pub fn diff_free(options: &mut DiffOptions) {
    if options.no_free {
        return;
    }
    options.objfind = None;
    options.orderfile = None;
    options.anchors.clear();
    if options.close_file {
        // Other copies of the options can still refer to the stream.
        if let DiffFile::Stream(stream) = &options.file {
            stream.borrow_mut().close_shared();
        }
        options.file = DiffFile::None;
    }
    options.ignore_regex.clear();
    options.pathspec = Pathspec::default();
}

/// Shows the queue in the requested formats and clears it.
pub fn diff_flush(options: &mut DiffOptions) {
    // Order: raw, stat, summary, patch
    // or:    name/name-status/checkdiff (other bits clear)
    if !options.queue.is_empty() || options.additional_path_headers.is_some() {
        flush_formats(options);
    }
    options.queue.clear();
    diff_free(options);

    // Report the content-level differences with HAS_CHANGES;
    // diff_addremove/diff_change does not set the bit when
    // DIFF_FROM_CONTENTS is in effect (e.g. with -w).
    if options.flags.diff_from_contents {
        options.flags.has_changes = options.found_changes;
    }
}

fn flush_formats(options: &mut DiffOptions) {
    let output_format = options.output_format;
    let has = |bits: u32| output_format & bits != 0;
    let mut separator = false;

    if has(DIFF_FORMAT_RAW | DIFF_FORMAT_NAME | DIFF_FORMAT_NAME_STATUS | DIFF_FORMAT_CHECKDIFF) {
        for p in options.queue.clone() {
            if !check_pair_status(&p) || options.flags.diff_from_contents && !diff_flush_patch_quietly(&p, options) {
                continue;
            }
            flush_one_pair(&p, options);
        }
        separator = true;
    }

    let dirstat_by_line = has(DIFF_FORMAT_DIRSTAT) && options.flags.dirstat_by_line;
    if has(DIFF_FORMAT_DIFFSTAT | DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_NUMSTAT) || dirstat_by_line {
        let mut diffstat = compute_diffstat(options);
        if has(DIFF_FORMAT_NUMSTAT) {
            show_numstat(&mut diffstat, options);
        }
        if has(DIFF_FORMAT_DIFFSTAT) {
            show_stats(&mut diffstat, options);
        }
        if has(DIFF_FORMAT_SHORTSTAT) {
            show_shortstats(&diffstat, options);
        }
        if dirstat_by_line {
            show_dirstat_by_line(&diffstat, options);
        }
        separator = true;
    }
    if has(DIFF_FORMAT_DIRSTAT) && !dirstat_by_line {
        show_dirstat(options);
    }

    if has(DIFF_FORMAT_SUMMARY) && !is_summary_empty(&options.queue) {
        for p in options.queue.clone() {
            diff_summary(options, &p);
        }
        separator = true;
    }

    if has(DIFF_FORMAT_PATCH) {
        if separator {
            options.emit(DiffSymbol::Separator, b"", 0);
            if options.stat_sep.is_some() {
                // attach patch instead of inline
                options.emit(DiffSymbol::StatSep, b"", 0);
            }
        }
        diff_flush_patch_all_file_pairs(options);
    }

    if has(DIFF_FORMAT_CALLBACK) {
        let Some(callback) = options.format_callback.clone() else { BUG!("DIFF_FORMAT_CALLBACK without a callback") };
        callback(&options.queue.clone(), options);
    }

    if has(DIFF_FORMAT_NO_OUTPUT) && options.flags.exit_with_status && options.flags.diff_from_contents {
        for p in options.queue.clone() {
            if check_pair_status(&p) {
                diff_flush_patch_quietly(&p, options);
            }
            if options.found_changes {
                break;
            }
        }
    }
}

fn match_filter(options: &DiffOptions, p: &DiffFilepair) -> bool {
    let status = match p.status.get() {
        DIFF_STATUS_MODIFIED if p.score.get() != 0 => DIFF_STATUS_FILTER_BROKEN,
        status => status,
    };
    filter_bit_tst(status, options)
}

fn diffcore_apply_filter(options: &mut DiffOptions) {
    if options.filter == 0 {
        return;
    }
    let mut queue = std::mem::take(&mut options.queue);
    if filter_bit_tst(DIFF_STATUS_FILTER_AON, options) {
        // All or none
        if !queue.iter().any(|p| match_filter(options, p)) {
            queue.clear();
        }
    } else {
        // Only the matching ones
        queue.retain(|p| match_filter(options, p));
    }
    options.queue = queue;
}

/// Check whether two filespecs with the same mode and size are identical
fn diff_filespec_is_identical(r: &'static Repository, one: &DiffFilespec, two: &DiffFilespec) -> bool {
    let full = PopulateOptions::default();
    !s_isgitlink(one.mode.get())
        && diff_populate_filespec(r, one, &full)
        && diff_populate_filespec(r, two, &full)
        && one.data()[..] == two.data()[..]
}

fn diff_filespec_check_stat_unmatch(r: &'static Repository, queue: &DiffQueue, p: &DiffFilepair) -> bool {
    if p.done_skip_stat_unmatch.get() {
        return p.skip_stat_unmatch_result.get();
    }
    let prefetch = || diff_queued_diff_prefetch(r, queue);
    let size_only = PopulateOptions { check_size_only: true, missing_object_cb: Some(&prefetch), ..Default::default() };

    p.done_skip_stat_unmatch.set(true);
    // 1. Entries that come from stat info dirtiness
    //    always have both sides (iow, not create/delete),
    //    one side of the object name is unknown, with
    //    the same mode and size. Keep the ones that
    //    do not match these criteria. They have real
    //    differences.
    //
    // 2. At this point, the file is known to be modified,
    //    with the same mode and size, and the object
    //    name of one side is unknown. Need to inspect
    //    the identical contents.
    let (one, two) = (&p.one, &p.two);
    let result = !one.valid() // (1)
        || !two.valid()
        || one.oid_valid.get() && two.oid_valid.get()
        || p.mode_changed()
        || !diff_populate_filespec(r, one, &size_only)
        || !diff_populate_filespec(r, two, &size_only)
        || one.size.get() != two.size.get()
        || !diff_filespec_is_identical(r, one, two); // (2)
    p.skip_stat_unmatch_result.set(result);
    result
}

fn diffcore_skip_stat_unmatch(diffopt: &mut DiffOptions) {
    let queue = std::mem::take(&mut diffopt.queue);
    for p in &queue {
        if diff_filespec_check_stat_unmatch(diffopt.repo, &queue, p) {
            diffopt.queue.push(p.clone());
        } else if !diffopt.flags.no_index {
            // The caller can subtract 1 from skip_stat_unmatch
            // to determine how many paths were dirty only
            // due to stat info mismatch.
            diffopt.skip_stat_unmatch += 1;
        }
    }
}

/// Sorts the queue by path.
pub fn diffcore_fix_diff_index(queue: &mut DiffQueue) {
    qsort_by(queue, |a, b| a.one.path.borrow().cmp(&b.one.path.borrow()));
}

/// Runs the requested transformations of the queue.
pub fn diffcore_std(options: &mut DiffOptions) {
    let output_formats_to_prefetch =
        DIFF_FORMAT_DIFFSTAT | DIFF_FORMAT_NUMSTAT | DIFF_FORMAT_PATCH | DIFF_FORMAT_SHORTSTAT | DIFF_FORMAT_DIRSTAT;

    // Check if the user requested a blob-data-requiring diff output and/or
    // break-rewrite detection (which requires blob data). If yes, prefetch
    // the diff pairs.
    //
    // If no prefetching occurs, diffcore_rename() will prefetch if it
    // decides that it needs inexact rename detection.
    if repo_has_promisor_remote(options.repo)
        && (options.output_format & output_formats_to_prefetch != 0
            || options.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK != 0)
    {
        diff_queued_diff_prefetch(options.repo, &options.queue);
    }

    // NOTE please keep the following in sync with diff_tree_combined()
    if options.skip_stat_unmatch != 0 {
        diffcore_skip_stat_unmatch(options);
    }
    if !options.found_follow {
        // See try_to_follow_renames() in tree-diff.c
        if options.break_opt != -1 {
            diffcore_break(options.repo, &mut options.queue, options.break_opt);
        }
        if options.detect_rename != 0 {
            diffcore_rename(options);
        }
        if options.break_opt != -1 {
            diffcore_merge_broken(&mut options.queue);
        }
    }
    if options.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK != 0 {
        diffcore_pickaxe(options);
    }
    if let Some(orderfile) = &options.orderfile {
        diffcore_order(&mut options.queue, orderfile);
    }
    if options.rotate_to.is_some() {
        diffcore_rotate(options);
    }
    if !options.found_follow && !options.skip_resolving_statuses {
        // See try_to_follow_renames() in tree-diff.c
        diff_resolve_rename_copy(&options.queue);
    }
    diffcore_apply_filter(options);

    options.flags.has_changes = !options.queue.is_empty() && !options.flags.diff_from_contents;
    options.found_follow = false;
}

/// The part of `diff_result_code()` that does not concern revisions.
pub fn diff_result_code(opt: &DiffOptions) -> i32 {
    diff_warn_rename_limit("diff.renameLimit", opt.needed_rename_limit, opt.degraded_cc_to_c);

    let mut result = 0;
    if opt.flags.exit_with_status && opt.flags.has_changes {
        result |= 1;
    }
    if opt.output_format & DIFF_FORMAT_CHECKDIFF != 0 && opt.flags.check_failed {
        result |= 2;
    }
    result
}

pub fn diff_can_quit_early(opt: &DiffOptions) -> bool {
    opt.flags.quick && opt.filter == 0 && opt.flags.has_changes
}

/// Shall changes to this submodule be ignored?
///
/// Submodule changes can be configured to be ignored separately for each path,
/// but that configuration can be overridden from the command line.
fn is_submodule_ignored(path: &[u8], options: &DiffOptions) -> bool {
    let mut flags = options.flags;
    if !flags.override_submodule_config {
        set_diffopt_flags_from_submodule_config(&mut flags, path);
    }
    flags.ignore_submodules
}

/// Computes the statistics of the queue.
pub fn compute_diffstat(options: &mut DiffOptions) -> Diffstat {
    let mut diffstat = Diffstat::new();
    for p in options.queue.clone() {
        // no useful stat for tree diffs
        if check_pair_status(&p) && !diff_unmodified_pair(&p) && !is_tree_diff(&p) {
            run_diffstat(&p, options, &mut diffstat);
        }
    }
    options.found_changes = !diffstat.is_empty();
    diffstat
}

/// Whether `options.prefix` excludes the path.
fn is_outside_prefix(options: &DiffOptions, path: &[u8]) -> bool {
    options.prefix.as_ref().is_some_and(|prefix| !path.starts_with(&prefix[..options.prefix_length]))
}

pub fn diff_queue_addremove(
    queue: &mut DiffQueue,
    options: &mut DiffOptions,
    change: &DiffAddRemove<'_>,
) -> Option<Rc<DiffFilepair>> {
    if s_isgitlink(change.mode) && is_submodule_ignored(change.fullpath, options) {
        return None;
    }

    // This may look odd, but it is a preparation for
    // feeding "there are unchanged files which should
    // not produce diffs, but when you are doing copy
    // detection you would need them, so here they are"
    // entries to the diff-core. They will be prefixed
    // with something like '=' or '*' (I haven't decided
    // which but should not make any difference).
    // Feeding the same new and old to diff_change()
    // also has the same effect.
    // Before the final output happens, they are pruned after
    // merged into rename/copy pairs as appropriate.
    let addremove = match change.addremove {
        b'+' if options.flags.reverse_diff => b'-',
        b'-' if options.flags.reverse_diff => b'+',
        addremove => addremove,
    };

    if is_outside_prefix(options, change.fullpath) {
        return None;
    }

    let one = DiffFilespec::new(change.fullpath);
    let two = DiffFilespec::new(change.fullpath);
    if addremove != b'+' {
        one.fill(change.oid, change.oid_valid, change.mode);
    }
    if addremove != b'-' {
        two.fill(change.oid, change.oid_valid, change.mode);
        two.dirty_submodule.set(change.dirty_submodule);
    }

    let pair = diff_queue(queue, one, two);
    if !options.flags.diff_from_contents {
        options.flags.has_changes = true;
    }
    Some(pair)
}

pub fn diff_queue_change(
    queue: &mut DiffQueue,
    options: &mut DiffOptions,
    change: &DiffChange<'_>,
) -> Option<Rc<DiffFilepair>> {
    let path = change.fullpath;
    if s_isgitlink(change.old_mode) && s_isgitlink(change.new_mode) && is_submodule_ignored(path, options) {
        return None;
    }
    if is_outside_prefix(options, path) {
        return None;
    }

    let old = DiffFilespec::new(path);
    old.fill(change.old_oid, change.old_oid_valid, change.old_mode);
    old.dirty_submodule.set(change.old_dirty_submodule);
    let new = DiffFilespec::new(path);
    new.fill(change.new_oid, change.new_oid_valid, change.new_mode);
    new.dirty_submodule.set(change.new_dirty_submodule);
    let (one, two) = if options.flags.reverse_diff { (new, old) } else { (old, new) };
    let p = diff_queue(queue, one, two);

    if options.flags.diff_from_contents {
        return Some(p);
    }
    if options.flags.quick
        && options.skip_stat_unmatch != 0
        && !diff_filespec_check_stat_unmatch(options.repo, queue, &p)
    {
        p.one.free_data();
        p.two.free_data();
        return Some(p);
    }

    options.flags.has_changes = true;
    Some(p)
}

/// Runs `f` with the queue of the options.
fn with_queue<T>(options: &mut DiffOptions, f: impl FnOnce(&mut DiffQueue, &mut DiffOptions) -> T) -> T {
    let mut queue = std::mem::take(&mut options.queue);
    let result = f(&mut queue, options);
    options.queue = queue;
    result
}

pub fn diff_addremove(options: &mut DiffOptions, change: &DiffAddRemove<'_>) {
    with_queue(options, |queue, options| diff_queue_addremove(queue, options, change));
}

pub fn diff_change(options: &mut DiffOptions, change: &DiffChange<'_>) {
    with_queue(options, |queue, options| diff_queue_change(queue, options, change));
}

/// Queues an unchanged file, for copy detection.
pub fn diff_same(options: &mut DiffOptions, mode: u32, oid: &ObjectId, path: &[u8]) {
    if s_isgitlink(mode) && is_submodule_ignored(path, options) || is_outside_prefix(options, path) {
        return;
    }
    let one = DiffFilespec::new(path);
    one.fill(oid, true, mode);
    diff_queue(&mut options.queue, one.clone(), one);
}

pub fn diff_unmerge(options: &mut DiffOptions, path: &[u8]) -> Option<Rc<DiffFilepair>> {
    if is_outside_prefix(options, path) {
        return None;
    }
    let pair = diff_queue(&mut options.queue, DiffFilespec::new(path), DiffFilespec::new(path));
    pair.is_unmerged.set(true);
    Some(pair)
}
