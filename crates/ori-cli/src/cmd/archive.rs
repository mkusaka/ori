use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use ori_core::attributes::{
    AttributeFileProvider, AttributeOptions, AttributeValue, check_attributes,
};
use ori_core::config::write_lockfile;
use ori_core::date::format_date;
use ori_core::object::ObjectKind;
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::tree_diff;
use ori_core::worktree::os_bytes;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git archive [<options>] <tree-ish> [<path>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        None,
        "format",
        "fmt",
        false,
        "create archive of the specified format",
    ),
    Opt::string(
        None,
        "prefix",
        "prefix",
        false,
        "prepend <prefix>/ to each filename",
    ),
    Opt::string(
        Some('o'),
        "output",
        "file",
        false,
        "write the archive to a file",
    ),
    Opt::string(
        None,
        "remote",
        "repo",
        false,
        "retrieve the archive from a remote repository",
    ),
    Opt::string(
        None,
        "exec",
        "command",
        false,
        "path to the remote archive command",
    ),
    Opt::string(
        None,
        "worktree-attributes",
        "",
        false,
        "use attributes from the worktree",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let Some(treeish) = parsed.arguments.first() else {
        return Err(Error::Usage(format!("{USAGE}\n")));
    };
    let treeish = treeish.to_string_lossy().into_owned();
    let oid = ori_core::revision::resolve(&repo, &treeish)?;
    let snapshot = tree_diff::tree_snapshot(&repo, &oid.to_hex())?;
    let config = ori_core::config::Config::read_all(Some(&repo))?;
    // ponytail: only file paths are checked, so a deep chain ending in an
    // empty tree slips through; walk trees here if that ever matters.
    let max_depth = ori_core::config::max_tree_depth(&config);
    if snapshot
        .keys()
        .any(|path| path.iter().filter(|byte| **byte == b'/').count() > max_depth)
    {
        let tree = ori_core::revision::resolve(&repo, &format!("{treeish}^{{tree}}"))?;
        return Err(Error::Exit(
            128,
            format!(
                "error: exceeded maximum allowed tree depth\nfatal: failed to unpack tree object {tree}"
            ),
        ));
    }
    let prefix = parsed
        .value("prefix")
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let paths = parsed
        .arguments
        .iter()
        .skip(1)
        .map(|s| os_bytes(s).to_vec())
        .collect::<Vec<_>>();
    let spec = Pathspec::parse(&paths, b"", b"/", GlobalPathspecFlags::default())?;
    let mut files = BTreeMap::new();
    let provider = TreeAttributes {
        repo: &repo,
        entries: &snapshot,
    };
    for (path, entry) in &snapshot {
        if !paths.is_empty() && spec.match_path(path, None).is_none() {
            continue;
        }
        let attrs = check_attributes(
            &provider,
            path,
            &[b"export-ignore", b"export-subst"],
            &AttributeOptions::default(),
        );
        if attrs.get(b"export-ignore".as_slice()) == Some(&AttributeValue::Set) {
            continue;
        }
        let object = repo.read_object(&entry.oid)?;
        if object.kind == ObjectKind::Blob {
            files.insert(path.clone(), object.data);
        }
    }
    let format = parsed
        .value("format")
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "tar".into());
    let bytes = match format.as_str() {
        "tar" => make_tar(&repo, oid, &files, &prefix)?,
        "zip" => make_zip(&repo, oid, &files, &prefix)?,
        _ => return Err(Error::fatal(format!("Unknown archive format '{format}'"))),
    };
    if let Some(output) = parsed.value("output") {
        write_lockfile(Path::new(output), &bytes)?;
    } else {
        std::io::stdout().lock().write_all(&bytes)?;
    }
    let _ = config;
    Ok(())
}

