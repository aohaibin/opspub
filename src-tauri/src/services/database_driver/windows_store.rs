use super::{single_link_identity, windows_impl, DriverError};
use std::{
    fs::{self, File},
    io::{self, Write},
    mem::{offset_of, size_of},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use windows::{
    Wdk::Storage::FileSystem::{
        FileRenameInformation, NtSetInformationFile, FILE_RENAME_INFORMATION,
    },
    Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE},
        Storage::FileSystem::{
            FileDispositionInfo, GetVolumeInformationByHandleW, SetFileInformationByHandle, DELETE,
            FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

pub(in crate::services) struct StoreDirectory {
    // 保留根目录及父目录的句柄，禁止重命名和删除目录。
    _ancestors: Vec<File>,
    directory: File,
    path: PathBuf,
}

impl StoreDirectory {
    pub(in crate::services) fn pin_existing(path: &Path) -> Result<Self, DriverError> {
        let (directory, ancestors) = windows_impl::open_hierarchy(path, true)?;
        require_ntfs(&directory)?;
        let path = windows_impl::path_from_handle(&directory)?;
        Ok(Self { _ancestors: ancestors, directory, path })
    }

    pub(in crate::services) fn write_new(&self, name: &str, contents: &[u8]) -> Result<(), DriverError> {
        // The selected hierarchy is pinned without write/delete sharing. Use its volume GUID
        // path, then create the leaf exclusively so the kernel refuses existing files and links.
        let _root = self.lock_for_child_access()?;
        let file = fs::OpenOptions::new()
            .write(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .create_new(true)
            .open(self.path.join(name))?;
        let mut created = StagedFile { directory: self, file, keep: false };
        created.file.write_all(contents)?;
        created.file.sync_all()?;
        created.keep();
        Ok(())
    }

    pub(in crate::services) fn publish_minio_download<T, E>(
        &self,
        name: &str,
        write: impl FnOnce(&mut File) -> Result<T, E>,
    ) -> Result<Result<T, E>, DriverError> {
        let mut staged = self.stage()?;
        let result = match write(&mut staged.file) {
            Ok(result) => result,
            Err(error) => return Ok(Err(error)),
        };
        // 暂存文件已在目标目录内。NT 同目录重命名使用叶文件名和空 RootDirectory。
        staged.rename_with_root(name, false, HANDLE::default())?;
        staged.keep();
        Ok(Ok(result))
    }

    pub(in super::super) fn open(
        app_data: &Path,
        name: &str,
        create: bool,
    ) -> Result<Option<Self>, DriverError> {
        let (app_directory, mut pins) = windows_impl::open_hierarchy(app_data, true)?;
        let app_path = windows_impl::path_from_handle(&app_directory)?;
        if create {
            require_ntfs(&app_directory)?;
        }
        let path = app_path.join(name);
        if create {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        // NTFS 原子重命名需要重新打开目标父目录并取得添加子项权限。
        let directory = match windows_impl::open_entry(&path, true, true) {
            Ok(directory) => directory,
            Err(DriverError::PackageMissing) if !create => return Ok(None),
            Err(error) => return Err(error),
        };
        // 后续只从句柄取得的卷 GUID 路径打开直接子项，避开盘符重新映射。
        let path = windows_impl::path_from_handle(&directory)?;
        pins.push(app_directory);
        Ok(Some(Self {
            _ancestors: pins,
            directory,
            path,
        }))
    }

    pub(in super::super) fn open_file(&self, name: &str) -> Result<File, DriverError> {
        let _root = self.lock_for_child_access()?;
        let file = windows_impl::open_entry(&self.path.join(name), false, false)?;
        single_link_identity(&file)?;
        Ok(file)
    }

    pub(in super::super) fn stage(&self) -> Result<StagedFile<'_>, DriverError> {
        // 打开子项时锁住已锚定的根，防止它被原地改为 reparse point。
        let _root = self.lock_for_child_access()?;
        let path = self.path.join(format!(".staging-{}", Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .write(true)
            .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .create_new(true)
            .open(path)?;
        Ok(StagedFile {
            directory: self,
            file,
            keep: false,
        })
    }

    fn lock_for_child_access(&self) -> Result<File, DriverError> {
        let directory = windows_impl::open_entry(&self.path, true, false)?;
        if windows_impl::file_identity(&directory)?.0
            != windows_impl::file_identity(&self.directory)?.0
        {
            return Err(DriverError::InvalidPath);
        }
        Ok(directory)
    }
}

fn require_ntfs(file: &File) -> Result<(), DriverError> {
    let mut name = [0u16; 16];
    // SAFETY: 句柄及输出缓冲区在调用期间有效。
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(file.as_raw_handle()),
            None,
            None,
            None,
            None,
            Some(&mut name),
        )
    }
    .map_err(|_| DriverError::StorageUnsupported)?;
    if name[..5] != [b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0] {
        return Err(DriverError::StorageUnsupported);
    }
    Ok(())
}

pub(in super::super) struct StagedFile<'a> {
    directory: &'a StoreDirectory,
    pub file: File,
    keep: bool,
}

impl StagedFile<'_> {
    pub(in super::super) fn rename(&self, name: &str, replace: bool) -> Result<(), DriverError> {
        self.rename_with_root(name, replace, HANDLE(self.directory.directory.as_raw_handle()))
    }

    fn rename_with_root(&self, name: &str, replace: bool, root: HANDLE) -> Result<(), DriverError> {
        self.file.sync_all()?;
        single_link_identity(&self.file)?;
        let name: Vec<_> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(Some(0))
            .collect();
        // 使用叶文件名提交，避免重命名重新解析存储根。
        // 结构体数组保证可变长 UTF-16 文件名缓冲区的对齐。
        let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
        let name_bytes = name.len() * size_of::<u16>();
        let allocation = (name_offset + name_bytes).max(size_of::<FILE_RENAME_INFORMATION>());
        let mut info = vec![
            FILE_RENAME_INFORMATION::default();
            allocation.div_ceil(size_of::<FILE_RENAME_INFORMATION>())
        ];
        info[0].Anonymous.ReplaceIfExists = replace;
        info[0].RootDirectory = root;
        info[0].FileNameLength = (name_bytes - size_of::<u16>()) as u32;
        // SAFETY: 数组起始地址对齐，可变字段尺寸在分配范围内，文件句柄在调用期间有效。
        unsafe {
            let buffer = info.as_mut_ptr().cast::<u8>();
            buffer
                .add(name_offset)
                .cast::<u16>()
                .copy_from_nonoverlapping(name.as_ptr(), name.len());
            NtSetInformationFile(
                HANDLE(self.file.as_raw_handle()),
                &mut IO_STATUS_BLOCK::default(),
                buffer.cast(),
                allocation as u32,
                FileRenameInformation,
            )
        }
        .ok()
        .map_err(|_| DriverError::FileOperation)
    }

    pub(in super::super) fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: Windows 只读取固定尺寸的删除标记。按句柄删除保证不会清理后来同名的文件。
        let result = unsafe {
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if result.is_err() {
            log::warn!("驱动包暂存清理失败 result=DRIVER_FILE_OPERATION");
        }
    }
}
