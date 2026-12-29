use crate::{ExitStatus, Standalone, output_error};
use fori_core::Result;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if matches!(args, [arg] if matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")) {
        ctx.out.write_all(b"--build-options --no-build-options\n").map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    let mut details = false;
    for arg in args {
        match arg.as_bytes() {
            b"--" => break,
            b"-" => (),
            value if value.starts_with(b"--") && b"--build-options".starts_with(value) => details = true,
            value if value.starts_with(b"--n") && value != b"--no-" && b"--no-build-options".starts_with(value) => {
                details = false
            }
            value if value.starts_with(b"-") => return Ok(ExitStatus::Usage),
            _ => (),
        }
    }
    if details {
        ctx.out.write_all(build_options().as_bytes()).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    print(ctx.out)
}

// Field names and order from Git help.c:get_version_info. Report this
// binary's backends, not the features of an installed Git.
// In particular a watcher client does not provide fsmonitor--daemon.
pub(super) fn build_options() -> String {
    format!(
        "git version 2.98.0\n\
         cpu: {}\n\
         no commit associated with this build\n\
         sizeof-long: {}\n\
         sizeof-size_t: {}\n\
         shell-path: /bin/sh\n\
         rust: enabled\n\
         zlib: zlib-rs\n\
         SHA-1: SHA1_DC\n\
         non-collision-detecting-SHA-1: sha1\n\
         SHA-256: sha2\n\
         default-ref-storage-format: files\n\
         default-hash: sha1\n",
        std::env::consts::ARCH,
        size_of::<std::ffi::c_long>(),
        size_of::<usize>(),
    )
}

pub(super) fn print(out: &mut dyn std::io::Write) -> Result<ExitStatus> {
    out.write_all(b"git version 2.98.0\n").map_err(output_error)?;
    Ok(ExitStatus::Success)
}
