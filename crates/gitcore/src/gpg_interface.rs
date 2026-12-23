//! Creating and checking signatures with gpg, gpgsm and ssh-keygen. Ported from
//! gpg-interface.c.

use crate::commit::{find_commit_header, remove_signature};
use crate::config::{config_error_nonbool, git_config_pathname, git_config_string, repo_config};
use crate::date::{DateMode, DateModeType, show_date};
use crate::ident::{IDENT_NO_DATE, IDENT_STRICT, git_committer_info, split_ident_line};
use crate::parse::strtoumax;
use crate::path::{file_exists, interpolate_path};
use crate::repository::the_repository;
use crate::run_command::{ChildProcess, pipe_command};
use crate::sigchain;
use crate::stdio::stdout;
use crate::strbuf;
use crate::tempfile::{Tempfile, mks_tempfile_tsm};
use crate::usage::b;
use crate::wrapper::{unlink_or_warn, write_in_full};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub const GPG_VERIFY_VERBOSE: u32 = 1 << 0;
pub const GPG_VERIFY_RAW: u32 = 1 << 1;
pub const GPG_VERIFY_OMIT_STATUS: u32 = 1 << 2;

/// `enum signature_trust_level`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum TrustLevel {
    #[default]
    Undefined,
    Never,
    Marginal,
    Fully,
    Ultimate,
}

const TRUST_LEVELS: [(TrustLevel, &str); 5] = [
    (TrustLevel::Undefined, "undefined"),
    (TrustLevel::Never, "never"),
    (TrustLevel::Marginal, "marginal"),
    (TrustLevel::Fully, "fully"),
    (TrustLevel::Ultimate, "ultimate"),
];

impl TrustLevel {
    /// `gpg_trust_level_to_str()`
    pub fn name(self) -> &'static str {
        TRUST_LEVELS[self as usize].1
    }

    /// `parse_gpg_trust_level()`: the name in upper case.
    fn parse(level: &[u8]) -> Option<TrustLevel> {
        TRUST_LEVELS.iter().find(|(_, name)| name.to_ascii_uppercase().as_bytes() == level).map(|(level, _)| *level)
    }
}

/// `enum payload_type`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PayloadType {
    #[default]
    Undefined,
    Commit,
    Tag,
    PushCert,
}

/// `struct signature_check`
#[derive(Default, Debug)]
pub struct SignatureCheck {
    pub payload: Vec<u8>,
    pub payload_type: PayloadType,
    pub payload_timestamp: u64,
    pub output: Option<Vec<u8>>,
    pub gpg_status: Option<Vec<u8>>,
    /// 0 (not checked), N (checked but no further result), G (good), B (bad), or
    /// one of the other letters of `SIGCHECK_GPG_STATUS`.
    pub result: u8,
    pub signer: Option<Vec<u8>>,
    pub key: Option<Vec<u8>>,
    pub fingerprint: Option<Vec<u8>>,
    pub primary_key_fingerprint: Option<Vec<u8>>,
    pub trust_level: TrustLevel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormatId {
    OpenPgp,
    X509,
    Ssh,
}

/// `struct gpg_format`; the program is in [`Settings`].
struct GpgFormat {
    id: FormatId,
    name: &'static str,
    program: &'static str,
    verify_args: &'static [&'static str],
    sigs: &'static [&'static str],
}

static GPG_FORMAT: [GpgFormat; 3] = [
    GpgFormat {
        id: FormatId::OpenPgp,
        name: "openpgp",
        program: "gpg",
        verify_args: &["--keyid-format=long"],
        sigs: &["-----BEGIN PGP SIGNATURE-----", "-----BEGIN PGP MESSAGE-----"],
    },
    GpgFormat {
        id: FormatId::X509,
        name: "x509",
        program: "gpgsm",
        verify_args: &[],
        sigs: &["-----BEGIN SIGNED MESSAGE-----"],
    },
    GpgFormat {
        id: FormatId::Ssh,
        name: "ssh",
        program: "ssh-keygen",
        verify_args: &[],
        sigs: &["-----BEGIN SSH SIGNATURE-----"],
    },
];

/// The configuration.
struct Settings {
    signing_key: Option<Vec<u8>>,
    ssh_default_key_command: Option<Vec<u8>>,
    ssh_allowed_signers: Option<Vec<u8>>,
    ssh_revocation_file: Option<Vec<u8>>,
    min_trust_level: TrustLevel,
    use_format: &'static GpgFormat,
    /// Indexed by `FormatId`.
    programs: [Vec<u8>; 3],
}

