use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::error::AppError;
use crate::models::DatabaseConnection;

use super::mongo_browser::{check_ipc_response, MongoBrowsePage, OUTPUT_LIMIT};

const PAGE_TTL: Duration = Duration::from_secs(300);
const MAX_SNAPSHOTS: usize = 12;

#[derive(Default)]
pub struct MongoExports(Mutex<VecDeque<ActivePage>>);

struct ActivePage {
    owner: String,
    token: Uuid,
    page: Option<Arc<MongoExportPage>>,
}

pub struct MongoExportPage {
    connection: DatabaseConnection,
    created: Instant,
    contents: Vec<u8>,
    count: usize,
    truncated: bool,
}

fn unavailable_page() -> AppError {
    AppError::ResourceUnsupported("MongoDB 导出页已失效，请刷新当前页后重试。".into())
}

impl MongoExports {
    pub(super) fn begin(&self, owner: &str) -> Result<Uuid, AppError> {
        let token = Uuid::new_v4();
        let mut pages = self.0.lock().map_err(|_| unavailable_page())?;
        pages.retain(|entry| entry.owner != owner);
        if pages.len() == MAX_SNAPSHOTS {
            pages.pop_front();
        }
        pages.push_back(ActivePage {
            owner: owner.into(),
            token,
            page: None,
        });
        Ok(token)
    }

    pub fn revoke(&self, owner: &str, token: Uuid) -> Result<(), AppError> {
        let mut pages = self.0.lock().map_err(|_| unavailable_page())?;
        pages.retain(|entry| entry.owner != owner || entry.token != token);
        Ok(())
    }

    pub(super) fn remember(
        &self,
        owner: &str,
        token: Uuid,
        connection: DatabaseConnection,
        page: &mut MongoBrowsePage,
    ) -> Result<(), AppError> {
        page.export_token = Some(token);
        check_ipc_response(page)?;
        let mut contents = serde_json::to_vec(&page.items)?;
        contents.push(b'\n');
        if page.items.is_empty() || contents.len() > OUTPUT_LIMIT {
            return Err(unavailable_page());
        }
        let snapshot = Arc::new(MongoExportPage {
            connection,
            created: Instant::now(),
            contents,
            count: page.items.len(),
            truncated: page.truncated,
        });
        let mut pages = self.0.lock().map_err(|_| unavailable_page())?;
        if let Some(entry) = pages
            .iter_mut()
            .find(|entry| entry.owner == owner && entry.token == token)
        {
            entry.page = Some(snapshot);
        } else {
            page.export_token = None;
        }
        Ok(())
    }

    pub(super) fn get(
        &self,
        owner: &str,
        connection: &DatabaseConnection,
        token: Uuid,
    ) -> Result<Arc<MongoExportPage>, AppError> {
        let pages = self.0.lock().map_err(|_| unavailable_page())?;
        current_page(&pages, owner, connection, token).map(Arc::clone)
    }

    pub(super) fn save_current(
        &self,
        owner: &str,
        connection: &DatabaseConnection,
        token: Uuid,
        pending: &Arc<MongoExportPage>,
        target: &MongoExportTarget,
    ) -> Result<usize, AppError> {
        // Hold the lock through commit so a transition and a save have a definite order.
        let pages = self.0.lock().map_err(|_| unavailable_page())?;
        let current = current_page(&pages, owner, connection, token)?;
        if !Arc::ptr_eq(current, pending) {
            return Err(unavailable_page());
        }
        target.write(&current.contents)?;
        Ok(current.count)
    }
}

fn current_page<'a>(
    pages: &'a VecDeque<ActivePage>,
    owner: &str,
    connection: &DatabaseConnection,
    token: Uuid,
) -> Result<&'a Arc<MongoExportPage>, AppError> {
    pages
        .iter()
        .find(|entry| entry.owner == owner && entry.token == token)
        .and_then(|entry| entry.page.as_ref())
        .filter(|page| page.matches(connection))
        .ok_or_else(unavailable_page)
}

