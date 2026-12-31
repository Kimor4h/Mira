//! User-session daemon control. Only status and cooperative stop cross the local socket.
pub mod autostart;
mod client;
pub mod config;
pub mod ipc;
mod process;
mod server;

pub use config::{Config, ConfigLock, ConfigReadLock, DEFAULT_IDLE, config_path, validate_sharing};
pub use ipc::{Phase, Status, SyncActivity, SyncActivityKind};
pub use process::resolve_daemon_exe;

use std::{
    io,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

/// Returns the per-user Mira runtime directory (`~/.mira`).
pub fn runtime_dir() -> io::Result<PathBuf> {
    Ok(config::home()?.join(".mira"))
}

/// Queries the running background daemon over the local control socket.
pub fn status() -> io::Result<Status> {
    client::request(&runtime_dir()?, false)
}

/// Requests cooperative shutdown of the background daemon and waits for exit.
pub fn stop() -> io::Result<Status> {
    process::shutdown(&runtime_dir()?)
}

/// Starts the background daemon using the current executable (`mira daemon serve`).
pub fn start() -> io::Result<Status> {
    start_with(&std::env::current_exe()?)
}

/// Starts the background daemon using an explicit `mira` executable path.
pub fn start_with(exe: &Path) -> io::Result<Status> {
    let dir = runtime_dir()?;
    Config::load(&config_path()?)?;
    if let current @ Status { pid: Some(_), .. } = client::request(&dir, false)? {
        Ok(current)
    } else {
        process::start_with(&dir, exe)
    }
}

/// Restarts the background daemon using the current executable.
pub fn restart() -> io::Result<Status> {
    restart_with(&std::env::current_exe()?)
}

/// Restarts the background daemon using an explicit `mira` executable path.
pub fn restart_with(exe: &Path) -> io::Result<Status> {
    let dir = runtime_dir()?;
    Config::load(&config_path()?)?;
    process::shutdown(&dir)?;
    process::start_with(&dir, exe)
}

/// Runs the background daemon server loop in the current process (`mira daemon serve`).
pub fn serve() -> io::Result<()> {
    server::serve(Config::load(&config_path()?)?, &runtime_dir()?)
}

/// Authorizes sharing for the currently saved `config.toml` scope under the config write lock.
pub fn authorize_current_config() -> io::Result<()> {
    let path = config_path()?;
    let _lock = ConfigLock::acquire(&path)?;
    let config = Config::load(&path)?;
    if !config.clipboard {
        return Err(io::Error::other("请先在配置中启用 clipboard"));
    }
    crate::account::cert::authorize_sharing(config.scope()?)
}

/// Checks locally whether `config`'s sharing scope matches the stored account consent.
pub fn is_config_authorized(config: &Config) -> io::Result<bool> {
    if !config.clipboard {
        return Ok(false);
    }
    crate::account::cert::sharing_authorized(config.scope()?)
}
