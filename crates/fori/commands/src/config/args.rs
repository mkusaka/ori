use fori_core::{Error, Result};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Get,
    List,
    Set,
    Unset,
    Rename,
    Remove,
    Edit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Bool,
    Int,
    BoolOrInt,
    BoolOrStr,
    Path,
}

impl Kind {
    // Reject unsupported conversions before opening a file or streaming the first key.
    fn parse(name: &[u8]) -> Result<Self> {
        match name {
            b"bool" => Ok(Self::Bool),
            b"int" => Ok(Self::Int),
            b"bool-or-int" => Ok(Self::BoolOrInt),
            b"bool-or-str" => Ok(Self::BoolOrStr),
            b"path" => Ok(Self::Path),
            b"expiry-date" => Err(Error::unsupported("config value type")),
            _ => Err(Error::invalid(format!("unrecognized --type argument, {}", String::from_utf8_lossy(name)))),
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) enum Location<'a> {
    #[default]
    Default,
    File(&'a [u8]),
    Local,
    Global,
    System,
    Worktree,
}

#[derive(Default)]
pub(super) struct Args<'a> {
    pub location: Location<'a>,
    pub operands: Vec<&'a [u8]>,
    pub all: bool,
    pub append: bool,
    pub fixed: bool,
    pub pattern: Option<&'a [u8]>,
    pub regexp: bool,
    pub names: bool,
    pub only_names: bool,
    pub null: bool,
    pub scope: bool,
    pub origin: bool,
    pub kind: Option<Kind>,
    pub default: Option<&'a [u8]>,
    pub color: bool,
    pub color_raw: bool,
}

impl<'a> Args<'a> {
    pub(super) fn parse(args: &'a [OsString]) -> Result<Option<(Action, Self)>> {
        use Action::*;
        let mut args = args.iter().map(|s| s.as_bytes()).peekable();
        let mut action = match args.peek().copied() {
            Some(b"get") => Some(Get),
            Some(b"edit") => Some(Edit),
            Some(b"set") => Some(Set),
            Some(b"unset") => Some(Unset),
            Some(b"list") => Some(List),
            Some(b"rename-section") => Some(Rename),
            Some(b"remove-section") => Some(Remove),
            _ => None,
        };
        let modern = action.is_some();
        if modern {
            args.next();
        }
        let mut opts = Self::default();
        let mut selected = None;
        while let Some(arg) = args.next() {
            if arg == b"--" {
                opts.operands.extend(args);
                break;
            }
            if !arg.starts_with(b"-") || arg == b"-" {
                opts.operands.push(arg);
                opts.operands.extend(args);
                break;
            }
            let mut parts = arg.splitn(2, |&c| c == b'=');
            let key = parts.next().unwrap_or_default();
            let value = parts.next();
            let mut required =
                || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing config option argument"));
            let location = match key {
                b"-f" | b"--file" => Some(Location::File(required()?)),
                b"--local" if value.is_none() => Some(Location::Local),
                b"--global" if value.is_none() => Some(Location::Global),
                b"--system" if value.is_none() => Some(Location::System),
                b"--worktree" if value.is_none() => Some(Location::Worktree),
                _ => None,
            };
            if let Some(location) = location {
                if !matches!(opts.location, Location::Default) {
                    return Err(Error::invalid("multiple config files"));
                }
                opts.location = location;
                continue;
            }
            match key {
                b"--type" | b"--bool" | b"--int" | b"--bool-or-int" | b"--bool-or-str" | b"--path"
                | b"--expiry-date" => {
                    let name = if key == b"--type" {
                        required()?
                    } else if value.is_none() {
                        key.strip_prefix(b"--").unwrap_or_default()
                    } else {
                        return Err(Error::unsupported("config option value"));
                    };
                    if selected.replace(name).is_some_and(|old| old != name) {
                        eprintln!("error: only one type at a time");
                        return Ok(None);
                    }
                    opts.color = name == b"color";
                    if !opts.color {
                        opts.kind = Some(Kind::parse(name)?);
                    }
                }
                b"--default" => opts.default = Some(required()?),
                b"--value" => opts.pattern = Some(required()?),
                _ if value.is_some() => return Err(Error::unsupported("config option value")),
                b"--no-type" => {
                    selected = None;
                    opts.kind = None;
                    opts.color = false;
                }
                b"--get-color" if action.is_none() => {
                    action = Some(Get);
                    opts.color = true;
                    opts.color_raw = true;
                }
                b"--show-origin" => opts.origin = true,
                b"--show-scope" => opts.scope = true,
                b"--show-names" => opts.names = true,
                b"--name-only" => opts.only_names = true,
                b"--null" | b"-z" => opts.null = true,
                b"--fixed-value" => opts.fixed = true,
                b"--all" if modern => opts.all = true,
                b"--append" if modern => opts.append = true,
                b"--regexp" if modern => {
                    opts.regexp = true;
                    opts.all = true;
                    opts.names = true;
                }
                _ if action.is_some() => return Err(Error::unsupported("config option")),
                _ => {
                    action = Some(match key {
                        b"--get" => Get,
                        b"--edit" | b"-e" => Edit,
                        b"--get-all" => {
                            opts.all = true;
                            Get
                        }
                        b"--get-regexp" => {
                            opts.regexp = true;
                            opts.all = true;
                            opts.names = true;
                            Get
                        }
                        b"--list" | b"-l" => List,
                        b"--add" => {
                            opts.append = true;
                            Set
                        }
                        b"--replace-all" => {
                            opts.all = true;
                            Set
                        }
                        b"--unset" => Unset,
                        b"--unset-all" => {
                            opts.all = true;
                            Unset
                        }
                        b"--rename-section" => Rename,
                        b"--remove-section" => Remove,
                        _ => return Err(Error::unsupported("config action")),
                    })
                }
            }
        }
        if action.is_none() && opts.operands.is_empty() {
            eprintln!("error: no action specified");
            return Ok(None);
        }
        let implicit_set = action.is_none()
            && matches!(opts.operands.as_slice(), [key] if key.contains(&b'=') && super::canonical(key).is_err());
        let action = action.unwrap_or(if opts.operands.len() == 1 && !implicit_set { Get } else { Set });
        if opts.color_raw && opts.operands.len() == 2 {
            opts.default = opts.operands.pop();
        }
        if modern && opts.color && opts.operands.first().is_some_and(|k| k.is_empty()) && opts.default.is_some() {
            opts.color_raw = true;
        }
        if opts.default.is_some() && (action != Get || opts.all) {
            if modern {
                return Err(Error::invalid("--default= cannot be used with --all or --url="));
            }
            eprintln!("error: --default is only applicable to --get");
            return Ok(None);
        }
        let count = match action {
            Set | Rename => 2,
            List | Edit => 0,
            _ => 1,
        };
        if !modern && matches!(action, Set | Get | Unset) && opts.operands.len() == count + 1 && opts.pattern.is_none()
        {
            opts.pattern = opts.operands.pop();
        }
        if (modern || implicit_set)
            && action == Set
            && let [key] = opts.operands.as_slice()
        {
            missing_value(key);
            return Ok(None);
        }
        if opts.operands.len() != count
            || opts.fixed && opts.pattern.is_none()
            || opts.append && (action != Set || opts.all || opts.pattern.is_some())
            || opts.regexp && action != Get
            || matches!(action, Set | Unset | Rename | Remove | Edit)
                && (opts.origin || opts.scope || opts.null || opts.names || opts.only_names)
            || action == Edit && (opts.color || opts.kind.is_some())
            || matches!(action, Rename | Remove | List | Edit) && (opts.pattern.is_some() || opts.all)
        {
            return Err(Error::invalid("invalid config arguments"));
        }
        Ok(Some((action, opts)))
    }
}

fn missing_value(arg: &[u8]) {
    let mut words = arg.splitn(2, |&b| b == b'=');
    let key = words.next().unwrap_or_default();
    let name = String::from_utf8_lossy(arg);
    if super::canonical(key).is_err() {
        eprintln!("error: missing value to set to a variable with an invalid name '{name}'");
        return;
    }
    eprintln!("error: missing value to set to the variable '{name}'");
    if let Some(value) = words.next() {
        eprintln!("hint: did you mean:\nhint:\nhint: \tgit config set {} {}", quote(key), quote(value));
    }
}

#[cfg(test)]
#[test]
fn unsupported_types_are_refused_before_query_dispatch() {
    for action in ["list", "--list"] {
        let args = [OsString::from(action), OsString::from("--type=expiry-date")];
        assert!(matches!(Args::parse(&args), Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_))));
    }
}

fn quote(arg: &[u8]) -> String {
    let text = String::from_utf8_lossy(arg);
    // Git quote.c:sq_quote_buf_pretty leaves these punctuation characters bare.
    if !arg.is_empty() && arg.iter().all(|b| b.is_ascii_alphanumeric() || b"+,-./:=@_^".contains(b)) {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''").replace('!', "'\\!'"))
    }
}