/// `gpg_interface_lazy_init()`. Do not keep the guard while running a program.
fn settings() -> MutexGuard<'static, Settings> {
    static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
    let settings = SETTINGS.get_or_init(|| {
        let mut settings = Settings {
            signing_key: None,
            ssh_default_key_command: None,
            ssh_allowed_signers: None,
            ssh_revocation_file: None,
            min_trust_level: TrustLevel::Undefined,
            use_format: &GPG_FORMAT[0],
            programs: GPG_FORMAT.each_ref().map(|fmt| fmt.program.into()),
        };
        repo_config(Some(the_repository()), &mut |var, value, _| settings.config(var, value));
        Mutex::new(settings)
    });
    settings.lock().unwrap_or_else(|e| e.into_inner())
}

impl Settings {
    /// `git_gpg_config()`
    fn config(&mut self, var: &[u8], value: Option<&[u8]>) -> i32 {
        let format = match var {
            b"user.signingkey" | b"gpg.format" | b"gpg.mintrustlevel" => {
                let Some(value) = value else { return config_error_nonbool(var) };
                match var {
                    b"user.signingkey" => self.signing_key = Some(value.to_vec()),
                    b"gpg.format" => match get_format_by_name(value) {
                        Some(fmt) => self.use_format = fmt,
                        None => return error!("invalid value for '{}': '{}'", b(var), b(value)),
                    },
                    _ => match TrustLevel::parse(&value.to_ascii_uppercase()) {
                        Some(level) => self.min_trust_level = level,
                        None => return error!("invalid value for '{}': '{}'", b(var), b(value)),
                    },
                }
                return 0;
            }
            b"gpg.ssh.defaultkeycommand" => return git_config_string(&mut self.ssh_default_key_command, var, value),
            b"gpg.ssh.allowedsignersfile" => return git_config_pathname(&mut self.ssh_allowed_signers, var, value),
            b"gpg.ssh.revocationfile" => return git_config_pathname(&mut self.ssh_revocation_file, var, value),
            b"gpg.program" | b"gpg.openpgp.program" => FormatId::OpenPgp,
            b"gpg.x509.program" => FormatId::X509,
            b"gpg.ssh.program" => FormatId::Ssh,
            _ => return 0,
        };
        let mut program = None;
        let status = git_config_pathname(&mut program, var, value);
        if status == 0
            && let Some(program) = program
        {
            self.programs[format as usize] = program;
        }
        status
    }
}

fn get_format_by_name(name: &[u8]) -> Option<&'static GpgFormat> {
    GPG_FORMAT.iter().find(|fmt| fmt.name.as_bytes() == name)
}

fn get_format_by_sig(sig: &[u8]) -> Option<&'static GpgFormat> {
    GPG_FORMAT.iter().find(|fmt| fmt.sigs.iter().any(|s| sig.starts_with(s.as_bytes())))
}

/// `get_signature_format()`: "openpgp", "x509", "ssh" or "unknown".
pub fn get_signature_format(buf: &[u8]) -> &'static str {
    get_format_by_sig(buf).map_or("unknown", |fmt| fmt.name)
}

pub fn valid_signature_format(format: &[u8]) -> bool {
    get_format_by_name(format).is_some() || format == b"unknown"
}

/// An exclusive status -- only one of them can appear in output
const GPG_STATUS_EXCLUSIVE: u32 = 1 << 0;
/// The status includes key identifier
const GPG_STATUS_KEYID: u32 = 1 << 1;
/// The status includes user identifier
const GPG_STATUS_UID: u32 = 1 << 2;
/// The status includes key fingerprints
const GPG_STATUS_FINGERPRINT: u32 = 1 << 3;
/// The status includes trust level
const GPG_STATUS_TRUST_LEVEL: u32 = 1 << 4;
/// Short-hand for standard exclusive *SIG status with keyid & UID
const GPG_STATUS_STDSIG: u32 = GPG_STATUS_EXCLUSIVE | GPG_STATUS_KEYID | GPG_STATUS_UID;

const SIGCHECK_GPG_STATUS: [(u8, &str, u32); 8] = [
    (b'G', "GOODSIG ", GPG_STATUS_STDSIG),
    (b'B', "BADSIG ", GPG_STATUS_STDSIG),
    (b'E', "ERRSIG ", GPG_STATUS_EXCLUSIVE | GPG_STATUS_KEYID),
    (b'X', "EXPSIG ", GPG_STATUS_STDSIG),
    (b'Y', "EXPKEYSIG ", GPG_STATUS_STDSIG),
    (b'R', "REVKEYSIG ", GPG_STATUS_STDSIG),
    (0, "VALIDSIG ", GPG_STATUS_FINGERPRINT),
    (0, "TRUST_", GPG_STATUS_TRUST_LEVEL),
];

