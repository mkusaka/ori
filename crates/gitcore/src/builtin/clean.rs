//! `git clean`. Ported from builtin/clean.c, which carries the notice
//! "Copyright (C) 2007 Shawn Bohrer".

use crate::abspath::realpath;
use crate::color::*;
use crate::column::{COL_ENABLE_MASK, COL_ENABLED, COL_ROW, ColumnOptions, git_column_config, print_columns};
use crate::config::{config_error_nonbool, git_config_bool, repo_config};
use crate::cstdlib::{atoi, c_str};
use crate::diff::want_color;
use crate::dir::*;
use crate::environment::git_default_config;
use crate::gettext::translated;
use crate::pager::term_columns;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_dry_run, opt_force, opt_quiet};
use crate::path::relative_path;
use crate::pathspec::{PATHSPEC_PREFER_CWD, parse_pathspec};
use crate::prompt::git_read_line_interactively;
use crate::quote::quote_path;
use crate::repository::{Repository, the_repository};
use crate::setup::{is_nonbare_repository_dir, original_cwd};
use crate::strbuf;
use crate::string_list::{STRING_LIST_SPLIT_TRIM, StringList, split_in_place_head};
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{lstat, rmdir, s_isdir, unlink};
use std::cell::{Cell, RefCell};

const USAGE: &[&str] = &["git clean [-d] [-f] [-i] [-n] [-q] [-e <pattern>] [-x | -X] [--] [<pathspec>...]"];

/// Paths relative to the current directory.
type DelList = Vec<Vec<u8>>;

/// The settings, with the colors in the order of `COLOR_SLOTS`.
struct Clean {
    require_force: Option<bool>,
    colopts: u32,
    use_color: GitColorbool,
    colors: [Vec<u8>; 6],
}

#[derive(Clone, Copy)]
enum ColorClean {
    Reset,
    Prompt = 2,
    Header,
    Help,
    Error,
}

const COLOR_SLOTS: [&str; 6] = ["reset", "plain", "prompt", "header", "help", "error"];

fn msg_remove(dry_run: bool, name: &[u8]) {
    if dry_run {
        printf!(_("Would remove {}\n"), b(name));
    } else {
        printf!(_("Removing {}\n"), b(name));
    }
}

/// Reports the current error for `path`.
fn warn_remove_failed(path: &[u8], prefix: Option<&[u8]>) {
    let saved_errno = errno();
    let quoted = quote_path(path, prefix, 0);
    set_errno(saved_errno);
    warning_errno!("failed to remove {}", b(&quoted));
}

struct RemoveDirs<'a> {
    prefix: Option<&'a [u8]>,
    force_flag: u32,
    dry_run: bool,
    quiet: bool,
}

impl RemoveDirs<'_> {
    /// Returns whether all went well, and whether the directory is gone.
    fn remove(&self, path: &mut Vec<u8>) -> (bool, bool) {
        let &RemoveDirs { prefix, force_flag, dry_run, quiet } = self;
        if force_flag & REMOVE_DIR_KEEP_NESTED_GIT != 0 && is_nonbare_repository_dir(path) {
            if !quiet {
                let quoted = quote_path(path, prefix, 0);
                if dry_run {
                    printf!(_("Would skip repository {}\n"), b(&quoted));
                } else {
                    printf!(_("Skipping repository {}\n"), b(&quoted));
                }
            }
            return (true, false);
        }

        let Some(dir) = read_dir(path) else {
            // an empty dir could be removed even if it is unreadble
            let ok = dry_run || rmdir(path) == 0;
            if !ok {
                warn_remove_failed(path, prefix);
            }
            return (ok, ok);
        };

        let original_len = path.len();
        strbuf::complete(path, b'/');
        let len = path.len();
        let (mut ok, mut dir_gone) = (true, true);
        let mut dels = Vec::new();
        for e in dir {
            path.truncate(len);
            path.extend_from_slice(&e.name);
            match lstat(path) {
                None => {
                    // path too long, stat fails, or non-directory still exists
                    warning_errno!("could not lstat {}\n", b(path));
                    (ok, dir_gone) = (false, false);
                    break;
                }
                Some(st) if s_isdir(st.st_mode) => {
                    let (dir_ok, gone) = self.remove(path);
                    ok &= dir_ok;
                    if gone {
                        dels.push(quote_path(path, prefix, 0));
                    } else {
                        dir_gone = false;
                    }
                }
                Some(_) => {
                    if dry_run || unlink(path) == 0 {
                        dels.push(quote_path(path, prefix, 0));
                    } else {
                        warn_remove_failed(path, prefix);
                        (ok, dir_gone) = (false, false);
                    }
                }
            }
        }
        path.truncate(original_len);

        if dir_gone {
            // The real path is absolute; for comparison, we would like to
            // transform the original working directory to an absolute path too.
            let real_path = realpath(path);
            if original_cwd().is_some_and(|cwd| real_path == realpath(&cwd)) {
                if dry_run {
                    printf!(_("Would refuse to remove current working directory\n"));
                } else {
                    printf!(_("Refusing to remove current working directory\n"));
                }
                dir_gone = false;
            } else if !dry_run && rmdir(path) != 0 {
                warn_remove_failed(path, prefix);
                (ok, dir_gone) = (false, false);
            }
        }

        if !dir_gone && !quiet {
            dels.iter().for_each(|name| msg_remove(dry_run, name));
        }
        (ok, dir_gone)
    }
}

