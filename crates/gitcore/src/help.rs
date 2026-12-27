//! Command listings and suggestions for unknown names. Ported from help.c.

use crate::column::{COL_ENABLE_MASK, COL_ENABLED, ColumnOptions, git_column_config, print_columns};
use crate::command_list::*;
use crate::config::{git_config_int, parse_config_key, read_early_config, repo_config};
use crate::dir::read_dir;
use crate::exec_cmd::git_exec_path;
use crate::gettext::{Translated, gettext, translated};
use crate::levenshtein::levenshtein;
use crate::pager::term_columns;
use crate::parse::git_parse_maybe_bool_text;
use crate::parse_options::{opt_bool, parse_options};
use crate::prompt::{PROMPT_ECHO, git_prompt};
use crate::refs::get_main_ref_store;
use crate::repository::the_repository;
use crate::run_command::git_shell_path;
use crate::run_command::is_executable;
use crate::stdio::{self, puts};
use crate::string_list::StringList;
use crate::usage::b;
use crate::utf8::utf8_strwidth;
use crate::version::{GIT_BUILT_FROM_COMMIT, GIT_VERSION, LIBCURL_VERSION};
use crate::wrapper::{getenv, sleep_millisec};
use std::cell::Cell;

const COMMON_CATEGORIES: &[(u32, &str)] = &[
    (CAT_INIT, "start a working area (see also: git help tutorial)"),
    (CAT_WORKTREE, "work on the current change (see also: git help everyday)"),
    (CAT_INFO, "examine the history and state (see also: git help revisions)"),
    (CAT_HISTORY, "grow, mark and tweak your common history"),
    (CAT_REMOTE, "collaborate (see also: git help workflows)"),
];

const MAIN_CATEGORIES: &[(u32, &str)] = &[
    (CAT_MAINPORCELAIN, "Main Porcelain Commands"),
    (CAT_ANCILLARYMANIPULATORS, "Ancillary Commands / Manipulators"),
    (CAT_ANCILLARYINTERROGATORS, "Ancillary Commands / Interrogators"),
    (CAT_FOREIGNSCMINTERFACE, "Interacting with Others"),
    (CAT_PLUMBINGMANIPULATORS, "Low-level Commands / Manipulators"),
    (CAT_PLUMBINGINTERROGATORS, "Low-level Commands / Interrogators"),
    (CAT_SYNCHINGREPOSITORIES, "Low-level Commands / Syncing Repositories"),
    (CAT_PUREHELPERS, "Low-level Commands / Internal Helpers"),
    (CAT_USERINTERFACES, "User-facing repository, command and file interfaces"),
    (CAT_DEVELOPERINTERFACES, "Developer-facing file formats, protocols and other interfaces"),
];

/// The categories whose commands `git help` lists.
pub const COMMON_MASK: u32 = CAT_INIT | CAT_WORKTREE | CAT_INFO | CAT_HISTORY | CAT_REMOTE;

fn drop_prefix(name: &[u8], category: u32) -> &[u8] {
    let prefix: &[u8] = match category {
        CAT_GUIDE | CAT_USERINTERFACES | CAT_DEVELOPERINTERFACES => b"git",
        _ => b"git-",
    };
    name.strip_prefix(prefix).unwrap_or(name)
}

/// `extract_cmds()`: the commands in any category of `mask`, without prefix.
pub fn extract_cmds(mask: u32) -> Vec<CmdnameHelp<'static>> {
    COMMAND_LIST
        .iter()
        .filter(|cmd| cmd.category & mask != 0)
        .map(|cmd| CmdnameHelp { name: drop_prefix(cmd.name, cmd.category), ..*cmd })
        .collect()
}

