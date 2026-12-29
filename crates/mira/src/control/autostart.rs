//! Per-user desktop sign-in. Only store the executable path and daemon command.
use std::{io, path::Path};

#[derive(Clone, Copy)]
enum Mode<'a> {
    Status(&'a Path),
    Enable(&'a Path),
    Disable,
}

/// Checks whether desktop autostart is currently registered for `exe`.
pub fn status_for(exe: &Path) -> io::Result<bool> {
    platform(Mode::Status(exe))
}

/// Enables or disables desktop autostart for `exe`.
pub fn configure_for(exe: &Path, enabled: bool) -> io::Result<()> {
    platform(if enabled {
        Mode::Enable(exe)
    } else {
        Mode::Disable
    })
    .map(|_| ())
}

/// Removes Mira's desktop autostart entry if present.
pub fn disable() -> io::Result<()> {
    platform(Mode::Disable).map(|_| ())
}

/// Checks whether desktop autostart is currently registered for the current executable.
pub fn status() -> io::Result<bool> {
    status_for(&std::env::current_exe()?)
}

/// Enables or disables desktop autostart for the current executable.
pub fn configure(enabled: bool) -> io::Result<()> {
    if enabled {
        configure_for(&std::env::current_exe()?, true)
    } else {
        disable()
    }
}

#[cfg(windows)]
pub(super) fn registry_command(exe: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let command: Vec<u16> = "\""
        .encode_utf16()
        .chain(exe.as_os_str().encode_wide())
        .chain("\" daemon start\0".encode_utf16())
        .collect();
    if command.len() > 260 {
        return Err(io::Error::other("Mira 自启命令超过 Windows 长度限制"));
    }
    Ok(command)
}

#[cfg(windows)]
pub(super) fn interpret_status(
    result: u32,
    data: &[u16],
    size: u32,
    command: &[u16],
) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE,
    };
    match result {
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => Ok(false),
        ERROR_SUCCESS => {
            let bytes = size as usize;
            Ok(bytes.is_multiple_of(2) && data.get(..bytes / 2) == Some(command))
        }
        _ => Err(io::Error::from_raw_os_error(result as i32)),
    }
}

#[cfg(windows)]
fn platform(mode: Mode<'_>) -> io::Result<bool> {
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
        },
        core::w,
    };
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value = w!("MiraLyraDaemon");
    match mode {
        Mode::Status(exe) => {
            let command = registry_command(exe)?;
            let mut data = [0u16; 260];
            let mut size = std::mem::size_of_val(&data) as u32;
            // SAFETY: size is the byte capacity of the writable data buffer.
            let result = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key,
                    value,
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            interpret_status(result, &data, size, &command)
        }
        Mode::Enable(exe) => {
            let command = registry_command(exe)?;
            // SAFETY: key, value and command are terminated UTF-16 and live through the call.
            let status = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key,
                    value,
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                )
            };
            if status == ERROR_SUCCESS {
                Ok(true)
            } else {
                Err(io::Error::from_raw_os_error(status as i32))
            }
        }
        Mode::Disable => {
            // SAFETY: both strings are static, terminated UTF-16.
            let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, value) };
            if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
                Ok(false)
            } else {
                Err(io::Error::from_raw_os_error(status as i32))
            }
        }
    }
}

#[cfg(unix)]
pub(super) fn desktop_entry(exe: &Path) -> io::Result<String> {
    let raw = exe
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| io::Error::other("桌面自启需要有效的 UTF-8 路径"))?;
    // Escape Exec quoting first, then desktop-entry string escaping.
    let quoted = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%")
        .replace('\\', "\\\\");
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Mira\nExec=\"{quoted}\" daemon start\nTerminal=false\n"
    ))
}

#[cfg(unix)]
fn platform(mode: Mode<'_>) -> io::Result<bool> {
    use std::{fs, io::Write};
    let dir = super::config_path()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("autostart");
    let path = dir.join("mira-lyra-daemon.desktop");
    match mode {
        Mode::Disable => match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            result => result.map(|_| false),
        },
        Mode::Status(exe) => {
            let contents = desktop_entry(exe)?;
            match fs::read_to_string(path) {
                Ok(data) => Ok(data == contents),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            }
        }
        Mode::Enable(exe) => {
            let contents = desktop_entry(exe)?;
            fs::create_dir_all(&dir)?;
            let mut entry = tempfile::NamedTempFile::new_in(dir)?;
            entry.write_all(contents.as_bytes())?;
            entry.persist(path)?;
            Ok(true)
        }
    }
}
