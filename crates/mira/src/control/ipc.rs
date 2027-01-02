use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
fn socket_dir(dir: &Path) -> PathBuf {
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        && std::env::home_dir().is_some_and(|home| dir == home.join(".mira"))
    {
        runtime.join("mira")
    } else {
        dir.to_path_buf()
    }
}

pub(super) fn endpoint(dir: &Path) -> io::Result<Name<'static>> {
    #[cfg(windows)]
    {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let mut name = String::from("mira-v1-");
        for byte in Sha256::digest(dir.as_os_str().as_encoded_bytes()) {
            write!(name, "{byte:02x}").expect("writing to a string cannot fail");
        }
        name.to_ns_name::<interprocess::local_socket::GenericNamespaced>()
    }
    #[cfg(unix)]
    {
        socket_dir(dir)
            .join("control.sock")
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
    }
}

pub(super) fn token_path(dir: &Path) -> PathBuf {
    dir.join("control.token")
}

pub(super) fn create_token(dir: &Path) -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("系统随机数不可用"))?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = token_path(dir);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    if let Err(error) = file
        .write_all(token.as_bytes())
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(token)
}

pub(super) fn read_token(dir: &Path) -> io::Result<String> {
    let raw = fs::read_to_string(token_path(dir)).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::other("无法读取后台控制令牌")
        } else {
            error
        }
    })?;
    let token = raw.trim();
    if token.len() != 32
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(io::Error::other("后台控制令牌无效"));
    }
    Ok(token.to_owned())
}

pub(super) fn listen(dir: &Path) -> io::Result<LocalSocketListener> {
    let options = ListenerOptions::new().name(endpoint(dir)?);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        let owner_only = SecurityDescriptor::deserialize(widestring::u16cstr!("D:P(A;;GA;;;OW)"))?;
        options.security_descriptor(owner_only)
    };
    #[cfg(unix)]
    let options = {
        use interprocess::os::unix::local_socket::ListenerOptionsExt;
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let socket_dir = socket_dir(dir);
        if socket_dir.as_path() != dir {
            if let Some(parent) = socket_dir.parent() {
                fs::create_dir_all(parent)?;
            }
            if !socket_dir.exists() {
                let mut builder = fs::DirBuilder::new();
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(&socket_dir)?;
            }
        }
        let meta = fs::symlink_metadata(&socket_dir)?;
        if !meta.is_dir() || meta.permissions().mode() & 0o022 != 0 {
            return Err(io::Error::other("控制 socket 目录权限不安全"));
        }
        // Only the holder of daemon.lock may reclaim a stale socket.
        let path = socket_dir.join("control.sock");
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
            fs::remove_file(path)?;
        }
        options.mode(0o600)
    };
    options
        .nonblocking(interprocess::local_socket::ListenerNonblockingMode::Both)
        .create_sync()
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    WaitingCredentials,
    Searching,
    Connecting,
    Connected,
    Retry,
    Stopping,
    Stopped,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncActivityKind {
    TextSent,
    TextReceived,
    ImageSent,
    ImageReceived,
    FileSent,
    FileReceived,
    InboxFull,
    Unsupported,
    Failed,
}

/// Desensitized sync event metadata safe to cross the local IPC boundary.
/// Never carries clipboard text, filenames, device addresses, or peer-supplied strings.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct SyncActivity {
    pub seq: u64,
    pub kind: SyncActivityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
    pub unix_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Status {
    pub pid: Option<u32>,
    pub state: Phase,
    #[serde(default)]
    pub connected_devices: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<crate::Device>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sharing_pending: bool,
    pub clipboard: bool,
    #[serde(default)]
    pub long_text: bool,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub files: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activities: Vec<SyncActivity>,
}

impl Status {
    pub fn stopped() -> Self {
        Self {
            pid: None,
            state: Phase::Stopped,
            connected_devices: 0,
            devices: Vec::new(),
            sharing_pending: false,
            clipboard: false,
            long_text: false,
            images: false,
            files: false,
            activities: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ControlRequest {
    pub(super) command: String,
    pub(super) token: String,
}

// A connection carries one short JSON line in each direction. Windows pipes
// lack read timeouts, so bound both length and elapsed time explicitly.
pub(super) fn read_line<const LIMIT: usize>(stream: &mut Stream) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut buf = [0; LIMIT];
    let mut n = 0;
    while n < buf.len() && Instant::now() < deadline {
        match stream.read(&mut buf[n..]) {
            // PIPE_NOWAIT can report zero bytes while the peer is still connected.
            Ok(0) if cfg!(windows) => thread::sleep(Duration::from_millis(10)),
            Ok(0) => break,
            Ok(count) => {
                n += count;
                if buf[n - 1] == b'\n' {
                    return Ok(buf[..n].to_vec());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || (cfg!(windows) && matches!(e.raw_os_error(), Some(231 | 232))) =>
            {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("后台控制消息无效或超时"))
}

pub(super) fn write_all_nonblocking(stream: &mut impl Write, data: &[u8]) -> io::Result<()> {
    write_all_with_timeout(stream, data, Duration::from_secs(1))
}

pub(super) fn write_all_with_timeout(
    stream: &mut impl Write,
    data: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    // On Windows PIPE_NOWAIT named pipes, a single write larger than the pipe's
    // available buffer returns 0 bytes instead of performing a partial write.
    const WINDOWS_CHUNK: usize = 512;
    let deadline = Instant::now() + timeout;
    let mut written = 0;
    while written < data.len() {
        let end = if cfg!(windows) {
            data.len().min(written + WINDOWS_CHUNK)
        } else {
            data.len()
        };
        match stream.write(&data[written..end]) {
            Ok(0) if cfg!(windows) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "后台控制消息写入超时",
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "后台控制连接已关闭",
                ));
            }
            Ok(count) => {
                written += count;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || (cfg!(windows) && matches!(e.raw_os_error(), Some(231 | 232))) =>
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "后台控制消息写入超时",
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
