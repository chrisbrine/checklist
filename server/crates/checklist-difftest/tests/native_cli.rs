//! Package 6A. All grants, provider events and conversations are fixture data.

#[path = "native_cli/attestation.rs"]
mod attestation;
use checklist_api::host_attestation;
#[path = "identity/fixtures.rs"]
#[allow(dead_code, reason = "only selected helpers are needed by this gate")]
mod identity_fixture;
#[path = "native_cli/unisolated.rs"]
mod unisolated;
#[cfg(feature = "assembled-3i")]
#[path = "native_cli/work.rs"]
mod work;
