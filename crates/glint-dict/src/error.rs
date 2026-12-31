use std::fmt;

/// Errors returned by glint-dict. All public operations are fail-closed and
/// leave existing state untouched when they return an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DictError {
    Io(String),
    Utf8(String),
    Schema(String),
    Limit(String),
    Manifest(String),
    State(String),
    NotFound(String),
    AlreadyExists(String),
    Rollback(String),
    Invalid(String),
}

impl DictError {
    pub fn io(err: impl fmt::Display) -> Self {
        DictError::Io(err.to_string())
    }
    pub fn schema(msg: impl Into<String>) -> Self {
        DictError::Schema(msg.into())
    }
    pub fn limit(msg: impl Into<String>) -> Self {
        DictError::Limit(msg.into())
    }
    pub fn manifest(msg: impl Into<String>) -> Self {
        DictError::Manifest(msg.into())
    }
    pub fn state(msg: impl Into<String>) -> Self {
        DictError::State(msg.into())
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        DictError::Invalid(msg.into())
    }
}

impl fmt::Display for DictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DictError::Io(m) => write!(f, "io error: {m}"),
            DictError::Utf8(m) => write!(f, "invalid UTF-8: {m}"),
            DictError::Schema(m) => write!(f, "schema error: {m}"),
            DictError::Limit(m) => write!(f, "limit exceeded: {m}"),
            DictError::Manifest(m) => write!(f, "manifest error: {m}"),
            DictError::State(m) => write!(f, "state error: {m}"),
            DictError::NotFound(m) => write!(f, "not found: {m}"),
            DictError::AlreadyExists(m) => write!(f, "already exists: {m}"),
            DictError::Rollback(m) => write!(f, "rollback error: {m}"),
            DictError::Invalid(m) => write!(f, "invalid input: {m}"),
        }
    }
}

impl std::error::Error for DictError {}

pub type Result<T> = std::result::Result<T, DictError>;
