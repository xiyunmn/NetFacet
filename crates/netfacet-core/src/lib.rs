//! Platform-independent backend. Windows identity and timezone evidence enters as explicit data.
pub mod aggregate;
pub mod detail;
pub mod history;
pub mod identity;
pub mod management;
pub mod notifications;
pub mod ring;
pub mod rules;
pub mod store;

use netfacet_protocol::{ApiError, ErrorCode};

#[derive(Debug)]
pub enum CoreError {
    InvalidArgument(String),
    NotFound,
    Conflict,
    Busy,
    QueryExpired,
    InvalidNetworkForScope,
    UnsupportedSourceForScope,
    PrecisionUnavailable,
    RangeTooLarge,
    NoMsixIdentity,
    Storage(rusqlite::Error),
    Json(serde_json::Error),
    Io(std::io::Error),
}

impl CoreError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidArgument(_) => ErrorCode::InvalidArgument,
            Self::NotFound => ErrorCode::NotFound,
            Self::Conflict => ErrorCode::Conflict,
            Self::Busy => ErrorCode::Busy,
            Self::QueryExpired => ErrorCode::QueryExpired,
            Self::InvalidNetworkForScope => ErrorCode::InvalidNetworkForScope,
            Self::UnsupportedSourceForScope => ErrorCode::UnsupportedSourceForScope,
            Self::PrecisionUnavailable => ErrorCode::PrecisionUnavailable,
            Self::RangeTooLarge => ErrorCode::RangeTooLarge,
            Self::NoMsixIdentity => ErrorCode::NoMsixIdentity,
            Self::Storage(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.extended_code & 0xff,
                    rusqlite::ffi::SQLITE_BUSY | rusqlite::ffi::SQLITE_LOCKED
                ) =>
            {
                ErrorCode::Busy
            }
            Self::Storage(_) | Self::Io(_) => ErrorCode::StorageUnavailable,
            Self::Json(_) => ErrorCode::Internal,
        }
    }

    pub fn api_error(&self) -> ApiError {
        ApiError {
            code: self.code(),
            // SQLite and OS errors can include private filesystem paths.
            message: match self {
                Self::Storage(_) | Self::Io(_) => "Storage operation failed".into(),
                _ => self.to_string(),
            },
            native_code: match self {
                Self::Storage(rusqlite::Error::SqliteFailure(e, _)) => Some(e.extended_code.into()),
                Self::Io(e) => e.raw_os_error().map(i64::from),
                _ => None,
            },
            related_job_id: None,
        }
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgument(s) => write!(f, "Invalid argument: {s}"),
            Self::Storage(e) => write!(f, "Storage: {e}"),
            Self::Json(e) => write!(f, "JSON: {e}"),
            Self::Io(e) => write!(f, "I/O: {e}"),
            other => write!(f, "{:?}", other.code()),
        }
    }
}
impl std::error::Error for CoreError {}
impl From<rusqlite::Error> for CoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e)
    }
}
impl From<serde_json::Error> for CoreError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
impl From<std::io::Error> for CoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, CoreError>;

pub(crate) fn invalid(message: &str) -> CoreError {
    CoreError::InvalidArgument(message.into())
}

pub(crate) fn sql_u64(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| invalid("integer exceeds SQLite INTEGER"))
}

pub(crate) fn tag<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .expect("enum serialization")
        .as_str()
        .expect("string enum")
        .into()
}
