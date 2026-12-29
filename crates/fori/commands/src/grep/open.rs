use super::{Error, ExitStatus, Matches, Options, Result, Source, options::Output};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;

pub(super) struct Open {
    program: OsString,
    pub jump: Option<Vec<u8>>,
    pub fold: bool,
}

impl Open {
    pub(super) fn new(program: &[u8]) -> Self {
        Self { program: OsStr::from_bytes(program).to_owned(), jump: None, fold: false }
    }

    pub(super) fn prepare(&self, opts: &mut Options) -> Result<()> {
        if opts.source == Source::Cached || !opts.revisions.is_empty() {
            return Err(Error::invalid("--open-files-in-pager only works on the worktree"));
        }
        if opts.quiet || opts.recurse || opts.textconv || opts.output == Output::Names(false) {
            return Err(Error::unsupported("grep pager combination"));
        }
        if opts.threads > 1 {
            eprintln!("warning: invalid option combination, ignoring --threads");
        }
        opts.threads = 1;
        opts.colours = None;
        opts.output = Output::Names(true);
        opts.zero = true;
        Ok(())
    }

    pub(super) fn run(&self, cwd: &Path, matches: Matches) -> Result<ExitStatus> {
        if !matches.hit {
            return Ok(ExitStatus::Failure);
        }
        // Only the configured command is shell syntax. Matching paths are
        // unquoted NUL-separated bytes and must stay individual arguments.
        let mut command = if self.program.as_bytes().iter().any(|b| b"|&;<>()$`\\\"' \t\n*?[#~=%".contains(b)) {
            let mut script = self.program.clone();
            script.push(" \"$@\"");
            let mut sh = Command::new("/bin/sh");
            sh.arg("-c").arg(script).arg(&self.program);
            sh
        } else {
            Command::new(&self.program)
        };
        let less = self.program == "less" || self.program.as_bytes().ends_with(b"/less");
        if let Some(pattern) = &self.jump
            && (less || self.program == "vi")
        {
            if less && self.fold {
                command.arg("-I");
            }
            let mut jump = OsString::from(if less { "+/*" } else { "+/" });
            jump.push(OsStr::from_bytes(pattern));
            command.arg(jump);
        }
        for name in matches.bytes.split(|&b| b == 0).filter(|name| !name.is_empty()) {
            if name.starts_with(b"-") || name.starts_with(b"+") {
                return Err(Error::unsupported("grep pager option-like filename"));
            }
            command.arg(OsStr::from_bytes(name));
        }
        command.current_dir(cwd);
        fori_core::child::prepare_path(&mut command);
        let status =
            fori_core::child::status(&mut command, "pager").map_err(|e| Error::io("run pager", &self.program, e))?;
        let code = status.code().unwrap_or_else(|| 128_i32.saturating_add(status.signal().unwrap_or(0)));
        Ok(ExitStatus::Code(u8::try_from(code).unwrap_or(1)))
    }
}
