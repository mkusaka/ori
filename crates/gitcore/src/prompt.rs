//! Asking the user. Ported from prompt.c.

use crate::parse::git_env_bool;
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::terminal::git_terminal_prompt;
use crate::usage::{b, errno, strerror};
use crate::wrapper::{close, getenv};
use crate::{stdio, strbuf};

pub const PROMPT_ASKPASS: u32 = 1 << 0;
pub const PROMPT_ECHO: u32 = 1 << 1;

fn do_askpass(cmd: &[u8], prompt: &[u8]) -> Option<Vec<u8>> {
    let mut pass = ChildProcess::new();
    pass.arg(cmd).arg(prompt);
    pass.out = -1;
    if start_command(&mut pass) != 0 {
        return None;
    }
    let mut buffer = Vec::new();
    let mut err = strbuf::read(&mut buffer, pass.out, 20) < 0;
    close(pass.out);
    err |= finish_command(&mut pass) != 0;
    if err {
        error!("unable to read askpass response from '{}'", b(cmd));
        return None;
    }
    let len = buffer.iter().position(|c| b"\r\n\0".contains(c)).unwrap_or(buffer.len());
    buffer.truncate(len);
    Some(buffer)
}

/// Dies if there is no answer.
pub fn git_prompt(prompt: &[u8], flags: u32) -> Vec<u8> {
    if flags & PROMPT_ASKPASS != 0 {
        let askpass = getenv("GIT_ASKPASS")
            .or_else(|| the_repository().cfg().askpass_program.borrow().clone())
            .or_else(|| getenv("SSH_ASKPASS"));
        if let Some(r) = askpass.filter(|a| !a.is_empty()).and_then(|a| do_askpass(&a, prompt)) {
            return r;
        }
    }
    let err = if git_env_bool("GIT_TERMINAL_PROMPT", true) {
        if let Some(r) = git_terminal_prompt(prompt, flags & PROMPT_ECHO != 0) {
            return r;
        }
        strerror(errno())
    } else {
        "terminal prompts disabled".to_owned()
    };
    // prompts already contain ": " at the end
    die!("could not read {}{}", b(prompt), err)
}

/// Returns false at the end of the input.
pub fn git_read_line_interactively(line: &mut Vec<u8>) -> bool {
    stdio::flush_stdout();
    strbuf::getline(line, &mut stdio::stdin())
}
