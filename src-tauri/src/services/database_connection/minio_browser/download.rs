use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use md5::{Digest, Md5};
use reqwest::header::{HeaderMap, CONTENT_LENGTH, ETAG};
use sha2::Sha256;

use super::{invalid, unavailable, MinioDownloadResult, MAX_DOWNLOAD_BYTES};
use crate::error::AppError;

pub struct MinioDownloadTarget {
    name: String,
    #[cfg(windows)]
    directory: crate::services::database_driver::PinnedNtfsDirectory,
    #[cfg(unix)]
    directory: rustix::fd::OwnedFd,
}

pub(super) struct DownloadExpectation {
    length: u64,
    etag: Option<String>,
    md5: Option<String>,
    sha256: Option<[u8; 32]>,
}

impl DownloadExpectation {
    pub(super) fn from_head(headers: &HeaderMap) -> Result<Self, AppError> {
        let length = content_length(headers)?.ok_or_else(integrity_error)?;
        if length > MAX_DOWNLOAD_BYTES {
            return Err(download_limit());
        }
        let etag = headers
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .filter(|value| strong_etag(value).is_some());
        // multipart、弱 ETag 和服务端加密的 ETag 不表示整个对象的 MD5。
        let md5 = etag
            .and_then(strong_etag)
            .filter(|value| {
                !encrypted(headers)
                    && value.len() == 32
                    && value.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .map(str::to_ascii_lowercase);
        Ok(Self {
            length,
            etag: etag.map(str::to_owned),
            md5,
            sha256: checksum_sha256(headers)?,
        })
    }

    pub(super) fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    pub(super) fn check_get(mut self, headers: &HeaderMap) -> Result<Self, AppError> {
        if let Some(length) = content_length(headers)? {
            if length > MAX_DOWNLOAD_BYTES {
                return Err(download_limit());
            }
            if length != self.length {
                return Err(integrity_error());
            }
        }
        if let Some(expected) = self.etag() {
            if headers.get(ETAG).and_then(|value| value.to_str().ok()) != Some(expected) {
                return Err(integrity_error());
            }
        }
        if encrypted(headers) {
            self.md5 = None;
        }
        if let Some(checksum) = checksum_sha256(headers)? {
            if self.sha256.is_some_and(|expected| expected != checksum) {
                return Err(integrity_error());
            }
            self.sha256 = Some(checksum);
        }
        Ok(self)
    }

    pub(super) fn verify_body(
        &self,
        source: impl Read,
        mut target: impl Write,
    ) -> Result<u64, AppError> {
        let mut source = source.take(self.length + 1);
        let mut md5 = self.md5.as_ref().map(|_| Md5::new());
        let mut sha256 = self.sha256.map(|_| Sha256::new());
        let mut bytes = 0;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = source.read(&mut buffer).map_err(|_| integrity_error())?;
            if count == 0 {
                break;
            }
            bytes += count as u64;
            if bytes > MAX_DOWNLOAD_BYTES {
                return Err(download_limit());
            }
            if bytes > self.length {
                return Err(integrity_error());
            }
            let chunk = &buffer[..count];
            target
                .write_all(chunk)
                .map_err(|_| unavailable("写入 MinIO 下载文件失败"))?;
            if let Some(hash) = &mut md5 {
                hash.update(chunk);
            }
            if let Some(hash) = &mut sha256 {
                hash.update(chunk);
            }
        }
        if bytes != self.length
            || md5
                .zip(self.md5.as_deref())
                .is_some_and(|(hash, expected)| super::hex(&hash.finalize()) != expected)
            || sha256
                .zip(self.sha256)
                .is_some_and(|(hash, expected)| <[u8; 32]>::from(hash.finalize()) != expected)
        {
            return Err(integrity_error());
        }
        Ok(bytes)
    }
}

fn content_length(headers: &HeaderMap) -> Result<Option<u64>, AppError> {
    headers
        .get(CONTENT_LENGTH)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(integrity_error)
        })
        .transpose()
}

fn strong_etag(value: &str) -> Option<&str> {
    let value = value.strip_prefix('"')?.strip_suffix('"')?;
    (!value.is_empty()
        && value
            .bytes()
            .all(|b| b == b'!' || (b'#'..=b'~').contains(&b)))
    .then_some(value)
}

