use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};

use crate::config::Config;
use crate::{Error, Result};

use super::push_worktree_diagnostic;

#[derive(Clone, Hash, PartialEq, Eq)]
struct SessionKey {
    root: PathBuf,
    driver: String,
    command: String,
}

struct FilterProcess {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    capabilities: Vec<Vec<u8>>,
    delayed: HashMap<Vec<u8>, Vec<u8>>,
}

impl FilterProcess {
    fn start(root: &Path, command: &str) -> std::io::Result<Self> {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = Some(child.stdin.take().expect("piped filter stdin"));
        let output = BufReader::new(child.stdout.take().expect("piped filter stdout"));
        let mut session = Self {
            child,
            input,
            output,
            capabilities: Vec::new(),
            delayed: HashMap::new(),
        };
        session.handshake()?;
        Ok(session)
    }

    fn handshake(&mut self) -> std::io::Result<()> {
        write_packet(
            self.input.as_mut().expect("filter stdin"),
            b"git-filter-client\n",
        )?;
        write_packet(self.input.as_mut().expect("filter stdin"), b"version=2\n")?;
        write_flush(self.input.as_mut().expect("filter stdin"))?;
        let greeting = read_packet_list(&mut self.output)?;
        if !greeting.iter().any(|line| line == b"git-filter-server")
            || !greeting.iter().any(|line| line == b"version=2")
        {
            return Err(protocol_error("invalid filter handshake"));
        }

        for capability in [b"clean".as_slice(), b"smudge", b"delay"] {
            let mut line = b"capability=".to_vec();
            line.extend_from_slice(capability);
            line.push(b'\n');
            write_packet(self.input.as_mut().expect("filter stdin"), &line)?;
        }
        write_flush(self.input.as_mut().expect("filter stdin"))?;
        self.capabilities = read_packet_list(&mut self.output)?
            .into_iter()
            .filter_map(|line| line.strip_prefix(b"capability=").map(<[u8]>::to_vec))
            .collect();
        Ok(())
    }

    fn request(
        &mut self,
        operation: &str,
        path: &[u8],
        content: &[u8],
        allow_delay: bool,
    ) -> std::io::Result<std::result::Result<Vec<u8>, ()>> {
        if let Some(output) = self.delayed.remove(path) {
            return Ok(Ok(output));
        }
        if !self
            .capabilities
            .iter()
            .any(|capability| capability == operation.as_bytes())
        {
            return Ok(Err(()));
        }
        self.send_request(operation, path, content, allow_delay)
    }

    fn send_request(
        &mut self,
        operation: &str,
        path: &[u8],
        content: &[u8],
        allow_delay: bool,
    ) -> std::io::Result<std::result::Result<Vec<u8>, ()>> {
        let mut line = b"command=".to_vec();
        line.extend_from_slice(operation.as_bytes());
        line.push(b'\n');
        write_packet(self.input.as_mut().expect("filter stdin"), &line)?;
        let mut pathname = b"pathname=".to_vec();
        pathname.extend_from_slice(path);
        pathname.push(b'\n');
        write_packet(self.input.as_mut().expect("filter stdin"), &pathname)?;
        if allow_delay && self.capabilities.iter().any(|cap| cap == b"delay") {
            write_packet(self.input.as_mut().expect("filter stdin"), b"can-delay=1\n")?;
        }
        write_flush(self.input.as_mut().expect("filter stdin"))?;
        write_content(self.input.as_mut().expect("filter stdin"), content)?;

        let status = read_packet_list(&mut self.output)?;
        let status = status_value(&status);
        match status.as_deref() {
            Some("success") => {
                let output = read_content(&mut self.output)?;
                // The final status list is optional in content but mandatory as
                // a protocol section; an empty list retains the prior status.
                let final_status = read_packet_list(&mut self.output)?;
                if let Some(final_status) = status_value(&final_status)
                    && final_status != "success"
                {
                    return Ok(Err(()));
                }
                Ok(Ok(output))
            }
            Some("delayed") if allow_delay => self.retrieve_delayed(path),
            Some("error") | Some("abort") | None | Some(_) => Ok(Err(())),
        }
    }

