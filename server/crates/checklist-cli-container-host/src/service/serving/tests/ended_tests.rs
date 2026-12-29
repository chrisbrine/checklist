//! CL-830: a client that leaves a served channel ends it and refuses nothing. An end after a
//! latched refusal, or for another reason, stays an error. Each end is one line in the log.

use super::*;
use crate::journal::taken;

/// Answer one `tools/list` on a read-only channel, with the rule for leaving clients or without it.
/// With `leaves`, the client closed its end of the replies before the host writes the answer.
async fn serve_one(leaves: bool, rule: bool) -> io::Result<()> {
    let fixture = Fixture::new();
    let serving = fixture.channel(APPROVED, true, false);
    let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let mut host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    let ((mut client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    client.write_all(format!("{list}\n").as_bytes()).await?;
    client.shutdown().await?;
    let kept = (!leaves).then_some(replies);
    let served = if rule {
        serve_until_left(&mut host, (ORIGIN, false), input, output).await
    } else {
        serve_io(&mut host, (ORIGIN, false), input, output).await
    };
    drop(kept);
    served
}

#[tokio::test]
async fn a_client_that_leaves_before_its_reply_ends_the_channel_without_a_refusal() {
    assert!(serve_one(false, true).await.is_ok());
    assert_eq!(taken(), ["channel ended: its client closed it"]);
    let left = serve_one(true, false).await.unwrap_err();
    assert!(client_left(&left, true), "{left}");
    assert!(serve_one(true, true).await.is_ok());
    assert_eq!(taken(), ["channel ended: its client left (broken pipe)"]);
}

/// The client closes the channel while a recheck runs. That recheck finds a changed channel, but the
/// end is already in the log, so nothing is refused after it.
#[tokio::test]
async fn a_recheck_that_ends_after_its_client_closed_refuses_nothing() {
    let fixture = Fixture::new();
    let serving = fixture.channel(APPROVED, false, false);
    let recheck = || {
        std::thread::sleep(Duration::from_millis(150));
        Err(Refusal::ExtraHolder)
    };
    let bound = Duration::from_millis(600);
    let supervisor = Supervisor::new(recheck, bound, true);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let mut host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    tokio::time::sleep(bound / 2 + Duration::from_millis(20)).await;
    let (mut client, input) = duplex(64 * 1024);
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_list"}});
    client
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    drop(client);
    let served = serve_until_left(&mut host, (ORIGIN, false), input, tokio::io::sink()).await;
    assert!(served.is_ok());
    assert_eq!(
        taken().last().unwrap(),
        "channel ended: its client closed it"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(host.recovers());
    assert_eq!(host.recheck().await, Err(Refusal::Unavailable));
}

/// The same rule on a channel that serves only the connection diagnostic.
#[tokio::test]
async fn a_client_that_leaves_a_diagnostics_channel_ends_it_without_a_refusal() {
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    for (leaves, line) in [
        (false, "channel ended: its client closed it"),
        (true, "channel ended: its client left (broken pipe)"),
    ] {
        let ((mut client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
        client
            .write_all(format!("{list}\n").as_bytes())
            .await
            .unwrap();
        drop(client);
        let kept = (!leaves).then_some(replies);
        assert_eq!(refuse_end(serve_diagnostics(input, output).await), Ok(()));
        assert_eq!(taken(), [line]);
        drop(kept);
    }
}

/// A client that dies in the middle of a request, on both kinds of channel.
#[tokio::test]
async fn a_client_that_dies_inside_a_request_ends_the_channel_without_a_refusal() {
    let line = "channel ended: its client left (incomplete Checklist JSON frame)";
    let fixture = Fixture::new();
    let serving = fixture.channel(APPROVED, true, false);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
    let mut host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    let half = async || {
        let (mut client, input) = duplex(64 * 1024);
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,")
            .await
            .unwrap();
        input
    };
    let served = serve_until_left(&mut host, (ORIGIN, false), half().await, tokio::io::sink());
    assert!(served.await.is_ok());
    assert_eq!(taken(), [line]);
    assert!(
        serve_diagnostics(half().await, tokio::io::sink())
            .await
            .is_ok()
    );
    assert_eq!(taken(), [line]);
}

/// An end that is not the client's stays a refusal, and one after a latched refusal as well.
#[test]
fn every_other_end_is_a_refusal() {
    let error = || io::Error::other("Checklist JSON frame exceeds the limit");
    assert_eq!(
        refuse_end(ended(Err(error()), true)),
        Err(Refusal::Unavailable)
    );
    let left = || io::Error::from(io::ErrorKind::BrokenPipe);
    assert_eq!(
        refuse_end(ended(Err(left()), false)),
        Err(Refusal::Unavailable)
    );
    assert!(ended(Ok(()), false).is_ok());
    assert!(taken().is_empty());
}

#[test]
fn only_a_closed_client_end_of_a_channel_that_was_not_refused_counts_as_leaving() {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, NotFound, TimedOut, UnexpectedEof};
    for (kind, recovers, left) in [
        (BrokenPipe, true, true),
        (ConnectionReset, true, true),
        (BrokenPipe, false, false),
        (TimedOut, true, false),
        (UnexpectedEof, true, true),
        (UnexpectedEof, false, false),
        (NotFound, true, false),
    ] {
        let error = io::Error::from(kind);
        assert_eq!(client_left(&error, recovers), left, "{kind:?} {recovers}");
    }
}
