use super::usage::Info;
use fori_core::{Error, Result};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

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
}

const ACTIONS: &[&[u8]] = &[
    b"--get",
    b"--get-all",
    b"--get-regexp",
    b"--get-urlmatch",
    b"--replace-all",
    b"--add",
    b"--unset",
    b"--unset-all",
    b"--rename-section",
    b"--remove-section",
    b"--list",
    b"--edit",
    b"--get-color",
    b"--get-colorbool",
];
const ALIASES: &[&[u8]] = &[b"--bool", b"--int", b"--bool-or-int", b"--bool-or-str", b"--path", b"--expiry-date"];

// Table order determines the last two candidates Git names for an ambiguous prefix.
fn option_groups(action: Option<Action>) -> &'static [&'static [&'static [u8]]] {
    use Action::*;
    const LOCATION: &[&[u8]] = &[b"--global", b"--system", b"--local", b"--worktree", b"--file", b"--blob"];
    const DISPLAY: &[&[u8]] = &[b"--null", b"--name-only", b"--show-origin", b"--show-scope", b"--show-names"];
    const FILTER: &[&[u8]] = &[b"--all", b"--value", b"--fixed-value"];
    const TYPE: &[&[u8]] = &[b"--type"];
    match action {
        None => {
            &[LOCATION, ACTIONS, DISPLAY, TYPE, ALIASES, &[b"--default", b"--comment", b"--fixed-value", b"--includes"]]
        }
        Some(List) => &[LOCATION, DISPLAY, TYPE, ALIASES, &[b"--includes"]],
        Some(Get) => &[
            LOCATION,
            &[b"--all", b"--regexp", b"--value", b"--fixed-value", b"--url"],
            DISPLAY,
            TYPE,
            ALIASES,
            &[b"--includes", b"--default"],
        ],
        Some(Set) => &[LOCATION, TYPE, ALIASES, FILTER, &[b"--comment", b"--append"]],
        Some(Unset) => &[LOCATION, FILTER],
        Some(Rename | Remove | Edit) => &[LOCATION],
    }
}

fn negatable(group: &[&[u8]]) -> bool {
    group != ACTIONS && group != ALIASES
}

fn takes_value(key: &[u8]) -> bool {
    matches!(
        key,
        b"-f" | b"--file" | b"--blob" | b"-t" | b"--type" | b"--default" | b"--comment" | b"--value" | b"--url"
    )
}

pub(super) fn completion(action: Option<Action>) -> Vec<u8> {
    let mut line = Vec::new();
    for &group in option_groups(action) {
        for &key in group {
            if !line.is_empty() {
                line.push(b' ');
            }
            line.extend_from_slice(key);
            if takes_value(key) {
                line.push(b'=');
            }
        }
    }
    let mut first = true;
    for &group in option_groups(action) {
        if negatable(group) {
            for key in group {
                line.extend_from_slice(b" --no-");
                line.extend_from_slice(&key[2..]);
                // Git places the separator after the first negated option.
                if first {
                    line.extend_from_slice(b" --");
                    first = false;
                }
            }
        }
    }
    line.push(b'\n');
    line
}

fn long_option(action: Option<Action>, arg: &[u8], key: &[u8]) -> Result<Option<(&'static [u8], bool)>> {
    let negative = key.starts_with(b"--no-") || matches!(arg, b"--n" | b"--no");
    let prefix = if negative { key.strip_prefix(b"--no-").unwrap_or_default() } else { &key[2..] };
    let mut last = None;
    let mut other = None;
    for &group in option_groups(action) {
        if negative && !negatable(group) {
            continue;
        }
        for &option in group {
            let name = &option[2..];
            if name == prefix {
                return Ok(Some((option, !negative)));
            }
            if name.starts_with(prefix) {
                other = last.replace(option);
            }
        }
    }
    let Some(found) = last else {
        super::usage::unknown(action, arg)?;
        return Ok(None);
    };
    // Share abbreviation policy and diagnostics without allocating an option list.
    let candidates: &[&[u8]] = match other {
        Some(previous) => &[&previous[2..], &found[2..]],
        None => &[&found[2..]],
    };
    if crate::options::long_option(&arg[2..], candidates)?.is_none() {
        super::usage::error(action)?;
        return Ok(None);
    }
    Ok(Some((found, !negative)))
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

// Git keeps independent selectors until all repetitions and negations have been parsed.
#[derive(Default)]
struct Sources<'a> {
    file: Option<&'a [u8]>,
    blob: Option<&'a [u8]>,
    local: bool,
    global: bool,
    system: bool,
    worktree: bool,
}

