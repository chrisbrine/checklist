//! The private move operator's measurement receipt.

use std::time::Duration;

#[derive(Default)]
pub struct Measurements {
    pub copy_bytes: u64,
    pub copy_rows: u64,
    pub staged_read_bytes: u64,
    pub projection_read_bytes: u64,
    pub projection_rows: u64,
    pub payload_bytes: u64,
    pub largest_db_part: u64,
    object_read_bytes: u64,
    object_write_bytes: u64,
    pub largest_object_part: u64,
    pub s3_retries: u64,
    pub initial_object_copy: Duration,
    pub initial_object_verify: Duration,
    pub initial_copy: Duration,
    pub stage_recheck: Duration,
    pub database: Duration,
    pub final_objects: Duration,
    pub final_object_bytes: u64,
    pub projection_reused: bool,
    pub elapsed: Duration,
    pub rss: u64,
}

impl Measurements {
    pub fn database_part(&mut self, bytes: usize) {
        self.largest_db_part = self.largest_db_part.max(bytes as u64);
    }

    pub fn object_read(&mut self, bytes: u64) {
        self.object_read_bytes += bytes;
    }

    pub fn object_written(&mut self, bytes: u64, part: u64) {
        self.object_write_bytes += bytes;
        self.largest_object_part = self.largest_object_part.max(part);
    }

    fn object_bytes(&self) -> u64 {
        self.object_read_bytes + self.object_write_bytes
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "bytes": (self.copy_bytes + self.staged_read_bytes + self.projection_read_bytes
                       + self.payload_bytes + self.object_bytes()).to_string(),
            "rows": (self.copy_rows + self.projection_rows).to_string(),
            "copy_rows": self.copy_rows.to_string(),
            "copy_bytes": self.copy_bytes.to_string(),
            "stage_read_bytes": self.staged_read_bytes.to_string(),
            "projection_rows": self.projection_rows.to_string(),
            "projection_read_bytes": self.projection_read_bytes.to_string(),
            "payload_bytes": self.payload_bytes.to_string(),
            "largest_db_part": self.largest_db_part.to_string(),
            "object_read_bytes": self.object_read_bytes.to_string(),
            "object_write_bytes": self.object_write_bytes.to_string(),
            "largest_object_part": self.largest_object_part.to_string(),
            "s3_retries": self.s3_retries.to_string(),
            "rss_bytes": self.rss.to_string(),
            "elapsed_ns": self.elapsed.as_nanos().to_string(),
            "initial_object_copy_ns": self.initial_object_copy.as_nanos().to_string(),
            "initial_object_verify_ns": self.initial_object_verify.as_nanos().to_string(),
            "initial_copy_ns": self.initial_copy.as_nanos().to_string(),
            "stage_recheck_ns": self.stage_recheck.as_nanos().to_string(),
            "database_ns": self.database.as_nanos().to_string(),
            "final_object_transfer_ns": self.final_objects.as_nanos().to_string(),
            "final_object_bytes": self.final_object_bytes.to_string(),
            "projection_reused": self.projection_reused,
        })
    }
}
