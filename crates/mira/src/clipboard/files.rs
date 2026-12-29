//! Files are capabilities scoped to one user-selected, trusted directory.
//! Clipboard paths and peer-provided display names are untrusted.
use same_file::Handle;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(crate) use crate::clipboard_data::{MAX_FILE, kind};
const PREFIX: &str = "Mira-";
const MAX_INBOX: usize = 32;

pub(crate) fn path_hash(path: &Path) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"Mira file selection\0")
        .chain_update(path.as_os_str().as_encoded_bytes())
        .finalize()
        .into()
}

#[derive(Clone)]
pub(crate) struct FileData {
    pub name: String,
    pub bytes: Zeroizing<Vec<u8>>,
}
impl FileData {
    pub fn digest(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"Mira file\0")
            .chain_update(&self.name)
            .chain_update([0])
            .chain_update(&*self.bytes)
            .finalize()
            .into()
    }
}

pub(super) fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotFound
            | io::ErrorKind::TimedOut
    ) || (cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)))
}

fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

#[derive(Clone)]
pub(super) struct Folder(PathBuf);

fn invalid() -> io::Error {
    io::Error::other("请为文件剪贴板指定已存在的本地专用目录（绝对路径，不能是链接或根目录）")
}

impl Folder {
    pub(super) fn new(root: PathBuf) -> io::Result<Self> {
        if !root.is_absolute()
            || root.parent().is_none()
            || root.to_str().is_none()
            || root
                .components()
                .any(|p| matches!(p, std::path::Component::ParentDir))
        {
            return Err(invalid());
        }
        #[cfg(windows)]
        if !matches!(root.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        {
            return Err(invalid());
        }
        let folder = Self(root);
        folder.check()?;
        Ok(folder)
    }
    fn check(&self) -> io::Result<()> {
        for dir in self.0.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let meta = dir.symlink_metadata().map_err(|_| invalid())?;
            if !meta.is_dir() || link(&meta) {
                return Err(invalid());
            }
        }
        Ok(())
    }
    pub(super) fn contains(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        let exact_match = parent == self.0.as_path();
        #[cfg(not(windows))]
        {
            exact_match
        }
        #[cfg(windows)]
        {
            if exact_match {
                return true;
            }
            if !path.is_absolute()
                || path.components().any(|p| {
                    matches!(
                        p,
                        std::path::Component::ParentDir | std::path::Component::CurDir
                    )
                })
                || !matches!(
                    path.components().next(),
                    Some(std::path::Component::Prefix(p))
                        if matches!(p.kind(), std::path::Prefix::Disk(_))
                )
            {
                return false;
            }
            if !parent.ancestors().all(|dir| {
                dir.symlink_metadata()
                    .is_ok_and(|meta| meta.is_dir() && !link(&meta))
            }) {
                return false;
            }
            same_file::is_same_file(parent, &self.0).unwrap_or(false)
        }
    }
    #[cfg(test)]
    pub(super) fn read(&self, path: &Path) -> Option<FileData> {
        self.try_read(path).ok().flatten()
    }

    // Ok(None) is permanent rejection. I/O failures and a file still being
    // written must not commit a new clipboard baseline on the first attempt.
    pub(super) fn try_read(&self, path: &Path) -> io::Result<Option<FileData>> {
        if !self.contains(path) {
            return Ok(None);
        }
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| kind(s).is_some())
        else {
            return Ok(None);
        };
        self.check()?;
        let source = self.0.join(name);
        let meta = source.symlink_metadata()?;
        if link(&meta) || !meta.is_file() || meta.len() > MAX_FILE as u64 {
            return Ok(None);
        }
        let file = open_regular(&source)?;
        let meta = file.metadata()?;
        if !meta.is_file() || link(&meta) || meta.len() > MAX_FILE as u64 {
            return Ok(None);
        }
        if meta.len() == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut bytes = Zeroizing::new(vec![0; meta.len() as usize]);
        (&file).read_exact(&mut bytes)?;
        let after = file.metadata()?;
        if after.len() != meta.len() || after.modified()? != meta.modified()? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(Some(FileData {
            name: name.to_owned(),
            bytes,
        }))
    }

    fn capacity(&self) -> io::Result<()> {
        self.check()?;
        let mut count = 0;
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(PREFIX)
                && entry.file_type()?.is_dir()
            {
                count += 1;
                if count >= MAX_INBOX {
                    return Err(io::Error::other(InboxFull));
                }
            }
        }
        Ok(())
    }
    pub(crate) fn preflight(&self) -> io::Result<()> {
        self.capacity()?;
        // Probe creation under the actual parent before requesting any bytes.
        tempfile::NamedTempFile::new_in(&self.0)?.close()
    }
    fn directory(&self) -> io::Result<EmptyDir> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        // Never let TempDir recursively remove a user-visible directory.
        Ok(EmptyDir(
            builder
                .prefix(PREFIX)
                .rand_bytes(16)
                .tempdir_in(&self.0)?
                .keep(),
        ))
    }
    pub(super) fn stage(&self, data: &FileData) -> io::Result<PendingFile> {
        if kind(&data.name).is_none() || !(1..=MAX_FILE).contains(&data.bytes.len()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.capacity()?;
        let dir = self.directory()?;
        let path = dir.0.join(&data.name);
        let mut tmp = tempfile::NamedTempFile::new_in(&dir.0)?;
        tmp.write_all(&data.bytes)?;
        tmp.as_file().sync_all()?;
        let identity = Handle::from_file(tmp.as_file().try_clone()?)?;
        tmp.persist_noclobber(&path).map_err(|e| e.error)?;
        let file = PendingFile {
            identity,
            dir: Some(dir),
            path,
            hash: data.digest(),
            size: data.bytes.len(),
        };
        file.verify()?;
        Ok(file)
    }
}

#[derive(Debug)]
pub(crate) struct InboxFull;
impl std::fmt::Display for InboxFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("请清理文件剪贴板接收目录")
    }
}
impl std::error::Error for InboxFull {}

struct EmptyDir(PathBuf);
impl EmptyDir {
    fn disarm(&mut self) {
        self.0.clear();
    }
}
impl Drop for EmptyDir {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir(&self.0);
        }
    }
}

pub(crate) struct PendingFile {
    identity: Handle,
    dir: Option<EmptyDir>,
    pub(super) path: PathBuf,
    pub(super) hash: [u8; 32],
    pub size: usize,
}

impl PendingFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn keep(&mut self) {
        if let Some(mut dir) = self.dir.take() {
            dir.disarm();
        }
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        let changed = || io::Error::other("暂存文件已变化");
        if self.dir.is_none()
            || link(&self.path.parent().ok_or_else(changed)?.symlink_metadata()?)
            || link(&self.path.symlink_metadata()?)
        {
            return Err(changed());
        }
        let mut file = open_regular(&self.path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || link(&meta)
            || meta.len() != self.size as u64
            || Handle::from_file(file.try_clone()?)? != self.identity
        {
            return Err(changed());
        }
        let mut bytes = Zeroizing::new(vec![0; self.size]);
        file.read_exact(&mut bytes)?;
        let data = FileData {
            name: self
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(changed)?
                .to_owned(),
            bytes,
        };
        if data.digest() != self.hash || file.metadata()?.len() != self.size as u64 {
            return Err(changed());
        }
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        // Only remove the exact file we published. If the user edited, replaced
        // it, or added another file, keep every file and leave the directory.
        if self.dir.is_some() && self.verify().is_ok() {
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn open_regular(source: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    options.open(source)
}

#[cfg(test)]
mod tests;
