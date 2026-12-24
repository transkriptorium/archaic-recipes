use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Why a call gave no output. The same in the host's process and over HTTP, where it is the body of the answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum GlueError {
    /// `field` is a JSON pointer into the params.
    Params {
        field: String,
        message: String,
    },
    /// `field` is a JSON pointer into the inputs; its first part is the port.
    Input {
        field: String,
        message: String,
    },
    TooLarge {
        limit_bytes: usize,
    },
    /// The function could not do its work, or took more than a call may have.
    Failed {
        message: String,
    },
}

impl GlueError {
    /// What a function returns when it can't do its work.
    pub fn failed(message: impl std::fmt::Display) -> Self {
        Self::Failed {
            message: message.to_string(),
        }
    }

    /// The HTTP status of a service's answer.
    pub fn status(&self) -> u16 {
        match self {
            // all of them would be the same with a second try, which an answer from 500 on asks for
            Self::Params { .. } | Self::Input { .. } | Self::Failed { .. } => 422,
            Self::TooLarge { .. } => 413,
        }
    }
}

impl std::fmt::Display for GlueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Params { field, message } => write!(f, "params {field}: {message}"),
            Self::Input { field, message } => write!(f, "input {field}: {message}"),
            Self::TooLarge { limit_bytes } => write!(f, "too_large: over {limit_bytes} bytes"),
            Self::Failed { message } => write!(f, "failed: {message}"),
        }
    }
}

impl std::error::Error for GlueError {}
