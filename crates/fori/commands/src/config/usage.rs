//! Git builtin/config.c uses a different option table for each subcommand.
use super::Action::{self, *};
use crate::output_error;
use fori_core::Result;
use std::io::Write;

const LOCATION: &str = "
Config file location
    --[no-]global         use global config file
    --[no-]system         use system config file
    --[no-]local          use repository config file
    --[no-]worktree       use per-worktree config file
    -f, --[no-]file <file>
                          use given config file
    --[no-]blob <blob-id> read config from given blob object
";
const ACTIONS: &str = "
Action
    --get                 get value: name [<value-pattern>]
    --get-all             get all values: key [<value-pattern>]
    --get-regexp          get values for regexp: name-regex [<value-pattern>]
    --get-urlmatch        get value specific for the URL: section[.var] URL
    --replace-all         replace all matching variables: name value [<value-pattern>]
    --add                 add a new variable: name value
    --unset               remove a variable: name [<value-pattern>]
    --unset-all           remove all matches: name [<value-pattern>]
    --rename-section      rename section: old-name new-name
    --remove-section      remove a section: name
    -l, --list            list all
    -e, --edit            open an editor
    --get-color           find the color configured: slot [<default>]
    --get-colorbool       find the color setting: slot [<stdout-is-tty>]
";
const DISPLAY: &str = "
Display options
    -z, --[no-]null       terminate values with NUL byte
    --[no-]name-only      show variable names only
    --[no-]show-origin    show origin of config (file, standard input, blob, command line)
    --[no-]show-scope     show scope of config (worktree, local, global, system, command)
    --[no-]show-names     show config keys in addition to their values
";
const TYPES: &str = "
Type
    -t, --[no-]type <type>
                          value is given this type
    --bool                value is \"true\" or \"false\"
    --int                 value is decimal number
    --bool-or-int         value is --bool or --int
    --bool-or-str         value is --bool or string
    --path                value is a path (file or directory name)
    --expiry-date         value is an expiry date
";
const FIXED: &str = "    --[no-]fixed-value    use string equality when comparing values to value pattern\n";
const VALUE: &str =
    "    --[no-]value <pattern>\n                          show config with values matching the pattern\n";
const INCLUDES: &str = "    --[no-]includes       respect include directives on lookup\n";
const COMMENT: &str = "    --[no-]comment <value>\n                          human-readable comment string (# will be prepended as needed)\n";

fn write(out: &mut dyn Write, action: Option<Action>) -> std::io::Result<()> {
    let synopsis = match action {
        None => crate::help::reserved_usage(b"config").expect("config synopsis"),
        Some(List) => "usage: git config list [<file-option>] [<display-option>] [--includes]",
        Some(Get) => {
            "usage: git config get [<file-option>] [<display-option>] [--includes] [--all] [--regexp=<regexp>] [--value=<pattern>] [--fixed-value] [--default=<default>] <name>"
        }
        Some(Set) => {
            "usage: git config set [<file-option>] [--type=<type>] [--comment=<message>] [--all] [--value=<pattern>] [--fixed-value] <name> <value>"
        }
        Some(Unset) => "usage: git config unset [<file-option>] [--all] [--value=<pattern>] [--fixed-value] <name>",
        Some(Rename) => "usage: git config rename-section [<file-option>] <old-name> <new-name>",
        Some(Remove) => "usage: git config remove-section [<file-option>] <name>",
        Some(Edit) => "usage: git config edit [<file-option>]",
    };
    writeln!(
        out,
        "{synopsis}\n{LOCATION}{}",
        match action {
            None => format!(
                "{ACTIONS}{DISPLAY}{TYPES}\nOther\n    --[no-]default <value>\n                          with --get, use default value when missing entry\n{COMMENT}{FIXED}{INCLUDES}"
            ),
            Some(List) => format!("{DISPLAY}{TYPES}\nOther\n{INCLUDES}"),
            Some(Get) => format!(
                "\nFilter options\n    --[no-]all            return all values for multi-valued config options\n    --[no-]regexp         interpret the name as a regular expression\n{VALUE}{FIXED}    --[no-]url <URL>      show config matching the given URL\n{DISPLAY}{TYPES}\nOther\n{INCLUDES}    --[no-]default <value>\n                          use default value when missing entry\n"
            ),
            Some(Set) => format!(
                "{TYPES}\nFilter\n    --[no-]all            replace multi-valued config option with new value\n{VALUE}{FIXED}\nOther\n{COMMENT}    --[no-]append         add a new line without altering any existing values\n"
            ),
            Some(Unset) => format!(
                "\nFilter\n    --[no-]all            unset all multi-valued config options\n    --[no-]value <pattern>\n                          unset multi-valued config options with matching values\n{FIXED}"
            ),
            Some(Rename | Remove | Edit) => String::new(),
        }
    )
}

pub(super) fn error(action: Option<Action>) -> Result<()> {
    write(&mut std::io::stderr().lock(), action).map_err(output_error)
}

pub(super) fn unknown(action: Option<Action>, arg: &[u8]) -> Result<()> {
    let mut err = std::io::stderr().lock();
    let (prefix, name) = match arg.strip_prefix(b"--") {
        Some(name) => (b"error: unknown option `".as_slice(), name),
        None => (b"error: unknown switch `".as_slice(), &arg[1..2]),
    };
    for part in [prefix, name, b"'\n"] {
        err.write_all(part).map_err(output_error)?;
    }
    write(&mut err, action).map_err(output_error)
}

pub(crate) fn help(out: &mut dyn Write, name: &[u8]) -> Result<bool> {
    let Some(action) = Action::subcommand(name) else { return Ok(false) };
    write(out, Some(action)).map_err(output_error)?;
    Ok(true)
}
