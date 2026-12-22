//! Low level 3-way in-core file merge. Ported from merge-ll.c.
//!
//! Copyright (c) 2007 Junio C Hamano

use crate::attr::{AttrValue, StaticAttrCheck};
use crate::config::{config_error_nonbool, git_config_string, parse_config_key, repo_config};
use crate::convert::renormalize_buffer;
use crate::cstdlib::{at, strtol_i};
use crate::ctype::isspace;
use crate::quote::sq_quote_buf;
use crate::read_cache::IndexState;
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, run_command};
use crate::strbuf;
use crate::tempfile::{Tempfile, xmks_tempfile};
use crate::usage::b;
use crate::wrapper::{fopen_read, write_in_full};
use crate::xdiff::{
    DEFAULT_CONFLICT_MARKER_SIZE, XDL_MERGE_FAVOR_OURS, XDL_MERGE_FAVOR_THEIRS, XDL_MERGE_FAVOR_UNION,
    XDL_MERGE_ZEALOUS, XmParam, XpParam, xdl_merge,
};
use crate::xdiff_interface::{GIT_XMERGE_STYLE, MAX_XDIFF_SIZE, buffer_is_binary, read_mmfile};
use std::cell::OnceCell;
use std::rc::Rc;

/// This describes the set of options the calling program wants to affect the
/// operation of a low-level (single file) merge.
#[derive(Clone, Debug)]
pub struct LlMergeOptions {
    /// Behave as though this were part of a merge between common ancestors in a
    /// recursive merge (merges of binary files may need to be handled
    /// differently in such cases, for example). If a helper program is specified
    /// by the `[merge "<driver>"] recursive` configuration, it will be used.
    pub virtual_ancestor: bool,
    /// Resolve local conflicts automatically in favor of one side or the other
    /// (as in 'git merge-file' `--ours`/`--theirs`/`--union`).  Can be `0`,
    /// `XDL_MERGE_FAVOR_OURS`, `XDL_MERGE_FAVOR_THEIRS`, or
    /// `XDL_MERGE_FAVOR_UNION`.
    pub variant: i32,
    /// Resmudge and clean the "base", "theirs" and "ours" files before merging.
    /// Use this when the merge is likely to have overlapped with a change in
    /// smudge/clean or end-of-line normalization rules.
    pub renormalize: bool,
    /// Increase the length of conflict markers so that nested conflicts can be
    /// differentiated.
    pub extra_marker_size: i32,
    /// Override the global conflict style, unless negative.
    pub conflict_style: i32,
    /// Extra flags for [`XpParam`].
    pub xdl_opts: u64,
}

