//! Ported from builtin/help.c.

use crate::advice;
use crate::alias::{alias_lookup, list_aliases, split_cmdline};
use crate::builtin::branch::COLOR_BRANCH_SLOTS;
use crate::builtin::commit::COLOR_STATUS_SLOTS;
use crate::config::{KeyValueInfo, config_error_nonbool, parse_config_key, repo_config};
use crate::config_list::CONFIG_NAME_LIST;
use crate::cstdlib::atoi;
use crate::diff::COLOR_DIFF_SLOTS;
use crate::environment::git_default_config;
use crate::exec_cmd::{execv_git_cmd, system_path};
use crate::fsck::list_config_fsck_msg_ids;
use crate::gettext::translated;
use crate::git::{GIT_MORE_INFO_STRING, GIT_USAGE_STRING, is_builtin};
use crate::grep::color_grep_slots;
use crate::help::{
    help_unknown_cmd, list_all_cmds_help, list_all_other_cmds, list_commands, list_common_cmds_help,
    list_developer_interfaces_help, list_guides_help, list_user_interfaces_help, load_command_list,
};
use crate::log_tree::COLOR_DECORATE_SLOTS;
use crate::pager::setup_pager;
use crate::parse_options::{
    Opt, PARSE_OPT_HIDDEN, opt_bool, opt_cmdmode, opt_hidden_bool, opt_set_int, parse_options, usage_msg_opt,
};
use crate::parse_options_cb::opt_verbose;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, SHELL_PATH, finish_command, start_command};
use crate::setup::setup_git_directory_gently;
use crate::sideband::config_color_sideband_slots;
use crate::stdio::{self, puts};
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::b;
use crate::wrapper::{close, cstr, getenv, s_isreg, setenv, stat};
use std::cell::Cell;

const GIT_MAN_PATH: &[u8] = b"share/man";
const GIT_INFO_PATH: &[u8] = b"share/info";
const GIT_HTML_PATH: &[u8] = b"share/doc/git-doc";

/// `color_interactive_slots` of builtin/clean.c.
const COLOR_INTERACTIVE_SLOTS: [&str; 6] = ["error", "header", "help", "plain", "prompt", "reset"];

// `enum help_format`; an integer because the options can be negated.
const HELP_FORMAT_NONE: i32 = 0;
const HELP_FORMAT_MAN: i32 = 1;
const HELP_FORMAT_INFO: i32 = 2;
const HELP_FORMAT_WEB: i32 = 3;

#[derive(Clone, Copy)]
enum ShowConfigType {
    Human,
    Vars,
    Sections,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelpAction {
    None,
    All,
    Guides,
    Config,
    UserInterfaces,
    DeveloperInterfaces,
    ConfigForCompletion,
    ConfigSectionsForCompletion,
    AliasesForCompletion,
}

const BUILTIN_HELP_USAGE: [&str; 6] = [
    "git help [-a|--all] [--[no-]verbose] [--[no-]external-commands] [--[no-]aliases]",
    "git help [[-i|--info] [-m|--man] [-w|--web]] [<command>|<doc>]",
    "git help [-g|--guides]",
    "git help [-c|--config]",
    "git help [--user-interfaces]",
    "git help [--developer-interfaces]",
];

/// `slot_expansions`: replaces the variable `<prefix>.<placeholder>` by its
/// known names. Returns false if `var` is no such variable.
fn expand_slots(list: &mut StringList, var: &str) -> bool {
    fn add<'a>(list: &mut StringList, prefix: &str, slots: impl IntoIterator<Item = &'a str>) {
        for slot in slots {
            list.append(format!("{prefix}.{slot}"));
        }
    }
    match var {
        "advice.*" => add(list, "advice", advice::KEYS),
        "color.branch.<slot>" => add(list, "color.branch", COLOR_BRANCH_SLOTS.into_iter().flatten()),
        "color.decorate.<slot>" => add(list, "color.decorate", COLOR_DECORATE_SLOTS.into_iter().flatten()),
        "color.diff.<slot>" => add(list, "color.diff", COLOR_DIFF_SLOTS.into_iter().flatten().chain(["plain"])),
        "color.grep.<slot>" => add(list, "color.grep", color_grep_slots()),
        "color.interactive.<slot>" => add(list, "color.interactive", COLOR_INTERACTIVE_SLOTS),
        "color.remote.<slot>" => add(list, "color.remote", config_color_sideband_slots()),
        "color.status.<slot>" => add(list, "color.status", COLOR_STATUS_SLOTS.into_iter().flatten().chain(["added"])),
        "fsck.<msg-id>" => list_config_fsck_msg_ids(list, "fsck"),
        "receive.fsck.<msg-id>" => list_config_fsck_msg_ids(list, "receive.fsck"),
        _ => return false,
    }
    true
}

