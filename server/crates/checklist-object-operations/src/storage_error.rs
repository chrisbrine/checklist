use crate::backend;

#[derive(Debug)]
pub enum Error {
    Changed,
    Forbidden,
    Missing,
    CaptureSourceMissing(uuid::Uuid),
    CaptureObjectCapacity,
    CaptureDeadline,
    CursorReset,
    ScheduleLimit,
    BackupRequired,
    CaptureBlocked,
    Busy,
    Unproved,
    Database(sqlx::Error),
    Storage(backend::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Changed => "REVISION_CONFLICT",
            Self::Forbidden => "FORBIDDEN",
            Self::Missing | Self::CaptureSourceMissing(_) => "NOT_FOUND",
            Self::CaptureObjectCapacity => "BACKUP_CAPACITY_EXCEEDED",
            Self::CaptureDeadline => "BACKUP_DEADLINE_EXCEEDED",
            Self::CursorReset => "CURSOR_RESET",
            Self::ScheduleLimit => "CLEAR_SCHEDULE_LIMIT",
            Self::BackupRequired => "BACKUP_PROOF_REQUIRED",
            Self::CaptureBlocked => "BACKUP_CAPTURE_ACTIVE",
            Self::Busy => "OBJECT_RETENTION_BUSY",
            Self::Unproved => "OBJECT_EFFECT_UNPROVED",
            Self::Database(_) | Self::Storage(_) => "OBJECT_STORE_UNAVAILABLE",
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<backend::Error> for Error {
    fn from(error: backend::Error) -> Self {
        Self::Storage(error)
    }
}