/// The output of a program up to the first NUL, where it ends for upstream.
fn text(mut buf: Vec<u8>) -> Vec<u8> {
    if let Some(end) = buf.iter().position(|&c| c == 0) {
        buf.truncate(end);
    }
    buf
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    crate::cstdlib::c_str(haystack).windows(needle.len()).any(|w| w == needle.as_bytes())
}

impl SignatureCheck {
    /// `parse_gpg_output()`
    fn parse_gpg_output(&mut self) {
        let buf = self.gpg_status.take().unwrap_or_default();
        if !self.parse_gpg_status(&buf) {
            self.result = b'E';
            // Clear partial data to avoid confusion
            self.primary_key_fingerprint = None;
            self.fingerprint = None;
            self.signer = None;
            self.key = None;
        }
        self.gpg_status = Some(buf);
    }

    fn parse_gpg_status(&mut self, buf: &[u8]) -> bool {
        /// strchrnul()
        fn find(buf: &[u8], from: usize, c: u8) -> usize {
            buf.iter().skip(from).position(|&x| x == c).map_or(buf.len(), |i| from + i)
        }
        let mut seen_exclusive_status = false;
        let mut line = 0;
        // Iterate over all lines
        while line < buf.len() {
            while buf.get(line) == Some(&b'\n') {
                line += 1;
            }
            let start = line;
            line = find(buf, line + 1, b'\n');
            // Skip lines that don't start with GNUPG status
            let Some(rest) = buf[start..].strip_prefix(b"[GNUPG:] ") else { continue };
            // Iterate over all search strings
            let found = SIGCHECK_GPG_STATUS.iter().find(|(_, check, _)| rest.starts_with(check.as_bytes()));
            let Some(&(result, check, flags)) = found else { continue };
            let mut pos = buf.len() - rest.len() + check.len();
            // GOODSIG, BADSIG etc. can occur only once for
            // each signature. Therefore, if we had more
            // than one then we're dealing with multiple
            // signatures. We don't support them
            // currently, and they're rather hard to
            // create, so something is likely fishy and we
            // should reject them altogether.
            if flags & GPG_STATUS_EXCLUSIVE != 0 && std::mem::replace(&mut seen_exclusive_status, true) {
                return false;
            }
            if result != 0 {
                self.result = result;
            }
            // Do we have key information?
            if flags & GPG_STATUS_KEYID != 0 {
                let next = find(buf, pos, b' ');
                self.key = Some(buf[pos..next].to_vec());
                // Do we have signer information?
                if next < buf.len() && flags & GPG_STATUS_UID != 0 {
                    pos = next + 1;
                    let next = find(buf, pos, b'\n');
                    self.signer = Some(buf[pos..next].to_vec());
                }
            }
            // Do we have trust level?
            if flags & GPG_STATUS_TRUST_LEVEL != 0 {
                // GPG v1 and v2 differs in how the
                // TRUST_ lines are written. Some
                // trust lines contain no additional
                // space-separated information for v1.
                let next = find(buf, pos, b' ').min(find(buf, pos, b'\n'));
                let Some(level) = TrustLevel::parse(&buf[pos..next]) else { return false };
                self.trust_level = level;
            }
            // Do we have fingerprint?
            if flags & GPG_STATUS_FINGERPRINT != 0 {
                let mut next = find(buf, pos, b' ');
                self.fingerprint = Some(buf[pos..next].to_vec());
                // Skip interim fields. The search is
                // limited to the same line since only
                // OpenPGP signatures has a field with
                // the primary fingerprint.
                let limit = find(buf, pos, b'\n');
                let mut j = 9;
                while j > 0 && next < limit {
                    pos = next + 1;
                    next = find(buf, pos, b' ');
                    j -= 1;
                }
                self.primary_key_fingerprint = (j == 0).then(|| buf[pos..find(buf, pos, b'\n')].to_vec());
            }
            // Upstream goes on after what it has parsed.
            line = find(buf, pos + 1, b'\n');
        }
        true
    }

