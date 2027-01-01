use fori_core::{Error, Result};
use regex::bytes::{CaptureLocations, Regex, RegexBuilder};
use std::borrow::Cow;

// Function patterns from Git userdiff.c v2.98.0, with literal brackets
// escaped for regex::bytes. Exclusions precede the positive expressions.
const BUILTINS: &[(&str, &[&str])] = &[
    (
        "ada",
        &[
            r"!^(.*[ \t])?(is[ \t]+new|renames|is[ \t]+separate)([ \t].*)?$",
            r"!^[ \t]*with[ \t].*$",
            r"^[ \t]*((procedure|function)[ \t]+.*)$",
            r"^[ \t]*((package|protected|task)[ \t]+.*)$",
        ],
    ),
    (
        "bash",
        &[
            r"^[ \t]*((([a-zA-Z_][a-zA-Z0-9_]*[ \t]*\([ \t]*\))|(function[ \t]+[a-zA-Z_][a-zA-Z0-9_]*(([ \t]*\([ \t]*\))|([ \t]+)))).*$)",
        ],
    ),
    ("bibtex", &[r#"(@[a-zA-Z]{1,}[ \t]*\{{0,1}[ \t]*[^ \t"@',#}{~%]*).*$"#]),
    ("cpp", &[r"!^[ \t]*[A-Za-z_][A-Za-z_0-9]*:[[:space:]]*($|/[/*])", r"^((::[[:space:]]*)?[A-Za-z_].*)$"]),
    (
        "csharp",
        &[
            r"!(^|[ \t]+)(do|while|for|foreach|if|else|new|default|return|switch|case|throw|catch|using|lock|fixed)([ \t(]+|$)",
            r"^[ \t]*(([\[\][:alnum:]@_.](<[\[\][:alnum:]@_, \t<>]+>)?)+([ \t]+([\[\][:alnum:]@_.](<[\[\][:alnum:]@_, \t<>]+>)?)+)+[ \t]*\([^;]*)$",
            r"^[ \t]*(([\[\][:alnum:]@_.](<[\[\][:alnum:]@_, \t<>]+>)?)+([ \t]+([\[\][:alnum:]@_.](<[\[\][:alnum:]@_, \t<>]+>)?)+)+[^;=:,()]*)$",
            r"^[ \t]*(((static|public|internal|private|protected|new|unsafe|sealed|abstract|partial)[ \t]+)*(class|enum|interface|struct|record)[ \t]+.*)$",
            r"^[ \t]*(namespace[ \t]+.*)$",
        ],
    ),
    ("css", &[r"![:;][[:space:]]*$", r"^[:\[@.#]?[_a-z0-9].*$"]),
    ("dts", &[r"!;", r"!=", r"^[ \t]*((/[ \t]*\{|&?[a-zA-Z_]).*)"]),
    ("elixir", &[r"^[ \t]*((def(macro|module|impl|protocol|p)?|test)[ \t].*)$"]),
    (
        "fortran",
        &[
            r"!^([C*]|[ \t]*!)",
            r"!^[ \t]*MODULE[ \t]+PROCEDURE[ \t]",
            r#"^[ \t]*((END[ \t]+)?(PROGRAM|MODULE|BLOCK[ \t]+DATA|([^!'" \t]+[ \t]+)*(SUBROUTINE|FUNCTION))[ \t]+[A-Z].*)$"#,
        ],
    ),
    ("fountain", &[r"^((\.[^.]|(int|ext|est|int\.?/ext|i/e)[. ]).*)$"]),
    ("golang", &[r"^[ \t]*(func[ \t]*.*(\{[ \t]*)?)", r"^[ \t]*(type[ \t].*(struct|interface)[ \t]*(\{[ \t]*)?)"]),
    ("html", &[r"^[ \t]*(<[Hh][1-6]([ \t].*)?>.*)$"]),
    ("ini", &[r"^[ \t]*\[[^\]]+\]"]),
    (
        "java",
        &[
            r"!^[ \t]*(catch|do|for|if|instanceof|new|return|switch|throw|while)",
            r"^[ \t]*(([a-z-]+[ \t]+)*(class|enum|interface|record)[ \t]+.*)$",
            r"^[ \t]*(([A-Za-z_<>&][\[\]?&<>.,A-Za-z_0-9]*[ \t]+)+[A-Za-z_][A-Za-z_0-9]*[ \t]*\([^;]*)$",
        ],
    ),
    ("kotlin", &[r"^[ \t]*(([a-z]+[ \t]+)*(fun|class|interface)[ \t]+.*)$"]),
    ("markdown", &[r"^ {0,3}#{1,6}[ \t].*"]),
    ("matlab", &[r"^[[:space:]]*((classdef|function)[[:space:]].*)$|^(%%%?|##)[[:space:]].*$"]),
    (
        "objc",
        &[
            r"!^[ \t]*(do|for|if|else|return|switch|while)",
            r"^[ \t]*([-+][ \t]*\([ \t]*[A-Za-z_][A-Za-z_0-9* \t]*\)[ \t]*[A-Za-z_].*)$",
            r"^[ \t]*(([A-Za-z_][A-Za-z_0-9]*[ \t]+)+[A-Za-z_][A-Za-z_0-9]*[ \t]*\([^;]*)$",
            r"^(@(implementation|interface|protocol)[ \t].*)$",
        ],
    ),
    (
        "pascal",
        &[
            r"^(((class[ \t]+)?(procedure|function)|constructor|destructor|interface|implementation|initialization|finalization)[ \t]*.*)$",
            r"^(.*=[ \t]*(class|record).*)$",
        ],
    ),
    (
        "perl",
        &[
            r"^package .*",
            r"^sub [[:alnum:]_':]+[ \t]*(\([^)]*\)[ \t]*)?(:[^;#]*)?(\{[ \t]*)?(#.*)?$",
            r"^(BEGIN|END|INIT|CHECK|UNITCHECK|AUTOLOAD|DESTROY)[ \t]*(\{[ \t]*)?(#.*)?$",
            r"^=head[0-9] .*",
        ],
    ),
    (
        "php",
        &[
            r"^[\t ]*(((public|protected|private|static|abstract|final)[\t ]+)*function.*)$",
            r"^[\t ]*((((final|abstract)[\t ]+)?class|enum|interface|trait).*)$",
        ],
    ),
    ("python", &[r"^[ \t]*((class|(async[ \t]+)?def)[ \t].*)$"]),
    ("r", &[r"^[ \t]*([a-zA-z][a-zA-Z0-9_.]*[ \t]*(<-|=)[ \t]*function.*)$"]),
    ("ruby", &[r"^[ \t]*((class|module|def)[ \t].*)$"]),
    (
        "rust",
        &[
            r#"^[\t ]*((pub(\([^\)]+\))?[\t ]+)?((async|const|unsafe|extern([\t ]+"[^"]+"))[\t ]+)?(struct|enum|union|mod|trait|fn|impl|macro_rules!)[< \t]+[^;]*)$"#,
        ],
    ),
    (
        "scheme",
        &[
            r"^(\(.*)$",
            r"^[\t ]*(\(((define|def(struct|syntax|class|method|rules|record|proto|alias)?)[-*/ \t]|(library|module|struct|class)[*+ \t]).*)$",
            r"^  ?(\([Dd][Ee][Ff].*)$",
        ],
    ),
    (
        "swift",
        &[
            r"^[ \t]*((@[A-Za-z_][A-Za-z0-9_]*(\([^()]*\))?[ \t]+)*([a-z]+[ \t]+)*(func|init|deinit|subscript|class|struct|enum|protocol|extension|actor)[ \t(?!<].*)$",
        ],
    ),
    ("tex", &[r"^(\\((sub)*section|chapter|part)\*{0,1}\{.*)$"]),
];

struct Rule {
    negative: bool,
    regex: Regex,
    slots: CaptureLocations,
}
#[derive(Default)]
pub struct Drivers {
    cache: Vec<(Cow<'static, str>, Vec<Rule>)>,
}
impl super::Workspace {
    /// Resolve a configured pattern only for files using this driver. Each
    /// workspace belongs to a single invocation with one configuration.
    pub fn custom_driver(&mut self, name: &str, patterns: impl FnOnce() -> Result<Vec<String>>) -> Result<()> {
        self.drivers.custom_driver(name, patterns)
    }
}
impl Drivers {
    pub fn custom_driver(&mut self, name: &str, patterns: impl FnOnce() -> Result<Vec<String>>) -> Result<()> {
        if self.cache.iter().any(|(key, _)| key == name) {
            return Ok(());
        }
        let mut rules = Vec::new();
        for pattern in patterns()? {
            let expression = pattern.strip_prefix('!');
            let regex = RegexBuilder::new(expression.unwrap_or(&pattern))
                .unicode(false)
                .build()
                .map_err(|_| Error::invalid("invalid diff function pattern"))?;
            rules.push(Rule { negative: expression.is_some(), slots: regex.capture_locations(), regex });
        }
        self.cache.push((Cow::Owned(name.to_owned()), rules));
        Ok(())
    }
    pub fn builtin(name: &[u8]) -> Option<&'static str> {
        BUILTINS.iter().find(|(key, _)| key.as_bytes() == name).map(|(name, _)| *name)
    }
    pub fn get(&mut self, name: &str) -> Result<Finder<'_>> {
        if let Some(index) = self.cache.iter().position(|(key, _)| key == name) {
            return Ok(Finder(Some(&mut self.cache[index].1)));
        }
        if name == "default" {
            return Ok(Finder(None));
        }
        let &(key, patterns) =
            BUILTINS.iter().find(|(key, _)| *key == name).ok_or_else(|| Error::unsupported("custom diff driver"))?;
        let mut rules = Vec::new();
        for &pattern in patterns {
            let expression = pattern.strip_prefix('!');
            let regex = RegexBuilder::new(expression.unwrap_or(pattern))
                .unicode(false)
                .case_insensitive(matches!(key, "ada" | "css" | "fortran" | "fountain"))
                .build()
                .map_err(|_| Error::unsupported("built-in diff pattern"))?;
            rules.push(Rule { negative: expression.is_some(), slots: regex.capture_locations(), regex });
        }
        self.cache.push((Cow::Borrowed(key), rules));
        Ok(Finder(self.cache.last_mut().map(|(_, rules)| rules.as_mut_slice())))
    }
}
pub struct Finder<'a>(Option<&'a mut [Rule]>);
impl Finder<'_> {
    pub fn find<'a>(&mut self, line: &'a [u8]) -> Option<&'a [u8]> {
        let found = if let Some(rules) = self.0.as_deref_mut() {
            let text = line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n")).unwrap_or(line);
            let matched = rules.iter_mut().find_map(|rule| {
                let m = rule.regex.captures_read(&mut rule.slots, text)?;
                Some((rule.negative, rule.slots.get(1).unwrap_or((m.start(), m.end()))))
            })?;
            let (false, (start, end)) = matched else {
                return None;
            };
            text.get(start..end)?
        } else {
            if !line.first().is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_' || c == b'$') {
                return None;
            }
            line
        };
        let mut s = found.get(..80).unwrap_or(found);
        let cut = found.len() > s.len();
        while let Some((&c, rest)) = s.split_last()
            && super::lines::space(c)
        {
            s = rest;
        }
        // The hunk label has a byte budget, not a character budget. Keep
        // non-UTF-8 labels bytewise but don't split a multibyte character.
        // Git trims first, so a space before the split character stays.
        if cut
            && let Err(e) = std::str::from_utf8(s)
            && e.error_len().is_none()
        {
            s = s.get(..e.valid_up_to()).unwrap_or_default();
        }
        Some(s)
    }
}
#[test]
fn configured_functions_skip_exclusions_and_reuse_captures() -> Result<()> {
    let mut workspace = super::Workspace::default();
    let key = "diff.example.xfuncname";
    workspace.custom_driver(key, || Ok(vec!["!^private".into(), "^.* fn (.*)$".into()]))?;
    workspace.custom_driver(key, || Err(Error::invalid("driver compiled twice")))?;
    let mut finder = workspace.drivers.get(key)?;
    assert_eq!(finder.find(b"private fn hidden\n"), None);
    assert_eq!(finder.find(b"public fn entry  \r\n"), Some(b"entry".as_slice()));
    assert_eq!(workspace.drivers.get("default")?.find(b"normal\n"), Some(b"normal".as_slice()));
    Ok(())
}

#[test]
fn all_patterns_compile() -> Result<()> {
    let mut cache = Drivers::default();
    for &(name, _) in BUILTINS {
        cache.get(name)?;
    }
    Ok(())
}
