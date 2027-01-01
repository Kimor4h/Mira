//! Per-user registration of the desktop application, including legacy CLI cleanup.
use std::{
    collections::HashSet,
    env,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

const CLI_NAME: &str = if cfg!(windows) { "mira.exe" } else { "mira" };

fn sibling_cli(exe: &Path) -> PathBuf {
    exe.with_file_name(CLI_NAME)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Registration {
    Missing,
    Owned,
    Other,
}

fn registration(matches: bool) -> Registration {
    if matches {
        Registration::Owned
    } else {
        Registration::Other
    }
}

fn legacy_matches(
    exe: &Path,
    path_env: Option<&OsStr>,
    mut matches: impl FnMut(&Path) -> io::Result<bool>,
) -> io::Result<bool> {
    // Launch priority is irrelevant here. A newer install may shadow the
    // executable which originally registered the user's CLI autostart.
    let sibling = sibling_cli(exe);
    let mut seen = HashSet::new();
    let paths = path_env
        .into_iter()
        .flat_map(env::split_paths)
        .map(|dir| dir.join(CLI_NAME));
    let mut probe_error = None;
    for candidate in std::iter::once(sibling.clone()).chain(paths) {
        if !seen.insert(candidate.clone()) || (candidate != sibling && !candidate.is_file()) {
            continue;
        }
        match matches(&candidate) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(err) => probe_error = Some(err),
        }
    }
    probe_error.map_or(Ok(false), Err)
}

fn managed_legacy(exe: &Path) -> io::Result<bool> {
    legacy_matches(
        exe,
        env::var_os("PATH").as_deref(),
        mira::control::autostart::status_for,
    )
}

fn state_for(
    desktop: io::Result<Registration>,
    legacy: impl FnOnce() -> io::Result<bool>,
) -> (bool, bool) {
    if matches!(desktop, Ok(Registration::Owned)) || legacy().unwrap_or(false) {
        (true, true)
    } else {
        (desktop.is_ok(), false)
    }
}

pub fn state() -> (bool, bool) {
    let Ok(exe) = env::current_exe() else {
        return (false, false);
    };
    state_for(platform::registration_for(&exe), || managed_legacy(&exe))
}

fn remove_if_owned(owned: bool, remove: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    if owned {
        remove()?;
    }
    Ok(())
}

pub fn upgrade_legacy() -> io::Result<bool> {
    let exe = env::current_exe()?;
    let sibling = sibling_cli(&exe);
    if !mira::control::autostart::status_for(&sibling)? {
        return Ok(false);
    }
    match platform::registration_for(&exe)? {
        Registration::Other => return Ok(false),
        Registration::Missing => platform::enable(&exe)?,
        Registration::Owned => {}
    }
    // Automatic migration must never take ownership of a PATH-only CLI.
    if platform::registration_for(&exe)? == Registration::Owned {
        remove_if_owned(
            mira::control::autostart::status_for(&sibling)?,
            mira::control::autostart::disable,
        )?;
    }
    Ok(true)
}

pub fn set_enabled(enabled: bool) -> io::Result<bool> {
    if !enabled {
        disable()?;
        return Ok(false);
    }
    let exe = env::current_exe()?;
    platform::enable(&exe)?;
    let registered = platform::registration_for(&exe)? == Registration::Owned;
    if registered && let Err(error) = remove_legacy(&exe) {
        eprintln!("mira-desktop: could not remove legacy autostart: {error}");
    }
    Ok(registered)
}

fn remove_legacy(exe: &Path) -> io::Result<()> {
    remove_if_owned(managed_legacy(exe)?, mira::control::autostart::disable)
}

pub fn disable() -> io::Result<()> {
    let exe = env::current_exe()?;
    platform::disable(&exe).and(remove_legacy(&exe))
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStrExt};
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
        types::ToRegValue,
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "MiraDesktop";

    fn command(exe: &Path) -> io::Result<OsString> {
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" --minimized");
        // winreg stores OsString as REG_SZ and appends the terminating NUL.
        if command.encode_wide().count() + 1 > 260 {
            return Err(io::Error::other("Mira 自启命令超过 Windows 长度限制"));
        }
        Ok(command)
    }

    pub fn registration_for(exe: &Path) -> io::Result<Registration> {
        let expected = command(exe)?;
        let value = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN, KEY_QUERY_VALUE)
            .and_then(|key| key.get_raw_value(VALUE));
        match value {
            Ok(data) => Ok(registration(data == expected.to_reg_value())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Registration::Missing),
            Err(err) => Err(err),
        }
    }

    pub fn enable(exe: &Path) -> io::Result<()> {
        let command = command(exe)?;
        let (key, _) =
            RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN, KEY_SET_VALUE)?;
        key.set_value(VALUE, &command)
    }

    pub fn disable(exe: &Path) -> io::Result<()> {
        let expected = command(exe)?;
        let result = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN, KEY_QUERY_VALUE | KEY_SET_VALUE)
            .and_then(|key| {
                remove_if_owned(key.get_raw_value(VALUE)? == expected.to_reg_value(), || {
                    key.delete_value(VALUE)
                })
            });
        match result {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    #[test]
    fn run_command_quotes_the_executable_and_counts_utf16_with_nul() {
        let path = Path::new(r"C:\小米 Mira\mira-desktop.exe");
        assert_eq!(
            command(path).unwrap(),
            r#""C:\小米 Mira\mira-desktop.exe" --minimized"#
        );
        let limit = 260 - "\"\" --minimized\0".len();
        assert!(command(Path::new(&"x".repeat(limit))).is_ok());
        let too_long = format!("{}📁", "x".repeat(limit - 1));
        assert!(command(Path::new(&too_long)).is_err());
    }
}

