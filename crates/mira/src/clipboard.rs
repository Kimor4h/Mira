//! Opt-in local clipboard adapter. Never logs contents.
mod backend;
pub(crate) mod files;
mod picture;
mod sync;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;
mod worker;

pub(crate) use crate::clipboard_data::{Stamp, hash_text};
use backend::ClipboardError;
#[cfg(any(test, windows))]
use backend::{Backend, Write, replace_checked};
use files::Folder;
pub(crate) use files::PendingFile;
pub(crate) use picture::{MAX_PNG, Picture};
#[cfg(test)]
use std::num::NonZeroU32;
use std::{io, path::Path};
pub use sync::{ClipboardSync, Outgoing};
pub(crate) use worker::Pending;
#[cfg(test)]
pub(crate) use worker::pending_pair;

#[cfg(test)]
use {
    self::{
        sync::{RECENT_SENT, SyncState},
        worker::{LocalChange, Worker},
    },
    crate::clipboard_data::{MAX_INLINE_TEXT, MAX_TEXT},
    std::{
        sync::Arc,
        time::{Duration, Instant},
    },
};

pub(crate) fn is_inbox_full(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<files::InboxFull>().is_some())
}

/// Validate the directory before creating or reloading a daemon configuration.
pub fn validate_folder(path: &Path) -> io::Result<()> {
    Folder::new(path.to_owned()).map(drop)
}
