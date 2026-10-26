use std::sync::OnceLock;

use super::options::{DeclarativeOption, OptionKind, ParsedName, ValueKind};

// Declarative registry columns: command, short, long, arity, negatable,
// whether help spells out arity/negation, and whether it came from detail or usage.
// The test parses captured help independently and checks this table against it.
const DECLARATIVE_OPTIONS: &str = include_str!("help-option-specs.tsv");

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HelpOptionSpec {
    pub command: &'static str,
    pub short: Option<char>,
    pub long: Option<&'static str>,
    pub value: ValueKind,
    pub negatable: bool,
    pub value_explicit: bool,
    pub negation_explicit: bool,
    pub source: char,
}

fn all_options() -> &'static [HelpOptionSpec] {
    static OPTIONS: OnceLock<Vec<HelpOptionSpec>> = OnceLock::new();
    OPTIONS.get_or_init(|| {
        DECLARATIVE_OPTIONS
            .lines()
            .flat_map(|line| {
                let (command, entries) = line
                    .split_once('\t')
                    .expect("captured help option row must contain a tab");
                entries
                    .split(';')
                    .filter(|entry| !entry.is_empty())
                    .map(move |entry| {
                        let fields: Vec<_> = entry.split(',').collect();
                        assert_eq!(fields.len(), 7, "malformed help option: {entry}");
                        let short = (fields[0] != "-").then(|| {
                            let mut chars = fields[0].chars();
                            let short = chars.next().expect("empty short option");
                            assert!(chars.next().is_none(), "short option must be one character");
                            short
                        });
                        let long = (fields[1] != "-").then_some(fields[1]);
                        let value = match fields[2] {
                            "F" => ValueKind::Flag,
                            "R" => ValueKind::Required,
                            "O" => ValueKind::Optional,
                            _ => panic!("unknown option arity in {entry}"),
                        };
                        let boolean = |field: &str| match field {
                            "true" => true,
                            "false" => false,
                            _ => panic!("invalid boolean in {entry}"),
                        };
                        let source = fields[6]
                            .chars()
                            .next()
                            .filter(|_| fields[6].len() == 1)
                            .expect("invalid source marker");
                        assert!(
                            matches!(source, 'D' | 'U'),
                            "invalid source marker {source}"
                        );
                        HelpOptionSpec {
                            command,
                            short,
                            long,
                            value,
                            negatable: boolean(fields[3]),
                            value_explicit: boolean(fields[4]),
                            negation_explicit: boolean(fields[5]),
                            source,
                        }
                    })
            })
            .collect()
    })
}

#[cfg(test)]
pub(super) fn has_command(command: &str) -> bool {
    DECLARATIVE_OPTIONS.lines().any(|line| {
        line.split_once('\t')
            .is_some_and(|(name, _)| name == command)
    })
}

pub(super) fn for_command(command: &str) -> Vec<HelpOptionSpec> {
    all_options()
        .iter()
        .filter(|option| option.command == command)
        .cloned()
        .collect()
}

/// Build the resolved option-spec view used by the registry consistency test.
/// Preserve existing internal names and record omitted legacy aliases as hidden.
pub(super) fn effective_options(
    command: &str,
    declared: &[DeclarativeOption],
) -> Vec<DeclarativeOption> {
    let help_options = for_command(command);
    let mut effective = declared.to_vec();
    let mut hidden_aliases = Vec::new();

    for option in &mut effective {
        if option.short.is_none() && option.long.is_none() {
            continue;
        }

        let original_short = option.short;
        let original_long = option.long;
        let short_visible = original_short
            .is_some_and(|short| help_options.iter().any(|shown| shown.short == Some(short)));
        let long_visible = original_long
            .is_some_and(|long| help_options.iter().any(|shown| shown.long == Some(long)));
        let exact = help_options
            .iter()
            .find(|shown| shown.short == original_short && shown.long == original_long);

        option.hidden = exact.is_none();
        if exact.is_none() {
            if short_visible && let Some(long) = original_long {
                let mut alias = *option;
                alias.short = None;
                alias.long = Some(long);
                alias.hidden = true;
                hidden_aliases.push(alias);
            }
            if long_visible && let Some(short) = original_short {
                let mut alias = *option;
                alias.short = Some(short);
                alias.long = None;
                alias.hidden = true;
                hidden_aliases.push(alias);
            }
        }

        if let Some(shown) = exact {
            if shown.value_explicit {
                set_value_kind(option, shown.value);
            }
            if shown.negation_explicit {
                option.negatable = shown.negatable;
            }
        }
    }

    effective.extend(hidden_aliases);

    for shown in &help_options {
        if effective
            .iter()
            .any(|option| !option.hidden && option_matches(option, shown))
        {
            continue;
        }
        let mut option = DeclarativeOption::new(
            shown.short,
            shown.long,
            kind_for(shown.value),
            shown.negatable,
            (shown.value != ValueKind::Flag).then_some("value"),
            "option shown in captured Git help",
        );
        // Give help-only entries a reserved name instead of aliasing an unrelated
        // partially implemented handler option.
        option.parsed_name = Some(ParsedName::Explicit("__help_only_option"));
        effective.push(option);
    }

    effective
}

fn option_matches(option: &DeclarativeOption, shown: &HelpOptionSpec) -> bool {
    if shown.short.is_some() && shown.long.is_some() {
        return option.short == shown.short && option.long == shown.long;
    }
    (shown.short.is_some() && option.short == shown.short)
        || (shown.long.is_some() && option.long == shown.long)
        || (shown.short.is_none()
            && shown.long.is_some_and(|long| {
                long.strip_prefix("no-")
                    .is_some_and(|base| option.long == Some(base) && option.negatable)
            }))
}

fn set_value_kind(option: &mut DeclarativeOption, value: ValueKind) {
    let current = match option.kind {
        OptionKind::Boolean | OptionKind::Count => ValueKind::Flag,
        OptionKind::String | OptionKind::Integer { .. } | OptionKind::StringList => {
            ValueKind::Required
        }
        OptionKind::OptionalString => ValueKind::Optional,
        OptionKind::Callback { value, .. } => value,
        OptionKind::Number(_) => return,
    };
    if current == value {
        return;
    }
    option.kind = match (option.kind, value) {
        (OptionKind::Callback { callback, .. }, value) => OptionKind::Callback { value, callback },
        (_, ValueKind::Flag) => OptionKind::Boolean,
        (_, ValueKind::Required) => OptionKind::String,
        (_, ValueKind::Optional) => OptionKind::OptionalString,
    };
    option.argument = (value != ValueKind::Flag).then_some("value");
}

fn kind_for(value: ValueKind) -> OptionKind {
    match value {
        ValueKind::Flag => OptionKind::Boolean,
        ValueKind::Required => OptionKind::String,
        ValueKind::Optional => OptionKind::OptionalString,
    }
}
