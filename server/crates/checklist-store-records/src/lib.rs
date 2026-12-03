pub mod importer;

/// Schema-preserving SQL shared by private restore paths.
pub const RESTORE_SQL: &str = include_str!("importer/restore.sql");

pub mod backup_records;
