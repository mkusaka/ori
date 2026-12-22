//! Command listings. Ported from the parts of help.c that only need
//! command-list.txt.
//!
//! The functions that scan `$PATH`, read the config, or list refs are not
//! ported; the ones here take such data as arguments.

use crate::command_list::*;
use crate::parse_options::utf8_strwidth;
use crate::parse_options::{opt_bool, parse_options};
use crate::run_command::git_shell_path;
use crate::stdio::puts;
use crate::string_list::StringList;
use crate::usage::b;
use crate::version::{GIT_BUILT_FROM_COMMIT, GIT_VERSION};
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
        let pad = longest.saturating_sub(utf8_strwidth(cmd.name));
        printf!("   {}   {:pad$}{}\n", b(cmd.name), "", b(cmd.help));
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
        puts(desc);
        print_command_list(&cmds, *category, longest);
    }
    longest
}

pub fn list_common_cmds_help() {
    puts("These are common Git commands used in various situations:");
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
    puts("See 'git help <command>' to read about a specific subcommand");
    puts("");
    let mut longest = print_cmd_by_category(MAIN_CATEGORIES);

    if let Some(others) = external_commands.map(|f| f()).filter(|l| !l.is_empty()) {
        puts("\nExternal commands");
        for name in others.strings() {
            printf!("   {}\n", b(name));
        }
    }
    if let Some(mut list) = aliases.map(|f| f()).filter(|l| !l.is_empty()) {
        list.sort();
        puts("\nCommand aliases");
        for name in list.strings() {
            longest = longest.max(utf8_strwidth(name));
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

/// `list_all_main_cmds()`
pub fn list_all_main_cmds(_list: &mut StringList) {
    die!("not ported: listing the programs in the exec path");
}

/// `list_all_other_cmds()`
pub fn list_all_other_cmds(_list: &mut StringList) {
    die!("not ported: listing the programs in the path");
}

/// `help_unknown_cmd()`: exits, or returns the command to run instead.
pub fn help_unknown_cmd(cmd: &[u8]) -> Vec<u8> {
    die!("not ported: looking for commands similar to '{}'", b(cmd));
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
