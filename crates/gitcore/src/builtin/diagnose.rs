//! `git diagnose`. Ported from builtin/diagnose.c.

use crate::abspath::prefix_filename;
use crate::credential::now;
use crate::date::localtime;
use crate::diagnose::{DiagnoseMode, create_diagnostics_archive, option_parse_diagnose};
use crate::parse_options::*;
use crate::path::{ScldError, safe_create_leading_directories};
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const USAGE: &[&str] =
    &["git diagnose [(-o | --output-directory) <path>] [(-s | --suffix) <format>]\n             [--mode=<mode>]"];

pub const DEFAULT_SUFFIX: &[u8] = b"%Y-%m-%d-%H%M";

/// The current local time.
pub fn local_now() -> libc::tm {
    // SAFETY: a zeroed `tm` is valid.
    let mut tm = unsafe { std::mem::zeroed() };
    localtime(now() as i64, &mut tm);
    tm
}

/// The directory for the output, ending in a slash.
pub fn output_directory(prefix: Option<&[u8]>, option_output: Option<Vec<u8>>) -> Vec<u8> {
    let mut path = prefix_filename(prefix, &option_output.unwrap_or_default());
    strbuf::complete(&mut path, b'/');
    path
}

/// Whether the directories that are to contain `path` exist now.
pub fn create_directories(path: &[u8]) -> bool {
    matches!(safe_create_leading_directories(Some(the_repository()), path), Ok(()) | Err(ScldError::Exists))
}

pub fn cmd_diagnose(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let tm = local_now();
    let mode = Cell::new(DiagnoseMode::Stats);
    let option_output: RefCell<OptString> = RefCell::new(None);
    let option_suffix: RefCell<OptString> = RefCell::new(Some(DEFAULT_SUFFIX.to_vec()));
    let options = [
        opt_string(
            b'o',
            "output-directory",
            &option_output,
            "path",
            "specify a destination for the diagnostics archive",
        ),
        opt_string(b's', "suffix", &option_suffix, "format", "specify a strftime format suffix for the filename"),
        opt_callback(0, "mode", "(stats|all)", "specify the content of the diagnostic archive", |opt, arg, unset| {
            option_parse_diagnose(&mode, opt, arg, unset)
        })
        .flags(PARSE_OPT_NONEG),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);

    // Prepare the path to put the result
    let mut zip_path = output_directory(prefix, option_output.take());
    zip_path.extend_from_slice(b"git-diagnostics-");
    // Upstream crashes without a suffix.
    strbuf::addftime(&mut zip_path, &option_suffix.take().unwrap_or_default(), &tm, 0, false);
    zip_path.extend_from_slice(b".zip");
    if !create_directories(&zip_path) {
        die_errno!("could not create leading directories for '{}'", b(&zip_path));
    }

    // Prepare diagnostics
    if create_diagnostics_archive(the_repository(), &zip_path, mode.get()) != 0 {
        die_errno!("unable to create diagnostics archive {}", b(&zip_path));
    }
    0
}