fn list_config_help(type_: ShowConfigType) {
    let mut keys = StringList::default();
    for var in CONFIG_NAME_LIST {
        if !expand_slots(&mut keys, var) {
            keys.append(var);
        }
    }

    let mut keys_uniq: StringList = StringList::default();
    for key in keys.strings() {
        let dot = key.iter().position(|&c| c == b'.');
        let wildcard = key.iter().position(|c| b"*<".contains(c));
        let cut = match type_ {
            ShowConfigType::Human => None,
            ShowConfigType::Sections => dot.or(wildcard),
            ShowConfigType::Vars => wildcard,
        };
        keys_uniq.append(&key[..cut.unwrap_or(key.len())]);
    }
    keys_uniq.sort_u();
    for key in keys_uniq.strings() {
        puts(key);
    }
}

fn parse_help_format(format: &[u8]) -> i32 {
    match format {
        b"man" => HELP_FORMAT_MAN,
        b"info" => HELP_FORMAT_INFO,
        b"web" | b"html" => HELP_FORMAT_WEB,
        // Please update _repo_config() in git-completion.bash when you add
        // new help formats.
        _ => die!("unrecognized help format '{}'", b(format)),
    }
}

/// `execlp()`: only returns on failure, with `errno` set.
fn execlp(path: &[u8], argv: &[&[u8]]) {
    let path = cstr(path);
    let args: Vec<_> = argv.iter().map(|a| cstr(a)).collect();
    let mut ptrs: Vec<_> = args.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    stdio::flush_stdout();
    // SAFETY: NUL-terminated strings in a null-terminated array.
    unsafe { libc::execvp(path.as_ptr(), ptrs.as_ptr()) };
}

fn check_emacsclient_version() -> bool {
    // emacsclient prints its version number on stderr
    let mut ec_process = ChildProcess { err: -1, stdout_to_stderr: true, ..ChildProcess::default() };
    ec_process.args(["emacsclient", "--version"]);
    if start_command(&mut ec_process) != 0 {
        error!("Failed to start emacsclient.");
        return false;
    }
    let mut buffer = Vec::new();
    strbuf::read(&mut buffer, ec_process.err, 20);
    close(ec_process.err);

    // Don't bother checking return value, because "emacsclient --version"
    // seems to always exits with code 1.
    finish_command(&mut ec_process);

    let Some(version) = buffer.strip_prefix(b"emacsclient") else {
        error!("Failed to parse emacsclient version.");
        return false;
    };
    let version = atoi(version);
    if version < 22 {
        error!("emacsclient version '{version}' too old (< 22).");
        return false;
    }
    true
}

fn exec_woman_emacs(path: Option<&[u8]>, page: &[u8]) {
    if check_emacsclient_version() {
        // This works only with emacsclient version >= 22.
        let path = path.unwrap_or(b"emacsclient");
        execlp(path, &[b"emacsclient", b"-e", &[b"(woman \"", page, b"\")"].concat()]);
        warning_errno!("failed to exec '{}'", b(path));
    }
}

fn exec_man_konqueror(path: Option<&[u8]>, page: &[u8]) {
    if getenv("DISPLAY").is_none_or(|d| d.is_empty()) {
        return;
    }
    // It's simpler to launch konqueror using kfmclient.
    let path = match path {
        None => b"kfmclient".to_vec(),
        Some(path) => match path.strip_suffix(b"/konqueror") {
            Some(dir) => [dir, b"/kfmclient"].concat(),
            None => path.to_vec(),
        },
    };
    let filename = path.rsplit(|&c| c == b'/').next().unwrap_or(&path);
    execlp(&path, &[filename, b"newTab", &[b"man:", page, b"(1)"].concat()]);
    warning_errno!("failed to exec '{}'", b(&path));
}

fn exec_man_man(path: Option<&[u8]>, page: &[u8]) {
    let path = path.unwrap_or(b"man");
    execlp(path, &[b"man", page]);
    warning_errno!("failed to exec '{}'", b(path));
}

