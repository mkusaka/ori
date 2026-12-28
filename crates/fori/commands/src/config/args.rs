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
    pub kind: Option<&'a [u8]>,
    pub default: Option<&'a [u8]>,
}

impl<'a> Args<'a> {
    pub(super) fn parse(args: &'a [OsString]) -> Result<(Action, Self)> {
        use Action::*;
        let mut args = args.iter().map(|s| s.as_bytes()).peekable();
        let mut action = match args.peek().copied() {
            Some(b"get") => Some(Get),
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
                b"--type" => opts.kind = Some(required()?),
                b"--default" => opts.default = Some(required()?),
                b"--value" => opts.pattern = Some(required()?),
                _ if value.is_some() => return Err(Error::unsupported("config option value")),
                b"--bool" | b"--int" | b"--bool-or-int" | b"--path" => opts.kind = key.strip_prefix(b"--"),
                b"--no-type" => opts.kind = None,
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
        let action = action.unwrap_or(if opts.operands.len() == 1 { Get } else { Set });
        let count = match action {
            Set | Rename => 2,
            List => 0,
            _ => 1,
        };
        if !modern && matches!(action, Set | Get | Unset) && opts.operands.len() == count + 1 && opts.pattern.is_none()
        {
            opts.pattern = opts.operands.pop();
        }
        if opts.operands.len() != count
            || opts.fixed && opts.pattern.is_none()
            || opts.append && (action != Set || opts.all || opts.pattern.is_some())
            || opts.default.is_some() && (action != Get || opts.all)
            || opts.regexp && action != Get
            || matches!(action, Set | Unset | Rename | Remove)
                && (opts.origin || opts.scope || opts.null || opts.names || opts.only_names)
            || matches!(action, Rename | Remove | List) && (opts.pattern.is_some() || opts.all)
        {
            return Err(Error::invalid("invalid config arguments"));
        }
        Ok((action, opts))
    }
}