/// The items of a menu; `struct menu_stuff`.
#[derive(Clone, Copy)]
enum MenuStuff<'a> {
    StringList(&'a [Vec<u8>]),
    /// Hotkeys and titles.
    MenuItem(&'a [(u8, &'a str)]),
}

impl MenuStuff<'_> {
    fn nr(&self) -> usize {
        match self {
            MenuStuff::StringList(list) => list.len(),
            MenuStuff::MenuItem(menu) => menu.len(),
        }
    }

    /// The number of the item, starting from 1, or something below it.
    fn find_unique(&self, choice: &[u8]) -> i32 {
        let matches = |title: &[u8]| title.get(..choice.len()).is_some_and(|t| t.eq_ignore_ascii_case(choice));
        let mut found = 0;
        match self {
            MenuStuff::MenuItem(menu) => {
                for (i, (hotkey, title)) in (1..).zip(*menu) {
                    if choice == [*hotkey] {
                        return i;
                    }
                    if matches(title.as_bytes()) {
                        found = match (found, choice.len()) {
                            (0, _) => i,
                            (_, 1) => -1, // continue for hotkey matching
                            _ => return 0,
                        };
                    }
                }
            }
            MenuStuff::StringList(list) => {
                for (i, _) in (1..).zip(*list).filter(|(_, item)| matches(item)) {
                    if found != 0 {
                        return 0;
                    }
                    found = i;
                }
            }
        }
        found
    }
}

/// `struct menu_opts`. No menu here has `MENU_OPTS_IMMEDIATE` or
/// `MENU_OPTS_LIST_ONLY`.
struct MenuOpts {
    header: Option<&'static str>,
    prompt: &'static str,
    singleton: bool,
}

impl Clean {
    fn config(&mut self, var: &[u8], value: Option<&[u8]>) -> Option<i32> {
        if var.starts_with(b"column.") {
            return Some(git_column_config(var, value, Some(b"clean"), &mut self.colopts));
        }

        // honors the color.interactive* config variables which also
        // applied in git-add--interactive and git-stash
        if var == b"color.interactive" {
            self.use_color = git_config_colorbool(Some(var), value, git_config_bool);
            return Some(0);
        }
        if let Some(slot_name) = var.strip_prefix(b"color.interactive.") {
            let Some(slot) = COLOR_SLOTS.iter().position(|slot| slot.as_bytes().eq_ignore_ascii_case(slot_name)) else {
                return Some(0);
            };
            let Some(value) = value else { return Some(config_error_nonbool(var)) };
            let Some(color) = color_parse(value) else { return Some(-1) };
            self.colors[slot] = color;
            return Some(0);
        }

        if var == b"clean.requireforce" {
            self.require_force = Some(git_config_bool(var, value));
            return Some(0);
        }
        (git_color_config(var, value, git_config_bool) < 0).then_some(-1)
    }

    fn color(&self, ix: ColorClean) -> String {
        if want_color(self.use_color) { b(&self.colors[ix as usize]).to_string() } else { String::new() }
    }

    fn print_color(&self, ix: ColorClean) {
        printf!("{}", self.color(ix));
    }

