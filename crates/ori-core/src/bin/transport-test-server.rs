use std::io::{self, Read, Write};
use std::path::PathBuf;

use ori_core::repo::Repository;
use ori_core::transport::{
    Packet, ReceivePackOptions, advertise_receive_pack, advertise_upload_pack,
    advertise_upload_pack_v1, encode_packet, read_packet, read_packet_or_eof, serve_receive_pack,
    serve_upload_pack, serve_upload_pack_v2,
};

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(io::stderr(), "{error}");
        std::process::exit(1);
    }
}

fn run() -> ori_core::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let service = args.next().ok_or("missing test service")?;
    let repo_path = PathBuf::from(args.next().ok_or("missing repository path")?);
    let (git_dir, worktree) = if repo_path.join(".git").is_dir() {
        (repo_path.join(".git"), Some(repo_path))
    } else {
        (repo_path, None)
    };
    let repo = Repository::open(git_dir, worktree)?;
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    if service == "upload-pack" {
        let protocol = std::env::var("GIT_PROTOCOL").unwrap_or_default();
        let protocol_v2 = protocol.split(':').any(|part| part == "version=2");
        let advertisement = if protocol_v2 {
            advertise_upload_pack(&repo, true)?
        } else if protocol.split(':').any(|part| part == "version=1") {
            advertise_upload_pack_v1(&repo)?
        } else {
            advertise_upload_pack(&repo, false)?
        };
        stdout.write_all(&advertisement)?;
        stdout.flush()?;
        if protocol_v2 {
            while let Some(first_packet) = read_packet_or_eof(&mut stdin)? {
                let mut request = Vec::new();
                let mut flush = first_packet == Packet::Flush;
                request.extend_from_slice(&encode_packet(&first_packet)?);
                while !flush {
                    let packet = read_packet(&mut stdin)?;
                    flush = packet == Packet::Flush;
                    request.extend_from_slice(&encode_packet(&packet)?);
                }
                if request == b"0000" {
                    break;
                }
                stdout.write_all(&serve_upload_pack_v2(&repo, &request)?)?;
                stdout.flush()?;
            }
        } else {
            let mut request = Vec::new();
            loop {
                let packet = read_packet(&mut stdin)?;
                let done = matches!(&packet, Packet::Data(line) if line.starts_with(b"done"));
                request.extend_from_slice(&encode_packet(&packet)?);
                if done {
                    break;
                }
            }
            stdout.write_all(&serve_upload_pack(&repo, &request)?)?;
        }
    } else if service == "receive-pack" {
        stdout.write_all(&advertise_receive_pack(&repo)?)?;
        stdout.flush()?;
        let mut request = Vec::new();
        let mut push_options = false;
        loop {
            let packet = read_packet(&mut stdin)?;
            if let Packet::Data(data) = &packet
                && let Some(nul) = data.iter().position(|byte| *byte == 0)
            {
                push_options = data[nul + 1..]
                    .windows(12)
                    .any(|window| window == b"push-options");
            }
            let flush = packet == Packet::Flush;
            request.extend_from_slice(&encode_packet(&packet)?);
            if flush {
                break;
            }
        }
        if push_options {
            loop {
                let packet = read_packet(&mut stdin)?;
                let flush = packet == Packet::Flush;
                request.extend_from_slice(&encode_packet(&packet)?);
                if flush {
                    break;
                }
            }
        }
        stdin.read_to_end(&mut request)?;
        stdout.write_all(&serve_receive_pack(
            &repo,
            &request,
            &ReceivePackOptions::default(),
        )?)?;
    } else {
        return Err("unsupported test service".into());
    }
    stdout.flush()?;
    Ok(())
}
