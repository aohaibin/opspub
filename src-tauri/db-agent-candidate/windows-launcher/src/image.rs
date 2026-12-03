use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::{invalid, win32, HELPER_FILENAME};

pub(crate) fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(invalid("embedded NUL"));
    }
    units.push(0);
    Ok(units)
}

pub(crate) struct Directory {
    pub path: PathBuf,
    _handles: Vec<File>,
}

impl Directory {
    pub fn lock(path: &Path) -> io::Result<Self> {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(invalid("expected a local absolute path"));
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            return Err(invalid("expected a local drive"));
        };
        if components.next() != Some(Component::RootDir) {
            return Err(invalid("expected a drive root"));
        }
        let drive_root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
        // DRIVE_FIXED。拒绝网络映射盘和设备路径，只处理本地目录。
        if unsafe { GetDriveTypeW(drive_root.as_ptr()) } != 3 {
            return Err(invalid("expected a fixed drive"));
        }

        let mut current = PathBuf::from(format!(r"\\?\{}:\", char::from(drive)));
        let mut handles = Vec::new();
        for component in components {
            let Component::Normal(name) = component else {
                return Err(invalid("unexpected path component"));
            };
            let name = name
                .to_str()
                .ok_or_else(|| invalid("invalid path Unicode"))?;
            if name.ends_with(['.', ' '])
                || name
                    .chars()
                    .any(|c| c.is_control() || ":<>\"|?*".contains(c))
            {
                return Err(invalid("invalid directory name"));
            }
            current.push(name);
            // 逐层拒绝重解析点，并持有禁止删除共享的目录句柄直至启动核验完成。
            handles.push(open_entry(&current, true)?);
        }
        if handles.is_empty() {
            return Err(invalid("drive root is not a helper or working directory"));
        }
        Ok(Self {
            path: current,
            _handles: handles,
        })
    }

    pub fn helper(&self, expected_sha256: [u8; 32]) -> io::Result<File> {
        let file = open_entry(&self.path.join(HELPER_FILENAME), false)?;
        file_identity(&file)?;
        let mut digest = Sha256::new();
        let mut reader = &file;
        let mut bytes = [0; 16 * 1024];
        loop {
            let length = reader.read(&mut bytes)?;
            if length == 0 {
                break;
            }
            digest.update(&bytes[..length]);
        }
        if <[u8; 32]>::from(digest.finalize()) != expected_sha256 {
            return Err(invalid("helper SHA-256 mismatch"));
        }
        Ok(file)
    }
}

pub(crate) fn verify_loaded_image(file: &File, path: &[u16]) -> io::Result<()> {
    let path = PathBuf::from(OsString::from_wide(path));
    let parent = path
        .parent()
        .ok_or_else(|| invalid("image has no directory"))?;
    let directory = Directory::lock(parent)?;
    let image_name = path
        .file_name()
        .ok_or_else(|| invalid("image has no filename"))?;
    if !image_name.eq_ignore_ascii_case(HELPER_FILENAME)
        || file_identity(file)?
            != file_identity(&open_entry(&directory.path.join(image_name), false)?)?
    {
        return Err(invalid("suspended process image mismatch"));
    }
    Ok(())
}

fn open_entry(path: &Path, directory: bool) -> io::Result<File> {
    let share = FILE_SHARE_READ | if directory { FILE_SHARE_WRITE } else { 0 };
    let file = OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let info = file.metadata()?;
    if info.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0
        || (directory && !info.is_dir())
        || (!directory && !info.is_file())
    {
        return Err(invalid(
            "expected a local file or directory without reparse points",
        ));
    }
    Ok(file)
}

fn file_identity(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 真实文件句柄与已分配的输出结构在调用期间有效。
    win32(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) },
        "GetFileInformationByHandle",
    )?;
    if info.nNumberOfLinks != 1 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
        return Err(invalid("expected a single-link helper file"));
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}