    fn pretty_print_dels(&self, del_list: &DelList) {
        let list: Vec<_> = del_list.iter().map(|item| quote_path(item, None, 0)).collect();
        // always enable column display, we only consult column.*
        // about layout strategy and stuff
        let colopts = (self.colopts & !COL_ENABLE_MASK) | COL_ENABLED;
        self.print_list(&list, colopts);
    }

    fn print_list(&self, list: &[Vec<u8>], colopts: u32) {
        let copts = ColumnOptions { indent: Some(b"  ".to_vec()), padding: 2, ..ColumnOptions::default() };
        print_columns(list, colopts, Some(&copts), term_columns);
    }

    fn prompt_help_cmd(&self, singleton: bool) {
        self.print_color(ColorClean::Help);
        printf!(
            "{}",
            if singleton {
                tr!("Prompt help:\n\
                 1          - select a numbered item\n\
                 foo        - select item based on unique prefix\n           \
                 - (empty) select nothing\n")
            } else {
                tr!("Prompt help:\n\
                 1          - select a single item\n\
                 3-5        - select a range of items\n\
                 2-3,6-9    - select multiple ranges\n\
                 foo        - select item based on unique prefix\n\
                 -...       - unselect specified items\n\
                 *          - choose all items\n           \
                 - (empty) finish selecting\n")
            }
        );
        self.print_color(ColorClean::Reset);
    }

    /// display menu stuff with number prefix and hotkey highlight
    fn print_highlight_menu_stuff(&self, stuff: MenuStuff<'_>, chosen: &[bool]) {
        let mut menu_list = Vec::new();
        for (i, &chosen) in chosen.iter().enumerate() {
            let mut menu = xstrfmt!("{}{:2}: ", if chosen { "*" } else { " " }, i + 1);
            match stuff {
                MenuStuff::StringList(list) => menu.extend_from_slice(&list[i]),
                MenuStuff::MenuItem(items) => {
                    let (hotkey, title) = items[i];
                    match title.split_once(char::from(hotkey)) {
                        Some((head, tail)) => {
                            let (prompt, reset) = (self.color(ColorClean::Prompt), self.color(ColorClean::Reset));
                            addf!(menu, "{}{}{}{}{}", head, prompt, char::from(hotkey), reset, tail);
                        }
                        None => menu.extend_from_slice(title.as_bytes()),
                    }
                }
            }
            menu_list.push(menu);
        }
        self.print_list(&menu_list, COL_ENABLED | COL_ROW);
    }

    /// Parse user input, and return choice(s) for menu (stuff).
    ///
    /// Input
    ///     (for single choice)
    ///         1          - select a numbered item
    ///         foo        - select item based on menu title
    ///                    - (empty) select nothing
    ///
    ///     (for multiple choice)
    ///         1          - select a single item
    ///         3-5        - select a range of items
    ///         2-3,6-9    - select multiple ranges
    ///         foo        - select item based on menu title
    ///         -...       - unselect specified items
    ///         *          - choose all items
    ///                    - (empty) finish selecting
    ///
    /// The parse result will be saved in `chosen`; returns whether anything is
    /// selected.
    fn parse_choice(&self, stuff: MenuStuff<'_>, is_single: bool, input: &[u8], chosen: &mut [bool]) -> bool {
        let mut choice = StringList::<()>::new();
        choice.split_f(c_str(input), if is_single { b"\n" } else { b", " }, None, STRING_LIST_SPLIT_TRIM);
        let nr = stuff.nr() as i32;

        for item in choice.strings().filter(|item| !item.is_empty()) {
            // Input that begins with '-'; unchoose
            let (choose, string) = match item.strip_prefix(b"-") {
                Some(string) => (false, string),
                None => (true, item),
            };
            let dashes = string.iter().filter(|&&c| c == b'-').count();
            let digits = string.iter().all(|&c| c == b'-' || c.is_ascii_digit());
            let (bottom, top) = if digits && dashes == 0 {
                (atoi(string), atoi(string))
            } else if digits && dashes == 1 {
                // a range can be specified like 5-7 or 5-
                let end = string.split(|&c| c == b'-').nth(1).unwrap_or_default();
                (atoi(string), if end.is_empty() { nr } else { atoi(end) })
            } else if string == b"*" {
                (1, nr)
            } else {
                let found = stuff.find_unique(string);
                (found, found)
            };

            if top <= 0 || bottom <= 0 || top > nr || bottom > top || is_single && bottom != top {
                self.print_color(ColorClean::Error);
                printf!(_("Huh ({})?\n"), b(string));
                self.print_color(ColorClean::Reset);
                continue;
            }
            chosen[bottom as usize - 1..top as usize].fill(choose);
        }
        chosen.contains(&true)
    }

