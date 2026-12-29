use super::*;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

const SAMPLE: &[u8] = b"\x00\x01\x02\xff";
const OTHER: &[u8] = b"\x05\x04\x03\x00";
const WINDOW: &str = "database";

// 宿主预期值独立于清单与导入请求，即使同时替换登记摘要和包内容也不能改变它。
const PIN: TrustedDriverPin = TrustedDriverPin {
    engine: "fixture",
    driver_id: "fixture-jdbc",
    version: "1",
    sha256: "3d1f57c984978ef98a18378c8166c1cb8ede02c03eeb6aee7e2f121dfeee3e56",
};

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CommitPoint {
    StoreOpened,
    PackagePinned,
}

#[cfg(windows)]
thread_local! {
    static COMMIT_HOOK: std::cell::RefCell<Option<(CommitPoint, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
fn on_commit(point: CommitPoint, callback: impl FnOnce() + 'static) {
    COMMIT_HOOK.with(|hook| {
        assert!(hook.replace(Some((point, Box::new(callback)))).is_none());
    });
}

#[cfg(windows)]
pub(super) fn during_commit(point: CommitPoint) {
    let hook = COMMIT_HOOK.with(|hook| {
        let mut hook = hook.borrow_mut();
        if hook
            .as_ref()
            .is_some_and(|(expected, _)| *expected == point)
        {
            hook.take()
        } else {
            None
        }
    });
    if let Some((_, callback)) = hook {
        callback();
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    app_data: PathBuf,
    source: PathBuf,
    service: DatabaseDriverService,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("isolated test directory");
        let root = directory
            .path()
            .canonicalize()
            .expect("normalize test directory");
        let app_data = root.join("app");
        let source = root.join("synthetic.bin");
        fs::create_dir(&app_data).expect("synthetic app data directory");
        let service = DatabaseDriverService::default();
        Self {
            directory,
            app_data,
            source,
            service,
        }
    }

    fn request(&self, version: &str, bytes: &[u8]) -> DriverImportRequest {
        let ticket = self
            .pick(WINDOW, &self.source)
            .expect("select synthetic package")
            .ticket;
        self.with_ticket(version, bytes, ticket)
    }

    fn with_ticket(&self, version: &str, bytes: &[u8], ticket: String) -> DriverImportRequest {
        DriverImportRequest {
            package: DriverVersionKey {
                driver_id: "fixture-jdbc".into(),
                version: version.into(),
                sha256: format!("{:x}", Sha256::digest(bytes)),
            },
            ticket,
            authorized: true,
            trusted_digest_confirmed: true,
        }
    }

    fn submit(&self, request: DriverImportRequest) -> Result<(), DriverError> {
        self.service.import(&self.app_data, WINDOW, request)
    }

    #[cfg(windows)]
    fn import(&self, version: &str, bytes: &[u8]) -> DriverVersionKey {
        fs::write(&self.source, bytes).expect("write synthetic file");
        let request = self.request(version, bytes);
        let key = request.package.clone();
        self.submit(request).expect("import synthetic file");
        key
    }

    fn select(&self, key: &DriverVersionKey, rollback: bool) -> Result<(), DriverError> {
        self.service.select(
            &self.app_data,
            DriverVersionRequest {
                package: key.clone(),
                confirmed: true,
            },
            rollback,
        )
    }

    fn root(&self) -> PathBuf {
        self.app_data.join(STORE_DIR)
    }

    fn preflight(&self) -> Result<(), DriverError> {
        self.service
            .preflight_active(&self.app_data, "fixture", "fixture-jdbc", &PIN)
    }

    #[cfg(windows)]
    fn assert_active(&self, service: &DatabaseDriverService, version: &str) {
        let versions = service.list(&self.app_data).expect("read catalog");
        assert_eq!(versions.iter().filter(|entry| entry.active).count(), 1);
        assert!(versions
            .iter()
            .any(|entry| entry.active && entry.package.version == version));
    }

    fn pick(&self, owner: &str, path: &Path) -> Result<DriverFileSelection, DriverError> {
        let session = self.service.begin_selection(owner)?;
        self.service
            .finish_selection(owner, session, Some(path), &self.app_data)
            .map(|selection| selection.expect("picker accepted source"))
    }
}

#[test]
fn preflight_checks_host_binding_before_reading_storage() {
    let fixture = Fixture::new();
    let check = |engine, id, pin| {
        fixture
            .service
            .preflight_active(&fixture.app_data, engine, id, pin)
    };
    assert_eq!(
        check("other", PIN.driver_id, &PIN),
        Err(DriverError::InvalidMetadata)
    );
    assert_eq!(
        check(PIN.engine, "other-jdbc", &PIN),
        Err(DriverError::InvalidMetadata)
    );
    let invalid = TrustedDriverPin {
        sha256: "../bad",
        ..PIN
    };
    assert_eq!(
        check(PIN.engine, PIN.driver_id, &invalid),
        Err(DriverError::InvalidMetadata)
    );
    #[cfg(windows)]
    assert_eq!(fixture.preflight(), Err(DriverError::PackageMissing));
    #[cfg(unix)]
    assert_eq!(fixture.preflight(), Err(DriverError::StorageUnsupported));
    assert!(!fixture.root().exists());
}

#[cfg(windows)]
#[test]
fn preflight_requires_the_pinned_version_to_be_currently_active() {
    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    assert_eq!(fixture.preflight(), Err(DriverError::VersionInactive));
    fixture.select(&first, false).expect("activate first");
    assert_eq!(fixture.preflight(), Ok(()));
    // 即使两版共用同一文件，也必须重新解析当前激活项。
    let second = fixture.import("2", SAMPLE);
    fixture.select(&second, false).expect("activate second");
    assert_eq!(fixture.preflight(), Err(DriverError::VersionInactive));
    fixture.select(&first, true).expect("restore first");
    assert_eq!(fixture.preflight(), Ok(()));
}

#[cfg(windows)]
#[test]
fn preflight_rehashes_each_snapshot_and_rejects_missing_or_linked_packages() {
    let fixture = Fixture::new();
    let key = fixture.import("1", SAMPLE);
    fixture.select(&key, false).expect("activate fixture");
    let package = fixture.root().join(package_name(&key.sha256));
    let catalog = fixture.root().join(CATALOG_FILE);
    let original = fs::read(&catalog).expect("snapshot catalog");
    assert_eq!(fixture.preflight(), Ok(()));
    let traversal = format!(r"{}\..\app", fixture.app_data.display());
    assert_eq!(
        fixture
            .service
            .preflight_active(Path::new(&traversal), PIN.engine, PIN.driver_id, &PIN),
        Err(DriverError::InvalidPath)
    );
    for replacement in [OTHER, &SAMPLE[..2]] {
        fs::write(&package, replacement).expect("change synthetic bytes");
        assert_eq!(fixture.preflight(), Err(DriverError::DigestMismatch));
    }
    fs::remove_file(&package).expect("remove synthetic package");
    assert_eq!(fixture.preflight(), Err(DriverError::PackageMissing));
    fs::hard_link(&fixture.source, &package).expect("link intact synthetic bytes");
    assert_eq!(fixture.preflight(), Err(DriverError::InvalidPath));
    assert_eq!(fs::read(catalog).expect("unchanged catalog"), original);
}

#[cfg(windows)]
#[test]
fn preflight_rejects_a_different_valid_package_under_the_pinned_version() {
    let fixture = Fixture::new();
    let key = fixture.import("1", OTHER);
    fixture.select(&key, false).expect("activate other bytes");
    assert_eq!(fixture.preflight(), Err(DriverError::VersionConflict));
}

#[cfg(windows)]
#[test]
fn preflight_rejects_an_inconsistent_or_linked_catalog() {
    let fixture = Fixture::new();
    let key = fixture.import("1", SAMPLE);
    fixture.select(&key, false).expect("activate fixture");
    let catalog = fixture.root().join(CATALOG_FILE);
    let original = fs::read(&catalog).expect("read catalog");
    let mut changed: Catalog = serde_json::from_slice(&original).expect("parse catalog");
    for (authorized, was_activated) in [(false, true), (true, false)] {
        changed.versions[0].authorized = authorized;
        changed.versions[0].was_activated = was_activated;
        let bytes = serde_json::to_vec(&changed).expect("serialize synthetic catalog");
        fs::write(&catalog, bytes).expect("invalidate active registration");
        assert_eq!(fixture.preflight(), Err(DriverError::CatalogInvalid));
    }
    fs::write(&catalog, original).expect("restore intact catalog");
    fs::hard_link(&catalog, fixture.app_data.join("alias")).expect("link catalog");
    assert_eq!(fixture.preflight(), Err(DriverError::CatalogInvalid));
}

#[cfg(windows)]
#[test]
fn import_checks_authorization_selection_source_and_actual_digest() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, SAMPLE).expect("write synthetic package");
    let mut request = fixture.request("1.0", SAMPLE);
    request.authorized = false;
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::AuthorizationRequired)
    );
    let mut request = fixture.request("1.0", SAMPLE);
    request.trusted_digest_confirmed = false;
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::TrustedDigestRequired)
    );
    let mut request = fixture.request("1.0", SAMPLE);
    request.ticket = Uuid::new_v4().to_string();
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::FileSelectionRequired)
    );
    let mismatched = fixture.request("1.0", OTHER);
    assert_eq!(fixture.submit(mismatched), Err(DriverError::DigestMismatch));
    assert_eq!(
        fs::read_dir(fixture.root())
            .expect("store contents")
            .count(),
        0
    );

    let mut request = fixture.request("1.0", SAMPLE);
    // 已知的独立测试向量，覆盖大写摘要兼容。
    request.package.sha256 =
        "3D1F57C984978EF98A18378C8166C1CB8EDE02C03EEB6AEE7E2F121DFEEE3E56".into();
    fixture.submit(request).expect("match SHA-256");
    let versions = fixture
        .service
        .list(&fixture.app_data)
        .expect("list imports");
    assert_eq!(versions.len(), 1);
    assert!(versions[0].authorized);
    assert!(!versions[0].active);
    let committed = fs::read(
        fixture
            .root()
            .join(format!("{}.package", versions[0].package.sha256)),
    )
    .expect("read synthetic blob");
    assert_eq!(committed, SAMPLE);
}

