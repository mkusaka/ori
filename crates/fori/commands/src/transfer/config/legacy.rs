//! Read-only compatibility with Git remote.c:read_remotes_file and
//! read_branches_file. Never treat a path as a legacy remote nickname.
use fori_core::{Error, Result};
use fori_repo::{Config, Layout};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
pub(crate) struct Legacy {
    pub urls: Vec<Vec<u8>>,
    pub fetch: Vec<Vec<u8>>,
    pub push: Vec<Vec<u8>>,
}

pub(super) fn read(layout: &Layout, config: &Config, name: &[u8]) -> Result<Option<Legacy>> {
    if name.is_empty() || name.contains(&b'/') || matches!(name, b"." | b"..") {
        return Ok(None);
    }
    for dir in ["remotes", "branches"] {
        let path = layout.common_dir.join(dir).join(OsStr::from_bytes(name));
        if !path.is_file() {
            continue;
        }
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("open", &path, e)),
        };
        if let Some((remote, _)) = parse(&file, &path, dir, layout, config, name)? {
            return Ok(Some(remote));
        }
    }
    Ok(None)
}

pub(crate) fn parse(
    file: &fs::File,
    path: &std::path::Path,
    dir: &str,
    layout: &Layout,
    config: &Config,
    name: &[u8],
) -> Result<Option<(Legacy, Vec<u8>)>> {
    const LIMIT: u64 = 16 << 20;
    let mut data = Vec::new();
    let size = file.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read", path, e))?;
    if size as u64 > LIMIT || data.contains(&0) {
        return Err(Error::invalid("invalid legacy remote file"));
    }
    let nick = String::from_utf8_lossy(name);
    // Git remote.c:warn_about_deprecated_remote_type.
    eprintln!(
        "warning: reading remote from \"{dir}/{nick}\", which is nominated for removal.\n\nIf you still use the \"remotes/\" directory it is recommended to\nmigrate to config-based remotes:\n\n\tgit remote rename {nick} {nick}\n\nIf you cannot, please let us know why you still need to use it by\nsending an e-mail to <git@vger.kernel.org>."
    );
    let mut remote = Legacy::default();
    let mut lines = data.split(|&b| b == b'\n');
    if dir == "branches" {
        let line = lines.next().unwrap_or_default().trim_ascii();
        if line.is_empty() {
            return Ok(None);
        }
        let mut fields = line.splitn(2, |&b| b == b'#');
        let url = fields.next().unwrap_or_default();
        let default;
        let branch = match fields.next() {
            Some(value) => value,
            None => {
                default = crate::init::default_branch(config);
                &default
            }
        };
        remote.urls.push(url.to_vec());
        let fetch = [b"refs/heads/".as_slice(), branch, b":refs/heads/", name].concat();
        let push = [b"HEAD:refs/heads/".as_slice(), branch].concat();
        super::check_mapping(Some(layout), b"fetch", &fetch)?;
        super::check_mapping(Some(layout), b"push", &push)?;
        remote.fetch.push(fetch);
        remote.push.push(push);
    } else {
        for line in lines {
            if let Some(value) = line.strip_prefix(b"URL:") {
                remote.urls.push(value.trim_ascii().to_vec());
            } else if let Some(value) = line.strip_prefix(b"Pull:") {
                let raw = value.trim_ascii();
                super::check_mapping(Some(layout), b"fetch", raw)?;
                remote.fetch.push(raw.to_vec());
            } else if let Some(value) = line.strip_prefix(b"Push:") {
                let raw = value.trim_ascii();
                super::check_mapping(Some(layout), b"push", raw)?;
                remote.push.push(raw.to_vec());
            }
        }
    }
    Ok((!remote.urls.is_empty()).then_some((remote, data)))
}