#[cfg(any(unix, test))]
fn desktop_entry(exe: &Path) -> io::Result<String> {
    let raw = exe
        .to_str()
        .filter(|s| !s.contains('=') && !s.chars().any(char::is_control))
        .ok_or_else(|| io::Error::other("自启路径须为 UTF-8，且不能含等号或控制字符"))?;
    // Apply Exec quoting before desktop-entry string escaping, as in the CLI.
    let quoted = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%")
        .replace('\\', "\\\\");
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Mira\nExec=\"{quoted}\" --minimized\nTerminal=false\n"
    ))
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{fs, io::Write, path::PathBuf};

    fn entry_path() -> io::Result<PathBuf> {
        let dir = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::home_dir().map(|home| home.join(".config")))
            .ok_or_else(|| io::Error::other("找不到用户配置目录"))?;
        Ok(dir.join("autostart/mira-desktop.desktop"))
    }

    pub fn registration_for(exe: &Path) -> io::Result<Registration> {
        let expected = desktop_entry(exe)?;
        match fs::read_to_string(entry_path()?) {
            Ok(contents) => Ok(registration(contents == expected)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Registration::Missing),
            Err(err) => Err(err),
        }
    }

    pub fn enable(exe: &Path) -> io::Result<()> {
        let contents = desktop_entry(exe)?;
        let path = entry_path()?;
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut entry = tempfile::NamedTempFile::new_in(dir)?;
        entry.write_all(contents.as_bytes())?;
        entry.persist(path)?;
        Ok(())
    }

    pub fn disable(exe: &Path) -> io::Result<()> {
        remove_if_owned(
            registration_for(exe)? == Registration::Owned,
            || match fs::remove_file(entry_path()?) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        )
    }
}

#[test]
fn desktop_entry_quotes_exec_and_rejects_line_breaks() {
    let entry = desktop_entry(Path::new(r#"/opt/Mira %f/$x"y"#)).unwrap();
    assert!(
        entry
            .lines()
            .any(|line| line == r#"Exec="/opt/Mira %%f/\\$x\\"y" --minimized"#)
    );
    assert!(desktop_entry(Path::new("/tmp/mira\nhidden")).is_err());
    assert!(desktop_entry(Path::new("/tmp/a=b/mira-desktop")).is_err());
}

#[test]
fn legacy_detection_checks_all_path_entries_even_when_sibling_exists() {
    let root = tempfile::tempdir().unwrap();
    let [install, first, old, external] = ["install", "first", "old bin", "external"].map(|name| {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(CLI_NAME), []).unwrap();
        dir
    });
    let desktop = install.join("mira-desktop");
    let paths = env::join_paths([&install, &first, &first, &old]).unwrap();
    for (dir, owned) in [
        (&install, true),
        (&first, true),
        (&old, true),
        (&external, false),
    ] {
        let registered = dir.join(CLI_NAME);
        let probe = || {
            let mut visited = HashSet::new();
            legacy_matches(&desktop, Some(&paths), |path| {
                assert!(visited.insert(path.to_owned()), "duplicate probe");
                Ok(path == registered)
            })
        };
        assert_eq!(state_for(Ok(Registration::Missing), probe), (true, owned));
        let mut removed = false;
        remove_if_owned(probe().unwrap(), || {
            removed = true;
            Ok(())
        })
        .unwrap();
        assert_eq!(removed, owned);
    }
    assert_eq!(
        state_for(Err(io::ErrorKind::PermissionDenied.into()), || Ok(true)),
        (true, true)
    );
    assert_eq!(
        state_for(Ok(Registration::Owned), || panic!("already enabled")),
        (true, true)
    );
}

#[test]
fn disabling_desktop_autostart_preserves_another_installation() {
    let current = desktop_entry(Path::new("install/mira-desktop")).unwrap();
    let other = desktop_entry(Path::new("external/mira-desktop")).unwrap();
    remove_if_owned(
        registration(current == other) == Registration::Owned,
        || panic!("removed a different installation"),
    )
    .unwrap();
    assert_eq!(
        state_for(Ok(Registration::Other), || Ok(false)),
        (true, false)
    );
}

#[test]
fn installer_removes_matching_run_entries_only_after_confirmed_uninstall() {
    let hooks = include_str!("../nsis/hooks.nsh");
    let (before, after) = hooks.split_once("!macro NSIS_HOOK_POSTUNINSTALL").unwrap();
    assert_eq!(before.matches("daemon stop").count(), 2);
    assert!(!before.contains("DeleteRegValue"));
    assert!(after.contains("${If} $UpdateMode <> 1"));
    for (key, command) in [
        ("MiraLyraDaemon", r#""$INSTDIR\mira.exe" daemon start"#),
        ("MiraDesktop", r#""$INSTDIR\mira-desktop.exe" --minimized"#),
    ] {
        let matching = after
            .split_once(command)
            .unwrap()
            .1
            .split_once("${EndIf}")
            .unwrap()
            .0;
        assert!(matching.contains("DeleteRegValue") && matching.contains(key));
    }
}
