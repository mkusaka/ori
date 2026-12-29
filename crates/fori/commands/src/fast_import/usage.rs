//! Options handled before the producer's first byte is read.
use crate::{Context, ExitStatus};
use fori_core::Result;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

const COMMON: &str = "--date-format= --stats --quiet --force --done --max-pack-size= --big-file-threshold= --depth= --active-branches= --import-marks= --import-marks-if-exists= --export-marks= --relative-marks --rewrite-submodules-from= --rewrite-submodules-to= --signed-commits= --signed-tags=";
const HIDDEN: &str = "--allow-unsafe-features --export-pack-edges= --cat-blob-fd=";
const USAGE: &str = "usage: git fast-import [<options>]

Common
    --date-format <fmt>   format of the commit/tag dates
    --stats               display some basic statistics (objects, packfiles and memory)
    --quiet               disable the output shown by --stats
    --force               force updating modified existing branches
    --done                require a terminating 'done' command
    --max-pack-size <n>   maximum size of each output pack file
    --big-file-threshold <n>
                          maximum size of a blob that will be deltified
    --depth <n>           maximum delta depth
    --active-branches <n> maximum number of branches to maintain active

Marks
    --import-marks <file> import marks from <file>
    --import-marks-if-exists <file>
                          import marks from <file> if it exists
    --export-marks <file> dump marks to <file>
    --[no-]relative-marks are --(import|export)-marks= paths relative to '.git/info/fast-import'?

Submodule rewrite
    --rewrite-submodules-from <name:filename>
                          rewrite object IDs for submodule <name> from <filename>
    --rewrite-submodules-to <name:filename>
                          rewrite object IDs for submodule <name> to <filename>

Signing
    --signed-commits <mode>
                          how to handle signed commits
    --signed-tags <mode>  how to handle signed tags\n";

pub(super) fn spelling(key: &[u8]) -> Option<&'static str> {
    let mut choices = COMMON
        .split_ascii_whitespace()
        .chain(HIDDEN.split_ascii_whitespace())
        .filter_map(|name| name.strip_prefix("--"))
        .filter(|name| name.trim_end_matches('=').as_bytes().starts_with(key));
    let first = choices.next()?;
    if first.trim_end_matches('=').as_bytes() == key {
        return Some(first);
    }
    if key.is_empty()
        || choices.next().is_some()
        || std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
            .is_some_and(|v| !matches!(v.as_bytes(), b"false" | b"0" | b"off" | b"no"))
    {
        return None;
    }
    Some(first)
}

pub(super) fn early(ctx: &mut Context<'_>, args: &[OsString]) -> Result<Option<ExitStatus>> {
    let [arg] = args else { return Ok(None) };
    let arg = arg.as_bytes();
    if matches!(arg, b"--git-completion-helper" | b"--git-completion-helper-all") {
        let hidden = if arg.ends_with(b"-all") { format!(" {HIDDEN}") } else { String::new() };
        ctx.line(format!("{COMMON}{hidden} --no-relative-marks").as_bytes())?;
        return Ok(Some(ExitStatus::Success));
    }
    if let Some(name) = arg.strip_prefix(b"--")
        && !name.is_empty()
        && !name.starts_with(b"no-")
        && !name.contains(&b'=')
        && !COMMON
            .split_ascii_whitespace()
            .chain(HIDDEN.split_ascii_whitespace())
            .any(|opt| opt.as_bytes().starts_with(arg))
    {
        eprintln!("error: unknown option `{}'\n{USAGE}", String::from_utf8_lossy(name));
        return Ok(Some(ExitStatus::Usage));
    }
    Ok(None)
}
