//! Conversion of decomposed file names on macOS. Ported from
//! compat/precompose_utf8.c; elsewhere names are used as they are.

use crate::repository::the_repository;

#[cfg(target_os = "macos")]
use crate::{
    config::repo_config_set,
    path::repo_git_path,
    usage::{b, errno, set_errno},
    utf8::{Iconv, reencode_string_iconv},
    wrapper::{access, close, open, unlink},
};

#[cfg(target_os = "macos")]
pub fn probe_utf8_pathname_composition() {
    const AUML_NFC: &[u8] = b"\xc3\xa4";
    const AUML_NFD: &[u8] = b"\x61\xcc\x88";
    let repo = the_repository();
    if repo.cfg().precomposed_unicode.get().is_some() {
        return; // Defined in the global config; respect it.
    }
    let nfc = repo_git_path(repo, AUML_NFC);
    let fd = open(&nfc, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
    if fd >= 0 {
        close(fd);
        let precomposed = access(&repo_git_path(repo, AUML_NFD), libc::R_OK) == 0;
        repo.cfg().precomposed_unicode.set(Some(precomposed));
        let value: &[u8] = if precomposed { b"true" } else { b"false" };
        repo_config_set(repo, b"core.precomposeunicode", Some(value));
        if unlink(&nfc) != 0 {
            die_errno!("failed to unlink '{}'", b(&nfc));
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn probe_utf8_pathname_composition() {}

#[cfg(target_os = "macos")]
pub fn precompose_string_if_needed(name: &[u8]) -> Vec<u8> {
    if name.is_ascii() {
        return name.to_vec();
    }
    let repo = the_repository();
    let cfg = repo.cfg();
    if cfg.precomposed_unicode.get().is_none() {
        cfg.precomposed_unicode.set(repo.config_get_bool("core.precomposeunicode"));
    }
    if cfg.precomposed_unicode.get() != Some(true) {
        return name.to_vec();
    }
    precompose_string(name).unwrap_or_else(|| name.to_vec())
}

/// The composed form of `name`, whatever the configuration says.
#[cfg(target_os = "macos")]
pub fn precompose_string(name: &[u8]) -> Option<Vec<u8>> {
    reencode_string_iconv(name, &mut Iconv::open(b"UTF-8", b"UTF-8-MAC")?, 0)
}

#[cfg(not(target_os = "macos"))]
pub fn precompose_string_if_needed(name: &[u8]) -> Vec<u8> {
    let _ = the_repository();
    name.to_vec()
}

/// Converts the arguments and the prefix of a command.
pub fn precompose_argv_prefix(argv: &mut [Vec<u8>], prefix: Option<&'static [u8]>) -> Option<&'static [u8]> {
    for arg in argv {
        *arg = precompose_string_if_needed(arg);
    }
    prefix.map(|p| {
        let new = precompose_string_if_needed(p);
        if new == p { p } else { crate::repository::leak(new) }
    })
}

/// Converts a directory entry. Unlike in the functions above, a missing
/// setting means no conversion. Keeps errno.
pub fn precompose_entry_name(name: Vec<u8>) -> Vec<u8> {
    #[cfg(target_os = "macos")]
    if !name.is_ascii() && the_repository().cfg().precomposed_unicode.get() == Some(true) {
        let saved_errno = errno();
        let Some(mut conv) = Iconv::open(b"UTF-8", b"UTF-8-MAC") else {
            die!(
                raw "iconv_open({},{}) failed, but needed:\n    precomposed unicode is not supported.\n    If you want to use decomposed unicode, run\n    \"git config core.precomposeunicode false\"\n",
                "UTF-8",
                "UTF-8-MAC"
            );
        };
        // Names that cannot be converted are shown as they are.
        let name = reencode_string_iconv(&name, &mut conv, 0).unwrap_or(name);
        set_errno(saved_errno);
        return name;
    }
    name
}