#[cfg(windows)]
#[test]
fn version_conflict_and_unconfirmed_activation_preserve_active_version() {
    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    fixture.select(&first, false).expect("activate first");
    let repeated = fixture.import("1", SAMPLE);
    assert_eq!(repeated.sha256, first.sha256);
    assert_eq!(
        fixture
            .service
            .list(&fixture.app_data)
            .expect("list imports")
            .len(),
        1
    );
    fs::write(&fixture.source, OTHER).expect("replace synthetic source");
    let conflict = fixture.request("1", OTHER);
    assert_eq!(fixture.submit(conflict), Err(DriverError::VersionConflict));
    let second = fixture.import("2", OTHER);
    assert_eq!(
        fixture.service.select(
            &fixture.app_data,
            DriverVersionRequest {
                package: second.clone(),
                confirmed: false
            },
            false
        ),
        Err(DriverError::AuthorizationRequired)
    );
    assert_eq!(
        fixture.select(&second, true),
        Err(DriverError::RollbackUnavailable)
    );
    fixture.assert_active(&fixture.service, "1");
}

#[cfg(windows)]
#[test]
fn rollback_and_reload_keep_old_versions() {
    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    fixture.select(&first, false).expect("activate first");
    let second = fixture.import("2", OTHER);
    fixture.select(&second, false).expect("activate second");
    let restarted = DatabaseDriverService::default();
    fixture.assert_active(&restarted, "2");
    restarted
        .select(
            &fixture.app_data,
            DriverVersionRequest {
                package: first,
                confirmed: true,
            },
            true,
        )
        .expect("rollback from persisted catalog");
    fixture.assert_active(&DatabaseDriverService::default(), "1");
    let versions = restarted
        .list(&fixture.app_data)
        .expect("list rollback history");
    assert_eq!(versions.len(), 2);
    assert!(versions.iter().all(|entry| entry.was_activated));
}

