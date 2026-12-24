//! `git-shell`, a login shell that only runs a few commands. Ported from
//! shell.c.

use crate::alias::split_cmdline;
use crate::cstdlib::c_str;
use crate::ctype::isspace;
use crate::exec_cmd::{execv_git_cmd, setup_path};
use crate::quote::sq_dequote;
use crate::run_command::{ChildProcess, run_command};
use crate::stdio;
use crate::usage::{b, errno};
use crate::wrapper::{access, chdir, cstr, getenv};

const COMMAND_DIR: &str = "git-shell-commands";
const HELP_COMMAND: &str = "git-shell-commands/help";
const NOLOGIN_COMMAND: &str = "git-shell-commands/no-interactive-login";

fn do_generic_cmd(me: &str, arg: Option<&[u8]>) -> i32 {
    setup_path();
    let Some(arg) = arg.and_then(sq_dequote).filter(|arg| arg.first() != Some(&b'-')) else { die!("bad argument") };
    let Some(me) = me.strip_prefix("git-") else { die!("bad command") };
    execv_git_cmd(&[me.as_bytes(), &arg])
}

/// Tests that the command contains no `.` or `/` characters.
fn is_valid_cmd_name(cmd: &[u8]) -> bool {
    !cmd.iter().any(|c| b"./".contains(c))
}

fn make_cmd(prog: &[u8]) -> Vec<u8> {
    [COMMAND_DIR.as_bytes(), b"/", prog].concat()
}

fn cd_to_homedir() {
    let Some(home) = getenv("HOME") else { die!("could not determine user's home directory; HOME is unset") };
    if chdir(&home) == -1 {
        die!("could not chdir to user's home directory");
    }
}

const MAX_INTERACTIVE_COMMAND: usize = 4 * 1024 * 1024;

/// `fgets()`, which never takes more than the buffer of the original.
fn read_command() -> Option<Vec<u8>> {
    let mut rawargs = Vec::new();
    let mut stdin = stdio::stdin();
    while rawargs.len() < MAX_INTERACTIVE_COMMAND - 1
        && let Some(c) = stdin.getc()
    {
        rawargs.push(c);
        if c == b'\n' {
            break;
        }
    }
    if rawargs.is_empty() || stdin.error() {
        return None;
    }
    rawargs.truncate(c_str(&rawargs).len());
    Some(rawargs)
}

fn run_shell() {
    if access(NOLOGIN_COMMAND.as_bytes(), libc::F_OK) == 0 {
        // Interactive login disabled.
        let mut nologin_cmd = ChildProcess::new();
        nologin_cmd.arg(NOLOGIN_COMMAND);
        let status = run_command(&mut nologin_cmd);
        stdio::exit(if status < 0 { 127 } else { status });
    }

    // Print help if enabled
    let mut help_cmd = ChildProcess::new();
    help_cmd.silent_exec_failure = true;
    help_cmd.arg(HELP_COMMAND);
    run_command(&mut help_cmd);

    loop {
        eprintf!("git> ");

        // We don't want to allocate arbitrary amounts of memory on behalf of
        // a possibly untrusted client, and we're subject to OS limits on
        // command length anyway.
        stdio::flush_stdout();
        let Some(mut rawargs) = read_command() else {
            eprintf!("\n");
            break;
        };

        // If the input was truncated, reject the command. That's better than
        // running bogus input, and there's a good chance it's just malicious
        // garbage anyway.
        if rawargs.len() >= MAX_INTERACTIVE_COMMAND - 1 {
            die!("invalid command format: input too long");
        }
        if rawargs.last() == Some(&b'\n') {
            rawargs.pop();
            if rawargs.last() == Some(&b'\r') {
                rawargs.pop();
            }
        }

        let mut argv = match split_cmdline(&rawargs) {
            Ok(argv) => argv,
            Err(err) => {
                eprintf!("invalid command format '{}': {}\n", b(&rawargs), err);
                continue;
            }
        };
        let prog = argv[0].clone();
        if matches!(&prog[..], b"quit" | b"logout" | b"exit" | b"bye") {
            break;
        } else if prog.is_empty() {
        } else if is_valid_cmd_name(&prog) {
            argv[0] = make_cmd(&prog);
            let mut cmd = ChildProcess::new();
            cmd.silent_exec_failure = true;
            cmd.args(argv);
            if run_command(&mut cmd) == -1 && errno() == libc::ENOENT {
                eprintf!("unrecognized command '{}'\n", b(&prog));
            }
        } else {
            eprintf!("invalid command format '{}'\n", b(&prog));
        }
    }
}

/// `execv()`; only returns if it failed.
fn execv(path: &[u8], argv: &[Vec<u8>]) {
    let argv: Vec<_> = argv.iter().map(|arg| cstr(arg)).collect();
    let mut ptrs: Vec<_> = argv.iter().map(|arg| arg.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    stdio::flush_stdout();
    // SAFETY: the array ends in a null pointer, and its strings outlive the
    // call.
    unsafe { libc::execv(cstr(path).as_ptr(), ptrs.as_ptr()) };
}

const CMD_LIST: [&str; 3] = ["git-receive-pack", "git-upload-pack", "git-upload-archive"];

pub fn cmd_main(argv: Vec<Vec<u8>>) -> i32 {
    // Special hack to pretend to be a CVS server
    let command = if argv.len() == 2 && argv[1] == b"cvs server" {
        &argv[1]
    } else if argv.len() == 1 {
        // Allow the user to run an interactive shell
        cd_to_homedir();
        if access(COMMAND_DIR.as_bytes(), libc::R_OK | libc::X_OK) == -1 {
            die!(
                raw "Interactive git shell is not enabled.\n\
                 hint: ~/git-shell-commands should exist and have read and execute access."
            );
        }
        run_shell();
        return 0;
    } else if argv.len() != 3 || argv[1] != b"-c" {
        // We do not accept any other modes except "-c" followed by "cmd arg",
        // where "cmd" is a very limited subset of git commands or a command
        // in the COMMAND_DIR
        die!("Run with no arguments or with -c cmd");
    } else {
        &argv[2]
    };

    let mut prog = command.clone();
    if prog.starts_with(b"git") && prog.get(3).is_some_and(|&c| isspace(c)) {
        // Accept "git foo" as if the caller said "git-foo".
        prog[3] = b'-';
    }

    for name in CMD_LIST {
        match prog.strip_prefix(name.as_bytes()) {
            Some([]) => return do_generic_cmd(name, None),
            Some([b' ', arg @ ..]) => return do_generic_cmd(name, Some(arg)),
            _ => {}
        }
    }

    cd_to_homedir();
    match split_cmdline(&prog) {
        Ok(user_argv) => {
            if is_valid_cmd_name(&user_argv[0]) {
                execv(&make_cmd(&user_argv[0]), &user_argv);
            }
            die!("unrecognized command '{}'", b(command));
        }
        Err(err) => die!("invalid command format '{}': {}", b(command), err),
    }
}