    /// Implement a git-add-interactive compatible UI, which is borrowed
    /// from add-interactive.c.
    ///
    /// If user pressed CTRL-D (i.e. EOF), no selection returned.
    fn list_and_choose(&self, opts: &MenuOpts, stuff: MenuStuff<'_>) -> Vec<usize> {
        let mut choice = Vec::new();
        let mut chosen = vec![false; stuff.nr()];
        loop {
            if let Some(header) = opts.header {
                printf!("{}{}{}\n", self.color(ColorClean::Header), translated(header), self.color(ColorClean::Reset));
            }
            self.print_highlight_menu_stuff(stuff, &chosen);
            let prompt = if opts.singleton { "> " } else { ">> " };
            printf!(
                "{}{}{}{}",
                self.color(ColorClean::Prompt),
                translated(opts.prompt),
                prompt,
                self.color(ColorClean::Reset)
            );

            if !git_read_line_interactively(&mut choice) {
                return Vec::new();
            }

            // help for prompt
            if c_str(&choice) == b"?" {
                self.prompt_help_cmd(opts.singleton);
                continue;
            }

            // for a multiple-choice menu, press ENTER (empty) will return back
            if !opts.singleton && choice.is_empty() {
                break;
            }
            if self.parse_choice(stuff, opts.singleton, &choice, &mut chosen) && opts.singleton {
                break;
            }
        }
        (0..chosen.len()).filter(|&i| chosen[i]).collect()
    }

    fn filter_by_patterns_cmd(&self, del_list: &mut DelList) {
        let mut confirm = Vec::new();
        let mut changed = true;
        while !del_list.is_empty() {
            if changed {
                self.pretty_print_dels(del_list);
            }

            self.print_color(ColorClean::Prompt);
            printf!(_("Input ignore patterns>> "));
            self.print_color(ColorClean::Reset);
            if !git_read_line_interactively(&mut confirm) {
                printf!("\n");
            }

            // quit filter_by_pattern mode if press ENTER or Ctrl-D
            if confirm.is_empty() {
                break;
            }

            let mut ignore_list = StringList::<()>::new();
            ignore_list.split_f(c_str(&confirm), b" ", None, STRING_LIST_SPLIT_TRIM);
            let mut dir = DirStruct::default();
            let pl = dir.add_pattern_list(EXC_CMDL, Some(b"manual exclude"));
            for (i, string) in (1..).zip(ignore_list.strings()).filter(|(_, string)| !string.is_empty()) {
                pl.add_pattern(string, &b""[..].into(), -i);
            }

            let nr = del_list.len();
            let index = the_repository().index();
            del_list.retain(|item| !dir.is_excluded(&index, item, &mut { libc::DT_UNKNOWN }));
            changed = del_list.len() != nr;
            if !changed {
                self.print_color(ColorClean::Error);
                let shown = split_in_place_head(&confirm, &ignore_list);
                printf!("{}\n", tr!("WARNING: Cannot find items matched by: {}", b(shown)));
                self.print_color(ColorClean::Reset);
            }
        }
    }

    fn select_by_numbers_cmd(&self, del_list: &mut DelList) {
        let menu_opts = MenuOpts { header: None, prompt: "Select items to delete", singleton: false };
        let chosen = self.list_and_choose(&menu_opts, MenuStuff::StringList(del_list));
        *del_list = chosen.into_iter().map(|i| std::mem::take(&mut del_list[i])).collect();
    }

    fn ask_each_cmd(&self, del_list: &mut DelList) {
        let mut confirm = Vec::new();
        let mut eof = false;
        del_list.retain(|item| {
            // Ctrl-D should stop removing files
            if !eof {
                printf!(_("Remove {} [y/N]? "), b(&quote_path(item, None, 0)));
                if !git_read_line_interactively(&mut confirm) {
                    printf!("\n");
                    eof = true;
                }
            }
            !confirm.is_empty() && b"yes".get(..confirm.len()).is_some_and(|yes| yes.eq_ignore_ascii_case(&confirm))
        });
    }

