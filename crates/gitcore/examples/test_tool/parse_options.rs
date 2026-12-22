//! Port of t/helper/test-parse-options.c.

use gitcore::parse::strtoimax;
use gitcore::parse_options::*;
use gitcore::string_list::StringList;
use gitcore::usage::b;
use gitcore::{die, error, printf, xstrfmt};
use std::cell::{Cell, RefCell};

fn collect_expect(expect: &RefCell<StringList<Vec<u8>>>, arg: Option<&[u8]>, unset: bool) -> i32 {
    let Some(arg) = arg.filter(|_| !unset) else {
        die!("malformed --expect option");
    };
    let Some(colon) = arg.iter().position(|&c| c == b':') else {
        die!("malformed --expect option, lacking a colon");
    };
    let mut expect = expect.borrow_mut();
    let item = expect.insert(&arg[..colon]);
    if item.util.is_some() {
        // Upstream prints the name after detaching it from its buffer.
        die!("malformed --expect option, duplicate {}", "");
    }
    item.util = Some(arg.to_vec());
    0
}

fn show(expect: &StringList<Vec<u8>>, status: &mut i32, buf: &[u8]) {
    if expect.is_empty() {
        printf!("{}\n", b(buf));
        return;
    }
    let Some(colon) = buf.iter().position(|&c| c == b':') else {
        die!("malformed output format, output lacking colon: {}", b(buf));
    };
    // Entries that were not asked for are not checked.
    if let Some(util) = expect.lookup(&buf[..colon]).and_then(|item| item.util.as_ref())
        && util != buf
    {
        printf!("-{}\n", b(util));
        printf!("+{}\n", b(buf));
        *status = 1;
    }
}

