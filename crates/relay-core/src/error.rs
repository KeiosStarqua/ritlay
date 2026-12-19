use crate::ports::ProviderError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RitlayError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Database(String),
    #[error("git error: {0}")]
    Git(String),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("offline: {0}")]
    Offline(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("conflict: {0}")]
    Conflict(String),
}

pub type Result<T> = std::result::Result<T, RitlayError>;