    /// `parse_ssh_output()`
    fn parse_ssh_output(&mut self) {
        // ssh-keygen output should be:
        // Good "git" signature for PRINCIPAL with RSA key SHA256:FINGERPRINT
        //
        // or for valid but unknown keys:
        // Good "git" signature with RSA key SHA256:FINGERPRINT
        //
        // Note that "PRINCIPAL" can contain whitespace, "RSA" and
        // "SHA256" part could be a different token that names of
        // the algorithms used, and "FINGERPRINT" is a hexadecimal
        // string. By finding the last occurrence of " with ", we can
        // reliably parse out the PRINCIPAL.
        self.result = b'B';
        self.trust_level = TrustLevel::Never;
        let output = self.output.as_deref().unwrap_or_default();
        let line = output.split(|&c| c == b'\n').next().unwrap_or_default();
        let line = if let Some(rest) = line.strip_prefix(b"Good \"git\" signature for ") {
            // Search for the last "with" to get the full principal
            let Some(with) = rest.windows(6).rposition(|w| w == b" with ") else { return };
            // Valid signature and known principal
            self.result = b'G';
            self.trust_level = TrustLevel::Fully;
            self.signer = Some(rest[..with].to_vec());
            &rest[with + 1..]
        } else if let Some(rest) = line.strip_prefix(b"Good \"git\" signature with ") {
            // Valid signature, but key unknown
            self.result = b'G';
            self.trust_level = TrustLevel::Undefined;
            rest
        } else {
            return;
        };
        match line.windows(4).position(|w| w == b"key ") {
            Some(key) => {
                self.fingerprint = Some(line[key + 4..].to_vec());
                self.key = self.fingerprint.clone();
            }
            // Output did not match what we expected
            // Treat the signature as bad
            None => self.result = b'B',
        }
    }

    /// `verify_gpg_signed_buffer()`
    fn verify_gpg(&mut self, fmt: &GpgFormat, program: &[u8], signature: &[u8]) -> bool {
        let Ok(mut temp) = write_signature(signature) else { return false };
        let mut gpg = ChildProcess::new();
        gpg.arg(program).args(fmt.verify_args).args(["--status-fd=1", "--verify"]).arg(temp.path()).arg("-");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let ret = pipe_ignoring_sigpipe(&mut gpg, Some(&self.payload), Some((&mut out, 0)), &mut err);
        temp.delete();

        let out = text(out);
        let good = contains(&out, "\n[GNUPG:] GOODSIG ") || contains(&out, "\n[GNUPG:] EXPKEYSIG ");
        self.output = Some(text(err));
        self.gpg_status = Some(out);
        self.parse_gpg_output();
        ret == 0 && good
    }

    /// `verify_ssh_signed_buffer()`
    fn verify_ssh(&mut self, program: &[u8], signature: &[u8]) -> bool {
        let (allowed_signers, revocation_file) = {
            let settings = settings();
            (settings.ssh_allowed_signers.clone(), settings.ssh_revocation_file.clone())
        };
        let Some(allowed_signers) = allowed_signers else {
            error!("gpg.ssh.allowedSignersFile needs to be configured and exist for ssh signature verification");
            return false;
        };
        let Ok(mut buffer_file) = write_signature(signature) else { return false };
        // SSH signing key validity has no timezone information - Use the local timezone
        let mode = DateMode { mode_type: DateModeType::Strftime, local: true, strftime_fmt: b"%Y%m%d%H%M%S".to_vec() };
        let verify_time = match self.payload_timestamp {
            0 => Vec::new(),
            time => xstrfmt!("-Overify-time={}", b(&show_date(time, 0, &mode))),
        };

        // Find the principal from the signers
        let mut ssh_keygen = ChildProcess::new();
        ssh_keygen.arg(program).args(["-Y", "find-principals", "-f"]).arg(&allowed_signers);
        ssh_keygen.arg("-s").arg(buffer_file.path()).arg(&verify_time);
        let (mut principals_out, mut principals_err) = (Vec::new(), Vec::new());
        let ret = pipe_command(&mut ssh_keygen, None, Some((&mut principals_out, 0)), Some((&mut principals_err, 0)));
        if ret != 0 && contains(&principals_err, "usage:") {
            error!(
                "ssh-keygen -Y find-principals/verify is needed for ssh signature verification (available in openssh version 8.2p1+)"
            );
            buffer_file.delete();
            return false;
        }
        let mut good = false;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        if ret != 0 || principals_out.is_empty() {
            // We did not find a matching principal in the allowedSigners
            // Check without validation
            let mut ssh_keygen = ChildProcess::new();
            ssh_keygen.arg(program).args(["-Y", "check-novalidate", "-n", "git", "-s"]);
            ssh_keygen.arg(buffer_file.path()).arg(&verify_time);
            // Fail on unknown keys
            // we still call check-novalidate to display the signature info
            pipe_command(&mut ssh_keygen, Some(&self.payload), Some((&mut out, 0)), Some((&mut err, 0)));
        } else {
            // Check every principal we found (one per line)
            for line in text(principals_out).split_inclusive(|&c| c == b'\n') {
                let principal = match line.strip_suffix(b"\n") {
                    Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
                    None => line,
                };
                // Not all lines are data. Skip empty ones
                if principal.is_empty() {
                    continue;
                }
                // We found principals
                // Try with each until we find a match
                let mut ssh_keygen = ChildProcess::new();
                ssh_keygen.arg(program).args(["-Y", "verify", "-n", "git", "-f"]).arg(&allowed_signers);
                ssh_keygen.arg("-I").arg(principal).arg("-s").arg(buffer_file.path()).arg(&verify_time);
                if let Some(file) = &revocation_file {
                    if file_exists(file) {
                        ssh_keygen.arg("-r").arg(file);
                    } else {
                        warning!("ssh signing revocation file configured but not found: {}", b(file));
                    }
                }
                out.clear();
                err.clear();
                let ret = pipe_ignoring_sigpipe(&mut ssh_keygen, Some(&self.payload), Some((&mut out, 0)), &mut err);
                good = ret == 0 && out.starts_with(b"Good");
                if good {
                    break;
                }
            }
        }
        buffer_file.delete();

        strbuf::stripspace(&mut out, None);
        strbuf::stripspace(&mut err, None);
        // Add stderr outputs to show the user actual ssh-keygen errors
        out.extend_from_slice(&principals_err);
        out.extend_from_slice(&err);
        self.output = Some(text(out));
        self.gpg_status = self.output.clone();
        self.parse_ssh_output();
        good
    }

