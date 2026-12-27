//! Translated messages of the programs that are shell scripts in upstream.
//! Ported from git-sh-i18n.sh, together with what gettext.sh of GNU gettext
//! does for it.
//!
//! Copyright (c) 2010 Ævar Arnfjörð Bjarmason
//!
//! The scripts are only translated where the shell finds gettext.sh or another
//! gettext(1). That is decided at run time here as well, so that the texts have
//! to be those of the scripts, with `$variables`.

use crate::exec_cmd::system_path;
use crate::gettext::{gettext, setup_gettext_in};
use crate::run_command::exists_in_path;
use crate::sh_i18n_envsubst::substitute;
use crate::wrapper::{getcwd, getenv, setenv, stat, unsetenv};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// `GIT_INTERNAL_GETTEXT_SH_SCHEME`
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scheme {
    /// GNU libintl's gettext.sh
    Gnu,
    /// There is a gettext(1), but no gettext.sh. It is likely to be one that is
    /// not of GNU libintl, as on Solaris.
    WithoutEvalGettext,
    Fallthrough,
}

/// Set once by [`sh_i18n`].
static SCHEME: OnceLock<Scheme> = OnceLock::new();

/// `$(gettext "$arg" 2>&1)`, or without the errors.
fn run_gettext(arg: &str, errors: bool) -> Vec<u8> {
    // Not a ChildProcess: that would show up in the traces.
    let output = Command::new("gettext").arg(arg).stdin(Stdio::inherit()).stderr(Stdio::piped()).output();
    let Ok(output) = output else { return Vec::new() };
    let mut text = output.stdout;
    if errors {
        text.extend_from_slice(&output.stderr);
    } else {
        crate::stdio::eprint_fmt(format_args!("{}", crate::usage::b(&output.stderr)));
    }
    text
}

fn find_scheme() -> Scheme {
    if getenv("GIT_INTERNAL_GETTEXT_TEST_FALLBACKS").is_some_and(|v| !v.is_empty()) {
        // no probing necessary
        Scheme::Fallthrough
    } else if exists_in_path(b"gettext.sh") {
        Scheme::Gnu
    } else if exists_in_path(b"gettext") && run_gettext("-h", true).trim_ascii_end() == b"-h" {
        Scheme::WithoutEvalGettext
    } else {
        Scheme::Fallthrough
    }
}

/// What a shell and the first lines of git-sh-setup and git-sh-i18n change in
/// the environment, which hooks and filters see.
pub fn sh_i18n() {
    let place = |path: &[u8]| stat(path).map(|st| (st.st_dev, st.st_ino));
    if !getenv("PWD").is_some_and(|pwd| pwd.starts_with(b"/") && place(&pwd) == place(b".")) {
        if let Some(cwd) = getcwd() {
            setenv("PWD", &cwd);
        }
    }
    unsetenv("CDPATH");
    setenv("TEXTDOMAIN", b"git");
    let podir = getenv("GIT_TEXTDOMAINDIR").filter(|dir| !dir.is_empty());
    let podir = podir.unwrap_or_else(|| system_path(b"share/locale"));
    setenv("TEXTDOMAINDIR", &podir);
    let scheme = *SCHEME.get_or_init(find_scheme);
    let name: &[u8] = match scheme {
        Scheme::Gnu => b"gnu",
        Scheme::WithoutEvalGettext => b"gettext_without_eval_gettext",
        Scheme::Fallthrough => b"fallthrough",
    };
    setenv("GIT_INTERNAL_GETTEXT_SH_SCHEME", name);
    if scheme == Scheme::Gnu {
        // Without effect after git_setup_gettext(), except that an empty
        // GIT_TEXTDOMAINDIR only counts there.
        setup_gettext_in(podir);
    }
}

/// `gettext`: the translation of a text of a script, or the text itself.
pub fn sh_gettext(text: &str) -> Vec<u8> {
    match SCHEME.get() {
        Some(Scheme::Gnu) => gettext(text.as_bytes()).into_owned(),
        Some(Scheme::WithoutEvalGettext) => run_gettext(text, false),
        _ => text.as_bytes().to_vec(),
    }
}

/// `eval_gettext`: the same, with the values of the variables that the text has.
pub fn eval_gettext(text: &str, variables: &[(&str, &[u8])]) -> Vec<u8> {
    substitute(text.as_bytes(), &sh_gettext(text), variables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_variables_of_the_message_are_replaced() {
        let values: &[(&str, &[u8])] = &[("a", b"$b"), ("b", b"2")];
        assert_eq!(eval_gettext("x $a ${b}.", values), b"x $b 2.");
        let check = |text: &str| String::from_utf8(substitute(b"$a", text.as_bytes(), values)).unwrap();
        assert_eq!(check("$b $a ${a} ${a $ab $ ${} $$a"), "$b $b $b ${a $ab $ ${} $$b");
    }
}
