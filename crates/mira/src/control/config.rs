//! Persistent background daemon configuration and sharing-scope hashing.
use crate::{
    diagnostics::Fault,
    service::{ClipboardMode, ClipboardOptions, IDLE_SECONDS},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const DEFAULT_IDLE: u64 = 120;

fn lock_path(config_path: &Path) -> io::Result<PathBuf> {
    let parent = config_path
        .parent()
        .ok_or_else(|| io::Error::other("配置文件路径缺少父目录"))?;
    Ok(parent.join("config.lock"))
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)
}

fn open_lock_file(config_path: &Path) -> io::Result<File> {
    let path = lock_path(config_path)?;
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn write_raw_atomic_unlocked(path: &Path, contents: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("配置文件路径缺少父目录"))?;
    create_private_dir(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".config.")
        .suffix(".tmp")
        .tempfile_in(parent)
        .inspect_err(|_| Fault::ConfigCreate.error())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(contents.as_bytes())?;
    temp.as_file().sync_all()?;
    persist_config(temp, path, std::thread::sleep).inspect_err(|_| Fault::ConfigCreate.error())
}

// Windows readers can briefly deny a rename. Keep the synced temporary file
// and configuration lock, retrying only the atomic replacement.
fn persist_config(
    mut temp: tempfile::NamedTempFile,
    path: &Path,
    mut wait: impl FnMut(std::time::Duration),
) -> io::Result<()> {
    let mut delays = [2, 5, 10, 20, 40].into_iter();
    loop {
        let err = match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(err) => err,
        };
        if !cfg!(windows) || !matches!(err.error.raw_os_error(), Some(5 | 32 | 33)) {
            return Err(err.error);
        }
        let Some(delay) = delays.next() else {
            return Err(err.error);
        };
        temp = err.file;
        wait(std::time::Duration::from_millis(delay));
    }
}

#[cfg(all(test, windows))]
#[test]
fn atomic_replacement_retries_only_while_windows_reader_blocks_rename() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "old").unwrap();
    // FILE_SHARE_READ without FILE_SHARE_DELETE prevents replacing the file.
    let reader = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let mut reader = Some(reader);
    let mut temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    temp.write_all(b"new").unwrap();
    persist_config(temp, &path, |_| {
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        drop(reader.take());
    })
    .unwrap();
    assert!(reader.is_none());
    assert_eq!(fs::read_to_string(path).unwrap(), "new");
}

/// Exclusive cross-process and inter-thread lock for mutating `config.toml` and its sharing
/// authorization. Backed by a dedicated `config.lock` file independent of `service::guard()`.
#[derive(Debug)]
pub struct ConfigLock {
    _file: File,
    path: PathBuf,
}

impl ConfigLock {
    /// Acquires an exclusive lock for mutations targeting `config_path`.
    pub fn acquire(config_path: &Path) -> io::Result<Self> {
        let file = open_lock_file(config_path)?;
        file.lock()?;
        Ok(Self {
            _file: file,
            path: config_path.to_path_buf(),
        })
    }

    /// Validates and atomically writes `config` to the locked configuration path.
    pub fn save(&self, config: &Config) -> io::Result<()> {
        config
            .validate()
            .inspect_err(|_| Fault::ConfigInvalid.error())?;
        let data = toml::to_string(config).map_err(io::Error::other)?;
        write_raw_atomic_unlocked(&self.path, &data)
    }

    /// Atomically restores previous raw TOML content (or removes the file when `None`) while
    /// still holding the exclusive write lock.
    pub fn restore_raw(&self, previous_raw: Option<&str>) -> io::Result<()> {
        match previous_raw {
            Some(raw) => write_raw_atomic_unlocked(&self.path, raw),
            None => match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        }
    }
}

/// Shared cross-process lock for reading a consistent `(config.toml, sharing_authorized)` snapshot.
#[derive(Debug)]
pub struct ConfigReadLock {
    _file: File,
}

impl ConfigReadLock {
    /// Acquires a shared lock for reading `config_path` consistently with concurrent writers.
    pub fn acquire(config_path: &Path) -> io::Result<Self> {
        let file = open_lock_file(config_path)?;
        file.lock_shared()?;
        Ok(Self { _file: file })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub name: Option<String>,
    #[serde(default = "default_idle")]
    pub idle_timeout: u64,
    #[serde(default)]
    pub clipboard: bool,
    #[serde(default)]
    pub long_text: bool,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub files: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: None,
            idle_timeout: DEFAULT_IDLE,
            clipboard: false,
            long_text: false,
            images: false,
            files: None,
        }
    }
}