fn print_command_list(cmds: &[CmdnameHelp<'_>], mask: u32, longest: usize) {
    for cmd in cmds.iter().filter(|cmd| cmd.category & mask != 0) {
        let pad = longest.saturating_sub(utf8_strwidth(cmd.name) as usize);
        printf!("   {}   {:pad$}{}\n", b(cmd.name), "", b(&gettext(cmd.help)));
    }
}

/// Returns the length of the longest name.
fn print_cmd_by_category(catdesc: &[(u32, &str)]) -> usize {
    let mut cmds = extract_cmds(catdesc.iter().fold(0, |mask, (category, _)| mask | category));
    let longest = cmds.iter().map(|cmd| cmd.name.len()).max().unwrap_or(0);
    cmds.sort_by_key(|cmd| cmd.name);
    for (i, (category, desc)) in catdesc.iter().enumerate() {
        if i > 0 {
            puts("");
        }
        puts(translated(desc));
        print_command_list(&cmds, *category, longest);
    }
    longest
}

pub fn list_common_cmds_help() {
    puts(tr!("These are common Git commands used in various situations:"));
    puts("");
    print_cmd_by_category(COMMON_CATEGORIES);
}

fn list_one_category(category: u32, desc: &str) {
    print_cmd_by_category(&[(category, desc)]);
    puts("");
}

pub fn list_guides_help() {
    list_one_category(CAT_GUIDE, "The Git concept guides are:");
}

pub fn list_user_interfaces_help() {
    list_one_category(CAT_USERINTERFACES, "User-facing repository, command and file interfaces:");
}

pub fn list_developer_interfaces_help() {
    list_one_category(CAT_DEVELOPERINTERFACES, "File formats, protocols and other developer interfaces:");
}

/// `list_all_cmds_help()`. The closures supply `list_all_other_cmds()` and
/// `list_aliases()`, and are only given when that section is wanted. They run
/// after the main categories were printed.
pub fn list_all_cmds_help(
    external_commands: Option<impl FnOnce() -> StringList>,
    aliases: Option<impl FnOnce() -> StringList<Vec<u8>>>,
) {
    puts(tr!("See 'git help <command>' to read about a specific subcommand"));
    puts("");
    let mut longest = print_cmd_by_category(MAIN_CATEGORIES);

    if let Some(others) = external_commands.map(|f| f()).filter(|l| !l.is_empty()) {
        puts("");
        puts(tr!("External commands"));
        for name in others.strings() {
            printf!("   {}\n", b(name));
        }
    }
    if let Some(mut list) = aliases.map(|f| f()).filter(|l| !l.is_empty()) {
        list.sort();
        puts("");
        puts(tr!("Command aliases"));
        for name in list.strings() {
            longest = longest.max(utf8_strwidth(name) as usize);
        }
        let cmds: Vec<CmdnameHelp<'_>> = list
            .iter()
            .map(|i| CmdnameHelp { name: &i.string, help: i.util.as_deref().unwrap_or(b""), category: 1 })
            .collect();
        print_command_list(&cmds, 1, longest);
    }
}

pub fn list_cmds_by_category(list: &mut StringList, cat: &[u8]) {
    let Some(i) = CATEGORY_NAMES.iter().position(|name| name.as_bytes() == cat) else {
        die!("unsupported command listing type '{}'", b(cat));
    };
    for cmd in COMMAND_LIST.iter().filter(|cmd| cmd.category & (1 << i) != 0) {
        list.append(drop_prefix(cmd.name, cmd.category));
    }
}

/// `list_cmds_by_config()`; `cmd_list` is the value of completion.commands.
pub fn list_cmds_by_config(list: &mut StringList, cmd_list: Option<&[u8]>) {
    let Some(mut rest) = cmd_list else {
        return;
    };
    list.sort_u();
    while !rest.is_empty() {
        let end = rest.iter().position(|&c| c == b' ').unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        match word.strip_prefix(b"-") {
            Some(name) => {
                list.remove(name);
            }
            None => {
                list.insert(word);
            }
        }
        rest = &tail[tail.iter().take_while(|&&c| c == b' ').count()..];
    }
}

/// `struct cmdname`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cmdname {
    /// Also used as a similarity index.
    pub len: usize,
    pub name: Vec<u8>,
}

/// `struct cmdnames`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cmdnames {
    pub names: Vec<Cmdname>,
}

impl Cmdnames {
    /// `add_cmdname()`.
    pub fn add(&mut self, name: &[u8]) {
        self.names.push(Cmdname { len: name.len(), name: name.to_vec() });
    }

    /// `QSORT(..., cmdname_compare)` followed by `uniq()`.
    pub fn sort_u(&mut self) {
        self.names.sort_by(|a, b| a.name.cmp(&b.name));
        self.names.dedup_by(|a, b| a.name == b.name);
    }

    /// `exclude_cmds()`: both lists must be sorted.
    pub fn exclude(&mut self, excludes: &Cmdnames) {
        let mut ei = excludes.names.iter().peekable();
        self.names.retain(|cmd| {
            while ei.next_if(|e| e.name < cmd.name).is_some() {}
            ei.next_if(|e| e.name == cmd.name).is_none()
        });
    }

