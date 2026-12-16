//! The operator command line of `checklist-server --seal-object-delta[-btrfs-fd] BASE[,DELTA=SHA256...]`.
//!
//! Fleet invokes `--seal-object-delta-btrfs-fd` via `checklist-recovery-guard`,
//! which checks the backup pool Btrfs UUID and passes fd 3 with no pathname fallback.
use super::{DeltaRequest, ExactStorage, seal_object_delta};
use sqlx::PgPool;
use std::{collections::HashSet, error::Error, ffi::OsStr, io::Write};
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
    let text = arg.to_str().ok_or("invalid seal-object-delta request")?;
    let (base, rest) = text
        .split_once(',')
        .map_or((text, None), |(base, rest)| (base, Some(rest)));
    let base = canonical_id(base)?;
    let prior = match rest {
        Some(rest) => parse_prior(base, rest)?,
        None => Vec::new(),
    };
    Ok(DeltaRequest { base, prior })
}

fn parse_prior(base: Uuid, rest: &str) -> Result<Vec<(Uuid, [u8; 32])>, &'static str> {
    let mut seen = HashSet::from([base]);
    let mut prior = Vec::new();
    for part in rest.split(',') {
        let (id, digest) = prior_delta(part)?;
        if !seen.insert(id) {
            return Err("earlier delta ids must be distinct and not equal the base");
        }
        prior.push((id, digest));
    }
    Ok(prior)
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
        let d1 = "4d3904dc-e731-4136-ba61-d6ba99a29c9b";
        let d2 = "8e4411aa-5312-41f0-9f11-112233445566";
        let h1 = "0f".repeat(32);
        let h2 = "a5".repeat(32);
        let request = parse_request(OsStr::new(&format!("{base},{d1}={h1},{d2}={h2}"))).unwrap();
        assert_eq!(request.base.to_string(), base);
        assert_eq!(request.prior.len(), 2);
        assert_eq!(request.prior[0].1, [0x0f; 32]);
        assert_eq!(request.prior[1].1, [0xa5; 32]);
        assert!(parse_request(OsStr::new(base)).unwrap().prior.is_empty());
        for bad in [
            String::new(),
            "B93C9BFA-B762-4141-A9A9-488BC8F49D27".into(),
            "00000000-0000-0000-0000-000000000000".into(),
            format!("{base},{d1}"),
            format!("{base},{d1}=0F0f"),
            format!("{base},"),
            format!("{base},{base}={h1}"),
            format!("{base},{d1}={h1},{d1}={h1}"),
            format!("{base},{d1}={h1},{d1}={h2}"),
        ] {
            assert!(parse_request(OsStr::new(&bad)).is_err(), "{bad:?}");
        }
    }
}
