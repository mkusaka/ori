use super::Entry;
use fori_core::{Error, HashKind, Id, Result};
use zlib_rs::{Deflate, DeflateFlush, Status};
fn large() -> Error {
    Error::unsupported("ZIP64 archive")
}
fn deflate(mut input: &[u8], level: i32) -> Result<Vec<u8>> {
    let mut z = Deflate::new(level, false, 15);
    let mut block = [0; 32768];
    let mut data = Vec::new();
    let bad = || Error::invalid("archive compression failed");
    loop {
        let (start, end) = (z.total_in(), z.total_out());
        let status = z.compress(input, &mut block, DeflateFlush::Finish).map_err(|_| bad())?;
        let used = usize::try_from(z.total_in().checked_sub(start).ok_or_else(bad)?).map_err(|_| bad())?;
        let produced = usize::try_from(z.total_out().checked_sub(end).ok_or_else(bad)?).map_err(|_| bad())?;
        data.extend_from_slice(block.get(..produced).ok_or_else(bad)?);
        input = input.get(used..).ok_or_else(bad)?;
        if status == Status::StreamEnd {
            return Ok(data);
        }
        if used == 0 && produced == 0 {
            return Err(bad());
        }
    }
}
pub(super) fn gzip(data: &[u8], level: i32) -> Result<Vec<u8>> {
    let extra = match level {
        0 | 1 => 4,
        9 => 2,
        _ => 0,
    };
    let mut out = vec![31, 139, 8, 0, 0, 0, 0, 0, extra, 3];
    if level == 0 {
        // Git feeds zlib in 10 KiB tar records. At level zero the first
        // complete record crossing 32 KiB flushes a stored block. Finish
        // always writes one last block, even on an exact boundary.
        let (blocks, tail) = data.as_chunks::<{ 40 * 1024 }>();
        for block in blocks {
            stored(&mut out, block, false)?;
        }
        stored(&mut out, tail, true)?;
    } else {
        out.extend_from_slice(&deflate(data, level)?);
    }
    out.extend_from_slice(&crc32fast::hash(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    Ok(out)
}
fn stored(out: &mut Vec<u8>, block: &[u8], last: bool) -> Result<()> {
    let size = u16::try_from(block.len()).map_err(|_| Error::invalid("oversized stored block"))?;
    out.push(u8::from(last));
    u16s(out, &[size, !size]);
    out.extend_from_slice(block);
    Ok(())
}
fn u16s(out: &mut Vec<u8>, values: &[u16]) {
    for x in values {
        out.extend_from_slice(&x.to_le_bytes());
    }
}
fn u32s(out: &mut Vec<u8>, values: &[u32]) {
    for x in values {
        out.extend_from_slice(&x.to_le_bytes());
    }
}
fn size(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| large())
}
pub(super) fn encode<H: HashKind>(
    entries: &[Entry<H>],
    commit: Option<Id<H>>,
    stamp: u64,
    level: i32,
) -> Result<Vec<u8>> {
    let count = u16::try_from(entries.len()).map_err(|_| large())?;
    let timestamp = jiff::Timestamp::new(i64::try_from(stamp).map_err(|_| large())?, 0).map_err(|_| large())?;
    let zone = match std::env::var("TZ").as_deref() {
        Ok("UTC" | "UTC0" | "GMT" | "GMT0") => jiff::tz::TimeZone::UTC,
        _ => jiff::tz::TimeZone::system(),
    };
    let local = zone.to_datetime(timestamp);
    let date = (i32::from(local.day()) + 32 * i32::from(local.month()) + 512 * (i32::from(local.year()) - 1980)) as u16;
    let time = (i32::from(local.second()) / 2 + 32 * i32::from(local.minute()) + 2048 * i32::from(local.hour())) as u16;
    let mut extra = Vec::new();
    if stamp <= i32::MAX as u64 {
        u16s(&mut extra, &[0x5455, 5]);
        extra.push(1);
        u32s(&mut extra, &[stamp as u32]);
    }
    let mut out = Vec::new();
    let mut directory = Vec::new();
    for entry in entries {
        let name = &entry.name;
        let data = &entry.data;
        let flags = if !name.is_ascii() && std::str::from_utf8(name).is_ok() { 0x800 } else { 0 };
        let (creator, attr) = match entry.mode {
            0o040000 | 0o160000 => (0, 16),
            0o120000 => (0x317, 0o120777u32 << 16),
            0o100755 => (0x317, entry.mode << 16),
            _ => (0, 0),
        };
        let mut packed = None;
        if level != 0 && !data.is_empty() && matches!(entry.mode, 0o100644 | 0o100755) {
            let z = deflate(data, level)?;
            if z.len() < data.len() {
                packed = Some(z);
            }
        }
        let method = if packed.is_some() { 8 } else { 0 };
        let body = packed.as_deref().unwrap_or(data);
        let offset = size(out.len())?;
        let start = out.len();
        u32s(&mut out, &[0x04034b50]);
        u16s(&mut out, &[10, flags, method, time, date]);
        u32s(&mut out, &[crc32fast::hash(data), size(body.len())?, size(data.len())?]);
        u16s(&mut out, &[u16::try_from(name.len()).map_err(|_| large())?, extra.len() as u16]);
        u32s(&mut directory, &[0x02014b50]);
        u16s(&mut directory, &[creator]);
        directory.extend_from_slice(out.get(start + 4..).ok_or_else(large)?);
        let text = !matches!(entry.mode, 0o040000 | 0o160000)
            && !entry.binary.unwrap_or_else(|| fori_diff::text::is_binary(data));
        u16s(&mut directory, &[0, 0, u16::from(text)]);
        u32s(&mut directory, &[attr, offset]);
        for dest in [&mut out, &mut directory] {
            dest.extend_from_slice(name);
            dest.extend_from_slice(&extra);
        }
        out.extend_from_slice(body);
    }
    let start = size(out.len())?;
    out.extend_from_slice(&directory);
    u32s(&mut out, &[0x06054b50]);
    u16s(&mut out, &[0, 0, count, count]);
    u32s(&mut out, &[size(directory.len())?, start]);
    if let Some(id) = commit {
        u16s(&mut out, &[(H::LEN * 2) as u16]);
        out.extend_from_slice(id.hex().as_bytes());
    } else {
        u16s(&mut out, &[0]);
    }
    Ok(out)
}
