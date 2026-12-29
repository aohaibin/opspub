mod filesystem;
#[cfg(windows)]
pub(super) use filesystem::StoreDirectory as PinnedNtfsDirectory;
#[cfg(unix)]
pub(super) use filesystem::open_directory as pin_unix_directory;
mod selection;

#[cfg(test)]
mod tests;

use crate::models::database_driver::{
    DriverFileSelection, DriverFileState, DriverImportRequest, DriverVersionInfo, DriverVersionKey,
    DriverVersionRequest,
};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::io::Write;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{self, Read},
    path::Path,
    sync::Mutex,
};
use uuid::Uuid;

const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_CATALOG_BYTES: u64 = 2 * 1024 * 1024;
const STORE_DIR: &str = "database-drivers";
const CATALOG_FILE: &str = "catalog.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DriverError {
    #[error("驱动标识、版本或 SHA-256 格式无效")]
    InvalidMetadata,
    #[error("请选择本机普通文件。路径不能包含链接、特殊文件、父目录跳转或应用内部文件")]
    InvalidPath,
    #[error("文件选择已失效，请重新选择导入文件")]
    FileSelectionRequired,
    #[error("此文件系统无法保护驱动包提交。本机 Windows NTFS 支持写入")]
    StorageUnsupported,
    #[error("请明确授权此操作")]
    AuthorizationRequired,
    #[error("请确认预期 SHA-256 是从可信发布渠道独立取得的")]
    TrustedDigestRequired,
    #[error("未找到该版本的驱动包文件")]
    PackageMissing,
    #[error("实际 SHA-256 与预期值不同")]
    DigestMismatch,
    #[error("此驱动标识和版本已登记了不同的 SHA-256")]
    VersionConflict,
    #[error("未登记该驱动版本")]
    VersionMissing,
    #[error("指定的驱动版本当前未激活")]
    VersionInactive,
    #[error("只能回滚到此驱动以前激活过的版本")]
    RollbackUnavailable,
    #[error("驱动包必须非空且不超过 512 MiB")]
    InvalidSize,
    #[error("驱动清单损坏或超出容量限制")]
    CatalogInvalid,
    #[error("驱动包文件操作失败")]
    FileOperation,
    #[error("驱动包管理器正忙，请重试")]
    Busy,
}

impl DriverError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidMetadata => "DRIVER_INVALID_METADATA",
            Self::InvalidPath => "DRIVER_INVALID_PATH",
            Self::FileSelectionRequired => "DRIVER_FILE_SELECTION_REQUIRED",
            Self::StorageUnsupported => "DRIVER_STORAGE_UNSUPPORTED",
            Self::AuthorizationRequired => "DRIVER_AUTHORIZATION_REQUIRED",
            Self::TrustedDigestRequired => "DRIVER_TRUSTED_DIGEST_REQUIRED",
            Self::PackageMissing => "DRIVER_PACKAGE_MISSING",
            Self::DigestMismatch => "DRIVER_DIGEST_MISMATCH",
            Self::VersionConflict => "DRIVER_VERSION_CONFLICT",
            Self::VersionMissing => "DRIVER_VERSION_MISSING",
            Self::VersionInactive => "DRIVER_VERSION_INACTIVE",
            Self::RollbackUnavailable => "DRIVER_ROLLBACK_UNAVAILABLE",
            Self::InvalidSize => "DRIVER_INVALID_SIZE",
            Self::CatalogInvalid => "DRIVER_CATALOG_INVALID",
            Self::FileOperation => "DRIVER_FILE_OPERATION",
            Self::Busy => "DRIVER_BUSY",
        }
    }
}

impl From<io::Error> for DriverError {
    fn from(_: io::Error) -> Self {
        Self::FileOperation
    }
}

impl DriverVersionKey {
    pub fn validated(&self) -> Result<Self, DriverError> {
        let valid_version = |byte: u8| byte.is_ascii_alphanumeric();
        if !valid_id(&self.driver_id)
            || !valid_label(&self.version, valid_version, b"._-+")
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(DriverError::InvalidMetadata);
        }
        Ok(Self {
            driver_id: self.driver_id.clone(),
            version: self.version.clone(),
            sha256: self.sha256.to_ascii_lowercase(),
        })
    }
}

fn valid_id(value: &str) -> bool {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    valid_label(value, alphanumeric, b"-_")
}

