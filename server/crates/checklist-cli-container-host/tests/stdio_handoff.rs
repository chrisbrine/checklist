//! The shim's stdio handoff end to end through the public API: `passing` sends a
//! provider's stdin and stdout to the host, and `stdio` serves what the host received
//! (moved from the library's unit tests to keep its test target within its line cap,
//! CL-791).
#![cfg(unix)]

use checklist_cli_container_host::{
    passing::{receive_stdio, send_stdio},
    stdio::{Kind, Stdio},
};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::{UnixDatagram, UnixStream as StdStream},
    },
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Hand `requests` and `replies` from a shim socket to the host side.
fn handoff(requests: BorrowedFd<'_>, replies: BorrowedFd<'_>) -> io::Result<(Stdio, Stdio)> {
    let (shim, host) = StdStream::pair()?;
    send_stdio(&shim, requests, replies)?;
    let (requests, replies, reconnected) = receive_stdio(&host)?;
    assert!(!reconnected);
    Ok((requests, replies))
}

/// One request line in, one reply line out, then the provider half-closes its
/// request side: the host reads end of file and can still write a last reply.
async fn serve_once(requests: &Stdio, replies: &Stdio) -> Vec<String> {
    let mut reader = BufReader::new(requests.reader().unwrap());
    let mut writer = replies.writer().unwrap();
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap() == 0 {
            writer.write_all(b"closed\n").await.unwrap();
            return lines;
        }
        writer.write_all(b"pong\n").await.unwrap();
        lines.push(line);
    }
}

fn provider(requests: &mut StdStream, replies: &mut StdStream) -> String {
    requests.write_all(b"ping\n").unwrap();
    let mut got = [0_u8; 5];
    replies.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"pong\n");
    requests.shutdown(Shutdown::Write).unwrap();
    let mut rest = String::new();
    replies.read_to_string(&mut rest).unwrap();
    rest
}

/// Serve one exchange while `client` plays the provider on its own thread: the host reads
/// one `ping`, and the provider reads `expected` to the end.
async fn serve_with_client(
    (requests, replies): (Stdio, Stdio),
    client: impl FnOnce() -> String + Send + 'static,
    expected: &str,
) {
    let client = std::thread::spawn(client);
    let served = serve_once(&requests, &replies).await;
    drop((requests, replies));
    assert_eq!(served, ["ping\n"]);
    assert_eq!(client.join().unwrap(), expected);
}

#[tokio::test]
async fn a_node_style_socket_pair_for_each_stream_is_accepted_and_serves() {
    let (host_in, mut provider_in) = StdStream::pair().unwrap();
    let (host_out, mut provider_out) = StdStream::pair().unwrap();
    let (requests, replies) = handoff(host_in.as_fd(), host_out.as_fd()).unwrap();
    assert_eq!((requests.kind, replies.kind), (Kind::Socket, Kind::Socket));
    drop((host_in, host_out));
    let client = move || provider(&mut provider_in, &mut provider_out);
    serve_with_client((requests, replies), client, "closed\n").await;
}

#[tokio::test]
async fn one_socket_for_both_streams_reads_and_writes_the_same_descriptor() {
    let (host_end, provider_end) = StdStream::pair().unwrap();
    let (requests, replies) = handoff(host_end.as_fd(), host_end.as_fd()).unwrap();
    drop(host_end);
    let mut provider_reads = provider_end.try_clone().unwrap();
    let mut provider_writes = provider_end;
    let client = move || provider(&mut provider_writes, &mut provider_reads);
    serve_with_client((requests, replies), client, "closed\n").await;
}

#[tokio::test]
async fn pipes_still_serve_through_the_async_adapters() {
    let (host_in, mut provider_in) = std::io::pipe().unwrap();
    let (mut provider_out, host_out) = std::io::pipe().unwrap();
    let (requests, replies) = handoff(host_in.as_fd(), host_out.as_fd()).unwrap();
    assert_eq!((requests.kind, replies.kind), (Kind::Pipe, Kind::Pipe));
    drop((host_in, host_out));
    let client = move || {
        provider_in.write_all(b"ping\n").unwrap();
        drop(provider_in);
        let mut rest = String::new();
        provider_out.read_to_string(&mut rest).unwrap();
        rest
    };
    serve_with_client((requests, replies), client, "pong\nclosed\n").await;
}

#[test]
fn datagram_and_network_sockets_are_refused() {
    let (datagram, _other) = UnixDatagram::pair().unwrap();
    assert!(handoff(datagram.as_fd(), datagram.as_fd()).is_err());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    assert!(handoff(tcp.as_fd(), tcp.as_fd()).is_err());
    let (stream, _peer) = StdStream::pair().unwrap();
    assert!(handoff(stream.as_fd(), datagram.as_fd()).is_err());
}