impl<'a> Sources<'a> {
    fn resolve(&self, inherited: Option<&'a OsStr>) -> Option<Location<'a>> {
        let mut locations = [
            self.file.or_else(|| inherited.map(OsStrExt::as_bytes)).map(Location::File),
            self.blob.map(Location::Blob),
            self.local.then_some(Location::Local),
            self.global.then_some(Location::Global),
            self.system.then_some(Location::System),
            self.worktree.then_some(Location::Worktree),
        ]
        .into_iter()
        .flatten();
        let location = locations.next().unwrap_or_default();
        if locations.next().is_some() {
            eprintln!("error: only one config file at a time");
            return None;
        }
        Some(location)
    }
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

pub(super) enum Parsed<'a> {
    Run(Action, Args<'a>),
    Display(Info),
}

impl<'a> Args<'a> {
    pub(super) fn conversion_diagnostic(&self, value: Option<&[u8]>) -> bool {
        self.color || self.kind == Some(Kind::Expiry) || self.kind == Some(Kind::Path) && value.is_none()
    }

    pub(super) fn parse(args: &'a [OsString], inherited: Option<&'a OsStr>) -> Result<Option<Parsed<'a>>> {
        use Action::*;
        let first = args.first().map(|s| s.as_bytes());
        if first.is_some_and(|arg| arg.starts_with(b"-h") || arg == b"--help-all") {
            return Ok(Some(Parsed::Display(Info::Synopsis)));
        }
        let subcommand = first.and_then(Action::subcommand);
        let mut action = subcommand;
        let modern = subcommand.is_some();
        // The optional subcommand pass consumes a leading --, but keeps --end-of-options.
        let nested = modern || first == Some(b"--");
        let args = if nested { &args[1..] } else { args };
        if let [flag] = args
            && matches!(flag.as_bytes(), b"--git-completion-helper" | b"--git-completion-helper-all")
        {
            return Ok(Some(Parsed::Display(if nested { Info::Options(subcommand) } else { Info::Subcommands })));
        }
        let mut args = args.iter().map(|s| s.as_bytes());
        let mut opts = Self { modern, ..Self::default() };
        let mut sources = Sources::default();
        let mut selected = None;
        let mut urlmatch = false;
        let mut legacy_mode = None;
        let mut short: &[u8] = &[];
        loop {
            let (key, value, enable) = if let Some((&flag, rest)) = short.split_first() {
                let key: &[u8] = match flag {
                    b'f' => b"-f",
                    b't' if matches!(subcommand, None | Some(Get | List | Set)) => b"-t",
                    b'z' if matches!(subcommand, None | Some(Get | List)) => b"-z",
                    b'l' if !modern => b"-l",
                    b'e' if !modern => b"-e",
                    b'h' => return Ok(Some(Parsed::Display(Info::Help(subcommand)))),
                    b'-' => {
                        super::usage::unknown_long(subcommand, rest)?;
                        return Ok(None);
                    }
                    _ => {
                        super::usage::unknown(subcommand, &[b'-', flag])?;
                        return Ok(None);
                    }
                };
                // Value switches consume the entire suffix, including '=' in -zf=cfg.
                let attached = matches!(flag, b'f' | b't') && !rest.is_empty();
                short = if attached { &[] } else { rest };
                (key, attached.then_some(rest), true)
            } else {
                let Some(arg) = args.next() else { break };
                if matches!(arg, b"--" | b"--end-of-options") {
                    opts.operands.extend(args);
                    break;
                }
                if matches!(arg, b"--help" | b"--help-all") {
                    return Ok(Some(Parsed::Display(Info::Help(subcommand))));
                }
                if !arg.starts_with(b"-") || arg == b"-" {
                    opts.operands.push(arg);
                    if matches!(subcommand, Some(List | Edit)) {
                        continue;
                    }
                    opts.operands.extend(args);
                    break;
                }
                if !arg.starts_with(b"--") {
                    short = &arg[1..];
                    if short.len() >= 3
                        && !matches!(short[0], b'f' | b't')
                        && option_groups(subcommand)
                            .iter()
                            .flat_map(|group| group.iter())
                            .any(|name| crate::options::short_typo(arg, &[&name[2..]]))
                    {
                        return Ok(None);
                    }
                    continue;
                }
                let mut parts = arg.splitn(2, |&c| c == b'=');
                let key = parts.next().unwrap_or_default();
                let Some((key, enable)) = long_option(subcommand, arg, key)? else { return Ok(None) };
                (key, parts.next(), enable)
            };
            let takes_value = takes_value(key);
            if value.is_some() && (!enable || !takes_value) && key.starts_with(b"--") {
                crate::options::no_value(&key[2..], enable)?;
                return Ok(None);
            }
            if !modern && value.is_none() && (matches!(key, b"-l" | b"-e") || ACTIONS.contains(&key)) {
                if let Some(first) = legacy_mode {
                    if action_name(first) == action_name(key) {
                        continue;
                    }
                    eprintln!(
                        "error: options '{}' and '{}' cannot be used together",
                        String::from_utf8_lossy(key),
                        String::from_utf8_lossy(first)
                    );
                    return Ok(None);
                }
                legacy_mode = Some(key);
            }
            let value = if enable && takes_value {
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
            match key {
                b"-f" | b"--file" => sources.file = value,
                b"--blob" => sources.blob = value,
                b"--local" => sources.local = enable,
                b"--global" => sources.global = enable,
                b"--system" => sources.system = enable,
                b"--worktree" => sources.worktree = enable,
                b"--default" => opts.default = value,
                b"--comment" => opts.comment = value,
                b"--value" => opts.pattern = value,
                b"--url" => opts.url = value,
                b"--type" if !enable => {
                    selected = None;
                    opts.kind = None;
                    opts.color = false;
                }
                b"-t" | b"--type" | b"--bool" | b"--int" | b"--bool-or-int" | b"--bool-or-str" | b"--path"
                | b"--expiry-date" => {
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
                b"--includes" => opts.includes = Some(enable),
                b"--get-color" | b"--get-colorbool" if action.is_none() || opts.color_query.is_some() => {
                    action = Some(Get);
                    opts.color_query =
                        Some(if key == b"--get-color" { ColorQuery::Value } else { ColorQuery::Enabled(None) });
                }
                b"--show-origin" => opts.origin = enable,
                b"--show-scope" => opts.scope = enable,
                b"--show-names" => opts.names = enable,
                b"--name-only" => opts.only_names = enable,
                b"--null" | b"-z" => opts.null = enable,
                b"--fixed-value" => opts.fixed = enable,
                b"--all" => opts.all = enable,
                b"--append" => opts.append = enable,
                b"--regexp" => opts.regexp = enable,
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
        if !modern {
            // Legacy --get-regexp forces names after parsing display options.
            opts.names |= opts.regexp;
            let Some(location) = sources.resolve(inherited) else { return Ok(None) };
            opts.location = location;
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
        if modern {
            let Some(location) = sources.resolve(inherited) else { return Ok(None) };
            opts.location = location;
        }
        Ok(Some(Parsed::Run(action, opts)))
    }
}

fn action_name(key: &[u8]) -> &[u8] {
    match key {
        b"-l" => b"--list",
        b"-e" => b"--edit",
        _ => key,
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
fn list_accepts_expiry_dates_in_both_modes() {
    for action in ["list", "--list"] {
        let args = [OsString::from(action), OsString::from("--type=expiry-date")];
        assert!(matches!(
            Args::parse(&args, None),
            Ok(Some(Parsed::Run(Action::List, Args { kind: Some(Kind::Expiry), .. })))
        ));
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