fn encrypted(headers: &HeaderMap) -> bool {
    headers.contains_key("x-amz-server-side-encryption")
        || headers.contains_key("x-amz-server-side-encryption-customer-algorithm")
}

fn checksum_sha256(headers: &HeaderMap) -> Result<Option<[u8; 32]>, AppError> {
    if headers
        .get("x-amz-checksum-type")
        .is_some_and(|kind| kind != "FULL_OBJECT")
    {
        return Ok(None);
    }
    let Some(value) = headers.get("x-amz-checksum-sha256") else {
        return Ok(None);
    };
    // 部分 S3 兼容实现用后缀标明复合校验和。
    if value.as_bytes().contains(&b'-') {
        return Ok(None);
    }
    let checksum: [u8; 32] = STANDARD
        .decode(value.as_bytes())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(integrity_error)?;
    Ok(Some(checksum))
}

pub(super) fn integrity_error() -> AppError {
    unavailable("MinIO 对象完整性校验失败，请刷新对象后重试")
}

impl MinioDownloadTarget {
    pub fn bind(path: &Path) -> Result<Self, AppError> {
        let invalid_path = || invalid("请选择新建的本地下载文件");
        let text = path.to_str().ok_or_else(invalid_path)?;
        let parent = path.parent().ok_or_else(invalid_path)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid_path)?;
        let separators = ['/', '\\'];
        if !path.is_absolute()
            || text.ends_with(separators)
            || text
                .split(separators)
                .any(|part| matches!(part, "." | ".."))
            || name.ends_with(['.', ' '])
            || name
                .chars()
                .any(|ch| ch.is_control() || ":<>\"|?*\\".contains(ch))
        {
            return Err(invalid_path());
        }
        #[cfg(windows)]
        let directory = crate::services::database_driver::PinnedNtfsDirectory::pin_existing(parent)
            .map_err(|_| invalid("请选择本机 NTFS 上不含链接的下载目录"))?;
        #[cfg(unix)]
        let directory = crate::services::database_driver::pin_unix_directory(parent)
            .map_err(|_| invalid("请选择不含符号链接的本地下载目录"))?;
        Ok(Self {
            name: name.into(),
            directory,
        })
    }

    pub(super) fn write(
        &self,
        source: impl Read,
        expected: DownloadExpectation,
    ) -> Result<MinioDownloadResult, AppError> {
        let write = |file: &mut File| {
            Ok(MinioDownloadResult {
                bytes_written: expected.verify_body(source, file)?,
            })
        };
        #[cfg(windows)]
        return self
            .directory
            .publish_minio_download(&self.name, write)
            .map_err(|_| cannot_publish())?;
        #[cfg(unix)]
        return self.publish(write);
    }

    #[cfg(unix)]
    fn publish(
        &self,
        write: impl FnOnce(&mut File) -> Result<MinioDownloadResult, AppError>,
    ) -> Result<MinioDownloadResult, AppError> {
        use rustix::fs::{linkat, mkdirat, openat, unlinkat, AtFlags, Mode, OFlags};

        let staging_name = format!(".minio-download-{}", uuid::Uuid::new_v4());
        mkdirat(&self.directory, staging_name.as_str(), Mode::RWXU)
            .map_err(|_| cannot_publish())?;
        let result = (|| {
            let staging = openat(
                &self.directory,
                staging_name.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| cannot_publish())?;
            let mut file = File::from(
                openat(
                    &staging,
                    "object",
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR,
                )
                .map_err(|_| cannot_publish())?,
            );
            let result = write(&mut file).and_then(|result| {
                file.sync_all().map_err(|_| cannot_publish())?;
                // 两个目录都已打开，linkat 对普通文件的发布不会覆盖现有同名项。
                linkat(
                    &staging,
                    "object",
                    &self.directory,
                    self.name.as_str(),
                    AtFlags::empty(),
                )
                .map_err(|_| cannot_publish())?;
                Ok(result)
            });
            let _ = unlinkat(&staging, "object", AtFlags::empty());
            result
        })();
        let _ = unlinkat(&self.directory, staging_name.as_str(), AtFlags::REMOVEDIR);
        result
    }
}

fn cannot_publish() -> AppError {
    invalid("下载目标已存在或无法安全创建，请选择新的文件名")
}

fn download_limit() -> AppError {
    unavailable("对象超过 128 MiB 的受控下载上限")
}