#[cfg(windows)]
#[test]
fn missing_and_same_size_corrupt_packages_fail_before_rollback() {
    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    fixture.select(&first, false).expect("activate first");
    let second = fixture.import("2", OTHER);
    fixture.select(&second, false).expect("activate second");
    let first_path = fixture.root().join(format!("{}.package", first.sha256));
    fs::write(&first_path, OTHER).expect("corrupt synthetic payload with same size");
    assert_eq!(
        fixture.select(&first, true),
        Err(DriverError::DigestMismatch)
    );
    fixture.assert_active(&fixture.service, "2");
    fs::remove_file(&first_path).expect("remove synthetic payload");
    assert_eq!(
        fixture.select(&first, true),
        Err(DriverError::PackageMissing)
    );
    let versions = fixture
        .service
        .list(&fixture.app_data)
        .expect("read versions");
    assert!(matches!(versions[0].file_state, DriverFileState::Missing));
    fixture.assert_active(&fixture.service, "2");
}

#[cfg(windows)]
#[test]
fn failed_atomic_catalog_replace_keeps_active_and_reclaims_new_payload() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    fixture.select(&first, false).expect("activate first");
    let second = fixture.import("2", OTHER);
    let manifest_path = fixture.root().join(CATALOG_FILE);
    let original = fs::read(&manifest_path).expect("snapshot active catalog");
    let holder = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&manifest_path)
        .expect("deny delete sharing on existing catalog");
    assert_eq!(
        fixture.select(&second, false),
        Err(DriverError::FileOperation)
    );
    fs::write(&fixture.source, b"third sample").expect("write third package");
    let third = fixture.request("3", b"third sample");
    let third_path = fixture
        .root()
        .join(format!("{}.package", third.package.sha256));
    let published = third_path.clone();
    on_commit(CommitPoint::PackagePinned, move || {
        std::thread::spawn(move || {
            assert!(published.is_file());
            assert!(fs::remove_file(&published).is_err());
            assert!(fs::write(&published, b"replacement").is_err());
        })
        .join()
        .expect("attempt to replace newly published package before cleanup");
    });
    assert_eq!(fixture.submit(third), Err(DriverError::FileOperation));
    assert!(!third_path.exists());
    assert_eq!(
        fs::read(&manifest_path).expect("read lifecycle state"),
        original
    );
    fixture.assert_active(&fixture.service, "1");
    drop(holder);
    fixture
        .select(&second, false)
        .expect("retry after releasing file lock");
    fixture.assert_active(&DatabaseDriverService::default(), "2");
    assert_eq!(
        fs::read_dir(fixture.root())
            .expect("store contents")
            .count(),
        3
    );
}

