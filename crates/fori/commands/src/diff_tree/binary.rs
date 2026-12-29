//! A binary patch can always be expressed as two independent literals. Git
//! may choose a smaller delta, but the two directions apply identically.
use crate::output_error;
use fori_core::{Error, Result};
use std::io::Write;
use zlib_rs::{Deflate, DeflateFlush, Status};

fn line(data: &[u8], out: &mut Vec<u8>) {
    let count = data.len() as u8;
    out.push(if count <= 26 { b'A' + count - 1 } else { b'a' + (count - 27) });
    for group in data.chunks(4) {
        let mut n = group.iter().fold(0u32, |acc, &b| (acc << 8) | u32::from(b)) << ((4 - group.len()) * 8);
        let mut encoded = [0; 5];
        for digit in encoded.iter_mut().rev() {
            *digit = crate::apply::BASE85[(n % 85) as usize];
            n /= 85;
        }
        out.extend_from_slice(&encoded);
    }
    out.push(b'\n');
}
fn literal(mut data: &[u8], level: i32, out: &mut Vec<u8>) -> Result<()> {
    writeln!(out, "literal {}", data.len()).map_err(output_error)?;
    let mut stream = Deflate::new(level, true, 15);
    let mut buf = [0u8; 52 * 128];
    let mut offset = 0usize;
    let bad = || Error::invalid("binary patch compression failed");
    loop {
        let (a, b) = (stream.total_in(), stream.total_out());
        let status = stream.compress(data, &mut buf[offset..], DeflateFlush::Finish).map_err(|_| bad())?;
        let consumed = (stream.total_in() - a) as usize;
        let written = (stream.total_out() - b) as usize;
        data = data.get(consumed..).ok_or_else(bad)?;
        offset += written;
        if offset == buf.len() || status == Status::StreamEnd {
            for chunk in buf[..offset].chunks(52) {
                line(chunk, out);
            }
            offset = 0;
        }
        if status == Status::StreamEnd {
            break;
        }
        if written == 0 && consumed == 0 {
            return Err(bad());
        }
    }
    out.push(b'\n');
    Ok(())
}

pub(super) fn patch(old: &[u8], new: &[u8], level: i32, out: &mut Vec<u8>) -> Result<()> {
    out.extend_from_slice(b"GIT binary patch\n");
    literal(new, level, out)?;
    literal(old, level, out)
}
