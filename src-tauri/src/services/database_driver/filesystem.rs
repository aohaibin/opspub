use super::DriverError;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(PartialEq, Eq)]
pub(super) struct FileIdentity(u64, u64);

#[cfg(unix)]
pub(super) fn single_link_identity(file: &File) -> Result<FileIdentity, DriverError> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    if meta.nlink() != 1 || meta.ino() == 0 {
        return Err(DriverError::InvalidPath);
    }
    Ok(FileIdentity(meta.dev(), meta.ino()))
}

#[cfg(unix)]
pub(super) fn normalized_directory(path: &Path) -> Result<PathBuf, DriverError> {
    Ok(fs::canonicalize(path)?)
}

pub(super) fn open_source(path: &Path) -> Result<(File, PathBuf), DriverError> {
    let text = path.to_str().ok_or(DriverError::InvalidPath)?;
    let separators: &[_] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    if !path.is_absolute()
        || text.ends_with(separators)
        || text
            .split(separators)
            .any(|part| matches!(part, "." | ".."))
    {
        return Err(DriverError::InvalidPath);
    }
    let file = open_regular(path)?;
    #[cfg(unix)]
    let normalized = path.components().collect();
    #[cfg(windows)]
    let normalized = windows_impl::path_from_handle(&file)?;
    Ok((file, normalized))
}

pub(super) fn inside(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    return path.components().count() >= root.components().count()
        && path
            .components()
            .zip(root.components())
            .all(|(left, right)| {
                left.as_os_str().to_string_lossy().to_lowercase()
                    == right.as_os_str().to_string_lossy().to_lowercase()
            });
    #[cfg(unix)]
    return path.starts_with(root);
}

#[cfg(unix)]
pub(super) fn open_regular(path: &Path) -> Result<File, DriverError> {
    let directory = open_directory(path.parent().ok_or(DriverError::InvalidPath)?)?;
    let name = path.file_name().ok_or(DriverError::InvalidPath)?;
    open_at(&directory, name)
}

#[cfg(unix)]
fn open_at(directory: &rustix::fd::OwnedFd, name: &std::ffi::OsStr) -> Result<File, DriverError> {
    use rustix::fs::{statat, AtFlags, FileType};
    let info = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(unix_open_error)?;
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile {
        return Err(DriverError::InvalidPath);
    }
    // NONBLOCK 保证路径被并发替换为 FIFO 时，仍能到达文件类型检查。
    let fd = rustix::fs::openat(
        directory,
        name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(unix_open_error)?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(DriverError::InvalidPath);
    }
    Ok(file)
}

#[cfg(unix)]
pub(in crate::services) fn open_directory(path: &Path) -> Result<rustix::fd::OwnedFd, DriverError> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::path::Component;

    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(DriverError::InvalidPath);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open("/", flags, Mode::empty()).map_err(unix_open_error)?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(DriverError::InvalidPath);
        };
        directory = openat(&directory, name, flags, Mode::empty()).map_err(unix_open_error)?;
    }
    Ok(directory)
}

#[cfg(unix)]
fn unix_open_error(error: rustix::io::Errno) -> DriverError {
    use rustix::io::Errno;
    match error {
        Errno::NOENT => DriverError::PackageMissing,
        Errno::LOOP | Errno::NOTDIR | Errno::NXIO => DriverError::InvalidPath,
        _ => DriverError::FileOperation,
    }
}

#[cfg(windows)]
#[path = "windows_store.rs"]
mod windows_store;
#[cfg(windows)]
pub(in crate::services) use windows_store::StoreDirectory;

#[cfg(windows)]
pub(super) use windows_impl::{normalized_directory, single_link_identity};

#[cfg(windows)]
use windows_impl::open_regular;

#[cfg(unix)]
pub(super) struct StoreDirectory(rustix::fd::OwnedFd);

#[cfg(unix)]
impl StoreDirectory {
    pub fn open(app_data: &Path, name: &str, create: bool) -> Result<Option<Self>, DriverError> {
        if create {
            return Err(DriverError::StorageUnsupported);
        }
        let path = normalized_directory(app_data)?.join(name);
        match open_directory(&path) {
            Ok(directory) => Ok(Some(Self(directory))),
            Err(DriverError::PackageMissing) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn open_file(&self, name: &str) -> Result<File, DriverError> {
        let file = open_at(&self.0, name.as_ref())?;
        single_link_identity(&file)?;
        Ok(file)
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::{
        ffi::OsString,
        fs::Metadata,
        io,
        os::windows::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{Component, Prefix},
    };
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetDriveTypeW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
                BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT,
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
                FILE_SHARE_WRITE, VOLUME_NAME_GUID,
            },
        },
    };