#[test]
fn paths_reject_traversal_relative_directory_and_app_data() {
    let fixture = Fixture::new();
    let root = fixture
        .directory
        .path()
        .canonicalize()
        .expect("normalize companion path");
    fs::write(&fixture.source, SAMPLE).expect("valid synthetic source");
    let internal = fixture.app_data.join("internal.bin");
    fs::write(&internal, SAMPLE).expect("create file below protected data directory");
    // Windows verbatim 路径的 Path::join 会折叠 `..`，直接构造用户输入的原始路径。
    let separator = std::path::MAIN_SEPARATOR;
    let traversal = format!(
        "{}{separator}app{separator}..{separator}synthetic.bin",
        root.display()
    );
    for path in [
        PathBuf::from("synthetic.bin"),
        PathBuf::from(traversal),
        root,
        internal,
    ] {
        assert_eq!(
            fixture.pick(WINDOW, &path).err(),
            Some(DriverError::InvalidPath),
            "fixture path: {}",
            path.display()
        );
    }
    assert!(fixture
        .service
        .list(&fixture.app_data)
        .expect("empty catalog")
        .is_empty());
}

#[test]
fn paths_reject_linked_parent_and_store_root() {
    let fixture = Fixture::new();
    let outside = fixture
        .directory
        .path()
        .canonicalize()
        .expect("companion path")
        .join("outside");
    fs::create_dir(&outside).expect("target directory");
    fs::write(outside.join("sample.bin"), SAMPLE).expect("target package");
    let linked = fixture.source.with_extension("link");
    create_directory_link(&linked, &outside);
    assert_eq!(
        fixture.pick(WINDOW, &linked.join("sample.bin")).err(),
        Some(DriverError::InvalidPath)
    );
    create_directory_link(&fixture.root(), &outside);
    #[cfg(windows)]
    assert_eq!(fixture.preflight(), Err(DriverError::InvalidPath));
    assert!(matches!(
        fixture.service.list(&fixture.app_data),
        Err(DriverError::InvalidPath)
    ));
    assert_eq!(
        fs::read_dir(outside).expect("link target contents").count(),
        1
    );
}

#[cfg(unix)]
fn create_directory_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).expect("create fixture link");
}

#[cfg(windows)]
fn create_directory_link(link: &Path, target: &Path) {
    // Junction 无需开发者模式或管理员权限，仍经过同一 reparse point 检查。
    let script = "New-Item -ItemType Junction -Path $env:OPSPUB_LINK_PATH -Target $env:OPSPUB_LINK_TARGET | Out-Null";
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("OPSPUB_LINK_PATH", link)
        .env("OPSPUB_LINK_TARGET", target)
        .status()
        .expect("create fixture junction");
    assert!(status.success());
}

