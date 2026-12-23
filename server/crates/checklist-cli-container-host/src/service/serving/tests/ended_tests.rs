//! CL-830: a client that leaves a served channel ends it and refuses nothing. An end after a
//! latched refusal, or for another reason, stays an error.

use super::*;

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
    let left = serve_one(true, false).await.unwrap_err();
    assert!(client_left(&left, true), "{left}");
    assert!(serve_one(true, true).await.is_ok());
}

#[test]
fn only_a_closed_client_end_of_a_channel_that_was_not_refused_counts_as_leaving() {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, NotFound, TimedOut, UnexpectedEof};
    for (kind, recovers, left) in [
        (BrokenPipe, true, true),
        (ConnectionReset, true, true),
        (BrokenPipe, false, false),
        (TimedOut, true, false),
        (UnexpectedEof, true, false),
        (NotFound, true, false),
    ] {
        let error = io::Error::from(kind);
        assert_eq!(client_left(&error, recovers), left, "{kind:?} {recovers}");
    }
}
