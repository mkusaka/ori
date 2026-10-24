use std::ffi::{OsStr, OsString};

use ori_core::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Flag,
    Required,
    Optional,
}

#[derive(Clone, Debug)]
pub struct OptionSpec {
    pub short: Option<char>,
    pub long: &'static str,
    pub value: ValueKind,
    pub negatable: bool,
    pub help: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedOption {
    pub name: String,
    pub value: Option<OsString>,
    pub negated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedToken {
    Option(ParsedOption),
    Argument(OsString),
}

#[derive(Clone, Debug, Default)]
pub struct ParsedArgs {
    pub options: Vec<ParsedOption>,
    pub arguments: Vec<OsString>,
    pub ordered: Vec<ParsedToken>,
}

pub fn parse_options(
    args: &[OsString],
    specs: &[OptionSpec],
    usage: &str,
    stop_at_first_non_option: bool,
) -> Result<ParsedArgs> {
    debug_assert!(specs.iter().all(|spec| !spec.help.is_empty()));
    let mut parsed = ParsedArgs::default();
    let mut i = 0;
    let mut end_options = false;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        if end_options {
            parsed.arguments.push(args[i].clone());
            parsed.ordered.push(ParsedToken::Argument(args[i].clone()));
            i += 1;
            continue;
        }
        if arg == "--" || arg == "--end-of-options" {
            end_options = true;
            i += 1;
            continue;
        }
        if arg == "-" || !arg.starts_with('-') {
            if stop_at_first_non_option {
                parsed.arguments.extend_from_slice(&args[i..]);
                parsed
                    .ordered
                    .extend(args[i..].iter().cloned().map(ParsedToken::Argument));
                break;
            }
            parsed.arguments.push(args[i].clone());
            parsed.ordered.push(ParsedToken::Argument(args[i].clone()));
            i += 1;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(a, b)| (a, Some(OsString::from(b))));
            let (spec, negated) =
                resolve_long(name, specs).ok_or_else(|| unknown_option(name, usage))?;
            if negated && !spec.negatable {
                return Err(unknown_option(name, usage));
            }
            let value = if negated {
                None
            } else {
                match (spec.value, attached) {
                    (ValueKind::Flag, Some(_)) => {
                        return Err(usage_error(
                            format!("option `--{}' does not take a value", spec.long),
                            usage,
                        ));
                    }
                    (ValueKind::Flag, None) => None,
                    (ValueKind::Required, Some(value)) => Some(value),
                    (ValueKind::Required, None) => {
                        i += 1;
                        Some(args.get(i).cloned().ok_or_else(|| {
                            usage_error(format!("option `--{}' requires a value", spec.long), usage)
                        })?)
                    }
                    (ValueKind::Optional, Some(value)) => Some(value),
                    (ValueKind::Optional, None) => None,
                }
            };
            let option = ParsedOption {
                name: spec.long.to_owned(),
                value,
                negated,
            };
            parsed.options.push(option.clone());
            parsed.ordered.push(ParsedToken::Option(option));
            i += 1;
            continue;
        }
        if arg
            .strip_prefix('-')
            .is_some_and(|number| number.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            parsed.arguments.push(args[i].clone());
            parsed.ordered.push(ParsedToken::Argument(args[i].clone()));
            i += 1;
            continue;
        }
        let bundle = arg.strip_prefix('-').unwrap_or("");
        if bundle.is_empty() {
            return Err(unknown_switch('-', usage));
        }
        let chars = bundle.char_indices();
        for (offset, ch) in chars {
            let Some(spec) = specs.iter().find(|s| s.short == Some(ch)) else {
                return Err(unknown_switch(ch, usage));
            };
            let suffix_start = offset + ch.len_utf8();
            let suffix = &bundle[suffix_start..];
            let value = match spec.value {
                ValueKind::Flag => None,
                ValueKind::Required if !suffix.is_empty() => Some(OsString::from(suffix)),
                ValueKind::Required => {
                    i += 1;
                    Some(args.get(i).cloned().ok_or_else(|| {
                        usage_error(format!("option requires a value -- {ch}"), usage)
                    })?)
                }
                ValueKind::Optional if !suffix.is_empty() => Some(OsString::from(suffix)),
                ValueKind::Optional => None,
            };
            let option = ParsedOption {
                name: spec.long.to_owned(),
                value,
                negated: false,
            };
            parsed.options.push(option.clone());
            parsed.ordered.push(ParsedToken::Option(option));
            if spec.value != ValueKind::Flag {
                break;
            }
        }
        i += 1;
    }
    Ok(parsed)
}

fn resolve_long<'a>(name: &str, specs: &'a [OptionSpec]) -> Option<(&'a OptionSpec, bool)> {
    if let Some(spec) = specs.iter().find(|s| s.long == name) {
        return Some((spec, false));
    }
    if let Some(name) = name.strip_prefix("no-")
        && let Some(spec) = specs.iter().find(|s| s.long == name && s.negatable)
    {
        return Some((spec, true));
    }
    let mut matches = specs
        .iter()
        .filter(|s| s.long.starts_with(name))
        .collect::<Vec<_>>();
    matches.sort_by_key(|s| s.long);
    matches.dedup_by_key(|s| s.long);
    (matches.len() == 1).then(|| (matches[0], false))
}

fn unknown_option(name: &str, usage: &str) -> Error {
    usage_error(format!("unknown option `{name}'"), usage)
}
fn unknown_switch(switch: char, usage: &str) -> Error {
    usage_error(format!("unknown switch `{switch}'"), usage)
}
fn usage_error(message: String, usage: &str) -> Error {
    Error::Usage(format!("error: {message}\n{usage}"))
}

pub fn help_error(usage: &str) -> Error {
    Error::UsageHelp(usage.to_owned())
}

pub fn os_value(value: Option<&OsStr>, name: &str, usage: &str) -> Result<String> {
    value
        .and_then(OsStr::to_str)
        .map(str::to_owned)
        .ok_or_else(|| usage_error(format!("option `--{name}' requires a UTF-8 value"), usage))
}