impl Default for LlMergeOptions {
    /// `LL_MERGE_OPTIONS_INIT`
    fn default() -> LlMergeOptions {
        LlMergeOptions {
            virtual_ancestor: false,
            variant: 0,
            renormalize: false,
            extra_marker_size: 0,
            conflict_style: -1,
            xdl_opts: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LlMergeResult {
    Error,
    Ok,
    Conflict,
    BinaryConflict,
}

/// One side of a merge.
pub struct LlMergeFile<'a> {
    pub content: Vec<u8>,
    /// Labels a conflict if the merge driver supports this.
    pub label: Option<&'a [u8]>,
}

/// What the built-in and external drivers are given.
struct Merge<'a> {
    path: &'a [u8],
    orig: LlMergeFile<'a>,
    src1: LlMergeFile<'a>,
    src2: LlMergeFile<'a>,
    opts: &'a LlMergeOptions,
    marker_size: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LlMergeFn {
    Binary,
    Xdl,
    Union,
    Ext,
}

/// `struct ll_merge_driver`
#[derive(Clone, Debug)]
struct LlMergeDriver {
    name: Vec<u8>,
    fn_: LlMergeFn,
    recursive: Option<Vec<u8>>,
    cmdline: Option<Vec<u8>>,
}

thread_local! {
    static MERGE_ATTRIBUTES: StaticAttrCheck =
        const { StaticAttrCheck::new(&["merge", "conflict-marker-size"]) };
}

pub fn reset_merge_attributes() {
    MERGE_ATTRIBUTES.with(StaticAttrCheck::reset);
}

// Built-in low-levels

fn ll_binary_merge(m: Merge<'_>) -> (LlMergeResult, Vec<u8>) {
    // The tentative merge result is the common ancestor for an internal merge.
    // For the final merge, it is "ours" by default but -Xours/-Xtheirs can tweak
    // the choice.
    match m.opts.variant {
        _ if m.opts.virtual_ancestor => (LlMergeResult::Ok, m.orig.content),
        XDL_MERGE_FAVOR_OURS => (LlMergeResult::Ok, m.src1.content),
        XDL_MERGE_FAVOR_THEIRS => (LlMergeResult::Ok, m.src2.content),
        _ => (LlMergeResult::BinaryConflict, m.src1.content),
    }
}

fn ll_xdl_merge(m: Merge<'_>, favor: i32) -> (LlMergeResult, Vec<u8>) {
    let files = [&m.orig, &m.src1, &m.src2];
    if files.iter().any(|f| f.content.len() > MAX_XDIFF_SIZE) || files.iter().any(|f| buffer_is_binary(&f.content)) {
        let opts = LlMergeOptions { variant: favor, ..m.opts.clone() };
        return ll_binary_merge(Merge { opts: &opts, ..m });
    }
    let style = if m.opts.conflict_style >= 0 { m.opts.conflict_style } else { GIT_XMERGE_STYLE.get().max(0) };
    let xmp = XmParam {
        xpp: XpParam { flags: m.opts.xdl_opts, ..XpParam::default() },
        marker_size: m.marker_size.max(0),
        level: XDL_MERGE_ZEALOUS,
        favor,
        style,
        ancestor: m.orig.label.unwrap_or_default(),
        file1: m.src1.label.unwrap_or_default(),
        file2: m.src2.label.unwrap_or_default(),
    };
    match xdl_merge(&m.orig.content, &m.src1.content, &m.src2.content, &xmp) {
        Ok(merged) if merged.conflicts > 0 => (LlMergeResult::Conflict, merged.buf),
        Ok(merged) => (LlMergeResult::Ok, merged.buf),
        Err(_) => (LlMergeResult::Error, Vec::new()),
    }
}

fn create_temp(src: &[u8]) -> Tempfile {
    let mut t = xmks_tempfile(b".merge_file_XXXXXX");
    if !write_in_full(t.fd(), src) {
        die_errno!("unable to write {}", b(t.path()));
    }
    if !t.close() {
        die_errno!("unable to close {}", b(t.path()));
    }
    t
}

fn temp_path_basename(t: &Tempfile) -> &[u8] {
    t.path().rsplit(|&c| c == b'/').next().unwrap_or_default()
}

/// User defined low-level merge driver support.
fn ll_ext_merge(driver: &LlMergeDriver, m: &Merge<'_>) -> (LlMergeResult, Vec<u8>) {
    let Some(mut format) = driver.cmdline.as_deref() else {
        die!("custom merge driver {} lacks command line.", b(&driver.name));
    };
    let mut tmp_o = create_temp(&m.orig.content);
    let mut tmp_a = create_temp(&m.src1.content);
    let mut tmp_b = create_temp(&m.src2.content);

    let mut cmd = Vec::new();
    while strbuf::expand_step(&mut cmd, &mut format) {
        let mut label = |label: Option<&[u8]>| sq_quote_buf(&mut cmd, label.unwrap_or_default());
        match at(format, 0) {
            b'O' => cmd.extend_from_slice(temp_path_basename(&tmp_o)),
            b'A' => cmd.extend_from_slice(temp_path_basename(&tmp_a)),
            b'B' => cmd.extend_from_slice(temp_path_basename(&tmp_b)),
            b'L' => addf!(cmd, "{}", m.marker_size),
            b'P' => label(Some(m.path)),
            b'S' => label(m.orig.label),
            b'X' => label(m.src1.label),
            b'Y' => label(m.src2.label),
            b'%' => cmd.push(b'%'),
            _ => {
                cmd.push(b'%');
                continue;
            }
        }
        format = &format[1..];
    }

    let mut child = ChildProcess { args: vec![cmd], use_shell: true, ..ChildProcess::default() };
    let mut ret = match run_command(&mut child) {
        0 => LlMergeResult::Ok,
        status if status <= 128 => LlMergeResult::Conflict,
        // died due to a signal: WTERMSIG(status) + 128
        _ => LlMergeResult::Error,
    };
    let result = read_mmfile(temp_path_basename(&tmp_a));
    if result.is_none() {
        ret = LlMergeResult::Error;
    }
    tmp_o.delete();
    tmp_a.delete();
    tmp_b.delete();
    (ret, result.unwrap_or_default())
}

/// merge.default and merge.driver configuration items
#[derive(Default)]
struct MergeConfig {
    user: Vec<Rc<LlMergeDriver>>,
    default: Option<Vec<u8>>,
}

fn read_merge_config(cfg: &mut MergeConfig, var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"merge.default" {
        return git_config_string(&mut cfg.default, var, value);
    }

    // We are not interested in anything but "merge.<name>.variable"; especially,
    // we do not want to look at variables such as "merge.summary",
    // "merge.tool", and "merge.verbosity".
    let Some((Some(name), key)) = parse_config_key(var, b"merge") else { return 0 };

    // Find existing one as we might be processing merge.<name>.var2 after seeing
    // merge.<name>.var1.
    let i = cfg.user.iter().position(|drv| drv.name == name).unwrap_or_else(|| {
        let drv = LlMergeDriver { name: name.to_vec(), fn_: LlMergeFn::Ext, recursive: None, cmdline: None };
        cfg.user.push(Rc::new(drv));
        cfg.user.len() - 1
    });
    let drv = Rc::make_mut(&mut cfg.user[i]);

    match key {
        // The description is not used.
        b"name" => git_config_string(&mut None, var, value),
        b"driver" => {
            // merge.<name>.driver specifies the command line. It will be
            // interpolated with the following tokens and is given to the shell:
            //
            //    %O - temporary file name for the merge base.
            //    %A - temporary file name for our version.
            //    %B - temporary file name for the other branches' version.
            //    %L - conflict marker length
            //    %P - the original path (safely quoted for the shell)
            //    %S - the revision for the merge base
            //    %X - the revision for our version
            //    %Y - the revision for their version
            //
            // If the file is not named identically in all versions, then each
            // revision is joined with the corresponding path, separated by a
            // colon. The external merge driver should write the results in the
            // file named by %A, and signal that it has done with zero exit
            // status.
            let Some(value) = value else { return config_error_nonbool(var) };
            drv.cmdline = Some(value.to_vec());
            0
        }
        b"recursive" => git_config_string(&mut drv.recursive, var, value),
        _ => 0,
    }
}

fn find_ll_merge_driver(merge_attr: &AttrValue) -> Rc<LlMergeDriver> {
    thread_local! {
        static CONFIG: OnceCell<Rc<MergeConfig>> = const { OnceCell::new() };
    }
    let cfg = CONFIG.with(OnceCell::clone).into_inner().unwrap_or_else(|| {
        let mut cfg = MergeConfig::default();
        repo_config(Some(the_repository()), &mut |var, value, _| read_merge_config(&mut cfg, var, value));
        CONFIG.with(|c| c.get_or_init(|| Rc::new(cfg)).clone())
    });

    let name: &[u8] = match merge_attr {
        AttrValue::True => b"text",
        AttrValue::False => b"binary",
        AttrValue::Unset => cfg.default.as_deref().unwrap_or(b"text"),
        AttrValue::Value(name) => name,
    };
    let is_builtin = matches!(merge_attr, AttrValue::True | AttrValue::False)
        || (*merge_attr == AttrValue::Unset && cfg.default.is_none());
    if let Some(drv) = cfg.user.iter().find(|drv| !is_builtin && drv.name == name) {
        return drv.clone();
    }
    let fn_ = match name {
        b"binary" => LlMergeFn::Binary,
        b"union" => LlMergeFn::Union,
        // default to the 3-way
        _ => LlMergeFn::Xdl,
    };
    Rc::new(LlMergeDriver { name: name.to_vec(), fn_, recursive: None, cmdline: None })
}

fn marker_size_from_attr(value: &AttrValue) -> i32 {
    let Some(value) = value.as_c_str() else { return DEFAULT_CONFLICT_MARKER_SIZE };
    let size = strtol_i(value).unwrap_or_else(|| {
        warning!("invalid marker-size '{}', expecting an integer", b(value));
        DEFAULT_CONFLICT_MARKER_SIZE
    });
    if size <= 0 { DEFAULT_CONFLICT_MARKER_SIZE } else { size }
}

/// Performs a three-way single-file merge in core.  This is a thin wrapper around
/// [`xdl_merge`] that takes the path and any merge backend specified in
/// `.gitattributes` or `.git/info/attributes` into account.
///
/// If the modifications do not merge cleanly, the result will generally include
/// a description of the conflict bracketed by markers such as the traditional
/// `<<<<<<<` and `>>>>>>>`.
pub fn ll_merge<'a>(
    path: &'a [u8],
    mut ancestor: LlMergeFile<'a>,
    mut ours: LlMergeFile<'a>,
    mut theirs: LlMergeFile<'a>,
    istate: Option<&IndexState>,
    opts: &'a LlMergeOptions,
) -> (LlMergeResult, Vec<u8>) {
    if opts.renormalize {
        for file in [&mut ancestor, &mut ours, &mut theirs] {
            if let Some(normalized) = renormalize_buffer(istate, path, &file.content) {
                file.content = normalized;
            }
        }
    }

    let [merge, marker_size] = MERGE_ATTRIBUTES.with(|check| check.check(istate, path));
    let marker_size = marker_size_from_attr(&marker_size);
    let mut driver = find_ll_merge_driver(&merge);
    if let Some(recursive) = driver.recursive.as_deref().filter(|_| opts.virtual_ancestor) {
        driver = find_ll_merge_driver(&AttrValue::Value(recursive.into()));
    }
    let marker_size = marker_size.wrapping_add(opts.extra_marker_size);
    let m = Merge { path, orig: ancestor, src1: ours, src2: theirs, opts, marker_size };
    match driver.fn_ {
        LlMergeFn::Binary => ll_binary_merge(m),
        LlMergeFn::Xdl => ll_xdl_merge(m, opts.variant),
        LlMergeFn::Union => ll_xdl_merge(m, XDL_MERGE_FAVOR_UNION),
        LlMergeFn::Ext => ll_ext_merge(&driver, &m),
    }
}

pub fn ll_merge_marker_size(istate: Option<&IndexState>, path: &[u8]) -> i32 {
    thread_local! {
        static CHECK: StaticAttrCheck = const { StaticAttrCheck::new(&["conflict-marker-size"]) };
    }
    let [value] = CHECK.with(|check| check.check(istate, path));
    marker_size_from_attr(&value)
}

/// The character of which the conflict marker consists, if the line is one.
pub fn is_conflict_marker_line(line: &[u8], marker_size: i32) -> Option<u8> {
    let marker_size = usize::try_from(marker_size).ok()?;
    let (marker, rest) = line.split_at_checked(marker_size)?;
    let (&next, &firstchar) = (rest.first()?, marker.first()?);
    if !b"=><|".contains(&firstchar) || marker.iter().any(|&c| c != firstchar) {
        return None;
    }
    if (firstchar == b'<' || firstchar == b'>') && next != b' ' {
        return None;
    }
    isspace(next).then_some(firstchar)
}

pub fn has_conflict_markers(istate: Option<&IndexState>, path: &[u8]) -> bool {
    let marker_size = ll_merge_marker_size(istate, path);
    let Some(mut f) = fopen_read(path) else { return false };
    let mut sb = Vec::new();
    while strbuf::getwholeline(&mut sb, &mut f, b'\n') {
        if is_conflict_marker_line(&sb, marker_size).is_some() {
            return true;
        }
        if buffer_is_binary(&sb) {
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_marker_lines() {
        for (line, want) in [
            ("<<<<<<< ours\n", Some(b'<')),
            ("<<<<<<<\n", None),
            ("=======\n", Some(b'=')),
            ("||||||| base\n", Some(b'|')),
            ("|||||||\n", Some(b'|')),
            ("=======", None),
            ("========\n", None),
            ("======\n", None),
        ] {
            assert_eq!(is_conflict_marker_line(line.as_bytes(), 7), want, "{line:?}");
        }
    }
}