    fn help_cmd(&self) {
        self.print_color(ColorClean::Help);
        printf!(
            "{}\n",
            tr!("clean               - start cleaning\n\
             filter by pattern   - exclude items from deletion\n\
             select by numbers   - select items to be deleted by numbers\n\
             ask each            - confirm each deletion (like \"rm -i\")\n\
             quit                - stop cleaning\n\
             help                - this screen\n\
             ?                   - help for prompt selection")
        );
        self.print_color(ColorClean::Reset);
    }

    fn interactive_main_loop(&self, del_list: &mut DelList) {
        const MENUS: [(u8, &str); 6] = [
            (b'c', "clean"),
            (b'f', "filter by pattern"),
            (b's', "select by numbers"),
            (b'a', "ask each"),
            (b'q', "quit"),
            (b'h', "help"),
        ];
        let menu_opts = MenuOpts { header: Some("*** Commands ***"), prompt: "What now", singleton: true };
        while !del_list.is_empty() {
            self.print_color(ColorClean::Header);
            let header =
                trn!(del_list.len() as u64, "Would remove the following item:", "Would remove the following items:");
            printf!("{}\n", header);
            self.print_color(ColorClean::Reset);

            self.pretty_print_dels(del_list);

            let chosen = self.list_and_choose(&menu_opts, MenuStuff::MenuItem(&MENUS));
            match chosen.first().map(|&i| MENUS[i].0) {
                Some(b'c') => return,
                Some(b'f') => self.filter_by_patterns_cmd(del_list),
                Some(b's') => self.select_by_numbers_cmd(del_list),
                Some(b'a') => return self.ask_each_cmd(del_list),
                Some(b'h') => self.help_cmd(),
                _ => {
                    del_list.clear();
                    printf!(_("Bye.\n"));
                    return;
                }
            }
            if del_list.is_empty() {
                self.print_color(ColorClean::Error);
                printf!("{}\n", tr!("No more files to clean, exiting."));
                self.print_color(ColorClean::Reset);
            }
        }
    }
}

/// Drops the entries that contain ignored paths or are inside other entries.
fn correct_untracked_entries(dir: &mut DirStruct) {
    let mut ignored = dir.ignored.iter().peekable();
    let mut last: Option<Vec<u8>> = None;
    dir.entries.retain(|entry| {
        // discard paths in entries[] contained inside the one we kept
        if last.as_ref().is_some_and(|last| check_dir_entry_contains(last, entry)) {
            return false;
        }
        last = None;
        // skip paths in ignored[] that cannot be inside the entry
        while ignored.next_if(|ignored| entry >= ignored).is_some() {}
        if ignored.peek().is_some_and(|ignored| check_dir_entry_contains(entry, ignored)) {
            return false; // it contains an ignored path, so we drop it
        }
        last = Some(entry.clone());
        true
    });
}