    fn unsafe_attributes(meta: &Metadata) -> bool {
        meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0) != 0
    }

    pub(super) fn open_regular(path: &Path) -> Result<File, DriverError> {
        let (file, _parents) = open_hierarchy(path, false)?;
        Ok(file)
    }

    pub(in super::super) fn normalized_directory(path: &Path) -> Result<PathBuf, DriverError> {
        let (file, _parents) = open_hierarchy(path, true)?;
        path_from_handle(&file)
    }

    pub(super) fn open_hierarchy(
        path: &Path,
        leaf_directory: bool,
    ) -> Result<(File, Vec<File>), DriverError> {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(DriverError::InvalidPath);
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            return Err(DriverError::InvalidPath);
        };
        if components.next() != Some(Component::RootDir) {
            return Err(DriverError::InvalidPath);
        }
        let drive_root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
        // SAFETY: 传入包含盘符且以 NUL 结尾的 UTF-16 根路径。
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(drive_root.as_ptr())) };
        // 仅允许可移动盘、本地盘、光盘及 RAM 盘，排除网络映射盘与未知设备。
        if !matches!(drive_type, 2 | 3 | 5 | 6) {
            return Err(DriverError::InvalidPath);
        }
        // 用 verbatim 路径逐级打开，避免 Win32 把文件名重解释为设备名。
        let mut current = PathBuf::from(format!(r"\\?\{}:\", char::from(drive)));
        let mut components = components.peekable();
        let mut ancestors = Vec::new();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(DriverError::InvalidPath);
            };
            let name_str = name.to_str().ok_or(DriverError::InvalidPath)?;
            if name_str.ends_with(['.', ' '])
                || name_str
                    .chars()
                    .any(|c| c.is_control() || ":<>\"|?*".contains(c))
            {
                return Err(DriverError::InvalidPath);
            }
            current.push(name);
            let has_child = components.peek().is_some();
            let file = open_entry(&current, has_child || leaf_directory, false)?;
            if !has_child {
                return Ok((file, ancestors));
            }
            ancestors.push(file);
        }
        Err(DriverError::InvalidPath)
    }

    pub(super) fn open_entry(
        path: &Path,
        directory: bool,
        share_write: bool,
    ) -> Result<File, DriverError> {
        let flags = FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0;
        let share = FILE_SHARE_READ.0 | if share_write { FILE_SHARE_WRITE.0 } else { 0 };
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .custom_flags(flags)
            .open(path)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => DriverError::PackageMissing,
                io::ErrorKind::NotADirectory => DriverError::InvalidPath,
                _ => DriverError::FileOperation,
            })?;
        let meta = file.metadata()?;
        if unsafe_attributes(&meta)
            || !(if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            })
        {
            return Err(DriverError::InvalidPath);
        }
        Ok(file)
    }

    pub(in super::super) fn single_link_identity(file: &File) -> Result<FileIdentity, DriverError> {
        let (identity, links) = file_identity(file)?;
        if links != 1 {
            return Err(DriverError::InvalidPath);
        }
        Ok(identity)
    }

    pub(super) fn file_identity(file: &File) -> Result<(FileIdentity, u32), DriverError> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: 文件句柄和输出结构在调用期间有效。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| DriverError::FileOperation)?;
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if index == 0 {
            return Err(DriverError::InvalidPath);
        }
        Ok((
            FileIdentity(u64::from(info.dwVolumeSerialNumber), index),
            info.nNumberOfLinks,
        ))
    }

    pub(super) fn path_from_handle(file: &File) -> Result<PathBuf, DriverError> {
        let mut buffer = vec![0u16; 32768];
        // SAFETY: 文件句柄在调用期间有效，Windows 只能写入传给它的缓冲区。
        let length = unsafe {
            GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buffer, VOLUME_NAME_GUID)
        } as usize;
        if length == 0 || length >= buffer.len() {
            return Err(DriverError::FileOperation);
        }
        Ok(OsString::from_wide(&buffer[..length]).into())
    }
}
