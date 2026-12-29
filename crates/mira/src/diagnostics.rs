//! Shared privately by the library and CLI. Never serialize the error chain.
use std::{
    error::Error,
    fmt,
    io::{self, Write},
};

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
// The CLI owns configuration and the library owns the other categories.
#[allow(dead_code)]
pub(crate) enum Fault {
    Credentials,
    Discovery,
    Handshake,
    Disconnected,
    Exchange,
    ConfigRead,
    ConfigParse,
    ConfigInvalid,
    ConfigCreate,
    Snapshot,
    Busy,
    WriteFailed,
}

impl Fault {
    fn module(self) -> &'static str {
        match self {
            Self::Credentials | Self::Discovery => "service",
            Self::Handshake | Self::Disconnected | Self::Exchange => "connection",
            Self::ConfigRead | Self::ConfigParse | Self::ConfigInvalid | Self::ConfigCreate => {
                "config"
            }
            Self::Snapshot | Self::Busy | Self::WriteFailed => "clipboard",
        }
    }

    pub(crate) fn error(self) {
        self.emit("error");
    }
    pub(crate) fn warn(self) {
        self.emit("warn");
    }

    pub(crate) fn enabled(self, filter: &str, level: &str) -> bool {
        let threshold = filter
            .split(',')
            .filter_map(|part| part.trim().split_once('='))
            .rfind(|(name, _)| *name == self.module())
            .map(|(_, value)| value);
        threshold == Some("warn") || (threshold == Some("error") && level == "error")
    }

    fn emit(self, level: &'static str) {
        let Ok(filter) = std::env::var("MIRA_LOG") else {
            return;
        };
        if self.enabled(&filter, level) {
            let record =
                serde_json::json!({"module": self.module(), "level": level, "fault": self});
            let _ = writeln!(io::stderr().lock(), "{record}");
        }
    }

    pub(crate) fn mapped(
        self,
        message: impl Into<std::borrow::Cow<'static, str>>,
        source: impl Error + Send + Sync + 'static,
    ) -> io::Error {
        let kind = match self {
            Self::Busy => {
                self.warn();
                io::ErrorKind::WouldBlock
            }
            Self::Snapshot => {
                self.warn();
                io::ErrorKind::Other
            }
            _ => {
                self.error();
                io::ErrorKind::Other
            }
        };
        io::Error::new(
            kind,
            Mapped {
                fault: self,
                message: message.into(),
                source: Box::new(source),
            },
        )
    }
}

struct Mapped {
    fault: Fault,
    message: std::borrow::Cow<'static, str>,
    source: Box<dyn Error + Send + Sync>,
}

impl fmt::Display for Mapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl fmt::Debug for Mapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mapped")
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

impl Error for Mapped {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}