    /// `parse_payload_metadata()`: false if the payload is malformed.
    fn parse_payload_metadata(&mut self) -> bool {
        let signer_header = match self.payload_type {
            PayloadType::Commit => "committer",
            PayloadType::Tag => "tagger",
            // Ignore payloads we don't want to parse
            PayloadType::Undefined | PayloadType::PushCert => return true,
        };
        let ident_line = find_commit_header(&self.payload, signer_header).filter(|line| !line.is_empty());
        let Some(ident) = ident_line.and_then(split_ident_line) else { return false };
        if self.payload_timestamp == 0
            && let Some((date, _)) = ident.date
        {
            self.payload_timestamp = strtoumax(date, 10).0;
        }
        true
    }

    /// `check_signature()`: whether the signature is good and trusted enough.
    /// Upstream returns the opposite.
    pub fn check(&mut self, signature: &[u8]) -> bool {
        self.result = b'N';
        self.trust_level = TrustLevel::Undefined;

        let Some(fmt) = get_format_by_sig(signature) else {
            die!("bad/incompatible signature '{}'", b(signature));
        };
        let (program, min_trust_level) = {
            let settings = settings();
            (settings.programs[fmt.id as usize].clone(), settings.min_trust_level)
        };
        if !self.parse_payload_metadata() {
            return false;
        }
        let good = match fmt.id {
            FormatId::Ssh => self.verify_ssh(&program, signature),
            _ => self.verify_gpg(fmt, &program, signature),
        };
        good && matches!(self.result, b'G' | b'Y') && self.trust_level >= min_trust_level
    }

    /// `print_signature_buffer()`
    pub fn print(&self, flags: u32) {
        if flags & GPG_VERIFY_VERBOSE != 0 {
            stdout().write(&self.payload);
        }
        let output = if flags & GPG_VERIFY_RAW != 0 { &self.gpg_status } else { &self.output };
        if let Some(output) = output {
            eprintf!("{}", b(output));
        }
    }
}

/// Writes a temporary file for the checked program; reports errors.
fn write_signature(signature: &[u8]) -> Result<Tempfile, i32> {
    let Some(mut temp) = mks_tempfile_tsm(b".git_vtag_tmpXXXXXX", 0, 0o600) else {
        return Err(error_errno!("could not create temporary file"));
    };
    if !write_in_full(temp.fd(), signature) || !temp.close() {
        let ret = error_errno!("failed writing detached signature to '{}'", b(temp.path()));
        temp.delete();
        return Err(ret);
    }
    Ok(temp)
}

/// The program could exit without reading, for example when the user name in the
/// signing key is bad, and then writing gets SIGPIPE.
fn pipe_ignoring_sigpipe(
    cmd: &mut ChildProcess,
    input: Option<&[u8]>,
    out: Option<(&mut Vec<u8>, usize)>,
    err: &mut Vec<u8>,
) -> i32 {
    sigchain::push_ignore(libc::SIGPIPE);
    let ret = pipe_command(cmd, input, out, Some((err, 0)));
    sigchain::pop(libc::SIGPIPE);
    ret
}