pub fn cmd_parse_options(args: &mut Vec<Vec<u8>>) -> i32 {
    let usage = ["test-tool parse-options <options>", "", "A helper function for the parse-options API."];
    let boolean = Cell::new(0i32);
    let integer = Cell::new(0i32);
    let unsigned_integer = Cell::new(0u64);
    let timestamp = 0u64;
    let abbrev = Cell::new(7);
    let verbose = Cell::new(-1); // unspecified
    let dry_run = Cell::new(false);
    let quiet = Cell::new(0i32);
    let string = RefCell::new(None);
    let file = RefCell::new(None);
    let ambiguous = Cell::new(0i32);
    let length_cb: RefCell<Option<(OptString, bool)>> = RefCell::new(None);
    let expect = RefCell::new(StringList::new());
    let list = RefCell::new(StringList::<()>::new());
    let u16 = Cell::new(0u16);
    let i16 = Cell::new(0i16);

    let mode34_callback = |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
        integer.set(match arg {
            _ if unset => 0,
            Some(b"3") => 3,
            Some(b"4") => 4,
            _ => return error!("invalid value for '{}': '{}'", "--mode34", b(arg.unwrap_or(b"(null)"))),
        });
        0
    };
    let length_callback = |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
        *length_cb.borrow_mut() = Some((arg.map(<[u8]>::to_vec), unset));
        if unset {
            return 1; // do not support unset
        }
        integer.set(arg.map_or(0, <[u8]>::len) as i32);
        0
    };
    let number_callback = |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
        bug_on_opt_neg(unset);
        integer.set(strtoimax(arg.unwrap_or(b""), 10).0 as i32);
        0
    };

    let options = [
        opt_bool(0, "yes", &boolean, "get a boolean"),
        opt_bool(b'D', "no-doubt", &boolean, "begins with 'no-'"),
        opt_bool(b'B', "no-fear", &boolean, "be brave").flags(PARSE_OPT_NONEG),
        opt_countup(b'b', "boolean", &boolean, "increment by one"),
        opt_bit(b'4', "or4", &boolean, "bitwise-or boolean with ...0100", 4),
        opt_negbit(0, "neg-or4", &boolean, "same as --no-or4", 4),
        opt_group(""),
        opt_integer(b'i', "integer", &integer, "get a integer"),
        opt_integer(0, "i16", &i16, "get a 16 bit integer"),
        opt_integer(b'j', "", &integer, "get a integer, too"),
        opt_unsigned(b'u', "unsigned", &unsigned_integer, "get an unsigned integer"),
        opt_unsigned(0, "u16", &u16, "get a 16 bit unsigned integer"),
        opt_set_int(0, "set23", &integer, "set integer to 23", 23),
        opt_cmdmode(0, "mode1", &integer, "set integer to 1 (cmdmode option)", 1),
        opt_cmdmode(0, "mode2", &integer, "set integer to 2 (cmdmode option)", 2),
        opt_callback(0, "mode34", "(3|4)", "set integer to 3 or 4 (cmdmode option)", mode34_callback).cmdmode(&integer),
        opt_callback(b'L', "length", "str", "get length of <str>", length_callback),
        opt_filename(b'F', "file", &file, "set file to <file>"),
        opt_group("String options"),
        opt_string(b's', "string", &string, "string", "get a string"),
        opt_string(0, "string2", &string, "str", "get another string"),
        opt_string(0, "st", &string, "st", "get another string (pervert ordering)"),
        opt_string(b'o', "", &string, "str", "get another string"),
        opt_noop_noarg(0, "obsolete"),
        opt_set_int(0, "longhelp", &integer, "help text of this entry\nspans multiple lines", 0).flags(PARSE_OPT_NONEG),
        opt_string_list(0, "list", &list, "str", "add str to list"),
        opt_group("Magic arguments"),
        opt_number_callback("set integer to NUM", number_callback),
        opt_countup(b'+', "", &boolean, "same as -b").flags(PARSE_OPT_NONEG | PARSE_OPT_NODASH),
        opt_countup(0, "ambiguous", &ambiguous, "positive ambiguity").flags(PARSE_OPT_NONEG),
        opt_countup(0, "no-ambiguous", &ambiguous, "negative ambiguity").flags(PARSE_OPT_NONEG),
        opt_group("Standard options"),
        opt_abbrev(&abbrev, || -1),
        opt_verbose(&verbose, "be verbose"),
        opt_dry_run(&dry_run, "dry run"),
        opt_quiet(&quiet, "be quiet"),
        opt_callback(0, "expect", "string", "expected output in the variable dump", |_, arg, unset| {
            collect_expect(&expect, arg, unset)
        }),
        opt_group("Alias"),
        opt_string(b'A', "alias-source", &string, "string", "get a string"),
        opt_alias(b'Z', "alias-target", "alias-source"),
        opt_hidden_group("Hidden options"),
        opt_hidden_bool(0, "hidden-bool", &boolean, "get a boolean"),
        opt_integer(b'k', "hidden-integer", &integer, "get a integer").flags(PARSE_OPT_HIDDEN),
    ];

    parse_options(args, Some(b"prefix/"), &options, &usage, 0);

    let mut ret = 0;
    let expect = expect.borrow();
    let mut show = |line: Vec<u8>| show(&expect, &mut ret, &line);
    let or_not_set = |s: &RefCell<OptString>| s.borrow().clone().unwrap_or(b"(not set)".to_vec());
    if let Some((arg, unset)) = &*length_cb.borrow() {
        let arg = arg.as_deref().unwrap_or(b"not set");
        show(xstrfmt!("Callback: \"{}\", {}", b(arg), i32::from(*unset)));
    }
    show(xstrfmt!("boolean: {}", boolean.get()));
    show(xstrfmt!("integer: {}", integer.get()));
    show(xstrfmt!("i16: {}", i16.get()));
    show(xstrfmt!("unsigned: {}", unsigned_integer.get()));
    show(xstrfmt!("u16: {}", u16.get()));
    show(xstrfmt!("timestamp: {timestamp}"));
    show(xstrfmt!("string: {}", b(&or_not_set(&string))));
    show(xstrfmt!("abbrev: {}", abbrev.get()));
    show(xstrfmt!("verbose: {}", verbose.get()));
    show(xstrfmt!("quiet: {}", quiet.get()));
    show(xstrfmt!("dry run: {}", if dry_run.get() { "yes" } else { "no" }));
    show(xstrfmt!("file: {}", b(&or_not_set(&file))));
    for s in list.borrow().strings() {
        show(xstrfmt!("list: {}", b(s)));
    }
    for (i, arg) in args.iter().enumerate() {
        show(xstrfmt!("arg {i:02}: {}", b(arg)));
    }
    ret
}

fn print_args(args: &[Vec<u8>]) {
    for (i, arg) in args.iter().enumerate() {
        printf!("arg {i:02}: {}\n", b(arg));
    }
}

fn parse_options_flags_cmd(args: &mut Vec<Vec<u8>>, test_flags: u32) -> i32 {
    let opt = Cell::new(0i32);
    let options = [opt_integer(b'o', "opt", &opt, "an integer option")];
    parse_options(args, None, &options, &["<...> cmd [options]"], test_flags);
    printf!("opt: {}\n", opt.get());
    print_args(args);
    0
}

