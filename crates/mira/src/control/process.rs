use super::{client::request, ipc::Status};
use crate::service;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DAEMON_EXE_NAME: &str = if cfg!(windows) { "mira.exe" } else { "mira" };

fn is_daemon_exe_name(name: &OsStr) -> bool {
    #[cfg(windows)]
    {
        name.to_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(DAEMON_EXE_NAME))
    }
    #[cfg(not(windows))]
    {
        name == OsStr::new(DAEMON_EXE_NAME)
    }
}

pub(super) fn resolve_daemon_exe_in(
    current_exe: &Path,
    path_env: Option<&OsStr>,
) -> io::Result<PathBuf> {
    if current_exe.file_name().is_some_and(is_daemon_exe_name) && current_exe.is_file() {
        return Ok(current_exe.to_path_buf());
    }
    if let Some(sibling) = current_exe.parent().map(|dir| dir.join(DAEMON_EXE_NAME))
        && sibling.is_file()
    {
        return Ok(sibling);
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(DAEMON_EXE_NAME);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "未找到 mira 可执行文件，请确保 mira 与桌面端位于同一目录或已加入 PATH",
    ))
}

/// Resolves the `mira` CLI/daemon executable path from `current_exe`, its sibling directory, or `PATH`.
pub fn resolve_daemon_exe(current_exe: &Path) -> io::Result<PathBuf> {
    resolve_daemon_exe_in(current_exe, std::env::var_os("PATH").as_deref())
}
// Piped stdout/stderr handles on Windows are inheritable. Explicitly clear
// that flag while spawning so the detached child cannot keep a shell pipe
// (or a CI capture) open after `daemon start` exits.
#[cfg(windows)]
fn spawn_background(cmd: &mut Command) -> io::Result<std::process::Child> {
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    let handles: [HANDLE; 3] = unsafe {
        [
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        ]
    };
    let mut restore = Vec::new();
    for handle in handles {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        let mut flags = 0u32;
        if unsafe { windows_sys::Win32::Foundation::GetHandleInformation(handle, &mut flags) } != 0
            && flags & HANDLE_FLAG_INHERIT != 0
            && unsafe {
                windows_sys::Win32::Foundation::SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0)
            } != 0
        {
            restore.push((handle, flags));
        }
    }
    let result = cmd.spawn();
    for (handle, flags) in restore {
        unsafe {
            windows_sys::Win32::Foundation::SetHandleInformation(
                handle,
                HANDLE_FLAG_INHERIT,
                flags,
            );
        };
    }
    result
}

#[cfg(not(windows))]
fn spawn_background(cmd: &mut Command) -> io::Result<std::process::Child> {
    cmd.spawn()
}

pub(super) fn start_with(dir: &Path, exe: &Path) -> io::Result<Status> {
    if let Some(pid) = request(dir, false)?.pid {
        return Err(io::Error::other(format!(
            "后台已经运行（PID {pid}），如需重新加载请用 mira daemon restart"
        )));
    }
    drop(service::guard()?);
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and runs in the child after fork.
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    cmd.args(["daemon", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = spawn_background(&mut cmd)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(exit) = child.try_wait()? {
            match exit.code() {
                Some(20) => return Err(io::Error::other("未找到登录会话，请先运行 mira login")),
                Some(21) => {
                    return Err(io::Error::other(
                        "凭据或证书无效，请检查 mira cert status，必要时退出后重新登录",
                    ));
                }
                _ => {}
            }
            if let Some(pid) = request(dir, false)?.pid {
                return Err(io::Error::other(format!(
                    "后台已经运行（PID {pid}），如需重新加载请用 mira daemon restart"
                )));
            }
            return Err(io::Error::other(
                "启动失败，请运行 mira status 检查登录和凭据，或检查控制端点权限",
            ));
        }
        if let Ok(status) = request(dir, false)
            && status.pid == Some(child.id())
            && status.state != super::ipc::Phase::Starting
        {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::other("后台启动超时"))
}

pub(super) fn shutdown(dir: &Path) -> io::Result<Status> {
    let previous = request(dir, true)?;
    if previous.pid.is_some() {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match service::guard() {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(100))
                }
                Err(_) => return Err(io::Error::other("尚未确认后台退出，请稍后查询状态")),
            }
        }
    }
    Ok(Status::stopped())
}
