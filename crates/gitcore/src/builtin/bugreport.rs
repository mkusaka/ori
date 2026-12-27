//! `git bugreport`. Ported from builtin/bugreport.c and compat/compiler.h.

use crate::builtin::diagnose::{DEFAULT_SUFFIX, create_directories, local_now, output_directory};
use crate::diagnose::{DiagnoseMode, create_diagnostics_archive, option_parse_diagnose};
use crate::editor::launch_editor;
use crate::gettext::translated;
use crate::help::get_version_info;
use crate::hook::{HOOK_NAME_LIST, hook_exists};
use crate::parse_options::*;
use crate::repository::{Repository, the_repository};
use crate::setup::have_repository;
use crate::strbuf;
use crate::usage::b;
use crate::version::get_uname_info;
use crate::wrapper::{close, getenv, write_in_full, xopen};
use std::cell::{Cell, RefCell};

fn get_libc_info(info: &mut Vec<u8>) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: returns a static string.
        let version = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
        addf!(*info, "glibc: {}\n", b(version.to_bytes()));
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    info.extend(tr!("no libc information available\n").0);
}

fn get_system_info(sys_info: &mut Vec<u8>) {
    // get git version from native cmd
    sys_info.extend_from_slice(&tr!("git version:\n").0);
    get_version_info(sys_info, true);
    // system call for other version info
    sys_info.extend_from_slice(b"uname: ");
    get_uname_info(sys_info, true);
    // There is no C compiler to name.
    sys_info.extend(tr!("compiler info: ").0);
    sys_info.extend(tr!("no compiler information available\n").0);
    sys_info.extend_from_slice(&tr!("libc info: ").0);
    get_libc_info(sys_info);
    let shell = getenv("SHELL").unwrap_or_else(|| b"<unset>".to_vec());
    addf!(*sys_info, "$SHELL (typically, interactive shell): {}\n", b(&shell));
}

fn get_populated_hooks(hook_info: &mut Vec<u8>, nongit: bool) {
    if nongit {
        hook_info.extend_from_slice(&tr!("not run from a git repository - no hooks to show\n").0);
        return;
    }
    for hook in HOOK_NAME_LIST {
        if hook_exists(Some(the_repository()), hook) {
            addf!(*hook_info, "{}\n", hook);
        }
    }
}

const USAGE: &[&str] = &[
    "git bugreport [(-o | --output-directory) <path>]\n              [(-s | --suffix) <format> | --no-suffix]\n              [--diagnose[=<mode>]]",
];

const TEMPLATE: &str = "\
Thank you for filling out a Git bug report!
Please answer the following questions to help us understand your issue.

What did you do before the bug happened? (Steps to reproduce your issue)

What did you expect to happen? (Expected behavior)

What happened instead? (Actual behavior)

What's different between what you expected and what actually happened?

Anything else you want to add:

Please review the rest of the bug report below.
You can delete any lines you don't wish to share.
";

pub fn cmd_bugreport(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let tm = local_now();
    let diagnose = Cell::new(DiagnoseMode::None);
    let option_output: RefCell<OptString> = RefCell::new(None);
    let option_suffix: RefCell<OptString> = RefCell::new(Some(DEFAULT_SUFFIX.to_vec()));
    let options = [
        opt_callback(
            0,
            "diagnose",
            "mode",
            "create an additional zip archive of detailed diagnostics (default 'stats')",
            |opt, arg, unset| option_parse_diagnose(&diagnose, opt, arg, unset),
        )
        .flags(PARSE_OPT_OPTARG),
        opt_string(b'o', "output-directory", &option_output, "path", "specify a destination for the bugreport file(s)"),
        opt_string(b's', "suffix", &option_suffix, "format", "specify a strftime format suffix for the filename(s)"),
    ];
    parse_options(&mut args, prefix, &options, USAGE, 0);
    if let Some(arg) = args.first() {
        error!("unknown argument `{}'", b(arg));
        usagef!("{}", USAGE[0]);
    }

    // Prepare the path to put the result
    let directory = output_directory(prefix, option_output.take());
    let option_suffix = option_suffix.take();
    let mut report_path = [&directory[..], b"git-bugreport"].concat();
    if let Some(suffix) = &option_suffix {
        report_path.push(b'-');
        strbuf::addftime(&mut report_path, suffix, &tm, 0, false);
    }
    report_path.extend_from_slice(b".txt");
    if !create_directories(&report_path) {
        die!("could not create leading directories for '{}'", b(&report_path));
    }

    // Prepare diagnostics, if requested
    if diagnose.get() != DiagnoseMode::None {
        let mut zip_path = [&directory[..], b"git-diagnostics-"].concat();
        // Upstream crashes without a suffix.
        strbuf::addftime(&mut zip_path, &option_suffix.unwrap_or_default(), &tm, 0, false);
        zip_path.extend_from_slice(b".zip");
        if create_diagnostics_archive(the_repository(), &zip_path, diagnose.get()) != 0 {
            die_errno!("unable to create diagnostics archive {}", b(&zip_path));
        }
    }

    // Prepare the report contents
    let mut buffer = translated(TEMPLATE).0;
    addf!(buffer, "\n\n[{}]\n", tr!("System Info"));
    get_system_info(&mut buffer);
    addf!(buffer, "\n\n[{}]\n", tr!("Enabled Hooks"));
    get_populated_hooks(&mut buffer, !have_repository());

    // fopen doesn't offer us an O_EXCL alternative, except with glibc.
    let report = xopen(&report_path, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o666);
    if !write_in_full(report, &buffer) {
        die_errno!("unable to write to {}", b(&report_path));
    }
    close(report);

    // We want to print the path relative to the user, but we still need the
    // path relative to us to give to the editor.
    let user_relative_path = prefix.and_then(|prefix| report_path.strip_prefix(prefix)).unwrap_or(&report_path);
    eprintf!(_("Created new report at '{}'.\n"), b(user_relative_path));

    i32::from(launch_editor(&report_path, None, &[]) != 0)
}