pub fn cmd_clean(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let colors = [
        GIT_COLOR_RESET,
        GIT_COLOR_NORMAL,
        GIT_COLOR_BOLD_BLUE,
        GIT_COLOR_BOLD,
        GIT_COLOR_BOLD_RED,
        GIT_COLOR_BOLD_RED,
    ];
    let mut clean =
        Clean { require_force: None, colopts: 0, use_color: GitColorbool::Unknown, colors: colors.map(<[u8]>::to_vec) };
    repo_config(Some(repo), &mut |var, value, kvi| {
        clean.config(var, value).unwrap_or_else(|| git_default_config(var, value, kvi))
    });

    let [quiet, force] = [const { Cell::new(0) }; 2];
    let [dry_run, interactive, remove_directories, ignored, ignored_only] = [const { Cell::new(false) }; 5];
    let exclude_list = RefCell::new(Vec::<Vec<u8>>::new());
    let options = [
        opt_quiet(&quiet, "do not print names of files removed"),
        opt_dry_run(&dry_run, "dry run"),
        opt_force(&force, "force", PARSE_OPT_NOCOMPLETE),
        opt_bool(b'i', "interactive", &interactive, "interactive cleaning"),
        opt_bool(b'd', "", &remove_directories, "remove whole directories"),
        opt_callback(b'e', "exclude", "pattern", "add <pattern> to ignore rules", |_, arg, unset| {
            bug_on_opt_neg(unset);
            exclude_list.borrow_mut().push(arg.unwrap_or_default().to_vec());
            0
        })
        .flags(PARSE_OPT_NONEG),
        opt_bool(b'x', "", &ignored, "remove ignored files, too"),
        opt_bool(b'X', "", &ignored_only, "remove only ignored files"),
    ];
    let argc = parse_options(&mut args, prefix, &options, USAGE, 0);
    let (dry_run, quiet, force) = (dry_run.get(), quiet.get() != 0, force.get());
    let (interactive, ignored, ignored_only) = (interactive.get(), ignored.get(), ignored_only.get());

    if clean.require_force != Some(false) && force == 0 && !interactive && !dry_run {
        die!("clean.requireForce is true and -f not given: refusing to clean");
    }

    let mut dir = DirStruct::new(DIR_SHOW_OTHER_DIRECTORIES);
    let mut rm_flags = 0;
    if force <= 1 {
        rm_flags = REMOVE_DIR_KEEP_NESTED_GIT;
        dir.flags |= DIR_SKIP_NESTED_GIT;
    }

    if ignored && ignored_only {
        die!("options '{}' and '{}' cannot be used together", "-x", "-X");
    }
    if !ignored {
        dir.setup_standard_excludes();
    }
    if ignored_only {
        dir.flags |= DIR_SHOW_IGNORED;
    }

    // Remaining args implies pathspecs specified, and we should
    // recurse within those.
    let remove_directories = remove_directories.get() || argc != 0;

    if remove_directories && !ignored_only {
        // We need to know about ignored files too:
        //
        // If (ignored), then we will delete ignored files as well.
        //
        // If (!ignored), then even though we not are doing
        // anything with ignored files, we need to know about them
        // so that we can avoid deleting a directory of untracked
        // files that also contains an ignored file within it.
        //
        // For the (!ignored) case, since we only need to avoid
        // deleting ignored files, we can set
        // DIR_SHOW_IGNORED_TOO_MODE_MATCHING in order to avoid
        // recursing into a directory which is itself ignored.
        dir.flags |= DIR_SHOW_IGNORED_TOO;
        if !ignored {
            dir.flags |= DIR_SHOW_IGNORED_TOO_MODE_MATCHING;
        }

        // Let the fill_directory() machinery know that we aren't
        // just recursing to collect the ignored files; we want all
        // the untracked ones so that we can delete them.  (Note:
        // we could also set DIR_KEEP_UNTRACKED_CONTENTS when
        // ignored_only is true, since DIR_KEEP_UNTRACKED_CONTENTS
        // only has effect in combination with DIR_SHOW_IGNORED_TOO.  It makes
        // the code clearer to exclude it, though.
        dir.flags |= DIR_KEEP_UNTRACKED_CONTENTS;
    }

    repo.settings_mut().command_requires_full_index = false;
    repo.read_index();
    let index = repo.index();

    let pl = dir.add_pattern_list(EXC_CMDL, Some(b"--exclude option"));
    for (i, pattern) in (1..).zip(exclude_list.borrow().iter()) {
        pl.add_pattern(pattern, &b""[..].into(), -i);
    }

    let pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, prefix, &args);
    fill_directory(&mut dir, &index, &pathspec);
    correct_untracked_entries(&mut dir);

    let mut del_list = DelList::new();
    for name in &dir.entries {
        if !index.name_is_other(name) {
            continue;
        }
        let Some(st) = lstat(name) else { die_errno!("Cannot lstat '{}'", b(name)) };
        if !s_isdir(st.st_mode) || remove_directories {
            del_list.push(relative_path(name, prefix).to_vec());
        }
    }

    if interactive {
        clean.interactive_main_loop(&mut del_list);
    }

    let mut errors = false;
    let dirs = RemoveDirs { prefix, force_flag: rm_flags, dry_run, quiet };
    for item in &del_list {
        let mut abs_path = [prefix.unwrap_or_default(), item].concat();

        // we might have removed this as part of earlier
        // recursive directory removal, so lstat() here could
        // fail with ENOENT.
        let Some(st) = lstat(&abs_path) else { continue };

        let gone = if s_isdir(st.st_mode) {
            let (ok, gone) = dirs.remove(&mut abs_path);
            errors |= !ok;
            gone
        } else if dry_run || unlink(&abs_path) == 0 {
            true
        } else {
            warn_remove_failed(item, None);
            errors = true;
            false
        };
        if gone && !quiet {
            msg_remove(dry_run, &quote_path(item, None, 0));
        }
    }
    i32::from(errors)
}