fn exec_man_cmd(cmd: &[u8], page: &[u8]) {
    execlp(SHELL_PATH, &[SHELL_PATH, b"-c", &[cmd, b" ", page].concat()]);
    warning!("failed to exec '{}'", b(cmd));
}

/// As upstream compares no more than the length of the name, a prefix of a
/// supported viewer counts as well.
fn supported_man_viewer(name: &[u8]) -> bool {
    ["man", "woman", "konqueror"]
        .iter()
        .any(|v| v.as_bytes().get(..name.len()).is_some_and(|v| v.eq_ignore_ascii_case(name)))
}

struct HelpConfig {
    help_format: i32,
    html_path: Option<Vec<u8>>,
    man_viewers: Vec<Vec<u8>>,
    /// Names, and their path or command.
    man_viewer_info: Vec<(Vec<u8>, Vec<u8>)>,
}

impl HelpConfig {
    fn add_man_viewer_info(&mut self, var: &[u8], value: Option<&[u8]>) -> i32 {
        let Some((Some(name), subkey)) = parse_config_key(var, b"man") else { return 0 };
        if subkey != b"path" && subkey != b"cmd" {
            return 0;
        }
        let Some(value) = value else { return config_error_nonbool(var) };
        // Upstream prints the rest of the variable with the name.
        let rest = &var[b"man.".len()..];
        match (subkey, supported_man_viewer(name)) {
            (b"path", false) => warning!(
                "'{}': path for unsupported man viewer.\nPlease consider using 'man.<tool>.cmd' instead.",
                b(rest)
            ),
            (b"cmd", true) => warning!(
                "'{}': cmd for supported man viewer.\nPlease consider using 'man.<tool>.path' instead.",
                b(rest)
            ),
            _ => self.man_viewer_info.push((name.to_vec(), value.to_vec())),
        }
        0
    }

    fn config(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match var {
            b"help.format" | b"help.htmlpath" | b"man.viewer" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                match var {
                    b"help.format" => self.help_format = parse_help_format(value),
                    b"help.htmlpath" => self.html_path = Some(value.to_vec()),
                    _ => self.man_viewers.push(value.to_vec()),
                }
                0
            }
            _ if var.starts_with(b"man.") => self.add_man_viewer_info(var, value),
            _ => git_default_config(var, value, kvi),
        }
    }

    fn exec_viewer(&self, name: &[u8], page: &[u8]) {
        let info = self.man_viewer_info.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case(name));
        let info = info.map(|(_, info)| &info[..]);
        match (&name.to_ascii_lowercase()[..], info) {
            (b"man", _) => exec_man_man(info, page),
            (b"woman", _) => exec_woman_emacs(info, page),
            (b"konqueror", _) => exec_man_konqueror(info, page),
            (_, Some(cmd)) => exec_man_cmd(cmd, page),
            (_, None) => warning!("'{}': unknown man viewer.", b(name)),
        }
    }

    fn show_man_page(&self, page: &[u8]) -> ! {
        let fallback = getenv("GIT_MAN_VIEWER");
        setup_man_path();
        for viewer in &self.man_viewers {
            self.exec_viewer(viewer, page); // will return when unable
        }
        if let Some(fallback) = fallback {
            self.exec_viewer(&fallback, page);
        }
        self.exec_viewer(b"man", page);
        die!("no man viewer handled the request");
    }

    fn html_page_path(&self, page: &[u8]) -> Vec<u8> {
        let path = self.html_path.clone().unwrap_or_else(|| system_path(GIT_HTML_PATH));
        let page_path = [&path, &b"/"[..], page, b".html"].concat();
        // Check that the page we're looking for exists.
        if !path.windows(3).any(|w| w == b"://") && !stat(&page_path).is_some_and(|st| s_isreg(st.st_mode)) {
            die!("'{}/{}.html': documentation file not found.", b(&path), b(page));
        }
        page_path
    }
}

fn is_git_command(s: &[u8]) -> bool {
    is_builtin(s) || {
        let (main_cmds, other_cmds) = load_command_list(b"git-");
        main_cmds.contains(s) || other_cmds.contains(s)
    }
}

fn cmd_to_page(git_cmd: &[u8]) -> Vec<u8> {
    if git_cmd.starts_with(b"git") {
        git_cmd.to_vec()
    } else if is_git_command(git_cmd) {
        [b"git-", git_cmd].concat()
    } else if git_cmd == b"scalar" {
        git_cmd.to_vec()
    } else {
        [b"git", git_cmd].concat()
    }
}