#[cfg(unix)]
#[test]
fn paths_reject_leaf_symlinks_and_special_files() {
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::new();
    let linked = fixture.source.with_extension("link");
    let socket = fixture.source.with_extension("socket");
    fs::write(&fixture.source, SAMPLE).expect("valid synthetic source");
    std::os::unix::fs::symlink(&fixture.source, &linked).expect("create leaf symlink");
    let _listener = UnixListener::bind(&socket).expect("create local fixture socket");
    assert_eq!(
        fixture.pick(WINDOW, &linked).err(),
        Some(DriverError::InvalidPath)
    );
    assert_eq!(
        fixture.pick(WINDOW, &socket).err(),
        Some(DriverError::InvalidPath)
    );
}

#[cfg(windows)]
#[test]
fn invalid_metadata_and_catalog_cannot_direct_file_access() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, SAMPLE).expect("write synthetic package");
    let invalid = fixture.request("../outside", SAMPLE);
    assert_eq!(fixture.submit(invalid), Err(DriverError::InvalidMetadata));
    assert!(!fixture.root().exists());
    let key = fixture.import("1", SAMPLE);
    let catalog = fixture.root().join(CATALOG_FILE);
    let original = fs::read_to_string(&catalog).expect("load synthetic manifest");
    fs::write(&catalog, original.replace(&key.sha256, "../escaped"))
        .expect("corrupt synthetic manifest");
    assert!(matches!(
        fixture.service.list(&fixture.app_data),
        Err(DriverError::CatalogInvalid)
    ));
    assert_eq!(
        fixture.select(&key, false),
        Err(DriverError::CatalogInvalid)
    );
}

#[test]
fn ticket_reselection_cancel_close_and_window_change_invalidate_old_selection() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, SAMPLE).expect("write synthetic package");
    let request = fixture.request("1", SAMPLE);
    let pending = fixture
        .service
        .begin_selection(WINDOW)
        .expect("reopen picker");
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::FileSelectionRequired)
    );
    assert!(fixture
        .service
        .finish_selection(WINDOW, pending, None, &fixture.app_data)
        .expect("cancel picker")
        .is_none());
    assert_eq!(
        fixture
            .service
            .finish_selection(WINDOW, pending, Some(&fixture.source), &fixture.app_data)
            .err(),
        Some(DriverError::FileSelectionRequired)
    );
    let request = fixture.request("1", SAMPLE);
    let foreign = fixture.with_ticket("1", SAMPLE, request.ticket.clone());
    assert_eq!(
        fixture.service.import(&fixture.app_data, "other", foreign),
        Err(DriverError::FileSelectionRequired)
    );
    fixture
        .service
        .change_window("other")
        .expect("switch window");
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::FileSelectionRequired)
    );
    let request = fixture.request("1", SAMPLE);
    fixture.service.lose_focus(WINDOW).expect("leave window");
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::FileSelectionRequired)
    );
    let request = fixture.request("1", SAMPLE);
    fixture
        .service
        .clear_selection(WINDOW)
        .expect("close import");
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::FileSelectionRequired)
    );

    let pending = fixture
        .service
        .begin_selection(WINDOW)
        .expect("start picker");
    fixture
        .service
        .clear_selection(WINDOW)
        .expect("close before picker completes");
    assert_eq!(
        fixture
            .service
            .finish_selection(WINDOW, pending, Some(&fixture.source), &fixture.app_data)
            .err(),
        Some(DriverError::FileSelectionRequired)
    );
    assert!(!fixture.root().exists());
}

#[cfg(windows)]
#[test]
fn ticket_is_consumed_on_success_or_failure_and_pins_selected_file() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, SAMPLE).expect("write synthetic package");
    let request = fixture.request("1", SAMPLE);
    let moved = fixture.source.with_extension("moved");
    assert!(fs::rename(&fixture.source, &moved).is_err());
    assert!(fs::write(&fixture.source, OTHER).is_err());
    let mut replay = fixture.with_ticket("2", SAMPLE, request.ticket.clone());
    replay.package.driver_id = "other-driver".into();
    fixture.submit(request).expect("import with granted ticket");
    assert_eq!(
        fixture.submit(replay),
        Err(DriverError::FileSelectionRequired)
    );
    assert_eq!(
        fixture
            .service
            .list(&fixture.app_data)
            .expect("read catalog")
            .len(),
        1
    );

    let wrong_hash = fixture.request("2", OTHER);
    let retry = fixture.with_ticket("2", SAMPLE, wrong_hash.ticket.clone());
    assert_eq!(fixture.submit(wrong_hash), Err(DriverError::DigestMismatch));
    assert_eq!(
        fixture.submit(retry),
        Err(DriverError::FileSelectionRequired)
    );
    let key = fixture.import("2", SAMPLE);
    assert_eq!(key.version, "2");
}