struct TreeAttributes<'a> {
    repo: &'a Repository,
    entries: &'a BTreeMap<Vec<u8>, tree_diff::DiffEntry>,
}
impl AttributeFileProvider for TreeAttributes<'_> {
    fn read_attribute_file(&self, path: &[u8]) -> Option<Vec<u8>> {
        self.entries
            .get(path)
            .and_then(|entry| self.repo.read_object(&entry.oid).ok())
            .map(|object| object.data)
    }
}
fn archive_entries(
    files: &BTreeMap<Vec<u8>, Vec<u8>>,
    prefix: &str,
) -> Vec<(Vec<u8>, Vec<u8>, bool)> {
    let mut all = BTreeMap::<Vec<u8>, (Vec<u8>, bool)>::new();
    if !prefix.is_empty() {
        let p = prefix.trim_end_matches('/').as_bytes().to_vec();
        all.insert([p.as_slice(), b"/"].concat(), (Vec::new(), true));
    }
    for (path, data) in files {
        let name = if prefix.is_empty() {
            path.clone()
        } else {
            [prefix.as_bytes(), path].concat()
        };
        let parts = name.split(|b| *b == b'/').collect::<Vec<_>>();
        for i in 1..parts.len() {
            let mut dir = parts[..i].join(&b"/"[..]);
            dir.push(b'/');
            all.entry(dir).or_insert((Vec::new(), true));
        }
        all.insert(name, (data.clone(), false));
    }
    all.into_iter()
        .map(|(n, (d, is_dir))| (n, d, is_dir))
        .collect()
}
fn make_tar(
    repo: &Repository,
    oid: ObjectId,
    files: &BTreeMap<Vec<u8>, Vec<u8>>,
    prefix: &str,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let commit = ori_core::revision::read_commit(repo, oid).ok();
    let timestamp = commit
        .as_ref()
        .map(|c| c.committer.date.timestamp)
        .unwrap_or(0);
    let pax = format!("comment={oid}");
    let record = pax_record(&pax);
    let mut header = tar_header(
        b"pax_global_header",
        0o666,
        record.len() as u64,
        timestamp,
        b'g',
    );
    out.extend_from_slice(&header);
    out.extend_from_slice(&record);
    pad512(&mut out, record.len());
    for (name, data, is_dir) in archive_entries(files, prefix) {
        header = tar_header(
            &name,
            if is_dir { 0o775 } else { 0o664 },
            data.len() as u64,
            timestamp,
            if is_dir { b'5' } else { b'0' },
        );
        out.extend_from_slice(&header);
        out.extend_from_slice(&data);
        pad512(&mut out, data.len());
    }
    out.resize(out.len() + ((10240 - out.len() % 10240) % 10240), 0);
    Ok(out)
}
fn pax_record(field: &str) -> Vec<u8> {
    let body = format!(" {field}\n");
    let mut n = body.len() + 1;
    loop {
        let record = format!("{n}{body}");
        if record.len() == n {
            return record.into_bytes();
        }
        n = record.len();
    }
}
fn tar_header(name: &[u8], mode: u32, size: u64, mtime: i64, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let name_part = name.get(..100).unwrap_or(name);
    h[..name_part.len()].copy_from_slice(name_part);
    octal(&mut h[100..108], mode as u64);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime.max(0) as u64);
    h[148..156].fill(b' ');
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[265..269].copy_from_slice(b"root");
    h[297..301].copy_from_slice(b"root");
    octal(&mut h[329..337], 0);
    octal(&mut h[337..345], 0);
    let sum: u64 = h.iter().map(|b| *b as u64).sum();
    let checksum = format!("{sum:07o}\0");
    h[148..156].copy_from_slice(checksum.as_bytes());
    h
}
fn octal(dst: &mut [u8], v: u64) {
    let text = format!("{:0width$o}\0", v, width = dst.len() - 1);
    dst.copy_from_slice(text.as_bytes());
}
fn pad512(out: &mut Vec<u8>, len: usize) {
    let n = (512 - len % 512) % 512;
    out.resize(out.len() + n, 0);
}
fn make_zip(
    repo: &Repository,
    oid: ObjectId,
    files: &BTreeMap<Vec<u8>, Vec<u8>>,
    prefix: &str,
) -> Result<Vec<u8>> {
    let timestamp = ori_core::revision::read_commit(repo, oid)
        .ok()
        .map(|c| c.committer.date.timestamp)
        .unwrap_or(0);
    let (dos_time, dos_date) = dos_timestamp(timestamp);
    let mut out = Vec::new();
    let mut central = Vec::new();
    let entries = archive_entries(files, prefix);
    for (name, data, is_dir) in &entries {
        let name = std::str::from_utf8(name).unwrap_or("_").as_bytes();
        let plain = if *is_dir { Vec::new() } else { data.clone() };
        let crc = crc32(&plain);
        let offset = out.len() as u32;
        let mut extra = Vec::with_capacity(9);
        put16(&mut extra, 0x5455);
        put16(&mut extra, 5);
        extra.push(1);
        extra.extend_from_slice(&(timestamp as u32).to_le_bytes());
        put32(&mut out, 0x04034b50);
        put16(&mut out, 10);
        put16(&mut out, 0);
        put16(&mut out, 0);
        put16(&mut out, dos_time);
        put16(&mut out, dos_date);
        put32(&mut out, crc);
        put32(&mut out, plain.len() as u32);
        put32(&mut out, plain.len() as u32);
        put16(&mut out, name.len() as u16);
        put16(&mut out, extra.len() as u16);
        out.extend_from_slice(name);
        out.extend_from_slice(&extra);
        out.extend_from_slice(&plain);
        let mut c = Vec::new();
        put32(&mut c, 0x02014b50);
        put16(&mut c, 0);
        put16(&mut c, 10);
        put16(&mut c, 0);
        put16(&mut c, 0);
        put16(&mut c, dos_time);
        put16(&mut c, dos_date);
        put32(&mut c, crc);
        put32(&mut c, plain.len() as u32);
        put32(&mut c, plain.len() as u32);
        put16(&mut c, name.len() as u16);
        put16(&mut c, extra.len() as u16);
        put16(&mut c, 0);
        put16(&mut c, 0);
        put16(&mut c, if *is_dir { 0 } else { 1 });
        put32(&mut c, if *is_dir { 0x10 } else { 0 });
        put32(&mut c, offset);
        c.extend_from_slice(name);
        c.extend_from_slice(&extra);
        central.extend_from_slice(&c);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    put32(&mut out, 0x06054b50);
    put16(&mut out, 0);
    put16(&mut out, 0);
    let count = entries.len() as u16;
    put16(&mut out, count);
    put16(&mut out, count);
    put32(&mut out, central.len() as u32);
    put32(&mut out, cd_offset);
    let comment = oid.to_hex();
    put16(&mut out, comment.len() as u16);
    out.extend_from_slice(comment.as_bytes());
    Ok(out)
}
fn dos_timestamp(timestamp: i64) -> (u16, u16) {
    let text =
        format_date(ori_core::date::Date::new(timestamp, 0), "iso", timestamp).unwrap_or_default();
    let mut i = text.split_whitespace();
    let date = i.next().unwrap_or("1980-01-01");
    let time = i.next().unwrap_or("00:00:00");
    let d = date
        .split('-')
        .filter_map(|s| s.parse::<u16>().ok())
        .collect::<Vec<_>>();
    let t = time
        .split(':')
        .filter_map(|s| s.parse::<u16>().ok())
        .collect::<Vec<_>>();
    let year = d.first().copied().unwrap_or(1980).clamp(1980, 2107) - 1980;
    let month = d.get(1).copied().unwrap_or(1);
    let day = d.get(2).copied().unwrap_or(1);
    let hour = t.first().copied().unwrap_or(0);
    let min = t.get(1).copied().unwrap_or(0);
    let sec = t.get(2).copied().unwrap_or(0);
    (
        (hour << 11) | (min << 5) | (sec / 2),
        (year << 9) | (month << 5) | day,
    )
}
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for b in bytes {
        crc ^= *b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb88320 } else { 0 };
        }
    }
    !crc
}
fn put16(v: &mut Vec<u8>, n: u16) {
    v.extend_from_slice(&n.to_le_bytes());
}
fn put32(v: &mut Vec<u8>, n: u32) {
    v.extend_from_slice(&n.to_le_bytes());
}