/// `parse_signed_buffer()`: where the detached signature that follows the
/// payload begins, or the end of the data when there is none.
pub fn parse_signed_buffer(buf: &[u8]) -> usize {
    let mut found = buf.len();
    let mut len = 0;
    for line in buf.split_inclusive(|&c| c == b'\n') {
        if get_format_by_sig(&buf[len..]).is_some() {
            found = len;
        }
        len += line.len();
    }
    found
}

/// `parse_signature()`: the payload and the signature of a signed tag object.
pub fn parse_signature(buf: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let (payload, signature) = buf.split_at(parse_signed_buffer(buf));
    if signature.is_empty() {
        return None;
    }
    let mut payload = payload.to_vec();
    remove_signature(&mut payload);
    Some((payload, signature))
}

pub fn set_signing_key(key: &[u8]) {
    settings().signing_key = Some(key.to_vec());
}

/// `is_literal_ssh_key()`: the actual key if the string contains one.
fn literal_ssh_key(string: &[u8]) -> Option<&[u8]> {
    string.strip_prefix(b"key::").or_else(|| string.starts_with(b"ssh-").then_some(string))
}

fn get_ssh_key_fingerprint(signing_key: &[u8]) -> Vec<u8> {
    let mut ssh_keygen = ChildProcess::new();
    ssh_keygen.args(["ssh-keygen", "-lf"]);
    // With SSH Signing this can contain a filename or a public key
    // For textual representation we usually want a fingerprint
    let literal_key = literal_ssh_key(signing_key);
    ssh_keygen.arg(if literal_key.is_some() { b"-" } else { signing_key });
    let mut out = Vec::new();
    if pipe_command(&mut ssh_keygen, literal_key, Some((&mut out, 0)), None) != 0 {
        die_errno!("failed to get the ssh fingerprint for key '{}'", b(signing_key));
    }
    let out = text(out);
    let mut fields = out.split(|&c| c == b' ');
    match (fields.nth(1), fields.next()) {
        (Some(fingerprint), Some(_)) => fingerprint.to_vec(),
        _ => die!("failed to get the ssh fingerprint for key {}", b(signing_key)),
    }
}

/// Returns the first public key from an ssh-agent to use for signing
fn get_default_ssh_signing_key() -> Option<Vec<u8>> {
    let Some(key_command) = settings().ssh_default_key_command.clone() else {
        die!("either user.signingkey or gpg.ssh.defaultKeyCommand needs to be configured");
    };
    let argv = crate::alias::split_cmdline(&key_command)
        .unwrap_or_else(|err| die!("malformed build-time gpg.ssh.defaultKeyCommand: {}", err));
    let mut ssh_default_key = ChildProcess::new();
    ssh_default_key.args(argv);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ret = pipe_command(&mut ssh_default_key, None, Some((&mut out, 0)), Some((&mut err, 0)));
    let (out, err) = (text(out), text(err));
    if ret != 0 {
        warning!("gpg.ssh.defaultKeyCommand failed: {} {}", b(&err), b(&out));
        return None;
    }
    // We only use `literal_ssh_key` here to check validity
    // The prefix will be stripped when the key is used.
    let first_line = out.split(|&c| c == b'\n').next().unwrap_or_default();
    if literal_ssh_key(first_line).is_none() {
        warning!("gpg.ssh.defaultKeyCommand succeeded but returned no keys: {} {}", b(&err), b(&out));
        return None;
    }
    Some(first_line.to_vec())
}

/// `get_signing_key_id()`: a textual but unique representation of the signing
/// key.
pub fn get_signing_key_id() -> Option<Vec<u8>> {
    let key = get_signing_key();
    if settings().use_format.id != FormatId::Ssh {
        // GPG/GPGSM only store a key id on this variable
        return key;
    }
    Some(get_ssh_key_fingerprint(&key?))
}

/// `get_signing_key()`; `None` only if the command for the default ssh key
/// fails.
pub fn get_signing_key() -> Option<Vec<u8>> {
    let (key, format) = {
        let settings = settings();
        (settings.signing_key.clone(), settings.use_format.id)
    };
    match key {
        Some(key) => Some(key),
        None if format == FormatId::Ssh => get_default_ssh_signing_key(),
        None => Some(git_committer_info(IDENT_STRICT | IDENT_NO_DATE)),
    }
}

