use super::{signature, socket};
use std::{io, os::fd::AsRawFd};
use tokio::net::UnixStream;

/// Validate the live signer that holds the direct connection. A user-writable
/// bundle path is never used as code-signing evidence.
pub fn app_signer_peer(stream: &UnixStream, account: (u32, u32)) -> io::Result<[u32; 8]> {
    let initial = peer_token(stream, account)?;
    socket::check_exclusive_holder(stream, initial[5] as i32)?;
    signature::app_signer(&initial)
        .ok_or_else(|| refused("its signature does not meet the Checklist app requirement"))?;
    if peer_token(stream, account)? != initial {
        return Err(refused("its audit token changed during the check"));
    }
    socket::check_holder(stream, initial[5] as i32)?;
    Ok(initial)
}

fn peer_token(stream: &UnixStream, account: (u32, u32)) -> io::Result<[u32; 8]> {
    let credentials = stream.peer_cred()?;
    let mut token = [0_u32; 8];
    let mut size = size_of_val(&token) as libc::socklen_t;
    // SAFETY: The borrowed stream and the two output buffers are live.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let pid = credentials
        .pid()
        .ok_or_else(|| refused("its process ID is unavailable"))?;
    if result != 0 || size as usize != size_of_val(&token) {
        return Err(refused("its audit token is unavailable"));
    }
    if (credentials.uid(), credentials.gid()) != account || !matches(&token, pid, account) {
        return Err(refused(
            "its user, group or process differs from the pairing account",
        ));
    }
    Ok(token)
}

fn matches(token: &[u32; 8], pid: i32, account: (u32, u32)) -> bool {
    account.0 != 0
        && account.1 != 0
        && pid > 1
        && (token[1], token[2], token[5]) == (account.0, account.1, pid as u32)
        && token[7] != 0
}

fn refused(reason: &str) -> io::Error {
    io::Error::other(format!(
        "Mac pairing peer is not the installing user's signed Checklist app: {reason}"
    ))
}

#[cfg(test)]
#[tokio::test]
async fn mac_app_signer_refuses_the_unsigned_test_peer() {
    let (stream, _other) = UnixStream::pair().unwrap();
    let ids = stream.peer_cred().unwrap();
    assert!(app_signer_peer(&stream, (ids.uid(), ids.gid())).is_err());
    if ids.uid() == 0 || ids.gid() == 0 {
        return;
    }
    let token = peer_token(&stream, (ids.uid(), ids.gid())).unwrap();
    assert!(signature::app_signer(&token).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_app_signer_token_matches_only_the_exact_nonroot_account_and_pid() {
        let token = [0, 501, 20, 501, 20, 27, 0, 33];
        assert!(matches(&token, 27, (501, 20)));
        for (pid, account) in [
            (0, (501, 20)),
            (28, (501, 20)),
            (27, (502, 20)),
            (27, (501, 0)),
        ] {
            assert!(!matches(&token, pid, account));
        }
        let mut no_generation = token;
        no_generation[7] = 0;
        assert!(!matches(&no_generation, 27, (501, 20)));
    }
}
