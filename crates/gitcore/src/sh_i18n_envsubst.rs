//! `git-sh-i18n--envsubst`, a stripped-down version of gettext's envsubst(1)
//! for git-sh-i18n. Ported from sh-i18n--envsubst.c.
//!
//! Copyright (C) 2010 Ævar Arnfjörð Bjarmason
//!
//! Substitution of environment variables in shell format strings:
//! Copyright (C) 2003-2007 Free Software Foundation, Inc.
//! Written by Bruno Haible <bruno@clisp.org>, 2003.
//!
//! Closing standard output and standard error:
//! Copyright (C) 1998-2007 Free Software Foundation, Inc.
//!
//! These parts are free software; you can redistribute them and/or modify them
//! under the terms of the GNU General Public License as published by the Free
//! Software Foundation; either version 2, or (at your option) any later
//! version. They are distributed WITHOUT ANY WARRANTY.

use crate::stdio;
use crate::trace2;
use crate::usage::errno;
use crate::wrapper::{close, getenv};

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    trace2::cmd_name("sh-i18n--envsubst");
    match argv.len() {
        1 => _ = error!("we won't substitute all variables on stdin for you"),
        // echo '$foo and $bar' | git sh-i18n--envsubst --variables '$foo and $bar'
        2 => {
            let mut variables_set = Vec::new();
            find_variables(&argv[1], |var| variables_set.push(var));
            variables_set.sort_unstable();
            subst_from_stdin(&variables_set);
        }
        // git sh-i18n--envsubst --variables '$foo and $bar'
        3 => {
            if argv[1] != b"--variables" {
                error!("first argument must be --variables when two are given");
            }
            find_variables(&argv[2], stdio::puts);
        }
        _ => _ = error!(raw "too many arguments"),
    }
    // Close standard error. All we can do at this point is to set an exit
    // status.
    i32::from(close(2) != 0 && errno() != libc::EBADF)
}

fn starts_name(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn continues_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Calls back each time a `$VARIABLE` or `${VARIABLE}` construct is seen,
/// where `VARIABLE` is a nonempty sequence of ASCII alphanumeric/underscore
/// characters, starting with an ASCII alphabetic/underscore character.
fn find_variables<'a>(mut string: &'a [u8], mut callback: impl FnMut(&'a [u8])) {
    while let Some(dollar) = string.iter().position(|&c| c == b'$') {
        string = &string[dollar + 1..];
        let brace = string.first() == Some(&b'{');
        if brace {
            string = &string[1..];
        }
        if string.first().is_some_and(|&c| starts_name(c)) {
            let len = string.iter().position(|&c| !continues_name(c)).unwrap_or(string.len());
            let (variable, rest) = string.split_at(len);
            string = rest;
            if brace {
                if string.first() != Some(&b'}') {
                    continue;
                }
                string = &string[1..];
            }
            callback(variable);
        }
    }
}

/// What `echo "$text" | envsubst "$format"` does with these values, as a whole.
pub fn substitute(format: &[u8], text: &[u8], values: &[(&str, &[u8])]) -> Vec<u8> {
    let mut variables = Vec::new();
    find_variables(format, |variable| variables.push(variable));
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(dollar) = rest.iter().position(|&c| c == b'$') {
        out.extend_from_slice(&rest[..dollar]);
        rest = &rest[dollar..];
        let brace = usize::from(rest.get(1) == Some(&b'{'));
        let name = &rest[1 + brace..];
        let len = name.iter().position(|&c| !continues_name(c)).unwrap_or(name.len());
        let name = &name[..len];
        let closed = brace == 0 || rest.get(2 + len) == Some(&b'}');
        if name.first().is_some_and(|&c| starts_name(c)) && closed && variables.contains(&name) {
            if let Some((_, value)) = values.iter().find(|(variable, _)| variable.as_bytes() == name) {
                out.extend_from_slice(value);
            }
            rest = &rest[1 + len + 2 * brace..];
        } else {
            out.push(b'$');
            rest = &rest[1..];
        }
    }
    out.extend_from_slice(rest);
    out
}

fn do_getc() -> Option<u8> {
    let mut stdin = stdio::stdin();
    let c = stdin.getc();
    if c.is_none() && stdin.error() {
        error!("error while reading standard input");
    }
    c
}

fn do_ungetc(c: Option<u8>) {
    if let Some(c) = c {
        stdio::stdin().ungetc(c);
    }
}

/// Copies stdin to stdout, performing substitutions.
fn subst_from_stdin(variables_set: &[&[u8]]) {
    let mut out = stdio::stdout();
    while let Some(c) = do_getc() {
        // Look for $VARIABLE or ${VARIABLE}.
        if c != b'$' {
            out.putc(c);
            continue;
        }
        let mut c = do_getc();
        let opening_brace = c == Some(b'{');
        if opening_brace {
            c = do_getc();
        }
        let Some(first) = c.filter(|&c| starts_name(c)) else {
            do_ungetc(c);
            out.write(if opening_brace { b"${" } else { b"$" });
            continue;
        };
        // Accumulate the VARIABLE in buffer.
        let mut buffer = vec![first];
        c = do_getc();
        while let Some(next) = c.filter(|&c| continues_name(c)) {
            buffer.push(next);
            c = do_getc();
        }
        let closing_brace = opening_brace && c == Some(b'}');
        if !closing_brace {
            do_ungetc(c);
        }
        // Test whether the variable shall be substituted.
        if opening_brace == closing_brace && variables_set.binary_search(&&buffer[..]).is_ok() {
            let name = std::str::from_utf8(&buffer).expect("the name is ASCII");
            if let Some(value) = getenv(name) {
                out.write(&value);
            }
        } else {
            // Perform no substitution at all. Since the buffered input
            // contains no other '$' than at the start, we can just output all
            // the buffered contents.
            out.write(if opening_brace { b"${" } else { b"$" });
            out.write(&buffer);
            if closing_brace {
                out.putc(b'}');
            }
        }
    }
}