fn setup_man_path() {
    // We should always put ':' after our path. If there is no old_path, the
    // ':' at the end will let 'man' to try system-wide paths after ours to
    // find the manual page. If there is old_path, we need ':' as delimiter.
    let mut new_path = system_path(GIT_MAN_PATH);
    new_path.push(b':');
    new_path.extend(getenv("MANPATH").unwrap_or_default());
    setenv("MANPATH", &new_path);
}

fn show_info_page(page: &[u8]) -> ! {
    setenv("INFOPATH", &system_path(GIT_INFO_PATH));
    execlp(b"info", &[b"info", b"gitman", page]);
    die!("no info viewer handled the request");
}

fn check_git_cmd(cmd: &[u8], exclude_guides: bool) -> Vec<u8> {
    if is_git_command(cmd) {
        return cmd.to_vec();
    }
    if let Some(alias) = alias_lookup(cmd) {
        // handle_builtin() in git.c rewrites "git cmd --help" to "git help
        // --exclude-guides cmd", so we can use exclude_guides to distinguish
        // "git cmd --help" from "git help cmd". In the latter case, or if cmd
        // is an alias for a shell command, just print the alias definition.
        if !exclude_guides || alias.starts_with(b"!") {
            printf!("{}\n", tr!("'{}' is aliased to '{}'", b(cmd), b(&alias)));
            stdio::exit(0);
        }
        // Otherwise, we pretend that the command was "git word0 --help". We
        // use split_cmdline() to get the first word of the alias, to ensure
        // that we use the same rules as when the alias is actually used.
        eprintf!("{}\n", tr!("'{}' is aliased to '{}'", b(cmd), b(&alias)));
        return match split_cmdline(&alias) {
            Ok(argv) => argv.into_iter().next().unwrap_or_default(),
            Err(e) => die!("bad alias.{} string: {}", b(cmd), e),
        };
    }
    if exclude_guides { help_unknown_cmd(cmd) } else { cmd.to_vec() }
}

