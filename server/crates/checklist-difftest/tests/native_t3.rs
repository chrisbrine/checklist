//! 6B component gate. The host replies in this gate are synthetic.

#[path = "native_t3/gate.rs"]
mod gate;
#[path = "identity/fixtures.rs"]
#[allow(
    dead_code,
    reason = "this gate uses only selected shared identity helpers"
)]
mod identity_fixture;