fn valid_label(value: &str, alphanumeric: impl Fn(u8) -> bool, punctuation: &[u8]) -> bool {
    value.len() <= 64
        && value.bytes().next().is_some_and(&alphanumeric)
        && value
            .bytes()
            .all(|byte| alphanumeric(byte) || punctuation.contains(&byte))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    package: DriverVersionKey,
    size_bytes: u64,
    authorized: bool,
    was_activated: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    versions: Vec<Registration>,
    active: BTreeMap<String, String>,
}

impl Catalog {
    fn validate(&self) -> Result<(), DriverError> {
        let mut versions = HashSet::new();
        let mut activated = HashSet::new();
        for entry in &self.versions {
            let key = entry
                .package
                .validated()
                .map_err(|_| DriverError::CatalogInvalid)?;
            let pair = (&entry.package.driver_id, &entry.package.version);
            if key.sha256 != entry.package.sha256
                || !entry.authorized
                || !(1..=MAX_PACKAGE_BYTES).contains(&entry.size_bytes)
                || !versions.insert(pair)
            {
                return Err(DriverError::CatalogInvalid);
            }
            if entry.was_activated {
                activated.insert(pair);
            }
        }
        if self.active.iter().any(|pair| !activated.contains(&pair)) {
            return Err(DriverError::CatalogInvalid);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn position(&self, key: &DriverVersionKey) -> Result<Option<usize>, DriverError> {
        let position = self.versions.iter().position(|entry| {
            entry.package.driver_id == key.driver_id && entry.package.version == key.version
        });
        if position.is_some_and(|index| self.versions[index].package.sha256 != key.sha256) {
            return Err(DriverError::VersionConflict);
        }
        Ok(position)
    }
}

/// 由宿主独立固定类型与包的对应关系。清单没有引擎字段，不能从清单或导入请求推导此配置。
pub(super) struct TrustedDriverPin {
    pub(super) engine: &'static str,
    pub(super) driver_id: &'static str,
    pub(super) version: &'static str,
    pub(super) sha256: &'static str,
}

#[derive(Default)]
pub struct DatabaseDriverService {
    // 桌面实例独占其应用数据目录。串行化清单的读改写，避免并发请求覆盖彼此。
    operation: Mutex<()>,
    selection: selection::Selection,
}

impl DatabaseDriverService {
    pub fn begin_selection(&self, window: &str) -> Result<Uuid, DriverError> {
        self.selection.begin(window)
    }

    pub fn finish_selection(
        &self,
        window: &str,
        ticket: Uuid,
        path: Option<&Path>,
        app_data: &Path,
    ) -> Result<Option<DriverFileSelection>, DriverError> {
        self.selection.finish(window, ticket, path, app_data)
    }

    pub fn clear_selection(&self, window: &str) -> Result<(), DriverError> {
        self.selection.clear(window, false)
    }

    pub fn change_window(&self, window: &str) -> Result<(), DriverError> {
        self.selection.clear(window, true)
    }

    pub fn lose_focus(&self, window: &str) -> Result<(), DriverError> {
        self.selection.lose_focus(window)
    }

    pub fn list(&self, app_data: &Path) -> Result<Vec<DriverVersionInfo>, DriverError> {
        let _guard = self.operation.try_lock().map_err(|_| DriverError::Busy)?;
        let Some(store) = Store::open(app_data, false)? else {
            return Ok(Vec::new());
        };
        let catalog = store.load()?;
        let mut versions: Vec<_> = catalog
            .versions
            .iter()
            .map(|entry| {
                let file_state = match store.open_package(&entry.package.sha256) {
                    Ok((_, size)) if size == entry.size_bytes => DriverFileState::Present,
                    Err(DriverError::PackageMissing) => DriverFileState::Missing,
                    Err(DriverError::FileOperation) => DriverFileState::Unreadable,
                    _ => DriverFileState::Invalid,
                };
                version_info(entry, &catalog, file_state)
            })
            .collect();
        versions.sort_by(|left, right| {
            (&left.package.driver_id, &left.package.version)
                .cmp(&(&right.package.driver_id, &right.package.version))
        });
        Ok(versions)
    }

    /// 只核验本次读取的活动项与包内容。结果不授权加载，后续使用时仍须核验实际加载的字节。
    pub(super) fn preflight_active(
        &self,
        app_data: &Path,
        engine: &str,
        driver_id: &str,
        pin: &TrustedDriverPin,
    ) -> Result<(), DriverError> {
        if engine != pin.engine || driver_id != pin.driver_id || !valid_id(engine) {
            return Err(DriverError::InvalidMetadata);
        }
        let key = DriverVersionKey {
            driver_id: pin.driver_id.into(),
            version: pin.version.into(),
            sha256: pin.sha256.into(),
        }
        .validated()?;
        let _guard = self.operation.try_lock().map_err(|_| DriverError::Busy)?;
        #[cfg(unix)]
        {
            let _ = (app_data, key);
            Err(DriverError::StorageUnsupported)
        }
        #[cfg(windows)]
        {
            // Windows verbatim 路径在 join 时会折叠父目录跳转，须先检查原始目录。
            if app_data
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            {
                return Err(DriverError::InvalidPath);
            }
            // 只读取可执行激活操作的本机 NTFS 存储，预检不得创建目录或改写清单。
            let store = Store {
                directory: PinnedNtfsDirectory::pin_existing(&app_data.join(STORE_DIR))?,
            };
            let catalog = store.load()?;
            let index = catalog.position(&key)?.ok_or(DriverError::VersionMissing)?;
            if catalog.active.get(&key.driver_id) != Some(&key.version) {
                return Err(DriverError::VersionInactive);
            }
            store.verify_package(&key, catalog.versions[index].size_bytes)?;
            Ok(())
        }
    }

    pub fn import(
        &self,
        app_data: &Path,
        window: &str,
        request: DriverImportRequest,
    ) -> Result<(), DriverError> {
        let source = self.selection.take(window, &request.ticket)?;
        let key = request.package.validated()?;
        if !request.authorized {
            return Err(DriverError::AuthorizationRequired);
        }
        if !request.trusted_digest_confirmed {
            return Err(DriverError::TrustedDigestRequired);
        }
        let _guard = self.operation.try_lock().map_err(|_| DriverError::Busy)?;
        source.validate()?;
        #[cfg(unix)]
        {
            let _ = (app_data, key);
            Err(DriverError::StorageUnsupported)
        }
        #[cfg(windows)]
        self.import_package(app_data, key, source)
    }

    #[cfg(windows)]
    fn import_package(
        &self,
        app_data: &Path,
        key: DriverVersionKey,
        source: selection::Source,
    ) -> Result<(), DriverError> {
        let store = Store::open(app_data, true)?.ok_or(DriverError::FileOperation)?;
        #[cfg(test)]
        tests::during_commit(tests::CommitPoint::StoreOpened);
        let mut catalog = store.load()?;
        let existing = catalog.position(&key)?;
        let mut staging = store.directory.stage()?;
        let (sha256, size_bytes) = hash_package(&source.file, &mut staging.file)?;
        source.validate()?;
        if sha256 != key.sha256 {
            return Err(DriverError::DigestMismatch);
        }
        // 贯穿清单提交持有目标文件句柄。新文件在失败时按句柄清理。
        let _existing_package = match store.verify_package(&key, size_bytes) {
            Ok(file) => Some(file),
            Err(DriverError::PackageMissing) => {
                staging.rename(&package_name(&key.sha256), false)?;
                if catalog
                    .versions
                    .iter()
                    .any(|entry| entry.package.sha256 == key.sha256)
                {
                    staging.keep();
                }
                None
            }
            Err(error) => return Err(error),
        };
        #[cfg(test)]
        tests::during_commit(tests::CommitPoint::PackagePinned);
        if existing.is_none() {
            catalog.versions.push(Registration {
                package: key.clone(),
                size_bytes,
                authorized: true,
                was_activated: false,
            });
            store.save(&catalog)?;
        }
        if _existing_package.is_none() {
            staging.keep();
        }
        Ok(())
    }

    pub fn select(
        &self,
        app_data: &Path,
        request: DriverVersionRequest,
        rollback: bool,
    ) -> Result<(), DriverError> {
        let key = request.package.validated()?;
        if !request.confirmed {
            return Err(DriverError::AuthorizationRequired);
        }
        let _guard = self.operation.try_lock().map_err(|_| DriverError::Busy)?;
        #[cfg(unix)]
        {
            let _ = (app_data, key, rollback);
            Err(DriverError::StorageUnsupported)
        }
        #[cfg(windows)]
        self.select_package(app_data, key, rollback)
    }

    #[cfg(windows)]
    fn select_package(
        &self,
        app_data: &Path,
        key: DriverVersionKey,
        rollback: bool,
    ) -> Result<(), DriverError> {
        let store = Store::open(app_data, true)?.ok_or(DriverError::FileOperation)?;
        let mut catalog = store.load()?;
        let index = catalog.position(&key)?.ok_or(DriverError::VersionMissing)?;
        if rollback
            && (!catalog.active.contains_key(&key.driver_id)
                || !catalog.versions[index].was_activated)
        {
            return Err(DriverError::RollbackUnavailable);
        }
        let _package = store.verify_package(&key, catalog.versions[index].size_bytes)?;
        #[cfg(test)]
        tests::during_commit(tests::CommitPoint::PackagePinned);
        if catalog.active.get(&key.driver_id) == Some(&key.version) {
            return Ok(());
        }
        catalog.versions[index].was_activated = true;
        catalog.active.insert(key.driver_id, key.version);
        store.save(&catalog)
    }
}

fn version_info(
    entry: &Registration,
    catalog: &Catalog,
    file_state: DriverFileState,
) -> DriverVersionInfo {
    DriverVersionInfo {
        package: entry.package.clone(),
        size_bytes: entry.size_bytes,
        authorized: entry.authorized,
        was_activated: entry.was_activated,
        active: catalog.active.get(&entry.package.driver_id) == Some(&entry.package.version),
        file_state,
    }
}

struct Store {
    directory: filesystem::StoreDirectory,
}

impl Store {
    fn open(app_data: &Path, create: bool) -> Result<Option<Self>, DriverError> {
        Ok(
            filesystem::StoreDirectory::open(app_data, STORE_DIR, create)?
                .map(|directory| Self { directory }),
        )
    }

    fn load(&self) -> Result<Catalog, DriverError> {
        let mut data = Vec::new();
        match self.directory.open_file(CATALOG_FILE) {
            Ok(file) => file.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut data)?,
            Err(DriverError::PackageMissing) => return Ok(Catalog::default()),
            Err(DriverError::InvalidPath) => return Err(DriverError::CatalogInvalid),
            Err(error) => return Err(error),
        };
        if data.len() as u64 > MAX_CATALOG_BYTES {
            return Err(DriverError::CatalogInvalid);
        }
        let catalog: Catalog =
            serde_json::from_slice(&data).map_err(|_| DriverError::CatalogInvalid)?;
        catalog.validate()?;
        Ok(catalog)
    }

    #[cfg(windows)]
    fn save(&self, catalog: &Catalog) -> Result<(), DriverError> {
        let bytes = serde_json::to_vec(catalog).map_err(|_| DriverError::CatalogInvalid)?;
        if bytes.len() as u64 > MAX_CATALOG_BYTES {
            return Err(DriverError::CatalogInvalid);
        }
        let mut temp = self.directory.stage()?;
        temp.file.write_all(&bytes)?;
        // 清单原子替换是提交点。失败时旧清单仍指向原活动版本。
        temp.rename(CATALOG_FILE, true)?;
        temp.keep();
        Ok(())
    }

    fn open_package(&self, sha256: &str) -> Result<(File, u64), DriverError> {
        let file = self.directory.open_file(&package_name(sha256))?;
        let size = file.metadata()?.len();
        Ok((file, size))
    }

    #[cfg(windows)]
    fn verify_package(
        &self,
        key: &DriverVersionKey,
        expected_size: u64,
    ) -> Result<File, DriverError> {
        let (file, size) = self.open_package(&key.sha256)?;
        if size != expected_size {
            return Err(DriverError::DigestMismatch);
        }
        let (hash, bytes) = hash_package(&file, io::sink()).map_err(|error| match error {
            DriverError::InvalidSize => DriverError::DigestMismatch,
            other => other,
        })?;
        if hash != key.sha256 || bytes != expected_size {
            return Err(DriverError::DigestMismatch);
        }
        Ok(file)
    }
}

fn package_name(sha256: &str) -> String {
    format!("{sha256}.package")
}

fn validate_size(size: u64) -> Result<(), DriverError> {
    if !(1..=MAX_PACKAGE_BYTES).contains(&size) {
        return Err(DriverError::InvalidSize);
    }
    Ok(())
}

#[cfg(windows)]
fn hash_package(
    mut source: impl Read,
    mut target: impl Write,
) -> Result<(String, u64), DriverError> {
    let mut sha256 = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        validate_size(size)?;
        let bytes = &buffer[..count];
        sha256.update(bytes);
        target.write_all(bytes)?;
    }
    validate_size(size)?;
    Ok((format!("{:x}", sha256.finalize()), size))
}
