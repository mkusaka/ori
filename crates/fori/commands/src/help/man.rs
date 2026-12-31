//! Only explicitly configured viewer programs may handle a manual page.
use crate::{ExitStatus, output_error};
use fori_core::{Error, Result, child};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

#[derive(Default)]
pub(super) struct Viewers<'a> {
    order: Vec<&'a [u8]>,
    settings: HashMap<Vec<u8>, &'a [u8]>,
}

// builtin/help.c compares only the configured subsection's length.
fn builtin(name: &[u8]) -> bool {
    [b"man".as_slice(), b"woman", b"konqueror"].iter().any(|s| s.starts_with(name))
}

fn warning(name: &[u8], message: &[u8]) -> Result<()> {
    let mut err = std::io::stderr().lock();
    for part in [b"warning: '".as_slice(), name, b"': ", message, b"\n"] {
        err.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

impl<'a> Viewers<'a> {
    pub(super) fn add(&mut self, setting: &[u8], value: &'a [u8]) -> Result<()> {
        if setting == b"viewer" {
            self.order.push(value);
            return Ok(());
        }
        let path = setting.ends_with(b".path");
        let Some(name) = setting.strip_suffix(b".path").or_else(|| setting.strip_suffix(b".cmd")) else {
            return Ok(());
        };
        let name = name.to_ascii_lowercase();
        let builtin = builtin(&name);
        if builtin && !path {
            warning(setting, b"cmd for supported man viewer.\nPlease consider using 'man.<tool>.path' instead.")?;
        } else if !builtin && path {
            warning(setting, b"path for unsupported man viewer.\nPlease consider using 'man.<tool>.cmd' instead.")?;
        } else {
            self.settings.insert(name, value);
        }
        Ok(())
    }

    pub(super) fn show(&self, cwd: &Path, page: &[u8], child_env: &dyn Fn(&mut Command)) -> Result<ExitStatus> {
        let fallback = std::env::var_os("GIT_MAN_VIEWER");
        let mut path = crate::options::documentation_dir(b"--man-path")?.into_os_string();
        path.push(":");
        path.push(std::env::var_os("MANPATH").unwrap_or_default());
        for viewer in
            self.order.iter().copied().chain(fallback.as_deref().map(OsStr::as_bytes)).chain([b"man".as_slice()])
        {
            let name = viewer.to_ascii_lowercase();
            if matches!(name.as_slice(), b"woman" | b"konqueror") {
                return Err(Error::refused("graphical manual viewer"));
            }
            let Some(&program) = self.settings.get(&name) else {
                if name == b"man" {
                    return Err(Error::refused("help --man, --info or help.format: manual viewer"));
                }
                warning(viewer, b"unknown man viewer.")?;
                continue;
            };
            let mut command = if name == b"man" {
                let mut cmd = Command::new(OsStr::from_bytes(program));
                cmd.arg0("man").arg(OsStr::from_bytes(page));
                cmd
            } else {
                // Never interpret a built-in viewer path as a shell command, even for a prefix.
                if !page.is_ascii() || builtin(&name) {
                    return Err(Error::refused("custom manual viewer"));
                }
                let mut cmd = Command::new("/bin/sh");
                let mut script = OsStr::from_bytes(program).to_owned();
                script.push(" ");
                script.push(OsStr::from_bytes(page));
                cmd.arg("-c").arg(script);
                cmd
            };
            child_env(&mut command);
            command.current_dir(cwd).env("MANPATH", &path);
            // A viewer replaces Git. Do not trace its configured script or retry after it starts.
            let mut process = match command.spawn() {
                Ok(process) => process,
                Err(e)
                    if name == b"man"
                        && matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) =>
                {
                    let reason = e.to_string();
                    let reason = reason.split(" (os error ").next().unwrap_or(&reason);
                    let mut err = std::io::stderr().lock();
                    for part in [b"warning: failed to exec '".as_slice(), program, b"': ", reason.as_bytes(), b"\n"] {
                        err.write_all(part).map_err(output_error)?;
                    }
                    continue;
                }
                Err(e) => return Err(Error::io("start manual viewer", cwd, e)),
            };
            let status = child::wait(&mut process).map_err(|e| Error::io("wait for manual viewer", cwd, e))?;
            return Ok(ExitStatus::Code(u8::try_from(child::exit_code(status)).unwrap_or(128)));
        }
        Err(Error::invalid("no man viewer handled the request"))
    }
}
