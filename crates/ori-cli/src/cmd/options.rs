#![allow(dead_code)] // Shared descriptor variants are consumed as commands migrate.

use std::ffi::{OsStr, OsString};

use ori_core::{Error, Result};

/// Argument arity used by the compatibility API and by callback options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Flag,
    Required,
    Optional,
}

/// The semantic kind of a parse-options entry.
#[derive(Clone, Copy, Debug)]
pub enum OptionKind {
    Boolean,
    Count,
    String,
    Integer {
        unit_suffixes: bool,
    },
    OptionalString,
    StringList,
    Callback {
        value: ValueKind,
        callback: OptionCallback,
    },
    Number(OptionCallback),
}

pub type OptionCallback = fn(&mut ParsedArgs, &ParsedOption) -> Result<()>;

#[derive(Clone, Copy, Debug)]
pub enum ParsedName {
    Explicit(&'static str),
    Short,
}

/// An option declaration. `group` starts a new usage group when it changes.
#[derive(Clone, Copy, Debug)]
pub struct DeclarativeOption {
    pub short: Option<char>,
    pub long: Option<&'static str>,
    pub kind: OptionKind,
    pub negatable: bool,
    /// Internal name stored in `ParsedArgs` when the public option spelling differs.
    pub parsed_name: Option<ParsedName>,
    pub argument: Option<&'static str>,
    pub help: &'static str,
    pub hidden: bool,
    pub group: Option<&'static str>,
}

impl DeclarativeOption {
    pub const fn new(
        short: Option<char>,
        long: Option<&'static str>,
        kind: OptionKind,
        negatable: bool,
        argument: Option<&'static str>,
        help: &'static str,
    ) -> Self {
        Self {
            short,
            long,
            kind,
            negatable,
            parsed_name: None,
            argument,
            help,
            hidden: false,
            group: None,
        }
    }

    pub const fn boolean(
        short: Option<char>,
        long: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(
            short,
            Some(long),
            OptionKind::Boolean,
            negatable,
            None,
            help,
        )
    }

    pub const fn count(
        short: Option<char>,
        long: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(short, Some(long), OptionKind::Count, negatable, None, help)
    }

    pub const fn string(
        short: Option<char>,
        long: &'static str,
        argument: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(
            short,
            Some(long),
            OptionKind::String,
            negatable,
            Some(argument),
            help,
        )
    }

    pub const fn integer(
        short: Option<char>,
        long: &'static str,
        argument: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(
            short,
            Some(long),
            OptionKind::Integer {
                unit_suffixes: true,
            },
            negatable,
            Some(argument),
            help,
        )
    }

    pub const fn optional(
        short: Option<char>,
        long: &'static str,
        argument: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(
            short,
            Some(long),
            OptionKind::OptionalString,
            negatable,
            Some(argument),
            help,
        )
    }

    pub const fn string_list(
        short: Option<char>,
        long: &'static str,
        argument: &'static str,
        negatable: bool,
        help: &'static str,
    ) -> Self {
        Self::new(
            short,
            Some(long),
            OptionKind::StringList,
            negatable,
            Some(argument),
            help,
        )
    }

    pub const fn number(callback: OptionCallback, help: &'static str) -> Self {
        Self::new(
            None,
            None,
            OptionKind::Number(callback),
            false,
            Some("NUM"),
            help,
        )
    }

    pub const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    pub const fn parsed_name(mut self, name: &'static str) -> Self {
        self.parsed_name = Some(ParsedName::Explicit(name));
        self
    }

    pub const fn parsed_name_from_short(mut self) -> Self {
        self.parsed_name = Some(ParsedName::Short);
        self
    }

    pub const fn group(mut self, group: &'static str) -> Self {
        self.group = Some(group);
        self
    }
}

/// Per-command parser behavior, corresponding to Git's PARSE_OPT_* flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct ParseFlags {
    pub stop_at_non_option: bool,
    pub keep_unknown: bool,
    pub keep_dashdash: bool,
    pub keep_end_of_options: bool,
    pub allow_number: bool,
    pub usage_on_error: bool,
}

