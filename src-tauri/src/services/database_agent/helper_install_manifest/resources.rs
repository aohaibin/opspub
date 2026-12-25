//! 逐级打开资源根和固定子目录。清单中的路径只参与比较，绝不参与文件系统寻址。
use std::{
    fs::File,
    io,
    path::{Component, Path},
};

use super::invalid;

const AGENT_DIR: &str = "db-agent";
const MANIFEST: &str = "helper-install-manifest.json";
#[cfg(windows)]
const IMAGE: &str = "opspub-db-agent.exe";
#[cfg(not(windows))]
const IMAGE: &str = "opspub-db-agent";

pub(super) fn relative_path() -> String {
    format!("{AGENT_DIR}/{IMAGE}")
}

pub(super) struct Resources {
    #[cfg(unix)]
    directory: rustix::fd::OwnedFd,
    #[cfg(windows)]
    directory: std::path::PathBuf,
    #[cfg(windows)]
    _locks: Vec<File>,
}

impl Resources {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        if !root.is_absolute() || root.file_name().is_none() {
            return Err(invalid("invalid bundle root"));
        }
        Self::pin(&root.join(AGENT_DIR))
    }

    pub(super) fn manifest(&self) -> io::Result<File> {
        self.open_file(MANIFEST)
    }

    pub(super) fn image(&self) -> io::Result<File> {
        self.open_file(IMAGE)
    }
}

#[cfg(unix)]
impl Resources {
    fn pin(path: &Path) -> io::Result<Self> {
        use rustix::fs::{open, openat, Mode, OFlags};
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(invalid("invalid bundle root"));
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory = open("/", flags, Mode::empty())?;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(invalid("invalid bundle component"));
            };
            directory = openat(&directory, name, flags, Mode::empty())?;
        }
        Ok(Self { directory })
    }

    fn open_file(&self, name: &str) -> io::Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        use std::os::unix::fs::MetadataExt;
        // 即使目录项变为 FIFO 也不能阻塞验证。文件类型、链接数和摘要均针对同一打开对象。
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = File::from(openat(&self.directory, name, flags, Mode::empty())?);
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(invalid("expected single-link bundle file"));
        }
        Ok(file)
    }
}

#[cfg(windows)]
mod windows_resources {
    use super::*;
    use std::{
        fs::OpenOptions,
        os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{PathBuf, Prefix},
    };
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetDriveTypeW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
                FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            },
        },
    };

    impl Resources {
        pub(super) fn pin(path: &Path) -> io::Result<Self> {
            let mut components = path.components();
            let Some(Component::Prefix(prefix)) = components.next() else {
                return Err(invalid("expected local bundle root"));
            };
            let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
                return Err(invalid("expected local drive"));
            };
            let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
            // SAFETY: root 在调用期间持有以 NUL 结尾的 UTF-16 盘符路径。
            if components.next() != Some(Component::RootDir)
                || unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3
            {
                return Err(invalid("expected fixed local drive"));
            }

            // 逐层禁止写入和删除共享，持有整条路径的句柄直到两份内容均核验完毕。
            let mut directory = PathBuf::from(format!(r"\\?\{}:\", char::from(drive)));
            let mut locks = Vec::new();
            for component in components {
                let Component::Normal(name) = component else {
                    return Err(invalid("invalid bundle component"));
                };
                let name = name
                    .to_str()
                    .ok_or_else(|| invalid("invalid directory name"))?;
                if name.ends_with(['.', ' '])
                    || name
                        .chars()
                        .any(|c| c.is_control() || ":<>\"|?*/\\".contains(c))
                {
                    return Err(invalid("invalid directory name"));
                }
                directory.push(name);
                locks.push(open_entry(&directory, true)?);
            }
            Ok(Self {
                directory,
                _locks: locks,
            })
        }

        pub(super) fn open_file(&self, name: &str) -> io::Result<File> {
            let file = open_entry(&self.directory.join(name), false)?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: file 持有有效句柄，info 是独占的输出缓冲区。
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .map_err(|_| invalid("cannot check bundle file identity"))?;
            if info.nNumberOfLinks != 1 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
                return Err(invalid("expected single-link bundle file"));
            }
            Ok(file)
        }
    }

    fn open_entry(path: &Path, is_dir: bool) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0) != 0
            || !(if is_dir {
                meta.is_dir()
            } else {
                meta.is_file()
            })
        {
            return Err(invalid("unexpected bundle entry"));
        }
        Ok(file)
    }
}
