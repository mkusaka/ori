//! Keep the TLS worker's exit status pending after its response pipe reaches EOF.
use super::super::{Client, Follow, Operation, Sender, plain};
use super::*;
use http_body_util::BodyExt;
use hyper::body::Bytes;
use smol::{Timer, future::or, io::AsyncBufReadExt, net::TcpListener};
use std::{cell::Cell, time::Duration};

// Model the pipe side only. No TLS or external network is needed for this race.
async fn worker(
    response: &str,
    success: bool,
) -> io::Result<(Tunnel, smol::channel::Receiver<()>, smol::channel::Sender<()>)> {
    let mut child = Command::new("sh")
        .args([
            "-c",
            r#"while IFS= read -r line; do
                test "$line" = "$(printf '\r')" && break
            done
            printf '%b' "$1"
            exec 1>&-
            exit "$2""#,
            "fixture",
            response,
            if success { "0" } else { "1" },
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (notify, observed) = smol::channel::bounded(1);
    let (release, wait) = smol::channel::bounded(1);
    let status = Box::pin(async move {
        notify.send(()).await.unwrap();
        wait.recv().await.map_err(|_| invalid("worker dropped"))?;
        if child.status().await?.success() { Ok(()) } else { Err(invalid("TLS transport failed")) }
    });
    Ok((Tunnel { input, output, status, closed: Arc::default(), eof: false }, observed, release))
}

async fn replacement() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url: Uri = format!("http://{}/repo", listener.local_addr()?).parse().unwrap();
    let opened = Cell::new(false);
    let client = Client::new(
        |uri| {
            assert!(!opened.replace(true));
            plain(uri)
        },
        Follow::Never,
    );
    let (socket, observed, _release) = worker(r"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", false).await?;
    let sender = socket.http_one().await?;
    *client.active.lock().await = Some((url.clone(), sender, false));
    let response = client.exchange(&url, &Operation::Discovery, false).await?;
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), "ok");
    observed.recv().await.unwrap();
    {
        let cached = client.active.lock().await;
        let Some((_, Sender::One(tx, _), false)) = cached.as_ref() else { panic!("missing HTTP/1 sender") };
        assert!(!tx.is_closed());
    }
    let op = Operation::Rpc(Bytes::from_static(b"0000"));
    let mut post = std::pin::pin!(client.exchange(&url, &op, false));
    assert!(smol::future::poll_once(post.as_mut()).await.is_none());
    assert!(opened.get(), "used a tunnel whose response pipe already closed");
    let server = async {
        let (socket, _) = listener.accept().await?;
        let mut input = smol::io::BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(input.read_line(&mut headers).await?, 0);
        }
        assert!(headers.starts_with("POST /repo HTTP/1.1\r\n"));
        let mut body = [0; 4];
        input.read_exact(&mut body).await?;
        assert_eq!(&body, b"0000");
        input.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await
    };
    let (_, response) = smol::future::try_zip(server, post).await?;
    assert!(response.status().is_success());
    Ok(())
}

async fn bounded(test: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    or(test, async {
        Timer::after(Duration::from_secs(10)).await;
        Err(io::ErrorKind::TimedOut.into())
    })
    .await
}

async fn body(response: &str, success: bool, complete: bool) -> io::Result<()> {
    let url: Uri = "http://localhost/repo".parse().unwrap();
    let client = Client::new(
        |_| async { Err::<(smol::net::TcpStream, hyper::Version), _>(invalid("unexpected reconnect")) },
        Follow::Never,
    );
    let (socket, observed, release) = worker(response, success).await?;
    let closed = socket.closed.clone();
    *client.active.lock().await = Some((url.clone(), socket.http_one().await?, false));
    let response = client.exchange(&url, &Operation::Download, false).await?;
    let mut collect = std::pin::pin!(response.into_body().collect());
    or(async { observed.recv().await.unwrap() }, async {
        let _ = collect.as_mut().await;
        panic!("body ended before worker status");
    })
    .await;
    assert!(closed.load(Ordering::Relaxed));
    assert!(smol::future::poll_once(collect.as_mut()).await.is_none());
    release.send(()).await.unwrap();
    let result = collect.await;
    if complete {
        assert_eq!(result.unwrap().to_bytes(), "ok");
    } else {
        assert!(result.is_err());
    }
    Ok(())
}

#[test]
fn close_delimited_body_waits_for_successful_exit() -> io::Result<()> {
    smol::block_on(bounded(async {
        let reply = r"HTTP/1.1 200 OK\r\n\r\nok";
        body(reply, true, true).await?;
        body(reply, false, false).await
    }))
}

#[test]
fn clean_worker_exit_cannot_complete_a_short_body() -> io::Result<()> {
    smol::block_on(bounded(async {
        body(r"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok", true, false).await?;
        body(r"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n", true, false).await
    }))
}

#[test]
fn complete_body_does_not_keep_a_dead_tunnel_alive() -> io::Result<()> {
    smol::block_on(bounded(replacement()))
}