    fn retrieve_delayed(
        &mut self,
        requested: &[u8],
    ) -> std::io::Result<std::result::Result<Vec<u8>, ()>> {
        // A filter may make several delayed paths available at once. Consume
        // every advertised path so later checkout requests can use the cached
        // response without asking the filter to produce it twice.
        for _ in 0..1024 {
            write_packet(
                self.input.as_mut().expect("filter stdin"),
                b"command=list_available_blobs\n",
            )?;
            write_flush(self.input.as_mut().expect("filter stdin"))?;
            let available = read_packet_list(&mut self.output)?;
            let status = read_packet_list(&mut self.output)?;
            if status_value(&status).as_deref() != Some("success") {
                return Ok(Err(()));
            }
            let paths = available
                .into_iter()
                .filter_map(|line| line.strip_prefix(b"pathname=").map(<[u8]>::to_vec))
                .collect::<Vec<_>>();
            if paths.is_empty() {
                return Ok(Err(()));
            }
            for path in paths {
                let output = match self.send_request("smudge", &path, b"", false)? {
                    Ok(output) => output,
                    Err(()) => return Ok(Err(())),
                };
                self.delayed.insert(path, output);
            }
            if let Some(output) = self.delayed.remove(requested) {
                return Ok(Ok(output));
            }
        }
        Ok(Err(()))
    }

    fn stop(&mut self) {
        self.input.take();
        let _ = self.child.wait();
    }
}

impl Drop for FilterProcess {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static FILTER_PROCESSES: OnceLock<Mutex<HashMap<SessionKey, FilterProcess>>> = OnceLock::new();

/// Run the configured clean/smudge driver. `None` means a non-required filter
/// failed, so callers must pass the original bytes through unchanged.
pub(super) fn run_filter(
    config: &Config,
    root: &Path,
    driver: &str,
    operation: &str,
    path: &[u8],
    content: &[u8],
) -> Result<Option<Vec<u8>>> {
    let prefix = format!("filter.{driver}");
    let required = config
        .value(&format!("{prefix}.required"))
        .is_some_and(crate::config::is_true);
    let process = config.value(&format!("{prefix}.process"));
    let command = process.filter(|command| !command.is_empty()).or_else(|| {
        config
            .value(&format!("{prefix}.{operation}"))
            .filter(|s| !s.is_empty())
    });
    let Some(command) = command else {
        return if required {
            Err(required_failure(path, operation, driver))
        } else {
            Ok(Some(content.to_vec()))
        };
    };

    let is_process = process.is_some_and(|value| !value.is_empty());
    let outcome = if is_process {
        run_process_filter(root, driver, command, operation, path, content)
    } else {
        run_single_filter(root, command, path, content)
    };
    match outcome {
        Ok(Some(output)) => Ok(Some(output)),
        Ok(None) | Err(_) if !required => Ok(None),
        Ok(None) | Err(_) => Err(required_failure(path, operation, driver)),
    }
}

fn required_failure(path: &[u8], operation: &str, driver: &str) -> Error {
    let path = String::from_utf8_lossy(path);
    let driver = if operation == "clean" {
        format!("'{driver}'")
    } else {
        driver.to_owned()
    };
    Error::fatal(format!("{path}: {operation} filter {driver} failed"))
}

fn run_single_filter(
    root: &Path,
    command: &str,
    path: &[u8],
    content: &[u8],
) -> std::io::Result<Option<Vec<u8>>> {
    let command = shell_quote::substitute(command, path);
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&command)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped filter stdin");
    let input = content.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output()?;
    let write_result = writer
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("filter input thread panicked")));
    push_worktree_diagnostic(&output.stderr);
    if output.status.success() {
        Ok(Some(output.stdout))
    } else {
        let code = output.status.code().unwrap_or(128);
        let escaped = command.to_string_lossy().replace('\'', "\\'");
        push_worktree_diagnostic(
            format!(
                "error: external filter '{escaped}' failed {code}\nerror: external filter '{escaped}' failed\n"
            )
            .as_bytes(),
        );
        let _ = write_result;
        Ok(None)
    }
}