    /// `is_in_cmdlist()`.
    pub fn contains(&self, name: &[u8]) -> bool {
        self.names.iter().any(|c| c.name == name)
    }
}

fn pretty_print_cmdnames(cmds: &Cmdnames, colopts: u32) {
    let list: Vec<&[u8]> = cmds.names.iter().map(|c| &c.name[..]).collect();
    // always enable column display, we only consult column.* about layout
    // strategy and stuff
    let colopts = (colopts & !COL_ENABLE_MASK) | COL_ENABLED;
    let copts = ColumnOptions { indent: Some(b"  ".to_vec()), padding: 2, ..ColumnOptions::default() };
    print_columns(&list, colopts, Some(&copts), term_columns);
}

fn list_commands_in_dir(cmds: &mut Cmdnames, path: &[u8], prefix: &[u8]) {
    for de in read_dir(path).into_iter().flatten() {
        let Some(ent) = de.name.strip_prefix(prefix) else { continue };
        if is_executable(&[path, b"/", &de.name].concat()) {
            cmds.add(ent.strip_suffix(b".exe").unwrap_or(ent));
        }
    }
}

/// `load_command_list()`: returns the commands that are built in or in the exec
/// path, and the others in `$PATH`.
pub fn load_command_list(prefix: &[u8]) -> (Cmdnames, Cmdnames) {
    let (mut main_cmds, mut other_cmds) = (Cmdnames::default(), Cmdnames::default());
    let exec_path = git_exec_path();
    crate::git::load_builtin_commands(prefix, &mut main_cmds);
    list_commands_in_dir(&mut main_cmds, &exec_path, prefix);
    main_cmds.sort_u();
    if let Some(env_path) = getenv("PATH") {
        for path in env_path.split(|&c| c == b':').filter(|path| *path != exec_path) {
            list_commands_in_dir(&mut other_cmds, path, prefix);
        }
        other_cmds.sort_u();
    }
    other_cmds.exclude(&main_cmds);
    (main_cmds, other_cmds)
}

pub fn list_commands(main_cmds: &Cmdnames, other_cmds: &Cmdnames) {
    let mut colopts = 0;
    repo_config(Some(the_repository()), &mut |var, value, _| {
        git_column_config(var, value, Some(b"help"), &mut colopts)
    });
    if !main_cmds.names.is_empty() {
        printf!("{}\n\n", tr!("available git commands in '{}'", b(&git_exec_path())));
        pretty_print_cmdnames(main_cmds, colopts);
        puts("");
    }
    if !other_cmds.names.is_empty() {
        puts(tr!("git commands available from elsewhere on your $PATH"));
        puts("");
        pretty_print_cmdnames(other_cmds, colopts);
        puts("");
    }
}

pub fn list_all_main_cmds(list: &mut StringList) {
    for cmd in load_command_list(b"git-").0.names {
        list.append(cmd.name);
    }
}