fn default_idle() -> u64 {
    DEFAULT_IDLE
}

pub(super) fn home() -> io::Result<PathBuf> {
    std::env::home_dir().ok_or_else(|| io::Error::other("找不到用户主目录"))
}

pub fn config_path() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("APPDATA 必须是绝对路径"))?
        .join("Mira");
    #[cfg(unix)]
    let root = match std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        _ => home()?.join(".config"),
    }
    .join("mira");
    Ok(root.join("config.toml"))
}

pub fn validate_sharing(
    clipboard: bool,
    long_text: bool,
    images: bool,
    files: Option<&Path>,
) -> io::Result<()> {
    if let Some(path) = files {
        if !clipboard {
            return Err(io::Error::other("启用 files 需要同时设置 clipboard = true"));
        }
        crate::clipboard::validate_folder(path)?;
    }
    if images && !clipboard {
        return Err(io::Error::other(
            "启用 images 需要同时设置 clipboard = true",
        ));
    }
    if long_text && !clipboard {
        return Err(io::Error::other(
            "启用 long_text 需要同时设置 clipboard = true",
        ));
    }
    Ok(())
}

impl Config {
    pub fn scope(&self) -> io::Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let data = serde_json::to_vec(&(
            "mira-sharing:all-verified-lyra-devices",
            &self.name,
            self.clipboard,
            self.long_text,
            self.images,
            &self.files,
        ))?;
        Ok(Sha256::digest(data).into())
    }

    /// Deterministic revision digest covering every persisted field and current authorization flag.
    /// Used by desktop clients for optimistic concurrency detection without exposing raw values.
    pub fn revision(&self, sharing_authorized: bool) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let files_bytes = self
            .files
            .as_ref()
            .map(|path| path.as_os_str().as_encoded_bytes());
        let data = serde_json::to_vec(&(
            "mira-config-revision:v1",
            &self.name,
            self.idle_timeout,
            self.clipboard,
            self.long_text,
            self.images,
            files_bytes,
            sharing_authorized,
        ))?;
        let digest = Sha256::digest(data);
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            write!(hex, "{byte:02x}").expect("writing to a string cannot fail");
        }
        Ok(hex)
    }

    pub fn validate(&self) -> io::Result<()> {
        validate_sharing(
            self.clipboard,
            self.long_text,
            self.images,
            self.files.as_deref(),
        )?;
        if self.name.as_ref().is_some_and(|name| {
            name.trim().is_empty() || name.len() > 255 || name.chars().any(char::is_control)
        }) || !IDLE_SECONDS.contains(&self.idle_timeout)
        {
            return Err(io::Error::other("请检查设备广播名和空闲超时（10–600 秒）"));
        }
        Ok(())
    }

    pub fn clipboard_options(&self) -> io::Result<ClipboardOptions> {
        let scope = self.scope()?;
        Ok(ClipboardMode::new(self.clipboard, self.long_text)
            .with_images(self.images)
            .with_files(self.files.clone())
            .require_approval(scope))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                Fault::ConfigRead.error();
                return Err(e);
            }
        };
        let config: Self = toml::from_str(&raw)
            .map_err(|error| Fault::ConfigParse.mapped("config.toml 格式或字段错误", error))?;
        config
            .validate()
            .inspect_err(|_| Fault::ConfigInvalid.error())?;
        Ok(config)
    }

    pub fn load_default() -> io::Result<Self> {
        Self::load(&config_path()?)
    }

    /// Creates a new configuration file under the config write lock and refuses to overwrite an existing one.
    pub fn create(&self, path: &Path) -> io::Result<()> {
        self.validate()
            .inspect_err(|_| Fault::ConfigInvalid.error())?;
        let data = toml::to_string(self).map_err(io::Error::other)?;
        let _lock = ConfigLock::acquire(path)?;
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(path).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Fault::ConfigCreate.mapped(format!("配置文件已存在，未覆盖：{}", path.display()), e)
            } else {
                Fault::ConfigCreate.error();
                e
            }
        })?;
        if let Err(error) = file
            .write_all(data.as_bytes())
            .and_then(|_| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(())
    }

    /// Validates and atomically writes the configuration file under the config write lock,
    /// replacing any existing one.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.validate()
            .inspect_err(|_| Fault::ConfigInvalid.error())?;
        let lock = ConfigLock::acquire(path)?;
        lock.save(self)
    }
}
