//! The operator command line of `checklist-server --seal-object-delta BASE[,DELTA=SHA256...]`.
//!
//! Fleet runs it inside the recovery container (`docker exec checklist-recovery-1`),
//! which already holds the recovery configuration, the backup pool mount and the
//! backup identity.
use super::{DeltaRequest, ExactStorage, seal_object_delta};
use sqlx::PgPool;
use std::{error::Error, ffi::OsStr, io::Write};
use uuid::Uuid;

/// Seal the delta and print its receipt.
pub async fn run(
    request: &DeltaRequest,
    db: &PgPool,
    managed: &ExactStorage,
    recovery: &ExactStorage,
) -> Result<(), Box<dyn Error>> {
    let receipt = seal_object_delta(db, managed, recovery, request)
        .await
        .map_err(|error| format!("seal-object-delta failed ({})", error.code()))?;
    let mut output = std::io::stdout().lock();
    writeln!(output, "{receipt}")?;
    Ok(output.flush()?)
}

/// Parse `BASE[,DELTA=SHA256...]` before any configuration or connection is opened.
pub fn parse_request(arg: &OsStr) -> Result<DeltaRequest, &'static str> {
    let mut parts = arg
        .to_str()
        .ok_or("invalid seal-object-delta request")?
        .split(',');
    let base = parts
        .next()
        .ok_or("seal-object-delta needs a base generation")?;
    Ok(DeltaRequest {
        base: canonical_id(base)?,
        prior: parts.map(prior_delta).collect::<Result<_, _>>()?,
    })
}

fn canonical_id(text: &str) -> Result<Uuid, &'static str> {
    Uuid::parse_str(text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
        .ok_or("expected a canonical non-nil UUID")
}

fn prior_delta(text: &str) -> Result<(Uuid, [u8; 32]), &'static str> {
    let (id, digest) = text
        .split_once('=')
        .ok_or("earlier deltas are DELTA=MANIFEST_SHA256")?;
    let valid = digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !valid {
        return Err("a delta manifest digest is 64 lowercase hex digits");
    }
    let mut bytes = [0u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16)
            .map_err(|_| "a delta manifest digest is 64 lowercase hex digits")?;
    }
    Ok((canonical_id(id)?, bytes))
}

#[cfg(test)]
mod tests {
    use super::parse_request;
    use std::ffi::OsStr;

    #[test]
    fn request_takes_a_canonical_base_and_digest_pinned_earlier_deltas() {
        let base = "b93c9bfa-b762-4141-a9a9-488bc8f49d27";
        let prior = format!("4d3904dc-e731-4136-ba61-d6ba99a29c9b={}", "0f".repeat(32));
        let request = parse_request(OsStr::new(&format!("{base},{prior}"))).unwrap();
        assert_eq!(request.base.to_string(), base);
        assert_eq!(request.prior[0].1, [0x0f; 32]);
        assert!(parse_request(OsStr::new(base)).unwrap().prior.is_empty());
        for bad in [
            String::new(),
            "B93C9BFA-B762-4141-A9A9-488BC8F49D27".into(),
            "00000000-0000-0000-0000-000000000000".into(),
            format!("{base},4d3904dc-e731-4136-ba61-d6ba99a29c9b"),
            format!("{base},4d3904dc-e731-4136-ba61-d6ba99a29c9b=0F0f"),
            format!("{base},"),
        ] {
            assert!(parse_request(OsStr::new(&bad)).is_err(), "{bad:?}");
        }
    }
}
