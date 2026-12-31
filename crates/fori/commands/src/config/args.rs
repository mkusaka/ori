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

impl Action {
    pub(super) fn subcommand(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"get" => Self::Get,
            b"edit" => Self::Edit,
            b"set" => Self::Set,
            b"unset" => Self::Unset,
            b"list" => Self::List,
            b"rename-section" => Self::Rename,
            b"remove-section" => Self::Remove,
            _ => return None,
        })
    }

    // Location options are common. All other options belong to specific action tables.
    fn accepts(self, key: &[u8]) -> bool {
        use Action::*;
        match key {
            b"--type" | b"--no-type" | b"-t" | b"--bool" | b"--int" | b"--bool-or-int" | b"--bool-or-str"
            | b"--path" | b"--expiry-date" => matches!(self, Get | List | Set),
            b"--includes" | b"--no-includes" | b"--show-origin" | b"--show-scope" | b"--show-names"
            | b"--name-only" | b"--null" | b"-z" => matches!(self, Get | List),
            b"--value" | b"--fixed-value" | b"--no-fixed-value" | b"--all" => matches!(self, Get | Set | Unset),
            b"--append" | b"--comment" => self == Set,
            b"--regexp" | b"--url" | b"--default" => self == Get,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Bool,
    Int,
    BoolOrInt,
    BoolOrStr,
    Expiry,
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
            b"expiry-date" => Ok(Self::Expiry),
            _ => Err(Error::invalid(format!("unrecognized --type argument, {}", String::from_utf8_lossy(name)))),
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) enum Location<'a> {
    #[default]
    Default,
    File(&'a [u8]),
    Blob(&'a [u8]),
    Local,
    Global,
    System,
    Worktree,
}

#[derive(Clone, Copy)]
pub(super) enum ColorQuery {
    Value,
    Enabled(Option<bool>),
}

#[derive(Default)]
pub(super) struct Args<'a> {
    pub location: Location<'a>,
    pub modern: bool,
    pub operands: Vec<&'a [u8]>,
    pub all: bool,
    pub append: bool,
    pub comment: Option<&'a [u8]>,
    pub url: Option<&'a [u8]>,
    pub includes: Option<bool>,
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
    pub color_query: Option<ColorQuery>,
}

impl<'a> Args<'a> {
    pub(super) fn conversion_diagnostic(&self, value: Option<&[u8]>) -> bool {
        self.color || self.kind == Some(Kind::Expiry) || self.kind == Some(Kind::Path) && value.is_none()
    }

    pub(super) fn parse(args: &'a [OsString]) -> Result<Option<(Action, Self)>> {
        use Action::*;
        let mut args = args.iter().map(|s| s.as_bytes()).peekable();
        let subcommand = args.peek().copied().and_then(Action::subcommand);
        let mut action = subcommand;
        let modern = subcommand.is_some();
        if modern {
            args.next();
        }
        let mut opts = Self { modern, ..Self::default() };
        let mut selected = None;
        let mut urlmatch = false;
        let mut legacy_mode = None;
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
            // Short options consume the whole suffix: -f=cfg names the file "=cfg".
            let (key, value) = if matches!(arg, [b'-', b'f' | b't', ..]) {
                (&arg[..2], arg.get(2..).filter(|s| !s.is_empty()))
            } else {
                let mut parts = arg.splitn(2, |&c| c == b'=');
                (parts.next().unwrap_or_default(), parts.next())
            };
            if subcommand.is_some_and(|mode| !mode.accepts(key)) || !modern && key == b"--value" {
                super::usage::unknown(subcommand, arg)?;
                return Ok(None);
            }
            if !modern && value.is_none() {
                if let Some(mode) = key.strip_prefix(b"--no-")
                    && legacy_action(mode)
                {
                    eprintln!("error: unknown option `no-{}'", String::from_utf8_lossy(mode));
                    return Ok(None);
                }
                if let Some(mode) = key.strip_prefix(b"--")
                    && legacy_action(mode)
                    && let Some(first) = legacy_mode.replace(key)
                    && first != key
                {
                    eprintln!(
                        "error: options '{}' and '{}' cannot be used together",
                        String::from_utf8_lossy(key),
                        String::from_utf8_lossy(first)
                    );
                    return Ok(None);
                }
            }
            let value = if matches!(
                key,
                b"-f" | b"--file" | b"--blob" | b"-t" | b"--type" | b"--default" | b"--comment" | b"--value"
            ) || modern && key == b"--url"
            {
                let Some(raw) = value.or_else(|| args.next()) else {
                    if let Some(name) = key.strip_prefix(b"--") {
                        eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                    } else {
                        eprintln!("error: switch `{}' requires a value", char::from(key[1]));
                    }
                    return Ok(None);
                };
                Some(raw)
            } else {
                value
            };
            let location = match (key, value) {
                (b"-f" | b"--file", Some(raw)) => Some(Location::File(raw)),
                (b"--blob", Some(raw)) => Some(Location::Blob(raw)),
                (b"--local", None) => Some(Location::Local),
                (b"--global", None) => Some(Location::Global),
                (b"--system", None) => Some(Location::System),
                (b"--worktree", None) => Some(Location::Worktree),
                _ => None,
            };
            if let Some(location) = location {
                if !matches!(opts.location, Location::Default) {
                    eprintln!("error: only one config file at a time");
                    return Ok(None);
                }
                opts.location = location;
                continue;
            }
            match key {
                b"--default" => opts.default = value,
                b"--comment" => opts.comment = value,
                b"--value" => opts.pattern = value,
                b"--url" if modern => opts.url = value,
                b"-t" | b"--type" | b"--bool" | b"--int" | b"--bool-or-int" | b"--bool-or-str" | b"--path"
                | b"--expiry-date" => {
                    if !matches!(key, b"-t" | b"--type") && value.is_some() {
                        crate::options::no_value(&key[2..], true)?;
                        return Ok(None);
                    }
                    let name = value.unwrap_or(&key[2..]);
                    if selected.replace(name).is_some_and(|old| old != name) {
                        eprintln!("error: only one type at a time");
                        return Ok(None);
                    }
                    opts.color = name == b"color";
                    if !opts.color {
                        opts.kind = Some(Kind::parse(name)?);
                    }
                }
                _ if value.is_some() => return Err(Error::unsupported("config option value")),
                b"--includes" | b"--no-includes" => opts.includes = Some(key == b"--includes"),
                b"--no-type" => {
                    selected = None;
                    opts.kind = None;
                    opts.color = false;
                }
                b"--get-color" | b"--get-colorbool" if action.is_none() || opts.color_query.is_some() => {
                    action = Some(Get);
                    opts.color_query =
                        Some(if key == b"--get-color" { ColorQuery::Value } else { ColorQuery::Enabled(None) });
                }
                b"--show-origin" => opts.origin = true,
                b"--show-scope" => opts.scope = true,
                b"--show-names" => opts.names = true,
                b"--name-only" => opts.only_names = true,
                b"--null" | b"-z" => opts.null = true,
                b"--fixed-value" | b"--no-fixed-value" => opts.fixed = key == b"--fixed-value",
                b"--all" if modern => opts.all = true,
                b"--append" if modern => opts.append = true,
                b"--regexp" if modern => opts.regexp = true,
                _ if action.is_some() => return Err(Error::unsupported("config option")),
                _ => {
                    action = Some(match key {
                        b"--get" => Get,
                        b"--get-urlmatch" => {
                            urlmatch = true;
                            Get
                        }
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
        if action.is_none() && !(1..=3).contains(&opts.operands.len()) {
            eprintln!("error: no action specified");
            return Ok(None);
        }
        let implicit_set = action.is_none()
            && matches!(opts.operands.as_slice(), [key] if key.contains(&b'=') && super::canonical(key).is_err());
        let action = action.unwrap_or(if opts.operands.len() == 1 && !implicit_set { Get } else { Set });
        if opts.color_query.is_some() && selected.is_some() {
            eprintln!("error: --get-color and variable type are incoherent");
            return Ok(None);
        }
        let count = match action {
            Set | Rename => 2,
            List | Edit => 0,
            _ => 1,
        };
        let positional_pattern = !modern
            && !urlmatch
            && opts.color_query.is_none()
            && (matches!(action, Get | Unset) || action == Set && !opts.append);
        let min = if urlmatch { 2 } else { count };
        let max = min + usize::from(positional_pattern || opts.color_query.is_some());
        if (modern || implicit_set)
            && action == Set
            && let [key] = opts.operands.as_slice()
        {
            missing_value(key);
            return Ok(None);
        }
        if !modern && opts.only_names && action != List && !opts.regexp {
            eprintln!("error: --name-only is only applicable to --list or --get-regexp");
            return Ok(None);
        }
        if !modern && opts.origin && (!matches!(action, Get | List) || urlmatch || opts.color_query.is_some()) {
            eprintln!("error: --show-origin is only applicable to --get, --get-all, --get-regexp, and --list");
            return Ok(None);
        }
        if !modern && opts.default.is_some() && (action != Get || opts.all || urlmatch || opts.color_query.is_some()) {
            eprintln!("error: --default is only applicable to --get");
            return Ok(None);
        }
        if let Some(comment) = opts.comment {
            if action != Set {
                eprintln!("error: --comment is only applicable to add/set/replace operations");
                return Ok(None);
            }
            if comment.contains(&b'\n') {
                return Err(Error::invalid(format!(
                    "no multi-line comment allowed: '{}'",
                    String::from_utf8_lossy(comment)
                )));
            }
        }
        if !modern && opts.fixed && !(positional_pattern && opts.operands.len() > count) {
            eprintln!("error: --fixed-value only applies with 'value-pattern'");
            return Ok(None);
        }
        if !(min..=max).contains(&opts.operands.len()) {
            if min == max {
                eprintln!("error: wrong number of arguments, should be {min}");
            } else {
                eprintln!("error: wrong number of arguments, should be from {min} to {max}");
            }
            return Ok(None);
        }
        if urlmatch {
            opts.url = opts.operands.pop();
        } else if positional_pattern && opts.operands.len() > count {
            opts.pattern = opts.operands.pop();
        }
        if modern && opts.fixed && opts.pattern.is_none() {
            return Err(Error::invalid(if action == Set {
                "--fixed-value only applies with --value=<pattern>"
            } else {
                "--fixed-value only applies with 'value-pattern'"
            }));
        }
        if opts.append && opts.pattern.is_some() {
            return Err(Error::invalid("--append cannot be used with --value=<pattern>"));
        }
        if modern && opts.default.is_some() && (opts.all || opts.url.is_some()) {
            return Err(Error::invalid("--default= cannot be used with --all or --url="));
        }
        if let Some(query) = opts.color_query {
            if opts.operands.len() == 2 {
                let extra = opts.operands.pop();
                match query {
                    ColorQuery::Value => opts.default = extra,
                    ColorQuery::Enabled(_) => {
                        opts.color_query = Some(ColorQuery::Enabled(Some(super::boolean(b"command line", extra)?)));
                    }
                }
            }
        } else if modern && opts.color && opts.operands.first().is_some_and(|k| k.is_empty()) && opts.default.is_some()
        {
            opts.color_query = Some(ColorQuery::Value);
        }
        if opts.url.is_some() {
            if opts.regexp || opts.all || opts.pattern.is_some() {
                return Err(Error::invalid("--url= cannot be used with --all, --regexp or --value"));
            }
            opts.names = opts.operands.first().is_some_and(|key| !key.contains(&b'.'));
        }
        if matches!(action, Set | Unset | Rename | Remove | Edit)
            && (opts.origin || opts.scope || opts.null || opts.names || opts.only_names)
            || action == Edit && (opts.color || opts.kind.is_some())
        {
            return Err(Error::invalid("invalid config arguments"));
        }
        Ok(Some((action, opts)))
    }
}

fn legacy_action(name: &[u8]) -> bool {
    matches!(
        name,
        b"get"
            | b"get-all"
            | b"get-regexp"
            | b"get-urlmatch"
            | b"get-color"
            | b"get-colorbool"
            | b"list"
            | b"add"
            | b"replace-all"
            | b"unset"
            | b"unset-all"
            | b"edit"
            | b"rename-section"
            | b"remove-section"
    )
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
fn list_accepts_expiry_dates_in_both_modes() {
    for action in ["list", "--list"] {
        let args = [OsString::from(action), OsString::from("--type=expiry-date")];
        assert!(matches!(Args::parse(&args), Ok(Some((Action::List, Args { kind: Some(Kind::Expiry), .. })))));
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