pub fn list_all_other_cmds(list: &mut StringList) {
    for cmd in load_command_list(b"git-").1.names {
        list.append(cmd.name);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Autocorrect {
    Show,
    Prompt,
    Never,
    Immediately,
    /// Tenths of a second to wait.
    Delay(i32),
}

fn parse_autocorrect(value: Option<&[u8]>) -> Option<Autocorrect> {
    match (git_parse_maybe_bool_text(value), value) {
        (Some(true), _) | (_, Some(b"immediate")) => Some(Autocorrect::Immediately),
        (Some(false), _) | (_, Some(b"show")) => Some(Autocorrect::Show),
        (_, Some(b"prompt")) => Some(Autocorrect::Prompt),
        (_, Some(b"never")) => Some(Autocorrect::Never),
        _ => None, // other random text
    }
}

/// An empirically derived magic number
const SIMILARITY_FLOOR: usize = 7;

/// `help_unknown_cmd()`: exits, or returns the command to run instead.
pub fn help_unknown_cmd(cmd: &[u8]) -> Vec<u8> {
    // Without a setting nothing is corrected, but similar commands are shown.
    let mut autocorrect = Autocorrect::Show;
    let mut aliases = Cmdnames::default();
    read_early_config(Some(the_repository()), &mut |var, value, kvi| {
        if var == b"help.autocorrect" {
            autocorrect = parse_autocorrect(value).unwrap_or_else(|| match git_config_int(var, value, kvi) {
                v if v < 0 || v == 1 => Autocorrect::Immediately,
                0 => Autocorrect::Show,
                v => Autocorrect::Delay(v),
            });
        }
        // Also use aliases for command lookup
        match parse_config_key(var, b"alias") {
            // [alias "name"] command = value
            Some((Some(subsection), b"command")) => aliases.add(subsection),
            Some((Some(_), _)) => aliases.add(&var[b"alias.".len()..]),
            // alias.name = value
            Some((None, key)) => aliases.add(key),
            None => {}
        }
        0
    });

    // Disable autocorrection prompt in a non-interactive session
    // SAFETY: isatty only inspects the descriptor.
    let interactive = unsafe { libc::isatty(0) != 0 && libc::isatty(2) != 0 };
    if autocorrect == Autocorrect::Prompt && !interactive {
        autocorrect = Autocorrect::Never;
    }
    let not_a_command = || eprintf!("{}\n", tr!("git: '{}' is not a git command. See 'git --help'.", b(cmd)));
    if autocorrect == Autocorrect::Never {
        not_a_command();
        stdio::exit(1);
    }

    let (mut main_cmds, mut other_cmds) = load_command_list(b"git-");
    main_cmds.names.append(&mut aliases.names);
    main_cmds.names.append(&mut other_cmds.names);
    main_cmds.sort_u();

    let common_cmds = extract_cmds(COMMON_MASK);
    let mut common = common_cmds.iter().peekable();
    // This abuses `len` for levenshtein distance
    for candidate in &mut main_cmds.names {
        let name = &candidate.name[..];
        // An exact match means we have the command, but for some reason
        // exec'ing it gave us ENOENT; probably it's a bad interpreter in the
        // #! line.
        if name == cmd {
            die!(
                "'{}' appears to be a git command, but we were not\nable to execute it. Maybe git-{} is broken?",
                b(cmd),
                b(cmd)
            );
        }
        // Does the candidate appear in the list of common commands?
        while common.next_if(|c| c.name < name).is_some() {}
        candidate.len = if common.next_if(|c| c.name == name).is_some() && name.starts_with(cmd) {
            0 // Give prefix match a very good score
        } else {
            (levenshtein(cmd, name, 0, 2, 1, 3) + 1) as usize
        };
    }
    let names = &mut main_cmds.names;
    names.sort_by(|a, b| (a.len, &a.name).cmp(&(b.len, &b.name)));
    if names.is_empty() {
        die!("Uh oh. Your system reports no Git commands at all.");
    }

    // skip and count prefix matches
    let mut n = names.iter().take_while(|c| c.len == 0).count();
    let best_similarity = match names.get(n) {
        // prefix matches with everything? that is too ambiguous
        None => SIMILARITY_FLOOR + 1,
        Some(first) => {
            // count all the most similar ones
            n += names[n..].iter().take_while(|c| c.len == first.len).count();
            first.len
        }
    };
    let similar_enough = best_similarity < SIMILARITY_FLOOR;
    if autocorrect != Autocorrect::Show && n == 1 && similar_enough {
        let assumed = names.swap_remove(0).name;
        eprintf!("{}\n", tr!("WARNING: You called a Git command named '{}', which does not exist.", b(cmd)));
        match autocorrect {
            Autocorrect::Prompt => {
                let answer = git_prompt(&xstrfmt!(_("Run '{}' instead [y/N]? "), b(&assumed)), PROMPT_ECHO);
                if !matches!(answer.first(), Some(b'y' | b'Y')) {
                    stdio::exit(1);
                }
            }
            Autocorrect::Delay(tenths) => {
                let seconds = f64::from(tenths as f32) / 10.0;
                eprintf!(
                    "{}\n",
                    tr!("Continuing in {:.1} seconds, assuming that you meant '{}'.", seconds, b(&assumed))
                );
                sleep_millisec(tenths.wrapping_mul(100));
            }
            _ => eprintf!("{}\n", tr!("Continuing under the assumption that you meant '{}'.", b(&assumed))),
        }
        return assumed;
    }

    not_a_command();
    if similar_enough {
        eprintf!("{}\n", trn!(n as u64, "\nThe most similar command is", "\nThe most similar commands are"));
        for c in &names[..n] {
            eprintf!("\t{}\n", b(&c.name));
        }
    }
    stdio::exit(1)
}

/// `help_unknown_ref()`: reports `error` about a reference, with suggestions.
pub fn help_unknown_ref(name: &[u8], cmd: &str, error: Translated) -> ! {
    let refs = get_main_ref_store(the_repository());
    let mut suggested = Vec::new();
    refs.for_each_ref(&mut |r| {
        // A remote branch of the same name is deemed similar
        if r.name.starts_with(b"refs/remotes/") && r.name.rsplit(|&c| c == b'/').next() == Some(name) {
            suggested.push(refs.shorten_unambiguous_ref(r.name, true));
        }
        0
    });
    eprintf!("{}\n", tr!("{}: {} - {}", cmd, b(name), error));
    if !suggested.is_empty() {
        eprintf!("{}\n", trn!(suggested.len() as u64, "\nDid you mean this?", "\nDid you mean one of these?"));
        for s in &suggested {
            eprintf!("\t{}\n", b(s));
        }
    }
    stdio::exit(1)
}

/// `get_version_info()`. The format of this string should be kept stable for
/// compatibility with external projects that rely on the output of "git version".
pub fn get_version_info(buf: &mut Vec<u8>, show_build_options: bool) {
    // Always show the version, even if other options are given.
    addf!(*buf, "git version {}\n", GIT_VERSION);
    if !show_build_options {
        return;
    }
    let cpu = if cfg!(all(target_os = "macos", target_arch = "aarch64")) { "arm64" } else { std::env::consts::ARCH };
    addf!(*buf, "cpu: {}\n", cpu);
    if GIT_BUILT_FROM_COMMIT.is_empty() {
        addf!(*buf, "no commit associated with this build\n");
    } else {
        addf!(*buf, "built from commit: {}\n", GIT_BUILT_FROM_COMMIT);
    }
    addf!(*buf, "sizeof-long: {}\n", size_of::<libc::c_long>());
    addf!(*buf, "sizeof-size_t: {}\n", size_of::<usize>());
    addf!(*buf, "shell-path: {}\n", b(&git_shell_path()));
    addf!(*buf, "rust: enabled\n");
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        addf!(*buf, "feature: fsmonitor--daemon\n");
    }
    addf!(*buf, "gettext: enabled\n");
    if let Some(version) = LIBCURL_VERSION {
        addf!(*buf, "libcurl: {}\n", version);
    }
    addf!(*buf, "zlib: {}\n", crate::git_zlib::version());
    addf!(*buf, "SHA-1: SHA1_DC\nSHA-256: RUST\n");
    addf!(*buf, "default-ref-storage-format: files\ndefault-hash: sha1\n");
}

pub fn cmd_version(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static crate::repository::Repository>,
) -> i32 {
    let build_options = Cell::new(false);
    let options = [opt_bool(0, "build-options", &build_options, "also print build options")];
    parse_options(&mut args, prefix, &options, &["git version [--build-options]"], 0);
    let mut buf = Vec::new();
    get_version_info(&mut buf, build_options.get());
    crate::stdio::stdout().write(&buf);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Cmdnames {
        let mut c = Cmdnames::default();
        list.iter().for_each(|n| c.add(n.as_bytes()));
        c
    }

    #[test]
    fn cmdnames_sets() {
        let mut c = names(&["c", "a", "b", "a"]);
        c.sort_u();
        assert_eq!(c, names(&["a", "b", "c"]));
        c.exclude(&names(&["", "b", "d"]));
        assert_eq!(c, names(&["a", "c"]));
        assert!(c.contains(b"c") && !c.contains(b"b"));
    }

    #[test]
    fn config_edits_the_command_list() {
        let mut list = StringList::new();
        ["push", "add", "add", "log"].iter().for_each(|n| {
            list.append(*n);
        });
        list_cmds_by_config(&mut list, Some(b"-log  bisect -none"));
        assert_eq!(list.strings().collect::<Vec<_>>(), [&b"add"[..], b"bisect", b"push"]);
    }

    #[test]
    fn prefixes_depend_on_the_category() {
        assert!(extract_cmds(CAT_MAINPORCELAIN).iter().any(|c| c.name == b"add"));
        assert!(extract_cmds(CAT_GUIDE).iter().any(|c| c.name == b"tutorial"));
        assert!(extract_cmds(CAT_USERINTERFACES).iter().any(|c| c.name == b"attributes"));
    }
}
