#![forbid(unsafe_code)]
//! Loopback CGI fixture, also used by the provider trial.
use crate::trial::{
    http::{Client, Follow, Operation},
    runtime::{Io, Spawn},
    tls,
};
use fori_core::{HashKind, Id, Sha1, Sha256};
use fori_net::{
    packet::{Band, Packet, Reader},
    process::Upload,
    protocol::{self, Event, Round, Section},
};
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response, Uri, Version,
    body::{Bytes, Incoming},
    server::conn::{http1, http2},
    service::service_fn,
};
use rustls::{ClientConfig, ServerConfig};
use smol::{
    Async, Timer,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::Command,
};
use std::{
    fs, io,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
const LIMIT: Duration = Duration::from_secs(10);
const LARGE: usize = 2 * 1024 * 1024;
static SERIAL: AtomicUsize = AtomicUsize::new(0);

mod stress;
pub(crate) fn bounded(task: impl Future<Output = io::Result<()>>) {
    smol::block_on(smol::future::or(task, async {
        Timer::after(Duration::from_secs(30)).await;
        Err(io::ErrorKind::TimedOut.into())
    }))
    .unwrap();
}
fn git() -> PathBuf {
    let path = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    assert!(path.is_file(), "set FORI_GIT to upstream git");
    path.canonicalize().unwrap()
}
struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(git());
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
            ]);
        cmd
    }
    async fn run(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let output = Command::from(self.command()).args(args).output().await?;
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        Ok(output.stdout)
    }
    async fn new<H: HashKind>() -> io::Result<Self> {
        let root =
            std::env::temp_dir().join(format!("fori-net-{}-{}", std::process::id(), SERIAL.fetch_add(1, SeqCst)));
        fs::create_dir(&root)?;
        let repo = Self(root);
        repo.run(&["init", "-q", "-b", "main", &format!("--object-format={}", H::FORMAT.name())]).await?;
        fs::write(repo.0.join("hello"), b"hello\n")?;
        repo.run(&["add", "hello"]).await?;
        repo.run(&["commit", "-qm", "one"]).await?;
        Ok(repo)
    }
    async fn verify<H: HashKind>(&self, head: Id<H>) -> io::Result<()> {
        assert_eq!(self.run(&["rev-parse", "HEAD"]).await?, format!("{}\n", head.hex().as_str()).as_bytes());
        let hash = self.run(&["index-pack", "--strict", "received.pack"]).await?;
        assert!(Id::<H>::from_hex(hash.trim_ascii()).is_some());
        eprintln!(
            "{} ls-refs HEAD={} index-pack={}",
            H::FORMAT.name(),
            head.hex().as_str(),
            String::from_utf8_lossy(hash.trim_ascii())
        );
        Ok(())
    }
    async fn backend(&self, req: Request<Incoming>) -> io::Result<Bytes> {
        let (parts, body) = req.into_parts();
        let bytes = body.collect().await.map_err(io::Error::other)?.to_bytes();
        let mut cmd = Command::from(self.command());
        cmd.arg("http-backend")
            .env("GIT_PROJECT_ROOT", &self.0)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("PATH_INFO", format!("/.git{}", parts.uri.path()))
            .env("QUERY_STRING", parts.uri.query().unwrap_or_default())
            .env("REQUEST_METHOD", parts.method.as_str())
            .env("HTTP_GIT_PROTOCOL", parts.headers["git-protocol"].to_str().unwrap())
            .env("CONTENT_LENGTH", bytes.len().to_string());
        if let Some(ct) = parts.headers.get("content-type") {
            cmd.env("CONTENT_TYPE", ct.to_str().unwrap());
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
        child.stdin.take().unwrap().write_all(&bytes).await?;
        let result = child.output().await?;
        assert!(result.status.success());
        let start = result.stdout.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        Ok(Bytes::from(result.stdout).slice(start..))
    }
}
fn discover<R: io::Read, H: HashKind>(reader: &mut Reader<R>) -> io::Result<()> {
    assert_eq!(reader.read()?, Packet::Data(b"version 2\n"));
    let mut keys = Vec::new();
    loop {
        match reader.read()? {
            Packet::Flush => break,
            Packet::Data(data) => {
                let cap = protocol::capability(data)?;
                if cap.key == b"object-format" {
                    assert_eq!(cap.value, Some(H::FORMAT.name().as_bytes()))
                }
                keys.push(cap.key.to_vec());
            }
            p => panic!("discovery {p:?}"),
        }
    }
    for key in [b"ls-refs".as_slice(), b"fetch", b"object-format"] {
        assert!(keys.iter().any(|k| k == key))
    }
    Ok(())
}
fn refs<R: io::Read, H: HashKind>(reader: &mut Reader<R>) -> io::Result<Id<H>> {
    let mut head = None;
    loop {
        match reader.read()? {
            Packet::Flush => break,
            Packet::Data(bytes) => {
                let r = protocol::reference::<H>(bytes)?;
                if r.name == b"HEAD" {
                    assert_eq!(r.symref, Some(b"refs/heads/main".as_slice()));
                    head = r.id;
                }
            }
            p => panic!("ls-refs {p:?}"),
        }
    }
    Ok(head.unwrap())
}
async fn pack<R: io::Read, H: HashKind>(reader: &mut Reader<R>, repo: &Repo) -> io::Result<()> {
    let mut file = smol::fs::File::create(repo.0.join("received.pack")).await?;
    let mut section = Section::Header;
    loop {
        match section.accept::<H>(reader.read()?)? {
            Event::Section(Section::End) => break,
            Event::Section(Section::Pack) | Event::Band(Band::Progress(_)) => {}
            Event::Band(Band::Pack(bytes)) => file.write_all(bytes).await?,
            other => panic!("fetch {other:?}"),
        }
    }
    file.flush().await
}
pub(crate) async fn local<H: HashKind>() -> io::Result<()> {
    let repo = Repo::new::<H>().await?;
    use fori_net::{process::Version, session::Negotiated};
    let expected = repo.run(&["rev-parse", "HEAD"]).await?;
    for version in [Version::V0, Version::V1, Version::V2] {
        let mut helper = repo.command();
        helper.arg("upload-pack");
        let peer = Negotiated::start(Upload::local_version(helper, &repo.0, version)?)?;
        assert_eq!(peer.format(), H::FORMAT);
        let mut names = Vec::new();
        let mut session = peer.list::<H>(|item| {
            assert_eq!(item.id, Id::from_hex(expected.trim_ascii()));
            if item.name == b"HEAD" {
                assert_eq!(item.symref, Some(b"refs/heads/main".as_slice()));
            }
            names.push(item.name.to_vec());
            Ok(())
        })?;
        assert_eq!(names, [b"HEAD".as_slice(), b"refs/heads/main"]);
        let tip = Id::<H>::from_hex(expected.trim_ascii()).unwrap();
        assert_eq!(session.supports_probe(), matches!(version, Version::V2));
        if !session.supports_probe() {
            let err = session.probe(&[tip], &mut Vec::new()).unwrap_err();
            assert_eq!(err.to_string(), "server does not support wait-for-done");
        }
        let mut incoming = session.fetch(&[tip], &[])?;
        assert!(!incoming.no_common());
        let mut file = fs::File::create(repo.0.join("received.pack"))?;
        io::copy(&mut incoming, &mut file)?;
        incoming.finish()?;
        repo.verify(tip).await?;
        fs::remove_file(repo.0.join("received.idx"))?;
    }
    let mut helper = repo.command();
    helper.arg("upload-pack");
    let peer = Negotiated::start(Upload::local(helper, &repo.0)?)?;
    peer.list::<H>(|_| Ok(()))?.finish()?;
    let tip = Id::<H>::from_hex(expected.trim_ascii()).unwrap();
    // A wait-for-done probe without offers gets a pack section, not a NAK.
    let mut helper = repo.command();
    helper.arg("upload-pack");
    let peer = Negotiated::start(Upload::local_version(helper, &repo.0, Version::V2)?)?;
    let mut probe = peer.by_id::<H>()?;
    assert!(probe.supports_probe());
    let mut reply = Vec::new();
    probe.probe(&[tip], &mut reply)?;
    assert_eq!(reply, [tip]);
    let err = probe.probe(&[], &mut reply).unwrap_err();
    assert_eq!(err.to_string(), "expected 'acknowledgments', received 'packfile'");
    drop(probe);
    use fori_net::session::Progress;
    let mut helper = repo.command();
    helper.arg("upload-pack");
    let peer = Negotiated::start(Upload::local_version(helper, &repo.0, Version::V2)?)?;
    let session = peer.list::<H>(|_| Ok(()))?;
    let mut common = Vec::new();
    let Progress::Continue(session) = session.negotiate(&[tip], &[Id::null()], &mut common)? else {
        panic!("server found unexpected common commit")
    };
    assert!(common.is_empty());
    let Progress::Ready(mut pack) = session.negotiate(&[tip], &[tip], &mut common)? else {
        panic!("server did not recognize its own tip")
    };
    assert_eq!(common, [tip]);
    io::copy(&mut pack, &mut io::sink())?;
    pack.finish()?;
    filtered_rounds(&repo, tip, false)?;
    filtered_rounds(&repo, tip, true)?;
    push(&repo, tip).await?;
    let mut boundaries = Vec::new();
    for name in ["left", "middle", "right"] {
        let id = repo.run(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", name]).await?;
        let id = Id::<H>::from_hex(id.trim_ascii()).unwrap();
        repo.run(&["branch", name, &id.to_string()]).await?;
        boundaries.push(id);
    }
    stateful_tails(&repo, tip, boundaries[0])?;
    stateful_depth(&repo, tip, boundaries[0])?;
    depth_rounds(&repo, tip, &boundaries)
}

fn stateful_tails<H: HashKind>(repo: &Repo, parent: Id<H>, tip: Id<H>) -> io::Result<()> {
    use fori_net::{process::Version, session::Negotiated};
    let unknown: Vec<_> =
        (1..=18).map(|i| Id::<H>::from_hex(format!("{i:0width$x}", width = H::LEN * 2).as_bytes()).unwrap()).collect();
    for (name, version, shared, count) in [
        ("tail", Version::V0, Some(17), 18),
        ("prior", Version::V1, Some(15), 18),
        ("unrelated", Version::V0, None, 18),
        ("empty-tail", Version::V1, None, 16),
    ] {
        let trace = repo.0.join(format!("stateful-{name}.trace"));
        let mut helper = repo.command();
        helper.env("GIT_TRACE_PACKET", &trace).arg("upload-pack");
        let mut session = Negotiated::start(Upload::local_version(helper, &repo.0, version)?)?.list::<H>(|_| Ok(()))?;
        let mut offers = unknown[..count].to_vec();
        if let Some(index) = shared {
            offers[index] = parent;
        }
        let (batch, tail) = offers.split_at(16);
        let mut common = Vec::new();
        session.stateful_batch(&[tip], batch, &mut common)?;
        assert_eq!(common.as_slice(), if shared == Some(15) { std::slice::from_ref(&parent) } else { &[] });
        let mut pack =
            if tail.is_empty() { session.stateful_done(&common)? } else { session.stateful_finish(tail, &common)? };
        assert_eq!(pack.no_common(), shared.is_none());
        let mut header = [0; 12];
        io::Read::read_exact(&mut pack, &mut header)?;
        assert_eq!(&header[..4], b"PACK");
        if shared.is_some() {
            assert_eq!(&header[8..], &1u32.to_be_bytes());
        }
        io::copy(&mut pack, &mut io::sink())?;
        pack.finish()?;
        let trace = fs::read_to_string(trace)?;
        let rows: Vec<_> = trace.lines().filter_map(|row| row.split_once("upload-pack< ").map(|(_, v)| v)).collect();
        assert!(rows[0].starts_with(&format!("want {tip} multi_ack_detailed ")));
        let mut expected = vec!["0000".to_owned()];
        expected.extend(batch.iter().map(|id| format!("have {id}")));
        expected.push("0000".to_owned());
        expected.extend(tail.iter().map(|id| format!("have {id}")));
        expected.push("done".to_owned());
        assert_eq!(rows[1..], expected);
    }
    for (version, have, no_common) in
        [(Version::V0, parent, false), (Version::V1, unknown[0], true), (Version::V2, unknown[0], false)]
    {
        let mut helper = repo.command();
        helper.arg("upload-pack");
        let session = Negotiated::start(Upload::local_version(helper, &repo.0, version)?)?.list::<H>(|_| Ok(()))?;
        let mut pack = if matches!(version, Version::V1) {
            // Only the local shallow boundary is offered, not a shared ancestor behind it.
            session.fetch_with(&[tip], &[have], &[have], None, None, |_, _| panic!("unexpected depth change"))?
        } else {
            session.fetch(&[tip], &[have])?
        };
        assert_eq!(pack.no_common(), no_common);
        io::copy(&mut pack, &mut io::sink())?;
        pack.finish()?;
    }
    Ok(())
}

fn stateful_depth<H: HashKind>(repo: &Repo, parent: Id<H>, tip: Id<H>) -> io::Result<()> {
    use fori_net::{
        process::Version,
        protocol::{BlobFilter, Depth},
        session::Negotiated,
    };
    let two = std::num::NonZeroU32::new(2).unwrap();
    let unknown = Id::<H>::from_hex(&vec![b'1'; H::LEN * 2]).unwrap();
    for (name, version, depth, filter, split) in [
        ("absolute", Version::V0, Some(Depth::Absolute(two)), None, false),
        ("relative", Version::V1, Some(Depth::Relative(two)), Some(BlobFilter::OMIT), false),
        ("split", Version::V0, Some(Depth::Absolute(two)), Some(BlobFilter::OMIT), true),
        ("filter", Version::V1, None, Some(BlobFilter::OMIT), false),
    ] {
        let trace = repo.0.join(format!("legacy-{name}.trace"));
        let mut helper = repo.command();
        helper.env("GIT_TRACE_PACKET", &trace).args(["-c", "uploadpack.allowFilter=true", "upload-pack"]);
        let mut session = Negotiated::start(Upload::local_version(helper, &repo.0, version)?)?.list::<H>(|_| Ok(()))?;
        let mut changes = Vec::new();
        let change = |id, add| {
            changes.push((id, add));
            Ok(())
        };
        let mut common = Vec::new();
        if split {
            session.stateful_begin(&[tip], &[tip], depth.clone().unwrap(), filter, change)?;
        } else {
            assert!(!session.stateful_batch_with(
                &[tip],
                &[unknown],
                &mut common,
                (&[tip], depth.clone()),
                filter,
                change,
            )?);
        }
        let mut expected = Vec::new();
        if matches!(depth, Some(Depth::Absolute(_))) {
            expected.push((parent, true));
        }
        if depth.is_some() {
            expected.push((tip, false));
        }
        assert_eq!(changes, expected, "{name}");
        assert!(common.is_empty());
        assert!(!session.stateful_batch(&[], &[unknown], &mut common)?);
        let mut pack = session.stateful_finish(&[tip], &common)?;
        assert!(!pack.no_common());
        io::copy(&mut pack, &mut io::sink())?;
        pack.finish()?;
        let trace = fs::read_to_string(trace)?;
        let rows: Vec<_> = trace.lines().filter_map(|row| row.split_once("upload-pack< ").map(|(_, v)| v)).collect();
        assert!(rows[0].starts_with(&format!("want {tip} multi_ack_detailed ")));
        assert_eq!(rows[0].contains(" deepen-relative"), matches!(depth, Some(Depth::Relative(_))));
        assert_eq!(rows[0].contains(" filter"), filter.is_some());
        let mut expected = vec![format!("shallow {tip}")];
        if depth.is_some() {
            expected.push("deepen 2".to_owned());
        }
        if filter.is_some() {
            expected.push("filter blob:none".to_owned());
        }
        expected.push("0000".to_owned());
        for _ in 0..if split { 1 } else { 2 } {
            expected.extend([format!("have {unknown}"), "0000".to_owned()]);
        }
        expected.extend([format!("have {tip}"), "done".to_owned()]);
        assert_eq!(rows[1..], expected, "{name}");
    }
    Ok(())
}

fn depth_rounds<H: HashKind>(repo: &Repo, parent: Id<H>, tips: &[Id<H>]) -> io::Result<()> {
    use fori_net::{
        process::Version,
        protocol::{BlobFilter, Depth},
        session::{Negotiated, Progress},
    };
    let two = std::num::NonZeroU32::new(2).unwrap();
    for (relative, depth) in [(false, Depth::Absolute(two)), (true, Depth::Relative(two))] {
        for banded in [false, true] {
            for filter in [None, Some(BlobFilter::OMIT)] {
                let trace = repo.0.join(format!("depth-{relative}-{banded}-{}.trace", filter.is_some()));
                let mut helper = repo.command();
                helper.env("GIT_TRACE_PACKET", &trace).args([
                    "-c",
                    "uploadpack.allowFilter=true",
                    "-c",
                    &format!("uploadpack.allowSidebandAll={banded}"),
                    "upload-pack",
                ]);
                let session =
                    Negotiated::start(Upload::local_version(helper, &repo.0, Version::V2)?)?.list::<H>(|_| Ok(()))?;
                let mut common = Vec::new();
                let session = if filter.is_some() {
                    let Progress::Continue(session) = session.negotiate_depth_with(
                        tips,
                        &[Id::null()],
                        &mut common,
                        (tips, Some(depth.clone())),
                        filter,
                        |_, _| panic!("shallow change before ready"),
                    )?
                    else {
                        panic!("unexpected depth pack")
                    };
                    assert!(common.is_empty());
                    session
                } else {
                    session
                };
                let mut changes = Vec::new();
                let Progress::Ready(mut pack) = session.negotiate_depth_with(
                    tips,
                    tips,
                    &mut common,
                    (tips, Some(depth.clone())),
                    filter,
                    |id, add| {
                        changes.push((id, add));
                        Ok(())
                    },
                )?
                else {
                    panic!("missing depth pack")
                };
                let mut expected = Vec::new();
                if !relative {
                    expected.push((parent, true));
                }
                expected.extend(tips.iter().map(|&id| (id, false)));
                assert_eq!(changes, expected);
                assert_eq!(common, tips);
                io::copy(&mut pack, &mut io::sink())?;
                pack.finish()?;
                let trace = fs::read_to_string(trace)?;
                let rows: Vec<_> = trace
                    .lines()
                    .filter_map(|row| row.split_once("upload-pack< ").map(|(_, v)| v))
                    .filter(|v| {
                        ["shallow ", "deepen", "filter ", "want ", "have ", "done"].iter().any(|s| v.starts_with(s))
                    })
                    .collect();
                let mut expected = Vec::new();
                let unknown = [Id::<H>::null()];
                let first = filter.map(|_| unknown.as_slice());
                for offers in first.into_iter().chain([tips]) {
                    expected.extend(tips.iter().map(|id| format!("shallow {id}")));
                    expected.push("deepen 2".to_owned());
                    if relative {
                        expected.push("deepen-relative".to_owned());
                    }
                    if filter.is_some() {
                        expected.push("filter blob:none".to_owned());
                    }
                    expected.extend(tips.iter().map(|id| format!("want {id}")));
                    expected.extend(offers.iter().map(|id| format!("have {id}")));
                }
                assert_eq!(rows, expected);
            }
        }
    }
    Ok(())
}

fn filtered_rounds<H: HashKind>(repo: &Repo, tip: Id<H>, banded: bool) -> io::Result<()> {
    use fori_net::{
        process::Version,
        protocol::BlobFilter,
        session::{Negotiated, Progress},
    };
    let trace = repo.0.join(format!("filter-{banded}.trace"));
    let open = |enabled: bool| {
        let mut helper = repo.command();
        helper.env("GIT_TRACE_PACKET", &trace).args([
            "-c",
            &format!("uploadpack.allowFilter={enabled}"),
            "-c",
            &format!("uploadpack.allowSidebandAll={banded}"),
            "upload-pack",
        ]);
        Negotiated::start(Upload::local_version(helper, &repo.0, Version::V2)?)?.list::<H>(|_| Ok(()))
    };
    let filter = Some(BlobFilter::OMIT);
    let mut common = Vec::new();
    let change = |_, _| panic!("unexpected shallow boundary");
    let refused = open(false)?.negotiate_filtered_with(&[tip], &[tip], &mut common, filter, change);
    assert!(matches!(refused, Err(e) if e.kind() == io::ErrorKind::Unsupported
        && e.to_string() == "not supported by fori yet: server lacks filter support"));
    let session = open(true)?;
    let Progress::Continue(session) =
        session.negotiate_filtered_with(&[tip], &[Id::null()], &mut common, filter, change)?
    else {
        panic!("unexpected filtered pack")
    };
    assert!(common.is_empty());
    let Progress::Ready(mut pack) = session.negotiate_filtered_with(&[tip], &[tip], &mut common, filter, change)?
    else {
        panic!("missing filtered pack")
    };
    assert_eq!(common, [tip]);
    io::copy(&mut pack, &mut io::sink())?;
    pack.finish()?;
    let packets = fs::read_to_string(&trace)?;
    assert_eq!(packets.matches("< sideband-all").count(), if banded { 2 } else { 0 });
    assert!(!packets.contains("< packfile-uris "));
    assert_eq!(packets.matches("< filter blob:none").count(), 2);
    assert_eq!(packets.matches(&format!("< want {tip}")).count(), 2);
    assert!(!packets.contains("< shallow "));

    for ready in [false, true] {
        let start = fs::metadata(&trace)?.len() as usize;
        let session = open(true)?;
        let Progress::Continue(session) =
            session.negotiate_shallow_with(&[tip], &[Id::null()], &mut common, &[tip], filter, change)?
        else {
            panic!("unexpected common commit")
        };
        assert!(common.is_empty());
        let mut pack = if ready {
            let Progress::Ready(pack) =
                session.negotiate_shallow_with(&[tip], &[tip], &mut common, &[tip], filter, change)?
            else {
                panic!("missing shallow pack")
            };
            assert_eq!(common, [tip]);
            pack
        } else {
            session.fetch_with(&[tip], &[], &[tip], None, filter, change)?
        };
        io::copy(&mut pack, &mut io::sink())?;
        pack.finish()?;
        let trace = fs::read_to_string(&trace)?;
        let rows: Vec<_> = trace[start..]
            .lines()
            .filter_map(|row| row.split_once("upload-pack< ").map(|(_, v)| v))
            .filter(|v| {
                v.starts_with("shallow ")
                    || v.starts_with("deepen")
                    || v.starts_with("filter ")
                    || v.starts_with("want ")
                    || *v == "done"
            })
            .collect();
        let shallow = format!("shallow {tip}");
        let want = format!("want {tip}");
        let mut expected = [shallow.as_str(), "filter blob:none", &want].repeat(2);
        if !ready {
            expected.push("done");
        }
        assert_eq!(rows, expected);
    }
    Ok(())
}

async fn push<H: HashKind>(repo: &Repo, tip: Id<H>) -> io::Result<()> {
    use fori_net::{
        process::Version,
        session::{
            Negotiated,
            push::{Status, Update},
        },
    };
    let connect = || {
        let mut helper = repo.command();
        helper.arg("receive-pack");
        let peer = Negotiated::start(Upload::local_version(helper, &repo.0, Version::V0)?)?;
        peer.list::<H>(|_| Ok(()))
    };
    let name = b"refs/heads/pushed";
    let empty_pack = repo.run(&["pack-objects", "--stdout"]).await?;
    let create = Update { old: Id::null(), new: tip, name };
    let statuses = connect()?.push(&[create], true, |stdin| io::Write::write_all(stdin, &empty_pack))?;
    assert_eq!(statuses, [Status::Accepted]);
    assert_eq!(repo.run(&["rev-parse", "refs/heads/pushed"]).await?.trim_ascii(), tip.hex().as_bytes());
    let delete = Update { old: tip, new: Id::null(), name };
    let statuses = connect()?.push(&[delete], false, |_| Err(io::Error::other("unexpected pack for deletion")))?;
    assert_eq!(statuses, [Status::Accepted]);
    assert!(repo.run(&["for-each-ref", "refs/heads/pushed"]).await?.is_empty());
    late_receiver_exit(repo, tip, &empty_pack).await
}

async fn late_receiver_exit<H: HashKind>(repo: &Repo, tip: Id<H>, empty_pack: &[u8]) -> io::Result<()> {
    use fori_net::{
        process::{Version, remote_status},
        session::{
            Negotiated,
            push::{Diagnostics, Status, Update},
        },
    };
    let connect = |code: u8| {
        let git = repo.command();
        let mut wrapper = std::process::Command::new("/bin/sh");
        wrapper
            .current_dir(&repo.0)
            .envs(git.get_envs().filter_map(|(key, value)| value.map(|value| (key, value))))
            .arg("-c")
            .arg(r#"code=$1; shift; "$@" || exit 99; exit "$code""#)
            .arg("receiver")
            .arg(code.to_string())
            .arg(git.get_program())
            .args(git.get_args())
            .args(["-c", "receive.denyDeletes=true", "receive-pack"]);
        let upload = Upload::local_version(wrapper, &repo.0, Version::V0)?;
        Negotiated::start(upload)?.list::<H>(|_| Ok(()))
    };
    let name = b"refs/heads/late";
    let create = Update { old: Id::null(), new: tip, name };
    let (reports, exit) = connect(7)?.push_outcome(Diagnostics::default(), &[create], false, &[], &[], |stdin| {
        io::Write::write_all(stdin, empty_pack)
    })?;
    assert!(!reports.unpack_failed);
    assert_eq!(reports.statuses, [Status::Accepted]);
    let error = exit.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert_eq!(remote_status(&error).unwrap().code(), Some(7));
    assert_eq!(repo.run(&["rev-parse", "refs/heads/late"]).await?.trim_ascii(), tip.hex().as_bytes());

    let delete = Update { old: tip, new: Id::null(), name };
    let (reports, exit) = connect(42)?
        .push_outcome(Diagnostics::default(), &[delete], false, &[], &[], |_| panic!("pack for deletion"))?;
    assert!(!reports.unpack_failed);
    assert!(matches!(reports.statuses.as_slice(), [Status::Rejected(reason)] if !reason.is_empty()));
    assert_eq!(remote_status(&exit.unwrap_err()).unwrap().code(), Some(42));
    assert_eq!(repo.run(&["rev-parse", "refs/heads/late"]).await?.trim_ascii(), tip.hex().as_bytes());

    // A preview still has to wait for the receiver after flushing its empty command list.
    let (reports, exit) =
        connect(143)?.push_outcome(Diagnostics::default(), &[], false, &[], &[], |_| panic!("pack for preview"))?;
    assert!(reports.statuses.is_empty());
    assert_eq!(remote_status(&exit.unwrap_err()).unwrap().code(), Some(143));
    let error = connect(255)?.push(&[], false, |_| panic!("pack for preview")).unwrap_err();
    assert_eq!(remote_status(&error).unwrap().code(), Some(255));
    repo.run(&["update-ref", "-d", "refs/heads/late", &tip.to_string()]).await?;
    Ok(())
}

#[derive(Default)]
struct Stats {
    connections: AtomicUsize,
    parallel: AtomicUsize,
    resets: AtomicUsize,
    stalls: AtomicUsize,
}
async fn serve(req: Request<Incoming>, repo: Arc<Repo>, stats: Arc<Stats>) -> io::Result<Response<Full<Bytes>>> {
    let mut builder = Response::builder();
    let data = match req.uri().path() {
        "/old/info/refs" => {
            builder = builder.status(301).header("location", "../../info/refs?service=git-upload-pack");
            Bytes::new()
        }
        "/parallel" => {
            stats.parallel.fetch_add(1, SeqCst);
            while stats.parallel.load(SeqCst) < 200 {
                Timer::after(Duration::from_millis(2)).await;
            }
            Bytes::from_static(b"ok")
        }
        "/slow" => Bytes::from(vec![17; LARGE]),
        "/ok" => Bytes::from_static(b"ok"),
        "/stall" => {
            stats.stalls.fetch_add(1, SeqCst);
            std::future::pending().await
        }
        "/reset" => {
            stats.resets.fetch_add(1, SeqCst);
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        "/redirect" => {
            builder = builder.status(302).header("location", "/gzip");
            Bytes::new()
        }
        "/gzip" => {
            builder = builder.header("content-encoding", "gzip");
            Bytes::from_static(&[
                31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 43, 206, 77, 44, 42, 81, 72, 207, 44, 1, 0, 16, 228, 77, 13, 9, 0,
                0, 0,
            ])
        }
        _ => repo.backend(req).await?,
    };
    Ok(builder.body(Full::new(data)).unwrap())
}
async fn handle<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    socket: T,
    version: Version,
    repo: Arc<Repo>,
    stats: Arc<Stats>,
) {
    let svc = service_fn(move |req| serve(req, repo.clone(), stats.clone()));
    if version == Version::HTTP_2 {
        let _ = http2::Builder::new(Spawn).max_concurrent_streams(256).serve_connection(Io::new(socket), svc).await;
    } else {
        let _ = http1::Builder::new().serve_connection(Io::new(socket), svc).await;
    }
}
struct Server {
    base: String,
    stats: Arc<Stats>,
    _task: smol::Task<()>,
}
impl Server {
    fn new(repo: Arc<Repo>, version: Version, tls: Option<Arc<ServerConfig>>) -> io::Result<Self> {
        let listener = Async::<TcpListener>::bind(([127, 0, 0, 1], 0))?;
        let base = format!("{}://{}", if tls.is_some() { "https" } else { "http" }, listener.get_ref().local_addr()?);
        let stats = Arc::new(Stats::default());
        let counts = stats.clone();
        let task = smol::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                counts.connections.fetch_add(1, SeqCst);
                let stats = counts.clone();
                let repo = repo.clone();
                let tls = tls.clone();
                smol::spawn(async move {
                    socket.get_ref().set_nodelay(true).unwrap();
                    if let Some(config) = tls {
                        let session = rustls::ServerConnection::new(config).unwrap();
                        let (stream, alpn) = tls::Stream::handshake(socket, session.into()).await.unwrap();
                        assert_eq!(alpn, version);
                        handle(stream, alpn, repo, stats).await;
                    } else {
                        handle(socket, version, repo, stats).await;
                    }
                })
                .detach();
            }
        });
        Ok(Self { base, stats, _task: task })
    }
    fn url(&self, path: &str) -> Uri {
        format!("{}{path}", self.base).parse().unwrap()
    }
}
async fn exchange<C, F, T, H>(server: &Server, client: &Client<C>, repo: &Repo) -> io::Result<()>
where
    C: Fn(Uri) -> F,
    F: Future<Output = io::Result<(T, Version)>>,
    T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    H: HashKind,
{
    let (url, body) = client.discover(&server.url("/"), LIMIT).await?;
    use smol::io::BlockOn;
    discover::<_, H>(&mut Reader::new(BlockOn::new(body)))?;
    assert_eq!(url, server.url("/git-upload-pack"));
    let (_, body) = client.request(url.clone(), Operation::Rpc(protocol::ls_refs::<H>(true)?.into()), LIMIT).await?;
    let head = refs::<_, H>(&mut Reader::new(BlockOn::new(body)))?;
    let (_, body) =
        client.request(url, Operation::Rpc(protocol::fetch(&[head], &[], Round::Done)?.into()), LIMIT).await?;
    pack::<_, H>(&mut Reader::new(BlockOn::new(body)), repo).await?;
    assert_eq!(server.stats.connections.load(SeqCst), 1);
    repo.verify(head).await
}
async fn clear(uri: Uri, version: Version) -> io::Result<(Async<TcpStream>, Version)> {
    let socket =
        Async::<TcpStream>::connect(uri.authority().unwrap().as_str().parse::<std::net::SocketAddr>().unwrap()).await?;
    socket.get_ref().set_nodelay(true)?;
    Ok((socket, version))
}
pub(crate) async fn git_http(
    version: Version,
    config: Option<(Arc<ServerConfig>, Arc<ClientConfig>)>,
) -> io::Result<()> {
    for sha256 in [false, true] {
        let repo = Arc::new(if sha256 { Repo::new::<Sha256>().await? } else { Repo::new::<Sha1>().await? });
        let server = Server::new(repo.clone(), version, config.as_ref().map(|c| c.0.clone()))?;
        eprintln!("{version:?} TLS={}", config.is_some());
        macro_rules! run {
            ($client:expr) => {{
                let client = $client;
                if sha256 {
                    exchange::<_, _, _, Sha256>(&server, &client, &repo).await?
                } else {
                    exchange::<_, _, _, Sha1>(&server, &client, &repo).await?
                }
            }};
        }
        if let Some((_, client)) = &config {
            run!(Client::new(|uri| tls::connect(uri, client.clone()), Follow::Initial))
        } else {
            run!(Client::new(|uri| clear(uri, version), Follow::Initial))
        }
    }
    Ok(())
}
