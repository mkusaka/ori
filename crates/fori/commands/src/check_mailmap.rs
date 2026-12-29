use crate::{
    Context, ExitStatus, output_error,
    pretty::{Format, Person},
};
use fori_core::{Error, Result};
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut contacts = Vec::new();
    let mut stdin = false;
    let mut args = args.iter().map(|arg| arg.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                contacts.extend(args);
                break;
            }
            b"--stdin" => stdin = true,
            [b'-', _, ..] => return Err(Error::unsupported("check-mailmap option")),
            _ => contacts.push(arg),
        }
    }
    if !stdin && contacts.is_empty() {
        return Err(Error::invalid("no contacts specified"));
    }
    let mut fmt = Format::default();
    fmt.map.load(ctx)?;
    let mut text = Vec::new();
    let mut emit = |line: &[u8]| -> Result<()> {
        let p = if line.splitn(2, |&b| b == b'<').nth(1).is_some_and(|rest| rest.contains(&b'>')) {
            Person::parse(line, b"")
        } else {
            Person { name: b"", email: line, date: b"" }
        };
        let p = fmt.map.apply(p);
        text.clear();
        if !p.name.is_empty() {
            text.extend_from_slice(p.name);
            text.push(b' ');
        }
        text.push(b'<');
        text.extend_from_slice(p.email);
        text.push(b'>');
        ctx.line(&text)?;
        ctx.out.flush().map_err(output_error)
    };
    for contact in contacts {
        emit(contact)?;
    }
    if stdin {
        let mut input = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
                break;
            }
            emit(line.strip_suffix(b"\n").unwrap_or(&line))?;
        }
    }
    Ok(ExitStatus::Success)
}
