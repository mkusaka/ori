use crate::{ExitStatus, output_error};
use fori_core::Result;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
};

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
// Bind tool values before choosing the repository or no-index execution path.
impl<'a> super::Options<'a> {
    pub(crate) fn parse(&mut self, out: &mut dyn Write, args: &'a [OsString]) -> Option<Result<ExitStatus>> {
        if let [arg] = args
            && matches!(arg.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
        {
            let hidden = if arg == "--git-completion-helper-all" { " --prompt" } else { "" };
            return Some(writeln!(out, "--gui --dir-diff --no-prompt{hidden} --symlinks --tool= --tool-help --trust-exit-code --extcmd= --no-index --index -- --no-gui --no-dir-diff --no-symlinks --no-tool --no-tool-help --no-trust-exit-code --no-extcmd")
            .map(|()| ExitStatus::Success).map_err(output_error));
        }
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(word) = arg.as_bytes().strip_prefix(b"-").filter(|w| !w.is_empty()) else {
                self.diff.push(arg);
                continue;
            };
            if let Some(long) = word.strip_prefix(b"-") {
                match long {
                    b"" | b"end-of-options" => {
                        self.diff.push(arg);
                        self.diff.extend(args.map(OsString::as_os_str));
                        break;
                    }
                    b"help" | b"help-all" => return Some(usage(out, long == b"help-all")),
                    _ => (),
                }
                let mut parts = long.splitn(2, |&b| b == b'=');
                let key = parts.next().unwrap_or_default();
                let value = parts.next().map(OsStr::from_bytes);
                match key {
                    b"tool" | b"extcmd" => {
                        let Some(value) = value.or_else(|| args.next().map(OsString::as_os_str)) else {
                            eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(key));
                            return Some(Ok(ExitStatus::Usage));
                        };
                        if key == b"tool" {
                            self.name = Some(value);
                        } else {
                            self.extcmd = Some(value);
                        }
                        continue;
                    }
                    b"gui" | b"no-gui" => self.gui = Some(key == b"gui"),
                    b"dir-diff" | b"no-dir-diff" => self.directory = key == b"dir-diff",
                    b"prompt" | b"no-prompt" => self.prompt = Some(key == b"prompt"),
                    b"symlinks" | b"no-symlinks" => self.no_links = key == b"no-symlinks",
                    b"tool-help" | b"no-tool-help" => self.tool_help = key == b"tool-help",
                    b"trust-exit-code" | b"no-trust-exit-code" => self.trust = key == b"trust-exit-code",
                    b"no-tool" => self.name = None,
                    b"no-extcmd" => self.extcmd = None,
                    b"index" | b"no-index" => self.no_index = key == b"no-index",
                    _ => {
                        self.diff.push(arg);
                        continue;
                    }
                }
                if value.is_some() {
                    return Some(if key == b"index" {
                        crate::options::no_value(b"no-index", false)
                    } else {
                        crate::options::no_value(key, true)
                    });
                }
                continue;
            }
            for (i, &key) in word.iter().enumerate() {
                match key {
                    b'g' => self.gui = Some(true),
                    b'd' => self.directory = true,
                    b'y' => self.prompt = Some(false),
                    b'h' => return Some(usage(out, false)),
                    b't' | b'x' => {
                        let value = if i + 1 < word.len() {
                            OsStr::from_bytes(&word[i + 1..])
                        } else if let Some(value) = args.next() {
                            value.as_os_str()
                        } else {
                            eprintln!("error: switch `{}' requires a value", char::from(key));
                            return Some(Ok(ExitStatus::Usage));
                        };
                        if key == b't' {
                            self.name = Some(value);
                        } else {
                            self.extcmd = Some(value);
                        }
                        break;
                    }
                    _ => {
                        self.diff.push(arg);
                        break;
                    }
                }
            }
        }
        None
    }
}
