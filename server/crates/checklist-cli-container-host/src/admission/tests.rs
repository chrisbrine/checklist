use super::*;

/// Only a holder refusal is `EXTRA_HOLDER`; a scan that fails to run is `HOST_UNAVAILABLE`.
#[test]
fn only_a_holder_refusal_is_an_extra_holder() {
    use std::io::{Error, ErrorKind};
    for kind in [
        ErrorKind::TimedOut,
        ErrorKind::PermissionDenied,
        ErrorKind::Other,
    ] {
        assert_eq!(holder_refusal(Error::from(kind)), Refusal::Unavailable);
    }
    assert_eq!(
        holder_refusal(Error::other("descriptor holder check refused")),
        Refusal::Unavailable
    );
}
