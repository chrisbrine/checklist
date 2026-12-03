//! PostgreSQL access for Checklist.

pub mod identity;
pub mod agents;
pub mod desktop_observations;
pub mod importer;
pub mod native_handoff;
pub mod owner_inbox;
pub mod owner_settings_slice;
pub mod source_capture;

pub mod admission;
pub mod base;
pub mod cache;
pub mod events;
pub mod queues;
pub mod production;

pub use base::postgres;
pub use base::{Error, Store};

pub mod projects;
pub mod tickets;

pub mod triages;

pub mod media_authoring;
pub mod media_decisions;
pub mod media_intake;
pub mod authority;
pub mod review;
pub mod communication;
pub mod retention_records;
pub mod activity;
pub mod backup_records;
pub mod project_transfer;