impl MongoExportPage {
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub(super) fn matches(&self, connection: &DatabaseConnection) -> bool {
        let saved = &self.connection;
        self.created.elapsed() < PAGE_TTL
            && saved.id == connection.id
            && saved.updated_at == connection.updated_at
            && saved.server_id == connection.server_id
            && saved.host == connection.host
            && saved.port == connection.port
            && saved.username == connection.username
            && saved.database_name == connection.database_name
            && saved.credentials_ref == connection.credentials_ref
            && saved.tls_config == connection.tls_config
            && saved.capabilities == connection.capabilities
    }
}

pub struct MongoExportTarget {
    #[cfg(windows)]
    directory: crate::services::database_driver::PinnedNtfsDirectory,
    #[cfg(windows)]
    name: String,
}

fn unsupported_directory() -> AppError {
    AppError::ResourceUnsupported(
        "无法安全绑定导出目录。请选择本机 Windows NTFS 上不含链接的目录。".into(),
    )
}

impl MongoExportTarget {
    pub fn bind(path: &Path) -> Result<Self, AppError> {
        let invalid_path = || AppError::InvalidInput("请选择新的本地 .json 文件。".into());
        let text = path.to_str().ok_or_else(invalid_path)?;
        let separators = ['/', '\\'];
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid_path)?;
        if !path.is_absolute()
            || text.ends_with(separators)
            || text
                .split(separators)
                .any(|part| matches!(part, "." | ".."))
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            || name
                .chars()
                .any(|c| c.is_control() || ":<>\"|?*".contains(c))
        {
            return Err(invalid_path());
        }
        #[cfg(windows)]
        {
            let parent = path.parent().ok_or_else(invalid_path)?;
            let directory =
                crate::services::database_driver::PinnedNtfsDirectory::pin_existing(parent)
                    .map_err(|_| unsupported_directory())?;
            Ok(Self {
                directory,
                name: name.into(),
            })
        }
        #[cfg(not(windows))]
        Err(unsupported_directory())
    }

    fn write(&self, contents: &[u8]) -> Result<(), AppError> {
        #[cfg(windows)]
        return self.directory.write_new(&self.name, contents).map_err(|_| {
            AppError::ResourceUnsupported(
                "无法安全创建导出文件，请确认目录可写并使用新文件名。".into(),
            )
        });
        #[cfg(not(windows))]
        {
            let _ = contents;
            Err(unsupported_directory())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn mongo_export_cannot_replace_files_or_redirect_to_non_json_targets() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("合成 页.json");
        let pinned = MongoExportTarget::bind(&target).unwrap();
        pinned.write(b"[{}]\n").unwrap();
        assert!(pinned.write(b"[]\n").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"[{}]\n");
        assert!(MongoExportTarget::bind(directory.path().join("other.txt").as_path()).is_err());
        assert!(MongoExportTarget::bind(
            directory.path().join("target.json:stream.json").as_path()
        )
        .is_err());
        assert!(MongoExportTarget::bind(Path::new("relative.json")).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn mongo_export_pins_selected_parent_and_ancestors_until_commit() {
        let root = tempfile::tempdir().unwrap();
        let ancestor = root.path().join("picked");
        let parent = ancestor.join("child");
        let replacement = root.path().join("replacement");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        let destination = parent.join("result.json");
        let pinned = MongoExportTarget::bind(&destination).unwrap();
        assert!(std::fs::rename(&parent, root.path().join("moved-parent")).is_err());
        assert!(std::fs::rename(&ancestor, root.path().join("moved-ancestor")).is_err());
        assert!(MongoExportTarget::bind(&ancestor.join("missing/result.json")).is_err());
        pinned.write(b"[]\n").unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"[]\n");
        assert!(!replacement.join("result.json").exists());
        drop(pinned);
        std::fs::rename(&ancestor, root.path().join("moved-ancestor")).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn mongo_export_refuses_unverified_directory_binding() {
        let directory = tempfile::tempdir().unwrap();
        assert!(MongoExportTarget::bind(&directory.path().join("result.json")).is_err());
    }
}