fn opt_mode_usage(args: &[Vec<u8>], opt_mode: &str, format: i32, options: &[Opt<'_>]) {
    if !args.is_empty() {
        usage_msg_opt(
            tr!("the '{opt_mode}' option doesn't take any non-option arguments"),
            &BUILTIN_HELP_USAGE,
            options,
        );
    }
    let opt_fmt = match format {
        HELP_FORMAT_NONE => return,
        HELP_FORMAT_MAN => "--man",
        HELP_FORMAT_INFO => "--info",
        _ => "--web",
    };
    usage_msg_opt(tr!("options '{opt_mode}' and '{opt_fmt}' cannot be used together"), &BUILTIN_HELP_USAGE, options);
}

pub fn cmd_help(mut args: Vec<Vec<u8>>, prefix: Option<&[u8]>, _repo: Option<&'static Repository>) -> i32 {
    let cmd_mode = Cell::new(HelpAction::None);
    let verbose = Cell::new(1i32);
    let help_format = Cell::new(HELP_FORMAT_NONE);
    let exclude_guides = Cell::new(false);
    let show_external_commands: Cell<Option<bool>> = Cell::new(None);
    let show_aliases: Cell<Option<bool>> = Cell::new(None);
    let mode = |s, l, h, mode| opt_cmdmode(s, l, &cmd_mode, h, mode);
    let options = [
        mode(b'a', "all", "print all available commands", HelpAction::All),
        opt_bool(0, "external-commands", &show_external_commands, "show external commands in --all"),
        opt_bool(0, "aliases", &show_aliases, "show aliases in --all"),
        opt_hidden_bool(0, "exclude-guides", &exclude_guides, "exclude guides"),
        opt_set_int(b'm', "man", &help_format, "show man page", HELP_FORMAT_MAN),
        opt_set_int(b'w', "web", &help_format, "show manual in web browser", HELP_FORMAT_WEB),
        opt_set_int(b'i', "info", &help_format, "show info page", HELP_FORMAT_INFO),
        opt_verbose(&verbose, "print command description"),
        mode(b'g', "guides", "print list of useful guides", HelpAction::Guides),
        mode(
            0,
            "user-interfaces",
            "print list of user-facing repository, command and file interfaces",
            HelpAction::UserInterfaces,
        ),
        mode(
            0,
            "developer-interfaces",
            "print list of file formats, protocols and other developer interfaces",
            HelpAction::DeveloperInterfaces,
        ),
        mode(b'c', "config", "print all configuration variable names", HelpAction::Config),
        mode(0, "config-for-completion", "", HelpAction::ConfigForCompletion).flags(PARSE_OPT_HIDDEN),
        mode(0, "config-sections-for-completion", "", HelpAction::ConfigSectionsForCompletion).flags(PARSE_OPT_HIDDEN),
        mode(0, "aliases-for-completion", "", HelpAction::AliasesForCompletion).flags(PARSE_OPT_HIDDEN),
    ];
    parse_options(&mut args, prefix, &options, &BUILTIN_HELP_USAGE, 0);
    let parsed_help_format = help_format.get();

    if cmd_mode.get() != HelpAction::All && (show_external_commands.get().is_some() || show_aliases.get().is_some()) {
        usage_msg_opt(
            tr!("the '--no-[external-commands|aliases]' options can only be used with '--all'"),
            &BUILTIN_HELP_USAGE,
            &options,
        );
    }

    let check = |opt_mode| opt_mode_usage(&args, opt_mode, parsed_help_format, &options);
    match cmd_mode.get() {
        HelpAction::None => {}
        HelpAction::All => {
            check("--all");
            if verbose.get() != 0 {
                setup_pager(the_repository());
                let external_commands = || {
                    let mut list = StringList::default();
                    list_all_other_cmds(&mut list);
                    list
                };
                let aliases = || {
                    let mut list = StringList::default();
                    list_aliases(&mut list);
                    list
                };
                list_all_cmds_help(
                    (show_external_commands.get() != Some(false)).then_some(external_commands),
                    (show_aliases.get() != Some(false)).then_some(aliases),
                );
                return 0;
            }
            printf!(_("usage: {}{}"), translated(GIT_USAGE_STRING), "\n\n");
            let (main_cmds, other_cmds) = load_command_list(b"git-");
            list_commands(&main_cmds, &other_cmds);
            printf!("{}\n", translated(GIT_MORE_INFO_STRING));
        }
        HelpAction::Guides => {
            check("--guides");
            list_guides_help();
            printf!("{}\n", translated(GIT_MORE_INFO_STRING));
            return 0;
        }
        HelpAction::ConfigForCompletion => {
            check("--config-for-completion");
            list_config_help(ShowConfigType::Vars);
            return 0;
        }
        HelpAction::UserInterfaces => {
            check("--user-interfaces");
            list_user_interfaces_help();
            return 0;
        }
        HelpAction::DeveloperInterfaces => {
            check("--developer-interfaces");
            list_developer_interfaces_help();
            return 0;
        }
        HelpAction::ConfigSectionsForCompletion => {
            check("--config-sections-for-completion");
            list_config_help(ShowConfigType::Sections);
            return 0;
        }
        HelpAction::AliasesForCompletion => {
            check("--aliases-for-completion");
            let mut alias_list = StringList::default();
            list_aliases(&mut alias_list);
            for alias in alias_list.iter() {
                printf!("{}\n{}\0", b(&alias.string), b(alias.util.as_deref().unwrap_or_default()));
            }
            return 0;
        }
        HelpAction::Config => {
            check("--config");
            setup_pager(the_repository());
            list_config_help(ShowConfigType::Human);
            printf!("\n{}\n", tr!("'git help config' for more information"));
            return 0;
        }
    }

    let Some(cmd) = args.first() else {
        printf!(_("usage: {}{}"), translated(GIT_USAGE_STRING), "\n\n");
        list_common_cmds_help();
        printf!("\n{}\n", translated(GIT_MORE_INFO_STRING));
        return 0;
    };

    setup_git_directory_gently(the_repository(), Some(&mut 0));
    let mut config = HelpConfig {
        help_format: parsed_help_format,
        html_path: None,
        man_viewers: Vec::new(),
        man_viewer_info: Vec::new(),
    };
    repo_config(Some(the_repository()), &mut |var, value, kvi| config.config(var, value, kvi));
    let format = if parsed_help_format != HELP_FORMAT_NONE { parsed_help_format } else { config.help_format };

    let page = cmd_to_page(&check_git_cmd(cmd, exclude_guides.get()));
    match format {
        HELP_FORMAT_INFO => show_info_page(&page),
        HELP_FORMAT_WEB => {
            let path = config.html_page_path(&page);
            execv_git_cmd(&[&b"web--browse"[..], b"-c", b"help.browser", &path]);
        }
        _ => config.show_man_page(&page), // DEFAULT_HELP_FORMAT
    }
    0
}
