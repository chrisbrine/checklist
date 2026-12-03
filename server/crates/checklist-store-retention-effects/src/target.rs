use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Serialize, sqlx::FromRow)]
pub struct CleanupTarget {
    pub object_id: Uuid,
    pub revision: i64,
    pub size: i64,
    pub sha256: String,
    pub kind: String,
    pub attachment_id: Option<String>,
    pub attachment_revision: Option<i64>,
    pub reason: Option<String>,
}