fn run_process_filter(
    root: &Path,
    driver: &str,
    command: &str,
    operation: &str,
    path: &[u8],
    content: &[u8],
) -> std::io::Result<Option<Vec<u8>>> {
    let key = SessionKey {
        root: root.to_path_buf(),
        driver: driver.to_owned(),
        command: command.to_owned(),
    };
    let processes = FILTER_PROCESSES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut processes = processes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !processes.contains_key(&key) {
        processes.insert(key.clone(), FilterProcess::start(root, command)?);
    }
    let session = processes.get_mut(&key).expect("inserted filter session");
    match session.request(operation, path, content, operation == "smudge")? {
        Ok(output) => Ok(Some(output)),
        Err(()) => Ok(None),
    }
}

/// Shut down long-running filters when the top-level CLI command completes.
pub fn shutdown_filter_processes() {
    if let Some(processes) = FILTER_PROCESSES.get() {
        let mut processes = processes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, mut process) in processes.drain() {
            process.stop();
        }
    }
}

fn write_packet(writer: &mut impl Write, packet: &[u8]) -> std::io::Result<()> {
    for chunk in packet.chunks(65_515) {
        write!(writer, "{:04x}", chunk.len() + 4)?;
        writer.write_all(chunk)?;
    }
    Ok(())
}

fn write_content(writer: &mut impl Write, content: &[u8]) -> std::io::Result<()> {
    write_packet(writer, content)?;
    write_flush(writer)
}

fn write_flush(writer: &mut impl Write) -> std::io::Result<()> {
    writer.write_all(b"0000")?;
    writer.flush()
}

fn read_packet(reader: &mut impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let length = usize::from_str_radix(std::str::from_utf8(&header).unwrap_or(""), 16)
        .map_err(|_| protocol_error("invalid pkt-line header"))?;
    match length {
        0 => Ok(None),
        1 | 2 => Err(protocol_error("unsupported pkt-line control packet")),
        3 => Err(protocol_error("invalid pkt-line length")),
        length if length <= 65_520 => {
            let mut payload = vec![0; length - 4];
            reader.read_exact(&mut payload)?;
            Ok(Some(payload))
        }
        _ => Err(protocol_error("oversized pkt-line")),
    }
}

fn read_packet_list(reader: &mut impl Read) -> std::io::Result<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    while let Some(mut packet) = read_packet(reader)? {
        if packet.last() == Some(&b'\n') {
            packet.pop();
        }
        packets.push(packet);
    }
    Ok(packets)
}

fn read_content(reader: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut content = Vec::new();
    while let Some(packet) = read_packet(reader)? {
        content.extend_from_slice(&packet);
    }
    Ok(content)
}

fn status_value(lines: &[Vec<u8>]) -> Option<String> {
    lines.iter().find_map(|line| {
        line.strip_prefix(b"status=")
            .map(|value| String::from_utf8_lossy(value).into_owned())
    })
}

fn protocol_error(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.to_owned())
}

// Keep the command-line string as an OsString so a non-UTF-8 path substituted
// for %f is passed to the shell losslessly on Unix.
mod shell_quote {
    use super::*;

    pub(super) fn substitute(command: &str, path: &[u8]) -> OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut result = Vec::new();
            let mut rest = command.as_bytes();
            while let Some(position) = rest.windows(2).position(|window| window == b"%f") {
                result.extend_from_slice(&rest[..position]);
                result.push(b'\'');
                for byte in path {
                    if *byte == b'\'' {
                        result.extend_from_slice(b"'\\''");
                    } else {
                        result.push(*byte);
                    }
                }
                result.push(b'\'');
                rest = &rest[position + 2..];
            }
            result.extend_from_slice(rest);
            OsString::from_vec(result)
        }
        #[cfg(not(unix))]
        {
            OsString::from(command.replace("%f", &format!("'{}'", String::from_utf8_lossy(path))))
        }
    }
}
