use crate::{ExitStatus, Standalone, output_error};
use fori_core::Result;
use std::{env::consts::ARCH, ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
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
    ctx.out.write_all(b"git version 2.98.0\n").map_err(output_error)?;
    if details {
        // Report this binary's backends, not those of the reference installation.
        let cpu = if cfg!(all(target_os = "macos", target_arch = "aarch64")) { "arm64" } else { ARCH };
        writeln!(
            ctx.out,
            "cpu: {cpu}\nno commit associated with this build\nsizeof-long: {}\nsizeof-size_t: {}\n\
             shell-path: /bin/sh\nrust: enabled\nSHA-1: SHA1_DC\nSHA-256: sha2\n\
             default-ref-storage-format: files\ndefault-hash: sha1",
            size_of::<std::ffi::c_long>(),
            size_of::<usize>(),
        )
        .map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
