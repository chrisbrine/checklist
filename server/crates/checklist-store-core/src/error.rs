use std::fmt;

#[derive(Debug)]
pub enum Error {
    InvalidInput,
    Unauthorized,
    CapabilityForbidden,
    OwnerProofRefused,
    ReceiptUnavailable {
        command_id: String,
        cause: Box<Error>,
    },
    NotFound,
    AdmissionRequired,
    IdempotencyConflict,
    ResultExpired,
    Fenced,
    ContinuityUnproved,
    CursorReset,
    ResultTooLarge,
    RetentionUnproved,
    CleanupBackupRequired,
    LeaseLost,
    /// A removal of records ended this run. It is queued again, or its receipt says why it ended.
    Interrupted,
    EffectRequiresReconciliation,
    Conflict,
    Database(Option<SqlState>),
    Migration(Option<SqlState>),
}

/// A diagnostic code with no server message, query or bound data attached.
pub struct SqlState([u8; 5]);

impl SqlState {
    fn from_error(error: &sqlx::Error) -> Option<Self> {
        let code = error.as_database_error()?.code()?;
        let bytes: [u8; 5] = code.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            .then_some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("SQLSTATE is ASCII")
    }
}

impl fmt::Debug for SqlState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(formatter)
    }
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput => "INVALID_INPUT",
            Self::Unauthorized => "FORBIDDEN",
            Self::OwnerProofRefused => "OWNER_PROOF_REFUSED",
            Self::ReceiptUnavailable { .. } => "RECEIPT_UNAVAILABLE",
            Self::NotFound => "NOT_FOUND",
            Self::AdmissionRequired => "COMMAND_ADMISSION_REQUIRED",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::ResultExpired => "COMMAND_RESULT_EXPIRED",
            Self::CursorReset => "CURSOR_RESET",
            Self::ResultTooLarge => "RESULT_TOO_LARGE",
            Self::Conflict => "CONFLICT",
            other => other.store_code(),
        }
    }

    fn store_code(&self) -> &'static str {
        match self {
            Self::CapabilityForbidden => "CAPABILITY_FORBIDDEN",
            Self::Fenced => "STORE_FENCED",
            Self::ContinuityUnproved => "STORE_CONTINUITY_UNPROVED",
            Self::RetentionUnproved => "RETENTION_UNPROVED",
            Self::CleanupBackupRequired => "BACKUP_PROOF_REQUIRED",
            Self::LeaseLost => "LEASE_LOST",
            Self::Interrupted => "OPERATION_INTERRUPTED",
            Self::EffectRequiresReconciliation => "EFFECT_REQUIRES_RECONCILIATION",
            _ => "STORE_UNAVAILABLE",
        }
    }

    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Database(state) | Self::Migration(state) => state.as_ref().map(SqlState::as_str),
            Self::ReceiptUnavailable { cause, .. } => cause.sqlstate(),
            _ => None,
        }
    }

    pub fn is_lock_contention(&self) -> bool {
        is_lock_contention_sqlstate(self.sqlstate())
    }

    pub fn receipt_unavailable(command_id: &str, cause: Self) -> Self {
        Self::ReceiptUnavailable {
            command_id: command_id.to_owned(),
            cause: Box::new(cause),
        }
    }
}

/// True for transient PostgreSQL lock, serialization, or deadlock contention (`55P03`/`40001`/`40P01`).
pub fn is_lock_contention_sqlstate(sqlstate: Option<&str>) -> bool {
    matches!(sqlstate, Some("55P03" | "40001" | "40P01"))
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(SqlState::from_error(&error))
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        use sqlx::migrate::MigrateError::{Execute, ExecuteMigration};
        let state = match error {
            Execute(error) | ExecuteMigration(error, _) => SqlState::from_error(&error),
            _ => None,
        };
        Self::Migration(state)
    }
}

impl From<checklist_domain::identity::InvalidIdentity> for Error {
    fn from(_: checklist_domain::identity::InvalidIdentity) -> Self {
        Self::InvalidInput
    }
}

/// The first credential check distinguishes authentication from later authority checks.
#[derive(Debug)]
pub enum AuthError {
    Unauthenticated,
    Store(Error),
}

impl AuthError {
    pub fn credential(error: Error) -> Self {
        match error {
            Error::Unauthorized => Self::Unauthenticated,
            other => Self::Store(other),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthenticated => Error::Unauthorized.code(),
            Self::Store(error) => error.code(),
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for AuthError {}

impl From<Error> for AuthError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<AuthError> for Error {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthenticated => Self::Unauthorized,
            AuthError::Store(error) => error,
        }
    }
}

impl From<sqlx::Error> for AuthError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}
