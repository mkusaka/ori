//! Aliases of commands and splitting of command lines. Ported from alias.c.

use crate::config::{config_error_nonbool, git_config_string, parse_config_key, read_early_config};
use crate::cstdlib::StrCase;
use crate::ctype::isspace;
use crate::repository::the_repository;
use crate::string_list::StringList;

/// The name of the alias that a configuration variable defines, and whether the
/// name is case-sensitive.
///
/// There are two syntaxes:
/// - `alias.name = value` (without subsection, case-insensitive)
/// - `[alias "name"] command = value` (with subsection, case-sensitive)
fn alias_name(var: &[u8]) -> Option<(&[u8], bool)> {
    let (subsection, key) = parse_config_key(var, b"alias")?;
    match subsection {
        // Treat [alias ""] (empty subsection) the same as plain [alias].
        None | Some(b"") => Some((key, false)),
        Some(subsection) if key == b"command" => Some((subsection, true)),
        // We have historically supported the "alias.name" form when "name"
        // happens to contain dots (e.g., alias.foo.bar to allow "git foo.bar").
        Some(_) => Some((&var[b"alias.".len()..], false)),
    }
}

pub fn alias_lookup(alias: &[u8]) -> Option<Vec<u8>> {
    let mut v = None;
    read_early_config(Some(the_repository()), &mut |var, value, _| {
        match alias_name(var) {
            Some((name, true)) if name == alias => {}
            Some((name, false)) if name.strcaseeq(alias) => {}
            _ => return 0,
        }
        v = None;
        git_config_string(&mut v, var, value)
    });
    v
}

/// Appends all aliases with their values as `util`.
pub fn list_aliases(list: &mut StringList<Vec<u8>>) {
    read_early_config(Some(the_repository()), &mut |var, value, _| {
        let Some((name, _)) = alias_name(var) else { return 0 };
        let Some(value) = value else { return config_error_nonbool(var) };
        list.append(name).util = Some(value.to_vec());
        0
    });
}

pub fn quote_cmdline<S: AsRef<[u8]>>(buf: &mut Vec<u8>, argv: &[S]) {
    for (i, arg) in argv.iter().enumerate() {
        if i > 0 {
            buf.push(b' ');
        }
        buf.push(b'"');
        for &c in arg.as_ref() {
            if c == b'"' || c == b'\\' {
                buf.push(b'\\');
            }
            buf.push(c);
        }
        buf.push(b'"');
    }
}

/// Splits a command line like a shell would; the error is a message.
pub fn split_cmdline(cmdline: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut argv = vec![Vec::new()];
    let mut quoted = 0;
    let mut src = 0;
    while let Some(&(mut c)) = cmdline.get(src) {
        src += 1;
        if quoted == 0 && isspace(c) {
            while cmdline.get(src).is_some_and(|&c| isspace(c)) {
                src += 1;
            }
            argv.push(Vec::new());
        } else if quoted == 0 && (c == b'\'' || c == b'"') {
            quoted = c;
        } else if c == quoted {
            quoted = 0;
        } else {
            if c == b'\\' && quoted != b'\'' {
                c = *cmdline.get(src).ok_or("cmdline ends with \\")?;
                src += 1;
            }
            if let Some(arg) = argv.last_mut() {
                arg.push(c);
            }
        }
    }
    if quoted != 0 {
        return Err("unclosed quote");
    }
    if argv.len() >= i32::MAX as usize {
        return Err("too many arguments");
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting() {
        let split = |s: &str| split_cmdline(s.as_bytes()).map(|v| v.join(&b'|'));
        assert_eq!(split("log  --format='%h \\ %s' \"a\\\"b\" c\\ d").unwrap(), b"log|--format=%h \\ %s|a\"b|c d");
        assert_eq!(split("").unwrap(), b"");
        assert_eq!(split("a ").unwrap(), b"a|");
        assert_eq!(split("a\\"), Err("cmdline ends with \\"));
        assert_eq!(split("a 'b"), Err("unclosed quote"));
        let mut quoted = Vec::new();
        quote_cmdline(&mut quoted, &["a b", "c\"\\"]);
        assert_eq!(quoted, br#""a b" "c\"\\""#);
        assert_eq!(split_cmdline(&quoted).unwrap(), [&b"a b"[..], b"c\"\\"]);
    }

    #[test]
    fn names() {
        assert_eq!(alias_name(b"alias.co"), Some((&b"co"[..], false)));
        assert_eq!(alias_name(b"alias..co"), Some((&b"co"[..], false)));
        assert_eq!(alias_name(b"alias.Foo.command"), Some((&b"Foo"[..], true)));
        assert_eq!(alias_name(b"alias.foo.bar"), Some((&b"foo.bar"[..], false)));
        assert_eq!(alias_name(b"core.alias"), None);
    }
}
