use serde::Serialize;

#[derive(Debug, thiserror::Error, Serialize)]
#[serde(tag = "code", content = "details", rename_all = "snake_case")]
pub enum McpError {
    #[error("Expected revision {expected}, current revision {actual}")]
    RevisionMismatch { expected: u64, actual: u64 },
    #[error("Interactive edit at revision {revision}")]
    BusyInteractiveEdit { revision: u64 },
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Media(String),
    #[error("{0}")]
    Render(String),

    #[error("{0}")]
    Export(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Internal(String),
}

impl From<McpError> for rmcp::ErrorData {
    fn from(error: McpError) -> Self {
        let mut data = serde_json::json!(error);

        if let Some(serde_json::Value::Object(map)) =
            data.as_object_mut().and_then(|o| o.remove("details"))
            && let Some(obj) = data.as_object_mut()
        {
            obj.extend(map);
        }

        let message = error.to_string();
        data["message"] = message.clone().into();

        match error {
            McpError::Validation(_) | McpError::Unsupported(_) => {
                Self::invalid_params(message, Some(data))
            }
            _ => Self::internal_error(message, Some(data)),
        }
    }
}
