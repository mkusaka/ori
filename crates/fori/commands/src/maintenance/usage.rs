use super::report;
use crate::{Context, ExitStatus};
use fori_core::Result;

#[derive(Clone, Copy)]
pub(super) enum Usage {
    Root,
    Run,
    Query,
    Register,
    Unregister,
}

impl Usage {
    fn text(self) -> &'static str {
        match self {
            Self::Root => "usage: git maintenance <subcommand> [<options>]\n",
            Self::Run => {
                "usage: git maintenance run [--auto] [--[no-]quiet] [--task=<task>] [--schedule]

    --[no-]auto           run tasks based on the state of the repository
    --[no-]detach         perform maintenance in the background
    --[no-]schedule <frequency>
                          run tasks based on frequency
    --[no-]quiet          do not report progress or other information over stderr
    --task <task>         run a specific task
"
            }
            Self::Query => {
                "usage: git maintenance is-needed [--task=<task>] [--schedule]

    --[no-]auto           run tasks based on the state of the repository
    --task <task>         check a specific task
"
            }
            Self::Register => {
                "usage: git maintenance register [--config-file <path>]

    --[no-]config-file <file>
                          use given config file
"
            }
            Self::Unregister => {
                "usage: git maintenance unregister [--config-file <path>] [--force]

    --[no-]config-file <file>
                          use given config file
    -f, --[no-]force      return success even if repository was not registered
"
            }
        }
    }

    pub(super) fn error(self) -> Result<ExitStatus> {
        let _ = report(format_args!("{}", self.text()));
        Ok(ExitStatus::Usage)
    }

    // Called by the option loops, never for a consumed value or after `--`.
    pub(super) fn unparsed(self, ctx: &mut Context<'_>, arg: &[u8]) -> Result<ExitStatus> {
        let mut short = arg.strip_prefix(b"-").unwrap_or_default();
        let names: &[&[u8]] = match self {
            Self::Root => &[],
            Self::Run => &[b"auto", b"detach", b"schedule", b"quiet", b"task"],
            Self::Query => &[b"auto", b"task"],
            Self::Register => &[b"config-file"],
            Self::Unregister => &[b"config-file", b"force"],
        };
        if short.len() >= 3 && (short.starts_with(b"no-") || names.iter().any(|name| name.starts_with(short))) {
            let name = String::from_utf8_lossy(short).replace(char::is_control, "?");
            let _ = report(format_args!("error: did you mean `--{name}` (with two dashes)?"));
            return Ok(ExitStatus::Usage);
        }
        if matches!(self, Self::Unregister) {
            while let Some(rest) = short.strip_prefix(b"f") {
                short = rest;
            }
        }
        if matches!(arg, b"--help" | b"--help-all") || short.starts_with(b"h") {
            ctx.line(self.text().as_bytes())?;
            return Ok(ExitStatus::Success);
        }
        if let Some(option) = arg.strip_prefix(b"--") {
            if let Some(end) = option.iter().position(|&c| c == b'=') {
                let name = &option[..end];
                let positive = name.strip_prefix(b"no-").unwrap_or(name);
                if names.contains(&positive) && !matches!(name, b"task" | b"no-task" | b"schedule" | b"config-file") {
                    let _ = report(format_args!("error: option `{}' takes no value", String::from_utf8_lossy(name)));
                    return Ok(ExitStatus::Usage);
                }
            }
            let option = String::from_utf8_lossy(option).replace(char::is_control, "?");
            let _ = report(format_args!("error: unknown option `{option}'"));
        } else if let Some(&switch) = short.first() {
            let switch = if switch.is_ascii_graphic() { char::from(switch) } else { '?' };
            let _ = report(format_args!("error: unknown switch `{switch}'"));
        }
        self.error()
    }
}
