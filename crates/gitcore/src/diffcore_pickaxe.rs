//! `-S`, `-G` and `--find-object`. Ported from diffcore-pickaxe.c.
//!
//! Copyright (C) 2005 Junio C Hamano
//! Copyright (C) 2010 Google Inc.

use crate::diff::*;
use crate::diffcore::DiffFilepair;
use crate::kwset::{KwSet, TOLOWER_TRANS_TBL};
use crate::quote::basic_regex_quote_buf;
use crate::regex::{REG_EXTENDED, REG_ICASE, REG_NEWLINE, REG_NOTBOL, Regex};
use crate::xdiff::{XDL_EMIT_NO_HUNK_HDR, XdEmitConf, XpParam};
use crate::xdiff_interface::xdi_diff_outf;
use std::rc::Rc;

/// What to look for.
enum Needle {
    /// `-G`
    Grep(Regex),
    /// `-S` with a regular expression
    Regex(Regex),
    /// `-S`
    Words(Box<KwSet>),
    /// `--find-object`
    Object,
}

/// We have both sides; need to run textual diff and see if
/// the pattern appears on added/deleted lines.
fn diff_grep(one: &[u8], two: &[u8], o: &DiffOptions, regexp: &Regex) -> bool {
    let xecfg = XdEmitConf {
        flags: XDL_EMIT_NO_HUNK_HDR,
        ctxlen: i64::from(o.context),
        interhunkctxlen: i64::from(o.interhunkcontext),
        find_func: None,
    };
    let consume = |hit: &mut bool, line: &[u8]| {
        if !matches!(line[0], b'+' | b'-') {
            return false;
        }
        if *hit {
            BUG!("Already matched in diffgrep_consume! Broken xdiff_emit_line_fn?");
        }
        *hit = regexp.exec_buf(&line[1..], &mut [None], 0);
        *hit
    };
    let mut hit = false;
    let result = xdi_diff_outf(one, two, None, Some(&consume), &mut hit, &XpParam::default(), &xecfg);
    // An xdiff error might be our "hit" from above, and upstream takes any
    // other error for a match, too.
    hit || result.is_err()
}

/// Counts matches, up to `limit` unless it is 0.
fn contains(mut data: &[u8], needle: &Needle, limit: u32) -> u32 {
    let mut cnt = 0;
    let mut flags = 0;
    while !data.is_empty() {
        let skip = match needle {
            Needle::Grep(regexp) | Needle::Regex(regexp) => {
                let mut regmatch = [None];
                if !regexp.exec_buf(data, &mut regmatch, flags) {
                    break;
                }
                flags |= REG_NOTBOL;
                let [Some(m)] = regmatch else { break };
                // skip a character after an empty match
                if m.start == m.end { (m.end + 1).min(data.len()) } else { m.end }
            }
            // Classic exact string match
            Needle::Words(kws) => match kws.exec(data) {
                Some(m) => m.offset + m.size,
                None => break,
            },
            Needle::Object => break,
        };
        data = &data[skip..];
        cnt += 1;
        if limit != 0 && cnt == limit {
            break;
        }
    }
    cnt
}

fn has_changes(one: &[u8], two: &[u8], needle: &Needle) -> bool {
    let c1 = contains(one, needle, 0);
    c1 != contains(two, needle, c1.wrapping_add(1))
}

fn pickaxe_match(p: &DiffFilepair, o: &DiffOptions, needle: &Needle) -> bool {
    let (one, two) = (&p.one, &p.two);
    // ignore unmerged
    if !one.valid() && !two.valid() {
        return false;
    }

    if let Some(objfind) = &o.objfind {
        return one.valid() && objfind.contains(&one.oid.get()) || two.valid() && objfind.contains(&two.oid.get());
    }

    let (mut textconv_one, mut textconv_two) = (None, None);
    if o.flags.allow_textconv {
        textconv_one = get_textconv(o.repo, one);
        textconv_two = get_textconv(o.repo, two);
    }

    // If we have an unmodified pair, we know that the count will be the
    // same and don't even have to load the blobs. Unless textconv is in
    // play, _and_ we are using two different textconv filters (e.g.,
    // because a pair is an exact rename with different textconv attributes
    // for each side, which might generate different content).
    if textconv_one.as_ref().map(Rc::as_ptr) == textconv_two.as_ref().map(Rc::as_ptr) && diff_unmodified_pair(p) {
        return false;
    }

    if o.pickaxe_opts & DIFF_PICKAXE_KIND_G != 0
        && !o.flags.text
        && (textconv_one.is_none() && diff_filespec_is_binary(o.repo, one)
            || textconv_two.is_none() && diff_filespec_is_binary(o.repo, two))
    {
        return false;
    }

    let mf1 = fill_textconv(o.repo, textconv_one.as_deref(), one);
    let mf2 = fill_textconv(o.repo, textconv_two.as_deref(), two);
    let ret = match needle {
        Needle::Grep(regexp) => diff_grep(&mf1, &mf2, o, regexp),
        _ => has_changes(&mf1, &mf2, needle),
    };
    one.free_data();
    two.free_data();
    ret
}

fn regcomp_or_die(needle: &[u8], cflags: i32) -> Regex {
    Regex::new(needle, cflags).unwrap_or_else(|err| die!("invalid regex: {}", err))
}

fn compile_needle(o: &DiffOptions) -> Needle {
    let needle = o.pickaxe.as_deref().unwrap_or(b"");
    let opts = o.pickaxe_opts;
    let ignore_case = opts & DIFF_PICKAXE_IGNORE_CASE != 0;
    if opts & !DIFF_PICKAXE_KIND_OBJFIND != 0 && needle.is_empty() {
        BUG!("should have needle under -G or -S");
    }
    if opts & (DIFF_PICKAXE_REGEX | DIFF_PICKAXE_KIND_G) != 0 {
        let mut cflags = REG_EXTENDED | REG_NEWLINE;
        if ignore_case {
            cflags |= REG_ICASE;
        }
        let regex = regcomp_or_die(needle, cflags);
        if opts & DIFF_PICKAXE_KIND_G != 0 { Needle::Grep(regex) } else { Needle::Regex(regex) }
    } else if opts & DIFF_PICKAXE_KIND_S != 0 {
        if ignore_case && !needle.is_ascii() {
            let mut sb = Vec::new();
            basic_regex_quote_buf(&mut sb, needle);
            return Needle::Regex(regcomp_or_die(&sb, REG_NEWLINE | REG_ICASE));
        }
        let mut kws = Box::new(KwSet::new(ignore_case.then_some(&TOLOWER_TRANS_TBL)));
        kws.incr(needle);
        kws.prep();
        Needle::Words(kws)
    } else if opts & DIFF_PICKAXE_KIND_OBJFIND != 0 {
        Needle::Object
    } else {
        BUG!("unknown pickaxe_opts flag");
    }
}

pub fn diffcore_pickaxe(o: &mut DiffOptions) {
    let needle = compile_needle(o);
    let mut queue = std::mem::take(&mut o.queue);
    if o.pickaxe_opts & DIFF_PICKAXE_ALL != 0 {
        // Showing the whole changeset if needle exists
        if !queue.iter().any(|p| pickaxe_match(p, o, &needle)) {
            queue.clear();
        }
    } else {
        // Showing only the filepairs that have the needle
        queue.retain(|p| pickaxe_match(p, o, &needle));
    }
    o.queue = queue;
}
