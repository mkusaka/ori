//! Running the user's editor. Ported from editor.c.

use crate::abspath::{is_absolute_path, realpath};
use crate::advice::{Advice, advice_enabled};
pub use crate::color::is_terminal_dumb;
use crate::path::repo_git_path;
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::usage::b;
use crate::wrapper::{close, getenv, open, unlink, write_in_full};
use crate::{pager, sigchain, strbuf};

const DEFAULT_EDITOR: &[u8] = b"vi";

/// `None` on dumb terminals without a configured editor.
pub fn git_editor() -> Option<Vec<u8>> {
    let terminal_is_dumb = is_terminal_dumb();
    getenv("GIT_EDITOR")
        .or_else(|| the_repository().cfg().editor_program.borrow().clone())
        .or_else(|| if terminal_is_dumb { None } else { getenv("VISUAL") })
        .or_else(|| getenv("EDITOR"))
        .or_else(|| (!terminal_is_dumb).then(|| DEFAULT_EDITOR.to_vec()))
}

pub fn git_sequence_editor() -> Option<Vec<u8>> {
    getenv("GIT_SEQUENCE_EDITOR")
        .or_else(|| the_repository().config_get_string_tmp("sequence.editor"))
        .or_else(git_editor)
}

fn launch_specified_editor(editor: Option<Vec<u8>>, path: &[u8], buffer: Option<&mut Vec<u8>>, env: &[Vec<u8>]) -> i32 {
    let Some(editor) = editor else {
        return error!("Terminal is dumb, but EDITOR unset");
    };
    if editor != b":" {
        // SAFETY: isatty only inspects the descriptor.
        let print_waiting_for_editor = advice_enabled(Advice::WaitingForEditor) && unsafe { libc::isatty(2) } != 0;
        if print_waiting_for_editor {
            // A dumb terminal cannot erase the line later on. Add a newline to
            // separate the hint from subsequent output.
            //
            // Make sure that our message is separated with a whitespace from
            // further cruft that may be written by the editor.
            let term = if is_terminal_dumb() { '\n' } else { ' ' };
            eprintf!(_("hint: Waiting for your editor to close the file...{}"), term);
        }
        let mut p = ChildProcess::new();
        p.arg(&editor).arg(realpath(path));
        p.env.extend_from_slice(env);
        p.use_shell = true;
        p.trace2_child_class = Some("editor");
        if start_command(&mut p) < 0 {
            return error!("unable to start editor '{}'", b(&editor));
        }
        sigchain::push_ignore(libc::SIGINT);
        sigchain::push_ignore(libc::SIGQUIT);
        let ret = finish_command(&mut p);
        sigchain::pop(libc::SIGINT);
        sigchain::pop(libc::SIGQUIT);
        let sig = ret - 128;
        if sig == libc::SIGINT || sig == libc::SIGQUIT {
            // SAFETY: no memory is involved.
            unsafe { libc::raise(sig) };
        }
        if print_waiting_for_editor && !is_terminal_dumb() {
            // Erase the entire line to avoid wasting the vertical space.
            pager::term_clear_line();
        }
        if ret != 0 {
            return error!("there was a problem with the editor '{}'", b(&editor));
        }
    }
    if let Some(buffer) = buffer {
        if strbuf::read_file(buffer, path) < 0 {
            return error_errno!(raw "could not read file '{}'", b(path));
        }
    }
    0
}

/// Lets the user edit a file, and appends its new contents to `buffer`.
pub fn launch_editor(path: &[u8], buffer: Option<&mut Vec<u8>>, env: &[Vec<u8>]) -> i32 {
    launch_specified_editor(git_editor(), path, buffer, env)
}

pub fn launch_sequence_editor(path: &[u8], buffer: Option<&mut Vec<u8>>, env: &[Vec<u8>]) -> i32 {
    launch_specified_editor(git_sequence_editor(), path, buffer, env)
}

/// Lets the user edit `buffer` in the file `path`, which is removed again. A
/// relative path is relative to the Git directory.
pub fn strbuf_edit_interactively(r: &'static Repository, buffer: &mut Vec<u8>, path: &[u8], env: &[Vec<u8>]) -> i32 {
    let path = if is_absolute_path(path) { path.to_vec() } else { repo_git_path(r, path) };
    let fd = open(&path, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o666);
    if fd < 0 {
        return error_errno!("could not open '{}' for writing", b(&path));
    }
    if !write_in_full(fd, buffer) {
        let res = error_errno!("could not write to '{}'", b(&path));
        close(fd);
        return res;
    }
    if close(fd) < 0 {
        return error_errno!("could not close '{}'", b(&path));
    }
    buffer.clear();
    let mut res = 0;
    if launch_editor(&path, Some(buffer), env) < 0 {
        res = error_errno!("could not edit '{}'", b(&path));
    }
    unlink(&path);
    res
}