/// Parses the flag options up to `cmd` and returns the flags to test.
fn parse_test_flags(args: &mut Vec<Vec<u8>>, usage: &[&str]) -> u32 {
    let flags = Cell::new(0u32);
    let flag = |name, help, bit| opt_bit(0, name, &flags, help, bit);
    let options = [
        opt_group("flag-options:"),
        flag("keep-dashdash", "pass PARSE_OPT_KEEP_DASHDASH to parse_options()", PARSE_OPT_KEEP_DASHDASH),
        flag(
            "stop-at-non-option",
            "pass PARSE_OPT_STOP_AT_NON_OPTION to parse_options()",
            PARSE_OPT_STOP_AT_NON_OPTION,
        ),
        flag("keep-argv0", "pass PARSE_OPT_KEEP_ARGV0 to parse_options()", PARSE_OPT_KEEP_ARGV0),
        flag("keep-unknown-opt", "pass PARSE_OPT_KEEP_UNKNOWN_OPT to parse_options()", PARSE_OPT_KEEP_UNKNOWN_OPT),
        flag("no-internal-help", "pass PARSE_OPT_NO_INTERNAL_HELP to parse_options()", PARSE_OPT_NO_INTERNAL_HELP),
        flag(
            "subcommand-optional",
            "pass PARSE_OPT_SUBCOMMAND_OPTIONAL to parse_options()",
            PARSE_OPT_SUBCOMMAND_OPTIONAL,
        ),
    ];
    parse_options(args, None, &options, usage, PARSE_OPT_STOP_AT_NON_OPTION);
    if args.first().is_none_or(|a| a != b"cmd") {
        error!("'cmd' is mandatory");
        usage_with_options(usage, &options);
    }
    flags.get()
}

pub fn cmd_parse_options_flags(args: &mut Vec<Vec<u8>>) -> i32 {
    let flags = parse_test_flags(args, &["test-tool parse-options-flags [flag-options] cmd [options]"]);
    parse_options_flags_cmd(args, flags)
}

type SubcommandFn = fn(&[Vec<u8>]) -> i32;

fn subcmd_one(args: &[Vec<u8>]) -> i32 {
    printf!("fn: subcmd_one\n");
    print_args(args);
    0
}

fn subcmd_two(args: &[Vec<u8>]) -> i32 {
    printf!("fn: subcmd_two\n");
    print_args(args);
    0
}

fn parse_subcommand_cmd(args: &mut Vec<Vec<u8>>, test_flags: u32) -> i32 {
    let f: Cell<Option<SubcommandFn>> = Cell::new(None);
    let opt = Cell::new(0i32);
    let options = [
        opt_group("Subcommands"),
        opt_subcommand_f("subcmd-one", &f, subcmd_one, "the first subcommand", 0),
        opt_subcommand("subcmd-two", &f, subcmd_two),
        opt_group("Options"),
        opt_integer(b'o', "opt", &opt, "an integer option"),
    ];
    if test_flags & PARSE_OPT_SUBCOMMAND_OPTIONAL != 0 {
        f.set(Some(subcmd_one));
    }
    parse_options(args, None, &options, &["<...> cmd subcmd-one", "<...> cmd subcmd-two"], test_flags);
    printf!("opt: {}\n", opt.get());
    f.get().expect("parse_options() requires a subcommand")(args)
}

pub fn cmd_parse_subcommand(args: &mut Vec<Vec<u8>>) -> i32 {
    let flags = parse_test_flags(args, &["test-tool parse-subcommand [flag-options] cmd <subcommand>"]);
    parse_subcommand_cmd(args, flags)
}

