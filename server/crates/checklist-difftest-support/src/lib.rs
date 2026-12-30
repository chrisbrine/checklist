//! Shared precompiled test harnesses for `checklist-difftest` integration suites.

#[cfg(feature = "difftest-fixture")]
pub mod assembly;
#[cfg(feature = "difftest-fixture")]
pub mod browser;
#[cfg(feature = "difftest-fixture")]
pub mod https;
#[cfg(feature = "difftest-fixture")]
pub mod identity;
#[cfg(feature = "difftest-fixture")]
pub mod s3_stub;
