//! Resolves the companion `mira` CLI/daemon executable cleanly.
use std::{
    io,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

#[cfg(debug_assertions)]
const DAEMON_EXE_NAME: &str = if cfg!(windows) { "mira.exe" } else { "mira" };

const MISS_CACHE_TTL: Duration = Duration::from_secs(15);

enum CachedProbe {
    Found(PathBuf),
    Missing(Instant),
}

static EXE_CACHE: Mutex<Option<CachedProbe>> = Mutex::new(None);

fn record_cache(result: &io::Result<PathBuf>) {
    let mut cache = EXE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some(match result {
        Ok(path) => CachedProbe::Found(path.clone()),
        Err(_) => CachedProbe::Missing(Instant::now()),
    });
}

/// Lightweight availability check for periodic status polling: reuses a verified cached path
/// (`stat` only) and throttles negative `PATH` rescans to avoid scanning `PATH` every 2 seconds.
pub fn is_available_cached() -> bool {
    {
        let cache = EXE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match cache.as_ref() {
            Some(CachedProbe::Found(path)) if path.is_file() => return true,
            Some(CachedProbe::Missing(at)) if at.elapsed() < MISS_CACHE_TTL => return false,
            _ => {}
        }
    }
    resolve().is_ok()
}

/// Finds the `mira` executable next to the desktop binary, in `PATH`, or (in debug builds)
/// inside the sibling repository Cargo target directory.
pub fn resolve() -> io::Result<PathBuf> {
    let result = resolve_uncached();
    record_cache(&result);
    result
}

fn resolve_uncached() -> io::Result<PathBuf> {
    let current = std::env::current_exe()?;
    if let Ok(found) = mira::control::resolve_daemon_exe(&current) {
        return Ok(found);
    }

    #[cfg(debug_assertions)]
    {
        if let Some(repo_root) = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(PathBuf::from)
        {
            for profile in ["debug", "release"] {
                let candidate = repo_root.join("target").join(profile).join(DAEMON_EXE_NAME);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        if let Ok(cargo_home) = std::env::var("CARGO_HOME") {
            let candidate = PathBuf::from(cargo_home).join("bin").join(DAEMON_EXE_NAME);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "未找到 mira 后台程序，请先构建 mira 或将其与桌面端放在同一目录",
    ))
}
