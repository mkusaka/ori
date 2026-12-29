//! Plain data shared by the command and its HTTP child. Sensitive values
//! travel on the private pipe; no URL or header is part of the command line.
use crate::{
    http_frames::{Entity, Frames},
    invalid,
};
use std::io::{self, Read, Write};

pub struct Settings {
    pub follow: u8,
    pub post_buffer: u64,
    pub headers: Vec<Vec<u8>>,
    pub proxy: Vec<u8>,
}
impl Default for Settings {
    fn default() -> Self {
        Self { follow: 1, post_buffer: 16 * 65520, headers: Vec::new(), proxy: Vec::new() }
    }
}

fn field(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let mut writer = Frames(out);
    writer.write_all(data)?;
    writer.end()
}
fn read(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    Entity::new(input).take(65537).read_to_end(&mut buf)?;
    if buf.len() > 65536 {
        return Err(invalid("oversized HTTP setting"));
    }
    Ok(buf)
}
impl Settings {
    pub(crate) fn send(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&[self.follow])?;
        out.write_all(&self.post_buffer.to_be_bytes())?;
        field(out, &self.proxy)?;
        for header in &self.headers {
            field(out, header)?;
        }
        field(out, b"")
    }
    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let mut follow = [0];
        let mut size = [0; 8];
        input.read_exact(&mut follow)?;
        input.read_exact(&mut size)?;
        let [follow] = follow;
        let proxy = read(input)?;
        let mut headers = Vec::new();
        loop {
            let line = read(input)?;
            if line.is_empty() {
                break;
            }
            if headers.len() >= 128 {
                return Err(invalid("too many HTTP headers"));
            }
            headers.push(line);
        }
        Ok(Self { follow, post_buffer: u64::from_be_bytes(size), headers, proxy })
    }
}
