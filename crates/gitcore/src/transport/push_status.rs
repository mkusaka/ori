//! Showing what became of pushed refs.

use super::transport_anonymize_url;
use crate::color::{GIT_COLOR_RED, GIT_COLOR_RESET, GitColorbool, color_parse, git_config_colorbool, want_color_fd};
use crate::config::git_config_bool;
use crate::environment::DEFAULT_ABBREV;
use crate::object_name::repo_find_unique_abbrev;
use crate::odb::FALLBACK_DEFAULT_ABBREV;
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store, prettify_refname};
use crate::remote::{Ref, RefPtr, RefPushReport, RefStatus};
use crate::repository::the_repository;
use crate::usage::b;
use std::cell::RefCell;

pub const REJECT_NON_FF_HEAD: u32 = 0x01;
pub const REJECT_NON_FF_OTHER: u32 = 0x02;
pub const REJECT_ALREADY_EXISTS: u32 = 0x04;
pub const REJECT_FETCH_FIRST: u32 = 0x08;
pub const REJECT_NEEDS_FORCE: u32 = 0x10;
pub const REJECT_REF_NEEDS_UPDATE: u32 = 0x20;

/// The colors of `color.transport.*`.
struct Colors {
    initialized: bool,
    use_color: GitColorbool,
    reset: Vec<u8>,
    rejected: Vec<u8>,
}

thread_local! {
    static COLORS: RefCell<Colors> = RefCell::new(Colors {
        initialized: false,
        use_color: GitColorbool::Unknown,
        reset: GIT_COLOR_RESET.to_vec(),
        rejected: GIT_COLOR_RED.to_vec(),
    });
}

fn want_color_stderr(var: GitColorbool) -> bool {
    want_color_fd(2, var, || false)
}

/// Returns false if a color is invalid, but only the first time.
pub(super) fn transport_color_config() -> bool {
    if COLORS.with_borrow_mut(|colors| std::mem::replace(&mut colors.initialized, true)) {
        return true;
    }
    let repo = the_repository();
    let mut use_color = GitColorbool::Unknown;
    if let Some(value) = repo.config_get_string_tmp("color.transport") {
        use_color = git_config_colorbool(Some(b"color.transport"), Some(&value), git_config_bool);
        COLORS.with_borrow_mut(|colors| colors.use_color = use_color);
    }
    if !want_color_stderr(use_color) {
        return true;
    }
    for (key, is_reset) in [("color.transport.reset", true), ("color.transport.rejected", false)] {
        if let Some(value) = repo.config_get_string_tmp(key) {
            let Some(color) = color_parse(&value) else { return false };
            COLORS.with_borrow_mut(|colors| *(if is_reset { &mut colors.reset } else { &mut colors.rejected }) = color);
        }
    }
    true
}

/// The start and the end of what is shown for a rejected ref.
fn rejected_colors() -> (Vec<u8>, Vec<u8>) {
    COLORS.with_borrow(|colors| {
        if want_color_stderr(colors.use_color) {
            return (colors.rejected.clone(), colors.reset.clone());
        }
        Default::default()
    })
}

pub(super) fn push_had_errors(refs: &[RefPtr]) -> bool {
    refs.iter().any(|ref_| had_error(ref_))
}

fn had_error(ref_: &Ref) -> bool {
    !matches!(ref_.status.get(), RefStatus::None | RefStatus::UpToDate | RefStatus::Ok)
}

pub fn transport_refs_pushed(refs: &[RefPtr]) -> bool {
    refs.iter().any(|ref_| !matches!(ref_.status.get(), RefStatus::None | RefStatus::UpToDate))
}

/// What to say about a ref: a flag, a summary, whether it has a source, and an
/// explanation.
struct Verdict {
    flag: char,
    summary: String,
    from: bool,
    msg: Option<Vec<u8>>,
}

struct Printer<'a> {
    dest: &'a [u8],
    porcelain: bool,
    summary_width: usize,
    /// The first ref is preceded by the destination.
    any: bool,
}

