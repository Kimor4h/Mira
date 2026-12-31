//! Xiaomi Lyra discovery, account authorization, certificates and connections.
pub mod account;
mod advertisement;
pub mod clipboard;
pub mod control;
mod diagnostics;
#[cfg(test)]
mod diagnostic_tests {
    use super::diagnostics::Fault;
    #[test]
    fn module_filters_separate_warnings_from_errors() {
        let filter = "clipboard=warn,connection=error,service=off";
        assert!(Fault::Busy.enabled(filter, "warn"));
        assert!(Fault::Exchange.enabled(filter, "error"));
        assert!(!Fault::Disconnected.enabled(filter, "warn"));
        assert!(!Fault::Credentials.enabled(filter, "error"));
        assert!(!Fault::Busy.enabled("clipboard=warn,clipboard=off", "warn"));
    }
}
mod discovery;
pub mod lyra;
pub mod service;

pub use discovery::{BleScanMode, Device, Report, discover, watch};
pub(crate) use discovery::{find_peer, find_until};

mod clipboard_data;
use std::io;
pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("系统随机数不可用"))?;
    Ok(bytes)
}
