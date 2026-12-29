//! The command line of fori.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1);
    // Short invocations already own each OsString. Avoid a second heap
    // allocation just to collect their handles into a contiguous slice.
    let mut inline = [const { std::ffi::OsString::new() }; 4];
    let status = if let Some(words) = inline.get_mut(..args.len()) {
        for (word, arg) in words.iter_mut().zip(args) {
            *word = arg;
        }
        fori_commands::run_cli(words)
    } else {
        fori_commands::run_cli(&args.collect::<Vec<_>>())
    };
    ExitCode::from(status.code())
}
