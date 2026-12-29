use crate::{ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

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
    if details {
        // The socket client and private watcher do not implement Git's
        // fsmonitor--daemon management interface. Do not claim that feature.
        return Err(Error::unsupported("version --build-options backend inventory"));
    }
    print(ctx.out)
}

pub(super) fn print(out: &mut dyn std::io::Write) -> Result<ExitStatus> {
    out.write_all(b"git version 2.98.0\n").map_err(output_error)?;
    Ok(ExitStatus::Success)
}