#[test]
fn rejects_hardlinks_to_internal_files_accepts_independent_source() {
    let fixture = Fixture::new();
    let internal = fixture.app_data.join("synthetic-secret.bin");
    fs::write(&internal, SAMPLE).expect("write synthetic internal file");
    fs::hard_link(&internal, &fixture.source).expect("create temporary hardlink");
    assert_eq!(
        fixture.pick(WINDOW, &internal).err(),
        Some(DriverError::InvalidPath)
    );
    assert_eq!(
        fixture.pick(WINDOW, &fixture.source).err(),
        Some(DriverError::InvalidPath)
    );
    fs::remove_file(&fixture.source).expect("unlink synthetic alias");
    fs::write(&fixture.source, SAMPLE).expect("write independent synthetic file");
    let picked = fixture
        .pick(WINDOW, &fixture.source)
        .expect("select independent file");
    assert_eq!(picked.name, "synthetic.bin");
    fixture
        .service
        .clear_selection(WINDOW)
        .expect("clear picker");
    assert_eq!(fs::read(&internal).expect("internal file contents"), SAMPLE);
}

#[cfg(windows)]
#[test]
fn directory_identity_is_pinned_before_staging_writes() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let escaped = fixture.app_data.join("renamed");
    let outside = fixture.source.with_extension("outside");
    fs::create_dir(&root).expect("create store");
    fs::create_dir(&outside).expect("create separate directory");
    let app_data = fixture.app_data.clone();
    let new_app = fixture.source.with_extension("renamed-app");
    on_commit(CommitPoint::StoreOpened, move || {
        std::thread::spawn(move || {
            assert!(fs::rename(&root, &escaped).is_err());
            assert!(fs::rename(&app_data, &new_app).is_err());
        })
        .join()
        .expect("directory replacement exercise");
    });
    let key = fixture.import("1", SAMPLE);
    assert!(!fixture.app_data.join("renamed").exists());
    assert!(fixture.root().join(package_name(&key.sha256)).is_file());
    assert_eq!(fs::read_dir(outside).expect("outside directory").count(), 0);
}

#[cfg(windows)]
#[test]
fn verified_package_is_pinned_during_activation_and_rollback() {
    let fixture = Fixture::new();
    let first = fixture.import("1", SAMPLE);
    fixture.select(&first, false).expect("activate first");
    let second = fixture.import("2", OTHER);

    for (key, rollback, expected) in [(&second, false, OTHER), (&first, true, SAMPLE)] {
        let package = fixture.root().join(package_name(&key.sha256));
        let original = package.clone();
        on_commit(CommitPoint::PackagePinned, move || {
            std::thread::spawn(move || {
                assert!(fs::write(&package, b"replacement").is_err());
                assert!(fs::rename(&package, package.with_extension("moved")).is_err());
            })
            .join()
            .expect("package replacement exercise");
        });
        fixture
            .select(key, rollback)
            .expect("commit verified original");
        fixture.assert_active(&fixture.service, &key.version);
        assert_eq!(
            fs::read(original).expect("original package contents"),
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn unix_write_commands_fail_closed_without_creating_store() {
    let fixture = Fixture::new();
    fs::write(&fixture.source, SAMPLE).expect("write synthetic package");
    let request = fixture.request("1", SAMPLE);
    let key = request.package.clone();
    assert_eq!(
        fixture.submit(request),
        Err(DriverError::StorageUnsupported)
    );
    assert_eq!(
        fixture.select(&key, false),
        Err(DriverError::StorageUnsupported)
    );
    assert_eq!(
        fixture.select(&key, true),
        Err(DriverError::StorageUnsupported)
    );
    assert!(!fixture.root().exists());
    assert!(fixture
        .service
        .list(&fixture.app_data)
        .expect("read-only list")
        .is_empty());
}
