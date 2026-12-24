//! `git var`. Ported from builtin/var.c.
//
// Copyright (C) Eric Biederman, 2005

use crate::attr::{git_attr_global_file, git_attr_system_file, git_attr_system_is_enabled};
use crate::config::{git_config_system, git_global_config_paths, git_system_config, repo_config};
use crate::editor::{git_editor, git_sequence_editor};
use crate::environment::{comment_line_str, git_default_config};
use crate::ident::{IDENT_STRICT, git_author_info, git_committer_info, split_ident_line};
use crate::pager::git_pager;
use crate::parse_options::*;
use crate::path::normalize_path_in_place;
use crate::refs::repo_default_branch_name;
use crate::repository::{Repository, the_repository};
use crate::run_command::git_shell_path;
use crate::usage::b;
use crate::wrapper::gethostname;
use std::cell::Cell;

const USAGE: &[&str] = &["git var [-z] -l", "git var [-z] <variable>..."];

#[derive(Clone, Copy)]
enum IdentPart {
    Name,
    Mail,
    Date,
}

fn ident_part(ident: &[u8], part: IdentPart) -> Option<Vec<u8>> {
    let split = split_ident_line(ident)?;
    Some(match part {
        IdentPart::Name => split.name.to_vec(),
        IdentPart::Mail => split.mail.to_vec(),
        IdentPart::Date => match split.date {
            Some((date, tz)) => [date, b" ", tz].concat(),
            None => BUG!("split_ident_line() gave NULL date/tz???"),
        },
    })
}

fn normalized(file: &[u8]) -> Vec<u8> {
    let mut file = file.to_vec();
    normalize_path_in_place(&mut file);
    file
}

fn git_config_val_global() -> Vec<Vec<u8>> {
    let (user, xdg) = git_global_config_paths();
    [xdg, user].into_iter().flatten().filter(|path| !path.is_empty()).map(|path| normalized(&path)).collect()
}

enum Read {
    /// Takes flags for the identity.
    One(fn(u32) -> Option<Vec<u8>>),
    Many(fn() -> Vec<Vec<u8>>),
}

impl Read {
    fn values(&self, ident_flag: u32) -> Vec<Vec<u8>> {
        match self {
            Read::One(read) => read(ident_flag).into_iter().collect(),
            Read::Many(read) => read(),
        }
    }
}

static GIT_VARS: &[(&str, Read)] = &[
    ("GIT_COMMITTER_IDENT", Read::One(|flag| Some(git_committer_info(flag)))),
    ("GIT_COMMITTER_NAME", Read::One(|flag| ident_part(&git_committer_info(flag), IdentPart::Name))),
    ("GIT_COMMITTER_EMAIL", Read::One(|flag| ident_part(&git_committer_info(flag), IdentPart::Mail))),
    ("GIT_COMMITTER_DATE", Read::One(|flag| ident_part(&git_committer_info(flag), IdentPart::Date))),
    ("GIT_AUTHOR_IDENT", Read::One(|flag| Some(git_author_info(flag)))),
    ("GIT_AUTHOR_NAME", Read::One(|flag| ident_part(&git_author_info(flag), IdentPart::Name))),
    ("GIT_AUTHOR_EMAIL", Read::One(|flag| ident_part(&git_author_info(flag), IdentPart::Mail))),
    ("GIT_AUTHOR_DATE", Read::One(|flag| ident_part(&git_author_info(flag), IdentPart::Date))),
    ("GIT_EDITOR", Read::One(|_| git_editor())),
    ("GIT_SEQUENCE_EDITOR", Read::One(|_| git_sequence_editor())),
    ("GIT_PAGER", Read::One(|_| git_pager(the_repository(), true).or_else(|| Some(b"cat".to_vec())))),
    ("GIT_DEFAULT_BRANCH", Read::One(|_| Some(repo_default_branch_name(the_repository(), true)))),
    ("GIT_SHELL_PATH", Read::One(|_| Some(git_shell_path()))),
    ("GIT_ATTR_SYSTEM", Read::One(|_| git_attr_system_is_enabled().then(|| normalized(git_attr_system_file())))),
    ("GIT_ATTR_GLOBAL", Read::One(|_| git_attr_global_file().map(|file| normalized(&file)))),
    ("GIT_CONFIG_SYSTEM", Read::One(|_| git_config_system().then(|| normalized(&git_system_config())))),
    ("GIT_CONFIG_GLOBAL", Read::Many(git_config_val_global)),
    ("GIT_COMMENT_STRING", Read::One(|_| Some(comment_line_str()))),
    ("GIT_HOSTNAME", Read::One(|_| gethostname())),
];

pub fn cmd_var(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let (list, nul_term) = (Cell::new(false), Cell::new(false));
    let options =
        [opt_bool(b'l', "", &list, "list all variables"), opt_bool(b'z', "", &nul_term, "terminate entries with NUL")];
    let argc = parse_options(&mut args, prefix, &options, USAGE, PARSE_OPT_STOP_AT_NON_OPTION);
    let (delim, term) = if nul_term.get() { ('\n', '\0') } else { ('=', '\n') };

    if list.get() {
        if argc != 0 {
            usage_with_options(USAGE, &options);
        }
        repo_config(Some(r), &mut |var, value, kvi| {
            match value {
                Some(value) => printf!("{}{}{}{}", b(var), delim, b(value), term),
                None => printf!("{}{}", b(var), term),
            }
            git_default_config(var, value, kvi)
        });
        for (name, read) in GIT_VARS {
            for value in read.values(0) {
                printf!("{}{}{}{}", name, delim, b(&value), term);
            }
        }
        return 0;
    }

    if argc == 0 {
        usage_with_options(USAGE, &options);
    }
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));

    for arg in &args {
        let Some((name, read)) = GIT_VARS.iter().find(|(name, _)| name.as_bytes() == arg) else {
            usage_with_options(USAGE, &options);
        };
        let values = read.values(IDENT_STRICT);
        if argc == 1 && values.is_empty() {
            return 1;
        }
        for value in values {
            if argc == 1 {
                printf!("{}{}", b(&value), term);
            } else {
                printf!("{}{}{}{}", name, delim, b(&value), term);
            }
        }
    }
    0
}