impl ParseFlags {
    pub const fn empty() -> Self {
        Self {
            stop_at_non_option: false,
            keep_unknown: false,
            keep_dashdash: false,
            keep_end_of_options: false,
            allow_number: false,
            usage_on_error: false,
        }
    }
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

impl ParsedArgs {
    pub fn is_set(&self, name: &str) -> bool {
        self.boolean(name).unwrap_or(false)
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        self.options
            .iter()
            .rev()
            .find(|option| option.name == name)
            .map(|option| !option.negated)
    }

    pub fn value(&self, name: &str) -> Option<&OsStr> {
        self.options
            .iter()
            .rev()
            .find(|option| option.name == name)
            .and_then(|option| {
                (!option.negated)
                    .then_some(option.value.as_deref())
                    .flatten()
            })
    }

    pub fn values(&self, name: &str) -> Vec<&OsStr> {
        let reset_at = self
            .options
            .iter()
            .rposition(|option| option.name == name && option.negated)
            .map_or(0, |index| index + 1);
        self.options[reset_at..]
            .iter()
            .filter(|option| option.name == name && !option.negated)
            .filter_map(|option| option.value.as_deref())
            .collect()
    }

    pub fn count(&self, name: &str) -> usize {
        let mut count = 0;
        for option in self.options.iter().filter(|option| option.name == name) {
            if option.negated {
                count = 0;
            } else {
                count += 1;
            }
        }
        count
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        let option = self
            .options
            .iter()
            .rev()
            .find(|option| option.name == name)?;
        if option.negated {
            Some(0)
        } else {
            option
                .value
                .as_deref()
                .and_then(|value| parse_integer(value, true).ok())
        }
    }
}

/// Compatibility parser retained for the few existing declarations while
/// commands are migrated to `DeclarativeOption`.
pub fn parse_options(
    args: &[OsString],
    specs: &[OptionSpec],
    usage: &str,
    stop_at_first_non_option: bool,
) -> Result<ParsedArgs> {
    let declarations = specs
        .iter()
        .map(|spec| {
            let kind = match spec.value {
                ValueKind::Flag => OptionKind::Boolean,
                ValueKind::Required => OptionKind::String,
                ValueKind::Optional => OptionKind::OptionalString,
            };
            DeclarativeOption::new(
                spec.short,
                Some(spec.long),
                kind,
                spec.negatable,
                matches!(kind, OptionKind::String | OptionKind::OptionalString).then_some("value"),
                spec.help,
            )
        })
        .collect::<Vec<_>>();
    parse_declarative(
        args,
        &declarations,
        usage,
        ParseFlags {
            stop_at_non_option: stop_at_first_non_option,
            ..ParseFlags::empty()
        },
    )
}

pub fn parse_declarative(
    args: &[OsString],
    specs: &[DeclarativeOption],
    usage: &str,
    flags: ParseFlags,
) -> Result<ParsedArgs> {
    if flags.keep_unknown && flags.stop_at_non_option {
        return Err(usage_error("incompatible parser flags".to_owned(), usage));
    }
    let mut parsed = ParsedArgs::default();
    let mut i = 0;
    let mut end_options = false;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        if end_options {
            push_argument(&mut parsed, args[i].clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            if flags.keep_dashdash {
                push_argument(&mut parsed, args[i].clone());
            }
            end_options = true;
            i += 1;
            continue;
        }
        if arg == "--end-of-options" {
            if flags.keep_end_of_options {
                push_argument(&mut parsed, args[i].clone());
            }
            end_options = true;
            i += 1;
            continue;
        }
        if arg == "-" || !arg.starts_with('-') {
            if flags.stop_at_non_option {
                for tail in &args[i..] {
                    push_argument(&mut parsed, tail.clone());
                }
                break;
            }
            push_argument(&mut parsed, args[i].clone());
            i += 1;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = long.split_once('=').map_or((long, None), |(name, value)| {
                (name, Some(OsString::from(value)))
            });
            let resolution = match resolve_long(name, specs) {
                Ok(resolution) => resolution,
                Err(error) if flags.keep_unknown => {
                    let _ = error;
                    push_argument(&mut parsed, args[i].clone());
                    i += 1;
                    continue;
                }
                Err(error) => {
                    return Err(if flags.usage_on_error {
                        Error::Usage(format!("{}\n", usage.trim_end()))
                    } else {
                        append_usage(error, usage)
                    });
                }
            };
            let (spec, negated) = resolution;
            let value = parse_long_value(spec, name, attached, negated, args, &mut i, usage)?;
            let option = ParsedOption {
                name: option_name(spec),
                value,
                negated,
            };
            record_option(&mut parsed, option, spec, usage)?;
            i += 1;
            continue;
        }
        if flags.allow_number
            && arg
                .strip_prefix('-')
                .is_some_and(|number| number.as_bytes().first().is_some_and(u8::is_ascii_digit))
            && !arg
                .strip_prefix('-')
                .and_then(|number| number.chars().next())
                .is_some_and(|digit| specs.iter().any(|spec| spec.short == Some(digit)))
            && let Some(number) = specs
                .iter()
                .find(|spec| matches!(spec.kind, OptionKind::Number(_)))
        {
            let option = ParsedOption {
                name: "number".to_owned(),
                value: Some(args[i].clone()),
                negated: false,
            };
            record_option(&mut parsed, option, number, usage)?;
            i += 1;
            continue;
        }
        let bundle = arg.strip_prefix('-').unwrap_or("");
        if bundle.is_empty() {
            return Err(append_usage(unknown_switch('-'), usage));
        }
        let mut bundle_args = ParsedArgs::default();
        let mut bundle_index = i;
        let mut unknown = None;
        for (offset, ch) in bundle.char_indices() {
            let Some(spec) = specs.iter().find(|spec| spec.short == Some(ch)) else {
                unknown = Some(ch);
                break;
            };
            let end = offset + ch.len_utf8();
            let suffix = &bundle[end..];
            let value = parse_short_value(spec, ch, suffix, args, &mut bundle_index, usage)?;
            let option = ParsedOption {
                name: option_name(spec),
                value,
                negated: false,
            };
            record_option(&mut bundle_args, option, spec, usage)?;
            if !matches!(spec.kind, OptionKind::Boolean | OptionKind::Count) {
                break;
            }
        }
        if let Some(switch) = unknown {
            if !flags.keep_unknown {
                return Err(if flags.usage_on_error {
                    Error::Usage(format!("{}\n", usage.trim_end()))
                } else {
                    append_usage(unknown_switch(switch), usage)
                });
            }
            push_argument(&mut parsed, args[i].clone());
            i += 1;
        } else {
            parsed.options.extend(bundle_args.options);
            parsed.ordered.extend(bundle_args.ordered);
            i = bundle_index + 1;
        }
    }
    Ok(parsed)
}

fn option_name(spec: &DeclarativeOption) -> String {
    match spec.parsed_name {
        Some(ParsedName::Explicit(name)) => name.to_owned(),
        Some(ParsedName::Short) => spec
            .short
            .map(|short| short.to_string())
            .unwrap_or_else(|| "number".to_owned()),
        None => spec
            .long
            .map(str::to_owned)
            .or_else(|| spec.short.map(|short| short.to_string()))
            .unwrap_or_else(|| "number".to_owned()),
    }
}

fn parse_long_value(
    spec: &DeclarativeOption,
    typed_name: &str,
    attached: Option<OsString>,
    negated: bool,
    args: &[OsString],
    i: &mut usize,
    usage: &str,
) -> Result<Option<OsString>> {
    if negated {
        if attached.is_some() {
            return Err(append_usage(
                usage_error(
                    format!("option `{typed_name}' does not take a value"),
                    usage,
                ),
                usage,
            ));
        }
        return Ok(None);
    }
    let arity = match spec.kind {
        OptionKind::Boolean | OptionKind::Count => ValueKind::Flag,
        OptionKind::String | OptionKind::Integer { .. } | OptionKind::StringList => {
            ValueKind::Required
        }
        OptionKind::OptionalString => ValueKind::Optional,
        OptionKind::Callback { value, .. } => value,
        OptionKind::Number(_) => ValueKind::Flag,
    };
    match (arity, attached) {
        (ValueKind::Flag, Some(_)) => Err(append_usage(
            usage_error(
                format!("option `{typed_name}' does not take a value"),
                usage,
            ),
            usage,
        )),
        (ValueKind::Flag, None) => Ok(None),
        (ValueKind::Required, Some(value)) => Ok(Some(value)),
        (ValueKind::Required, None) => {
            *i += 1;
            args.get(*i).cloned().map(Some).ok_or_else(|| {
                append_usage(
                    usage_error(format!("option `{typed_name}' requires a value"), usage),
                    usage,
                )
            })
        }
        (ValueKind::Optional, value) => Ok(value),
    }
}

fn parse_short_value(
    spec: &DeclarativeOption,
    short: char,
    suffix: &str,
    args: &[OsString],
    i: &mut usize,
    usage: &str,
) -> Result<Option<OsString>> {
    let arity = match spec.kind {
        OptionKind::Boolean | OptionKind::Count | OptionKind::Number(_) => ValueKind::Flag,
        OptionKind::String | OptionKind::Integer { .. } | OptionKind::StringList => {
            ValueKind::Required
        }
        OptionKind::OptionalString => ValueKind::Optional,
        OptionKind::Callback { value, .. } => value,
    };
    match arity {
        ValueKind::Flag => Ok(None),
        ValueKind::Required if !suffix.is_empty() => Ok(Some(OsString::from(suffix))),
        ValueKind::Optional if !suffix.is_empty() => Ok(Some(OsString::from(suffix))),
        ValueKind::Optional => Ok(None),
        ValueKind::Required => {
            *i += 1;
            args.get(*i).cloned().map(Some).ok_or_else(|| {
                let message = if spec.short.is_some() {
                    format!("switch `{short}' requires a value")
                } else {
                    format!(
                        "option `{}` requires a value",
                        spec.long.unwrap_or_default()
                    )
                };
                append_usage(usage_error(message, usage), usage)
            })
        }
    }
}

fn record_option(
    parsed: &mut ParsedArgs,
    option: ParsedOption,
    spec: &DeclarativeOption,
    usage: &str,
) -> Result<()> {
    if let OptionKind::Integer { unit_suffixes } = spec.kind
        && !option.negated
        && let Some(value) = option.value.as_deref()
    {
        parse_integer(value, unit_suffixes).map_err(|_| {
            usage_error(
                format!(
                    "option `{}` expects a numerical value",
                    spec.long.unwrap_or_default()
                ),
                usage,
            )
        })?;
    }
    if let OptionKind::Callback { callback, .. } | OptionKind::Number(callback) = spec.kind {
        parsed.options.push(option.clone());
        parsed.ordered.push(ParsedToken::Option(option.clone()));
        callback(parsed, &option)?;
    } else {
        parsed.options.push(option.clone());
        parsed.ordered.push(ParsedToken::Option(option));
    }
    Ok(())
}

fn resolve_long<'a>(
    name: &str,
    specs: &'a [DeclarativeOption],
) -> std::result::Result<(&'a DeclarativeOption, bool), Error> {
    if let Some(spec) = specs.iter().find(|spec| spec.long == Some(name)) {
        return Ok((spec, false));
    }
    let (prefix, negated) = name
        .strip_prefix("no-")
        .map_or((name, false), |prefix| (prefix, true));
    let mut matches = specs
        .iter()
        .filter_map(|spec| {
            let long = spec.long?;
            let explicit_no = negated && long.starts_with("no-") && long.starts_with(name);
            let normal = if negated {
                spec.negatable && long.starts_with(prefix)
            } else {
                long.starts_with(prefix)
            };
            (normal || explicit_no).then_some((spec, negated && !explicit_no))
        })
        .collect::<Vec<_>>();
    let mut seen = std::collections::HashSet::new();
    matches.retain(|(spec, is_negated)| seen.insert((spec.long, *is_negated)));
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(unknown_option(name)),
        many => {
            let choices = many
                .iter()
                .map(|(spec, is_negated)| {
                    let long = spec.long.unwrap_or_default();
                    if *is_negated {
                        format!("--no-{long}")
                    } else {
                        format!("--{long}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" or ");
            Err(usage_error(
                format!(
                    "ambiguous option: {} (could be {choices})",
                    name.trim_start_matches("--")
                ),
                "",
            ))
        }
    }
}

fn parse_integer(value: &OsStr, unit_suffixes: bool) -> std::result::Result<i64, ()> {
    let value = value.to_str().ok_or(())?;
    let (number, multiplier) = if unit_suffixes {
        match value.as_bytes().last().copied() {
            Some(b'k' | b'K') => (&value[..value.len() - 1], 1024_i64),
            Some(b'm' | b'M') => (&value[..value.len() - 1], 1024_i64.pow(2)),
            Some(b'g' | b'G') => (&value[..value.len() - 1], 1024_i64.pow(3)),
            _ => (value, 1),
        }
    } else {
        (value, 1)
    };
    number
        .parse::<i64>()
        .map_err(|_| ())?
        .checked_mul(multiplier)
        .ok_or(())
}

fn push_argument(parsed: &mut ParsedArgs, value: OsString) {
    parsed.arguments.push(value.clone());
    parsed.ordered.push(ParsedToken::Argument(value));
}

fn unknown_option(name: &str) -> Error {
    usage_error(format!("unknown option `{name}'"), "")
}

fn unknown_switch(switch: char) -> Error {
    usage_error(format!("unknown switch `{switch}'"), "")
}

fn usage_error(message: String, usage: &str) -> Error {
    let suffix = if usage.is_empty() {
        String::new()
    } else {
        format!("\n{usage}")
    };
    Error::Usage(format!("error: {message}{suffix}"))
}

fn append_usage(error: Error, usage: &str) -> Error {
    let Error::Usage(message) = error else {
        return error;
    };
    if usage.is_empty() || message.contains(usage.trim_end()) {
        Error::Usage(message)
    } else {
        Error::Usage(format!("{}\n{usage}", message.trim_end_matches('\n')))
    }
}

pub fn help_error(usage: &str) -> Error {
    Error::UsageHelp(usage.to_owned())
}

pub fn render_usage(usage: &str, options: &[DeclarativeOption], help_all: bool) -> String {
    let mut output = format!("{}\n\n", usage.trim_end());
    let mut group = None;
    for option in options.iter().filter(|option| help_all || !option.hidden) {
        if let Some(title) = option.group
            && group != Some(title)
        {
            if !output.ends_with("\n\n") {
                output.push('\n');
            }
            output.push_str(title);
            output.push('\n');
            group = Some(title);
        }
        let label = option_label(option);
        if label.len() <= 20 {
            output.push_str(&format!("    {label:<20}  {}\n", option.help));
        } else {
            output.push_str(&format!("    {label}\n"));
            for line in option.help.lines() {
                output.push_str(&format!("                          {line}\n"));
            }
        }
    }
    output
}

fn option_label(option: &DeclarativeOption) -> String {
    if matches!(option.kind, OptionKind::Number(_)) {
        return format!("-{}", option.argument.unwrap_or("NUM"));
    }
    let mut label = match (option.short, option.long) {
        (Some(short), Some(long)) => format!("-{short}, {}", long_label(long, option.negatable)),
        (Some(short), None) => format!("-{short}"),
        (None, Some(long)) => long_label(long, option.negatable),
        (None, None) => String::new(),
    };
    match option.kind {
        OptionKind::Boolean | OptionKind::Count | OptionKind::Number(_) => {}
        OptionKind::OptionalString => {
            label.push_str(&format!("[=<{}>]", option.argument.unwrap_or("value")));
        }
        OptionKind::Callback {
            value: ValueKind::Flag,
            ..
        } => {}
        OptionKind::Callback {
            value: ValueKind::Optional,
            ..
        } => {
            label.push_str(&format!("[=<{}>]", option.argument.unwrap_or("value")));
        }
        OptionKind::String
        | OptionKind::Integer { .. }
        | OptionKind::StringList
        | OptionKind::Callback {
            value: ValueKind::Required,
            ..
        } => {
            label.push_str(&format!(" <{}>", option.argument.unwrap_or("value")));
        }
    }
    label
}

fn long_label(long: &str, negatable: bool) -> String {
    if negatable && let Some(rest) = long.strip_prefix("no-") {
        format!("--no-{rest}")
    } else if negatable {
        format!("--[no-]{long}")
    } else {
        format!("--{long}")
    }
}

pub fn os_value(value: Option<&OsStr>, name: &str, usage: &str) -> Result<String> {
    value
        .and_then(OsStr::to_str)
        .map(str::to_owned)
        .ok_or_else(|| usage_error(format!("option `--{name}' requires a UTF-8 value"), usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: &[DeclarativeOption] = &[
        DeclarativeOption::boolean(Some('q'), "quiet", true, "be quiet"),
        DeclarativeOption::count(Some('v'), "verbose", true, "be verbose"),
        DeclarativeOption::string(Some('m'), "message", "message", true, "use message"),
        DeclarativeOption::optional(None, "color", "when", true, "colorize output"),
        DeclarativeOption::integer(None, "depth", "depth", true, "limit depth"),
        DeclarativeOption::string_list(None, "pathspec-from-file", "file", true, "read pathspec"),
        DeclarativeOption::boolean(None, "no-fear", true, "be brave"),
        DeclarativeOption::boolean(None, "force", true, "force operation"),
    ];
    const USAGE: &str = "usage: git sample [<options>]";

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_short_bundles_attached_values_and_counted_options() {
        let parsed = parse_declarative(
            &os(&["-qvvmtext", "--depth=2k"]),
            OPTIONS,
            USAGE,
            ParseFlags::default(),
        )
        .unwrap();
        assert!(parsed.is_set("quiet"));
        assert_eq!(parsed.count("verbose"), 2);
        assert_eq!(parsed.value("message").unwrap(), OsStr::new("text"));
        assert_eq!(parsed.integer("depth"), Some(2048));
    }

    #[test]
    fn resolves_unique_prefixes_and_negation_without_hiding_real_no_options() {
        let parsed = parse_declarative(
            &os(&["--qui", "--no-for", "--no-no-fear"]),
            OPTIONS,
            USAGE,
            ParseFlags::default(),
        )
        .unwrap();
        assert!(parsed.is_set("quiet"));
        assert!(!parsed.is_set("force"));
        assert!(!parsed.is_set("no-fear"));
    }

    #[test]
    fn optional_values_require_equals_and_ambiguities_are_reported() {
        let parsed = parse_declarative(
            &os(&["--color", "tail"]),
            OPTIONS,
            USAGE,
            ParseFlags::default(),
        )
        .unwrap();
        assert_eq!(parsed.value("color"), None);
        assert_eq!(parsed.arguments, os(&["tail"]));
        let ambiguous =
            parse_declarative(&os(&["--no-f"]), OPTIONS, USAGE, ParseFlags::default()).unwrap_err();
        assert!(format!("{ambiguous}").contains("ambiguous option"));
    }

    #[test]
    fn flags_control_unknowns_delimiters_and_non_option_stopping() {
        let flags = ParseFlags {
            keep_unknown: true,
            keep_dashdash: true,
            keep_end_of_options: true,
            ..ParseFlags::default()
        };
        let parsed = parse_declarative(
            &os(&["--other", "--", "--end-of-options", "-q"]),
            OPTIONS,
            USAGE,
            flags,
        )
        .unwrap();
        assert_eq!(
            parsed.arguments,
            os(&["--other", "--", "--end-of-options", "-q"])
        );
        let unknown_bundle = parse_declarative(
            &os(&["-qZ"]),
            OPTIONS,
            USAGE,
            ParseFlags {
                keep_unknown: true,
                ..ParseFlags::default()
            },
        )
        .unwrap();
        assert!(!unknown_bundle.is_set("quiet"));
        assert_eq!(unknown_bundle.arguments, os(&["-qZ"]));
        let stopped = parse_declarative(
            &os(&["operand", "-q"]),
            OPTIONS,
            USAGE,
            ParseFlags {
                stop_at_non_option: true,
                ..ParseFlags::default()
            },
        )
        .unwrap();
        assert!(!stopped.is_set("quiet"));
        assert_eq!(stopped.arguments, os(&["operand", "-q"]));
    }

    fn collect_callback(parsed: &mut ParsedArgs, option: &ParsedOption) -> Result<()> {
        parsed.options.push(ParsedOption {
            name: if option.name == "number" {
                "number-result".into()
            } else {
                "callback-result".into()
            },
            value: option.value.clone(),
            negated: option.negated,
        });
        Ok(())
    }

    #[test]
    fn supports_integer_lists_callbacks_number_options_and_hidden_usage() {
        let options = [
            DeclarativeOption::integer(None, "limit", "n", true, "limit output"),
            DeclarativeOption::string_list(None, "exclude", "pattern", true, "exclude pattern"),
            DeclarativeOption::new(
                None,
                Some("ordered"),
                OptionKind::Callback {
                    value: ValueKind::Required,
                    callback: collect_callback,
                },
                false,
                Some("value"),
                "order-sensitive setting",
            ),
            DeclarativeOption::number(collect_callback, "set numeric option"),
            DeclarativeOption::boolean(None, "secret", false, "hidden control").hidden(),
        ];
        let parsed = parse_declarative(
            &os(&[
                "--limit=-2k",
                "--exclude=a",
                "--exclude=b",
                "--exclude=c",
                "--ordered=x",
                "-12",
            ]),
            &options,
            USAGE,
            ParseFlags {
                allow_number: true,
                ..ParseFlags::default()
            },
        )
        .unwrap();
        assert_eq!(parsed.integer("limit"), Some(-2048));
        assert_eq!(
            parsed.values("exclude"),
            vec![OsStr::new("a"), OsStr::new("b"), OsStr::new("c")]
        );
        assert_eq!(parsed.value("callback-result"), Some(OsStr::new("x")));
        assert_eq!(parsed.value("number-result"), Some(OsStr::new("-12")));
        assert_eq!(parsed.value("number"), Some(OsStr::new("-12")));
        assert!(!render_usage(USAGE, &options, false).contains("--secret"));
        assert!(render_usage(USAGE, &options, true).contains("--secret"));
    }

    #[test]
    fn renders_grouped_usage_with_git_column_alignment() {
        let options = [
            DeclarativeOption::boolean(Some('q'), "quiet", true, "be quiet").group("General"),
            DeclarativeOption::string(
                Some('m'),
                "message",
                "message",
                true,
                "set the commit message",
            ),
        ];
        assert_eq!(
            render_usage(USAGE, &options, false),
            concat!(
                "usage: git sample [<options>]\n\n",
                "General\n",
                "    -q, --[no-]quiet      be quiet\n",
                "    -m, --[no-]message <message>\n",
                "                          set the commit message\n"
            )
        );
    }
}