/// `sign_buffer()`: appends a detached signature for `buffer` to `signature`.
/// With `SIGN_BUFFER_USE_DEFAULT_KEY`, no or an empty key stands for the
/// configured one.
pub fn sign_buffer(buffer: &[u8], signature: &mut Vec<u8>, signing_key: Option<&[u8]>, flags: u32) -> i32 {
    let default_key;
    let mut signing_key = signing_key;
    if flags & SIGN_BUFFER_USE_DEFAULT_KEY != 0 && signing_key.is_none_or(<[u8]>::is_empty) {
        default_key = get_signing_key();
        signing_key = default_key.as_deref();
    }
    let (format, program) = {
        let settings = settings();
        (settings.use_format.id, settings.programs[settings.use_format.id as usize].clone())
    };
    match format {
        FormatId::Ssh => sign_buffer_ssh(&program, buffer, signature, signing_key),
        _ => sign_buffer_gpg(&program, buffer, signature, signing_key),
    }
}

pub const SIGN_BUFFER_USE_DEFAULT_KEY: u32 = 1 << 0;

/// Strip CR before LF from the line endings, in case we are on Windows.
fn strip_cr_before_lf(buffer: &mut Vec<u8>, offset: usize) {
    let tail = buffer.split_off(offset);
    buffer.extend(
        tail.iter().enumerate().filter(|&(i, &c)| c != b'\r' || tail.get(i + 1) != Some(&b'\n')).map(|(_, &c)| c),
    );
}

fn sign_buffer_gpg(program: &[u8], buffer: &[u8], signature: &mut Vec<u8>, signing_key: Option<&[u8]>) -> i32 {
    const SIG_CREATED: &str = "[GNUPG:] SIG_CREATED ";
    let mut gpg = ChildProcess::new();
    gpg.arg(program).args(["--status-fd=2", "-bsau"]).args(signing_key);
    let bottom = signature.len();
    let mut gpg_status = Vec::new();
    let ret = pipe_ignoring_sigpipe(&mut gpg, Some(buffer), Some((signature, 1024)), &mut gpg_status);
    let gpg_status = text(gpg_status);
    let created = gpg_status.starts_with(SIG_CREATED.as_bytes()) || contains(&gpg_status, &format!("\n{SIG_CREATED}"));
    if ret != 0 || !created {
        let output = if gpg_status.is_empty() { b"(no gpg output)" } else { &gpg_status[..] };
        return error!("gpg failed to sign the data:\n{}", b(output));
    }
    strip_cr_before_lf(signature, bottom);
    0
}

fn sign_buffer_ssh(program: &[u8], buffer: &[u8], signature: &mut Vec<u8>, signing_key: Option<&[u8]>) -> i32 {
    let Some(signing_key) = signing_key.filter(|key| !key.is_empty()) else {
        return error!("user.signingKey needs to be set for ssh signing");
    };
    // The files are deleted when they are dropped.
    let mut key_file = None;
    let ssh_signing_key_file = match literal_ssh_key(signing_key) {
        // A literal ssh key
        Some(literal_key) => {
            let Some(file) = mks_tempfile_tsm(b".git_signing_key_tmpXXXXXX", 0, 0o600) else {
                return error_errno!("could not create temporary file");
            };
            let file = key_file.insert(file);
            if !write_in_full(file.fd(), literal_key) || !file.close() {
                return error_errno!("failed writing ssh signing key to '{}'", b(file.path()));
            }
            Some(file.path().to_vec())
        }
        // We assume a file
        None => interpolate_path(signing_key, true),
    };

    let Some(mut buffer_file) = mks_tempfile_tsm(b".git_signing_buffer_tmpXXXXXX", 0, 0o600) else {
        return error_errno!("could not create temporary file");
    };
    if !write_in_full(buffer_file.fd(), buffer) || !buffer_file.close() {
        return error_errno!("failed writing ssh signing key buffer to '{}'", b(buffer_file.path()));
    }

    let mut signer = ChildProcess::new();
    signer.arg(program).args(["-Y", "sign", "-n", "git", "-f"]).args(ssh_signing_key_file);
    if key_file.is_some() {
        signer.arg("-U");
    }
    signer.arg(buffer_file.path());
    let mut signer_stderr = Vec::new();
    if pipe_ignoring_sigpipe(&mut signer, None, None, &mut signer_stderr) != 0 {
        if contains(&signer_stderr, "usage:") {
            error!("ssh-keygen -Y sign is needed for ssh signing (available in openssh version 8.2p1+)");
        }
        return error!("{}", b(&text(signer_stderr)));
    }

    let bottom = signature.len();
    let signature_filename = xstrfmt!("{}.sig", b(buffer_file.path()));
    let mut ret = 0;
    if strbuf::read_file(signature, &signature_filename) < 0 {
        ret = error_errno!("failed reading ssh signing data buffer from '{}'", b(&signature_filename));
    } else {
        strip_cr_before_lf(signature, bottom);
    }
    unlink_or_warn(&signature_filename);
    ret
}