pub fn cmd_early_scan_options(args: &mut Vec<Vec<u8>>) -> i32 {
    let a_string: RefCell<OptString> = RefCell::new(None);
    let an_int = Cell::new(0i32);
    let a_bool = Cell::new(false);
    let a_short = Cell::new(false);
    let string = |name, help, flags| opt_string(0, name, &a_string, "str", help).flags(flags);
    let options = [
        opt_group("early scan test options"),
        opt_bool(0, "wanted", &a_bool, "wanted option taking no value").flags(PARSE_OPT_EARLY),
        string("wanted-value", "wanted option taking a value", PARSE_OPT_EARLY),
        string("skipped-value", "option whose value has to be skipped", 0),
        opt_alias(0, "alias-of-skipped", "skipped-value"),
        opt_integer(0, "number", &an_int, "option taking an integer value"),
        string("optarg", "option with an optional value", PARSE_OPT_OPTARG),
        string("lastarg", "option with a last argument default", PARSE_OPT_LASTARG_DEFAULT),
        string("early-optarg", "early option with an optional value", PARSE_OPT_EARLY | PARSE_OPT_OPTARG),
        string(
            "early-lastarg",
            "early option with a last argument default",
            PARSE_OPT_EARLY | PARSE_OPT_LASTARG_DEFAULT,
        ),
        opt_bool(0, "no-early", &a_bool, "early option whose name starts with 'no-'").flags(PARSE_OPT_EARLY),
        opt_bool(b's', "", &a_short, "short only option"),
        opt_lowlevel_callback(0, "low-level", "", "option with a low-level callback", |_, _, _, _| {
            ParseOptResult::Done
        })
        .flags(PARSE_OPT_NOARG | PARSE_OPT_NONEG),
        opt_callback_ll(0, "ll-value", "str", "option with a value and a low-level callback", |_, _, _, _| {
            ParseOptResult::Done
        })
        .flags(PARSE_OPT_NONEG),
    ];

    let mut flags = 0;
    let mut stop_at_found = false;
    let mut args = &args[1..];
    while let [first, rest @ ..] = args {
        match &first[..] {
            b"--stop-at-non-option" => flags |= EARLY_SCAN_STOP_AT_NON_OPTION,
            b"--stop-at-found" => stop_at_found = true,
            _ => break,
        }
        args = rest;
    }
    let stopped = early_scan_options(args, &options, flags, |opt, value, unset, pos| {
        printf!("found: {} at {pos}", b(opt.long()));
        if unset {
            printf!(" unset");
        }
        if let Some(value) = value {
            printf!(" value: {}", b(value));
        }
        printf!("\n");
        stop_at_found
    });
    printf!("stopped at: {stopped} of {}\n", args.len());
    0
}

/// The value checks of t0040, which go through the `--expect` option of the
/// tool itself. compat/harness/test_tool_diff.py covers output and errors.
#[cfg(test)]
mod tests {
    use super::*;

    fn check(expect: &[&str], words: &[&str]) {
        let mut args = vec![b"parse-options".to_vec()];
        args.extend(expect.iter().map(|e| [b"--expect=", e.as_bytes()].concat()));
        args.extend(words.iter().map(|w| w.as_bytes().to_vec()));
        assert_eq!(cmd_parse_options(&mut args), 0, "{words:?}");
    }

    #[test]
    fn booleans_and_bits() {
        for (value, words) in [
            (1, &["--yes"][..]),
            (1, &["--no-doubt"]),
            (1, &["-D"]),
            (1, &["--no-fear"]),
            (1, &["-B"]),
            (1, &["--yes", "--yes"]),
            (1, &["-DB"]),
            (0, &["-D", "--no-yes"]),
            (0, &["-D", "--no-no-doubt"]),
            (0, &["-D", "--doubt"]),
            (1, &["-bbbbb", "--no-or4"]),
            (1, &["-bbbbb", "--neg-or4"]),
            (6, &["-bb", "--or4"]),
            (6, &["-bb", "--no-neg-or4"]),
            (6, &["+", "+", "+", "+", "+", "+"]),
            (0, &["--boolean", "--no-bo"]),
        ] {
            check(&[&format!("boolean: {value}")], words);
        }
    }

    #[test]
    fn numbers() {
        check(&["integer: -2345"], &["-i", "-2345"]);
        check(&["integer: -239616"], &["-i", "-234k"]);
        check(&["unsigned: 3221225472"], &["-u", "3g"]);
        check(&["i16: 9000", "u16: 32768"], &["--i16", "9000", "--u16", "32k"]);
        check(&["integer: 1"], &["--mode1"]);
        check(&["integer: 3"], &["--mode34=3"]);
        check(&["integer: 12345"], &["-12345"]);
        check(&["integer: 4", "boolean: 5", "Callback: \"four\", 0"], &["--length=four", "-b", "-4"]);
    }

    #[test]
    fn strings_aliases_and_arguments() {
        check(&["string: 123"], &["--st", "123"]);
        check(&["string: 123"], &["--alias", "123"]);
        check(&["string: x", "file: prefix/f"], &["-Zx", "--file", "f"]);
        check(&["quiet: 0", "verbose: 3", "abbrev: 10"], &["-qq", "--no-quiet", "-vvv", "--abbrev=10"]);
        check(
            &["string: 123", "integer: 13", "arg 00: a1", "arg 01: b1", "arg 02: --boolean"],
            &["a1", "--string", "123", "b1", "--boolean", "-j", "13", "--", "--boolean"],
        );
        check(&["verbose: -1", "arg 00: --verbose"], &["--end-of-options", "--verbose"]);
    }
}
