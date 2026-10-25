use std::ffi::OsString;

use ori_core::repo::Repository;
use ori_core::{Error, Result};

pub fn run(args: &[OsString]) -> Result<()> {
    let mut all = false;
    let mut no_prune = false;
    let mut help = false;
    for arg in args {
        match arg
            .to_str()
            .ok_or_else(|| Error::Usage("error: invalid pack-refs argument".into()))?
        {
            "--all" => all = true,
            "--no-prune" => no_prune = true,
            "--auto" => (),
            "--include" | "--exclude" => {
                return Err(Error::fatal(
                    "include/exclude pattern filtering is not supported",
                ));
            }
            "-h" | "--help" => help = true,
            option if option.starts_with("--include=") || option.starts_with("--exclude=") => {
                return Err(Error::fatal(
                    "include/exclude pattern filtering is not supported",
                ));
            }
            option => {
                return Err(Error::Usage(format!(
                    "error: unknown option `{option}'\nusage: git pack-refs [--all] [--no-prune] [--auto]"
                )));
            }
        }
    }
    if help {
        return Err(Error::UsageHelp(
            "usage: git pack-refs [--all] [--no-prune] [--auto]\n".into(),
        ));
    }
    Repository::discover()?.pack_refs(all, no_prune)
}
