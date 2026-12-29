//! Unified serializable errors for desktop commands. Never expose raw secrets.
use serde::Serialize;
use std::io;

#[derive(Debug, Clone, Serialize)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

pub type CommandResult<T> = Result<T, CommandError>;

impl CommandError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn from_io(error: io::Error) -> Self {
        let code = match error.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::AlreadyExists => "already_exists",
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => "invalid_input",
            io::ErrorKind::Interrupted => "cancelled",
            io::ErrorKind::TimedOut => "timeout",
            _ => "io_error",
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl From<io::Error> for CommandError {
    fn from(error: io::Error) -> Self {
        Self::from_io(error)
    }
}
