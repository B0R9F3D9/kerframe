//! Typed errors returned by headless session services.

/// Result alias for session operations.
pub type SessionResult<T> = Result<T, SessionError>;

/// Failure of a headless session operation.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("{context}: {detail}")]
    Context { context: String, detail: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Core(#[from] kerframe_core::CoreError),
    #[error(transparent)]
    Time(#[from] time::error::Format),
    #[error("logging initialization failed: {0}")]
    Logging(String),
}

/// Adds human-readable context to fallible session operations.
pub trait SessionResultExt<T> {
    fn session_context(self, context: impl Into<String>) -> SessionResult<T>;
    fn session_with_context(self, context: impl FnOnce() -> String) -> SessionResult<T>;
}

impl<T, E: std::fmt::Display> SessionResultExt<T> for Result<T, E> {
    fn session_context(self, context: impl Into<String>) -> SessionResult<T> {
        self.session_with_context(|| context.into())
    }

    fn session_with_context(self, context: impl FnOnce() -> String) -> SessionResult<T> {
        self.map_err(|error| SessionError::Context {
            context: context(),
            detail: error.to_string(),
        })
    }
}