impl Printer<'_> {
    /// `print_ref_status()`. `rest` are the refs from `to` on: as in C, the color
    /// is that of an error if any of them has one.
    fn print_ref_status(&self, rest: &[RefPtr], to: &Ref, report: Option<&RefPushReport>, v: &Verdict) {
        let to_name = report.and_then(|report| report.ref_name.as_ref()).unwrap_or(&to.name);
        let from = to.peer().filter(|_| v.from);
        if self.porcelain {
            let from_name = from.as_ref().map_or(&b""[..], |from| &from.name);
            printf!("{}\t{}:{}\t{}", v.flag, b(from_name), b(to_name), v.summary);
            if let Some(msg) = &v.msg {
                printf!(" ({})", b(msg));
            }
            printf!("\n");
            return;
        }
        let (red, reset) = if push_had_errors(rest) { rejected_colors() } else { Default::default() };
        eprintf!(" {}{} {:<width$}{} ", b(&red), v.flag, v.summary, b(&reset), width = self.summary_width);
        if let Some(from) = from {
            eprintf!("{} -> ", b(prettify_refname(&from.name)));
        }
        eprintf!("{}", b(prettify_refname(to_name)));
        if let Some(msg) = &v.msg {
            eprintf!(" ({})", b(msg));
        }
        eprintf!("\n");
    }

    fn print_one_push_report(&mut self, rest: &[RefPtr], ref_: &Ref, report: Option<&RefPushReport>) {
        if !std::mem::replace(&mut self.any, true) {
            let url = transport_anonymize_url(self.dest);
            if self.porcelain {
                printf!("To {}\n", b(&url));
            } else {
                eprintf!("To {}\n", b(&url));
            }
        }
        let rejected = |msg: &str| ('!', "[rejected]", true, Some(msg.into()));
        let has_source = !ref_.deletion.get();
        let (flag, summary, from, msg) = match ref_.status.get() {
            RefStatus::Ok => return self.print_ref_status(rest, ref_, report, &ok_verdict(ref_, report)),
            RefStatus::None => ('X', "[no match]", false, None),
            RefStatus::RejectNoDelete => {
                ('!', "[rejected]", false, Some(b"remote does not support deleting refs".to_vec()))
            }
            RefStatus::UpToDate => ('=', "[up to date]", true, None),
            RefStatus::RejectNonFastForward => rejected("non-fast-forward"),
            RefStatus::RejectAlreadyExists => rejected("already exists"),
            RefStatus::RejectFetchFirst => rejected("fetch first"),
            RefStatus::RejectNeedsForce => rejected("needs force"),
            RefStatus::RejectStale => rejected("stale info"),
            RefStatus::RejectRemoteUpdated => rejected("remote ref updated since checkout"),
            RefStatus::RejectShallow => rejected("new shallow roots not allowed"),
            RefStatus::AtomicPushFailed => rejected("atomic push failed"),
            RefStatus::RemoteReject => ('!', "[remote rejected]", has_source, ref_.remote_status.borrow().clone()),
            RefStatus::ExpectingReport => {
                ('!', "[remote failure]", has_source, Some(b"remote failed to report status".to_vec()))
            }
        };
        self.print_ref_status(rest, ref_, report, &Verdict { flag, summary: summary.into(), from, msg });
    }

    /// `print_one_push_status()` for the first ref.
    fn print(&mut self, rest: &[RefPtr]) {
        let Some(ref_) = rest.first() else { return };
        let reports = ref_.report.borrow();
        if reports.is_empty() {
            self.print_one_push_report(rest, ref_, None);
        }
        for report in reports.iter() {
            self.print_one_push_report(rest, ref_, Some(report));
        }
    }
}

fn abbrev(oid: &crate::hash::ObjectId) -> String {
    repo_find_unique_abbrev(the_repository(), oid, DEFAULT_ABBREV.get())
}

fn ok_verdict(ref_: &Ref, report: Option<&RefPushReport>) -> Verdict {
    let old_oid = report.and_then(|report| report.old_oid).unwrap_or(ref_.old_oid.get());
    let new_oid = report.and_then(|report| report.new_oid).unwrap_or(ref_.new_oid.get());
    let forced_update = report.is_some_and(|report| report.forced_update) || ref_.forced_update.get();
    let ref_name = report.and_then(|report| report.ref_name.as_ref()).unwrap_or(&ref_.name);

    if ref_.deletion.get() {
        return Verdict { flag: '-', summary: "[deleted]".into(), from: false, msg: None };
    }
    if old_oid.is_null() {
        let summary = if ref_name.starts_with(b"refs/tags/") {
            "[new tag]"
        } else if ref_name.starts_with(b"refs/heads/") {
            "[new branch]"
        } else {
            "[new reference]"
        };
        return Verdict { flag: '*', summary: summary.into(), from: true, msg: None };
    }
    let (flag, dots, msg) =
        if forced_update { ('+', "...", Some(b"forced update".to_vec())) } else { (' ', "..", None) };
    Verdict { flag, summary: format!("{}{dots}{}", abbrev(&old_oid), abbrev(&new_oid)), from: true, msg }
}

pub fn transport_summary_width(refs: &[RefPtr]) -> usize {
    let widths = refs.iter().flat_map(|ref_| [ref_.old_oid.get(), ref_.new_oid.get()]).map(|oid| abbrev(&oid).len());
    2 * widths.max().unwrap_or(FALLBACK_DEFAULT_ABBREV as usize) + 3
}

/// Returns why refs were rejected, as `REJECT_*`.
pub fn transport_print_push_status(dest: &[u8], refs: &[RefPtr], verbose: bool, porcelain: bool) -> u32 {
    let mut printer = Printer { dest, porcelain, summary_width: transport_summary_width(refs), any: false };
    if !transport_color_config() {
        warning!("could not parse transport.color.* config");
    }
    let head = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING).ok();

    let suffixes = || (0..refs.len()).map(|i| &refs[i..]);
    let mut print_all = |want: &dyn Fn(RefStatus) -> bool| {
        suffixes().filter(|rest| want(rest[0].status.get())).for_each(|rest| printer.print(rest));
    };
    if verbose {
        print_all(&|status| status == RefStatus::UpToDate);
    }
    print_all(&|status| status == RefStatus::Ok);
    print_all(&|status| !matches!(status, RefStatus::None | RefStatus::UpToDate | RefStatus::Ok));

    let reason = |ref_: &RefPtr| match ref_.status.get() {
        RefStatus::RejectNonFastForward if head.as_ref().is_some_and(|head| head.name == ref_.name) => {
            REJECT_NON_FF_HEAD
        }
        RefStatus::RejectNonFastForward => REJECT_NON_FF_OTHER,
        RefStatus::RejectAlreadyExists => REJECT_ALREADY_EXISTS,
        RefStatus::RejectFetchFirst => REJECT_FETCH_FIRST,
        RefStatus::RejectNeedsForce => REJECT_NEEDS_FORCE,
        RefStatus::RejectRemoteUpdated => REJECT_REF_NEEDS_UPDATE,
        _ => 0,
    };
    refs.iter().fold(0, |reasons, ref_| reasons | reason(ref_))
}
