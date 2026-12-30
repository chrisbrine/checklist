//! Private server-to-integration-edge messages, error mappings, audit labels, metrics, and CLI `--token-stdin` staging client.
pub mod audit;
pub mod cli_stdin;
pub mod error;
pub mod error_mapping;
pub mod file_io;
pub mod ip_guard;
pub mod metrics;
pub mod protocol;
