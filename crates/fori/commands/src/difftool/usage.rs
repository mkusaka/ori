use crate::{ExitStatus, output_error};
use fori_core::Result;
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

pub(crate) fn usage(out: &mut dyn Write, all: bool) -> Result<ExitStatus> {
    crate::help::usage(out, b"difftool")?;
    out.write_all(
        b"
    -g, --[no-]gui        use `diff.guitool` instead of `diff.tool`
    -d, --[no-]dir-diff   perform a full-directory diff
    -y, --no-prompt       do not prompt before launching a diff tool
",
    )
    .map_err(output_error)?;
    if all {
        writeln!(out, "    --prompt").map_err(output_error)?;
    }
    out.write_all(
        b"    --[no-]symlinks       use symlinks in dir-diff mode
    -t, --[no-]tool <tool>
                          use the specified diff tool
    --[no-]tool-help      print a list of diff tools that may be used with `--tool`
    --[no-]trust-exit-code
                          make 'git-difftool' exit when an invoked diff tool returns a non-zero exit code
    -x, --[no-]extcmd <command>
                          specify a custom command for viewing diffs
    --no-index            passed to `diff`
    --index               opposite of --no-index

",
    )
    .map_err(output_error)?;
    Ok(ExitStatus::Success)
}

// Difftool consumes its options before forwarding unknown words to diff.
// Resolve help before either execution path can select or start a tool.
pub(crate) fn early(out: &mut dyn Write, args: &[OsString]) -> Option<Result<ExitStatus>> {
    if let [arg] = args
        && matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
    {
        let hidden = if arg == "--git-completion-helper-all" { " --prompt" } else { "" };
        return Some(writeln!(out, "--gui --dir-diff --no-prompt{hidden} --symlinks --tool= --tool-help --trust-exit-code --extcmd= --no-index --index -- --no-gui --no-dir-diff --no-symlinks --no-tool --no-tool-help --no-trust-exit-code --no-extcmd")
            .map(|()| ExitStatus::Success).map_err(output_error));
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(word) = arg.as_bytes().strip_prefix(b"-") else { continue };
        if let Some(long) = word.strip_prefix(b"-") {
            match long {
                b"" | b"end-of-options" => break,
                b"help" | b"help-all" => return Some(usage(out, long == b"help-all")),
                b"tool" | b"extcmd" => {
                    if args.next().is_none() {
                        eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(long));
                        return Some(Ok(ExitStatus::Usage));
                    }
                }
                _ => {
                    let Some(end) = memchr::memchr(b'=', long) else { continue };
                    let key = &long[..end];
                    match key {
                        b"index" => return Some(crate::options::no_value(b"no-index", false)),
                        b"gui"
                        | b"no-gui"
                        | b"dir-diff"
                        | b"no-dir-diff"
                        | b"prompt"
                        | b"no-prompt"
                        | b"symlinks"
                        | b"no-symlinks"
                        | b"tool-help"
                        | b"no-tool-help"
                        | b"trust-exit-code"
                        | b"no-trust-exit-code"
                        | b"no-tool"
                        | b"no-extcmd"
                        | b"no-index" => {
                            return Some(crate::options::no_value(key, true));
                        }
                        _ => (),
                    }
                }
            }
            continue;
        }
        for (i, &key) in word.iter().enumerate() {
            match key {
                b'g' | b'd' | b'y' => (),
                b'h' => return Some(usage(out, false)),
                b't' | b'x' => {
                    if i + 1 == word.len() && args.next().is_none() {
                        eprintln!("error: switch `{}' requires a value", char::from(key));
                        return Some(Ok(ExitStatus::Usage));
                    }
                    break;
                }
                _ => break,
            }
        }
    }
    None
}