/// Modes for `--signed-tags=<mode>` and `--signed-commits=<mode>` options.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignMode {
    Abort,
    AbortIfInvalid,
    WarnVerbatim,
    Verbatim,
    WarnStrip,
    Strip,
    StripIfInvalid,
    SignIfInvalid,
}

/// `parse_sign_mode()`: the mode, and the key id of `sign-if-invalid=<keyid>`.
pub fn parse_sign_mode(arg: &[u8]) -> Option<(SignMode, Option<&[u8]>)> {
    let mode = match arg {
        b"abort" => SignMode::Abort,
        b"verbatim" | b"ignore" => SignMode::Verbatim,
        b"warn-verbatim" | b"warn" => SignMode::WarnVerbatim,
        b"warn-strip" => SignMode::WarnStrip,
        b"strip" => SignMode::Strip,
        b"abort-if-invalid" => SignMode::AbortIfInvalid,
        b"strip-if-invalid" => SignMode::StripIfInvalid,
        b"sign-if-invalid" => SignMode::SignIfInvalid,
        _ => return arg.strip_prefix(b"sign-if-invalid=").map(|keyid| (SignMode::SignIfInvalid, Some(keyid))),
    };
    Some((mode, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(status: &str) -> SignatureCheck {
        let mut sigc = SignatureCheck { gpg_status: Some(status.into()), ..Default::default() };
        sigc.parse_gpg_output();
        sigc
    }

    #[test]
    fn gpg_status() {
        let sigc = parse(
            "[GNUPG:] NEWSIG\n[GNUPG:] GOODSIG 0123 C O Mitter <c@example.com>\n\
             [GNUPG:] VALIDSIG AAAA 2020-01-01 1 0 4 0 1 10 00 BBBB\n[GNUPG:] TRUST_ULTIMATE 0 pgp\n",
        );
        assert_eq!(sigc.result, b'G');
        assert_eq!(sigc.key.as_deref(), Some(&b"0123"[..]));
        assert_eq!(sigc.signer.as_deref(), Some(&b"C O Mitter <c@example.com>"[..]));
        assert_eq!(sigc.fingerprint.as_deref(), Some(&b"AAAA"[..]));
        assert_eq!(sigc.primary_key_fingerprint.as_deref(), Some(&b"BBBB"[..]));
        assert_eq!(sigc.trust_level, TrustLevel::Ultimate);

        // Several signatures are rejected, and so are unknown trust levels.
        for bad in ["GOODSIG 1 a\n[GNUPG:] GOODSIG 2 b\n", "GOODSIG 1 a\n[GNUPG:] TRUST_ME\n"] {
            let sigc = parse(&format!("[GNUPG:] {bad}"));
            assert_eq!((sigc.result, sigc.key), (b'E', None));
        }
        assert_eq!(parse("[GNUPG:] VALIDSIG AAAA 1 2\n").primary_key_fingerprint, None);
        assert_eq!(parse("[GNUPG:] GOODSIG ").key.as_deref(), Some(&b""[..]));
    }

    #[test]
    fn ssh_output() {
        let parse = |output: &str| {
            let mut sigc = SignatureCheck { output: Some(output.into()), ..Default::default() };
            sigc.parse_ssh_output();
            (sigc.result, sigc.trust_level, sigc.signer, sigc.key)
        };
        assert_eq!(
            parse("Good \"git\" signature for me with you with RSA key SHA256:abc\nmore"),
            (b'G', TrustLevel::Fully, Some(b"me with you".to_vec()), Some(b"SHA256:abc".to_vec()))
        );
        assert_eq!(
            parse("Good \"git\" signature with RSA key SHA256:abc"),
            (b'G', TrustLevel::Undefined, None, Some(b"SHA256:abc".to_vec()))
        );
        assert_eq!(parse("Could not verify signature."), (b'B', TrustLevel::Never, None, None));
    }

    #[test]
    fn signed_buffers() {
        let sig = "-----BEGIN PGP SIGNATURE-----\nx\n";
        let buf = format!("text\n{sig}{sig}");
        assert_eq!(parse_signed_buffer(buf.as_bytes()), 5 + sig.len());
        assert_eq!(parse_signature(b"text\n"), None);
        let mut buf = b"a\r\nb\r\r\nc\r".to_vec();
        strip_cr_before_lf(&mut buf, 3);
        assert_eq!(buf, b"a\r\nb\r\nc\r");
    }
}
