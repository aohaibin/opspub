//! 只验证安装候选。没有启动权限，也不改变 DesktopHost 的关闭状态。
//! 返回值不保留路径或可执行文件句柄，后续受限启动器仍须独立核验实际加载的镜像。

mod resources;

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::Manager;

use super::transport::v2_protocol::V2 as PROTOCOL_VERSION;
use resources::{relative_path as expected_helper_relative_path, Resources};

const PRODUCT_IDENTIFIER: &str = "com.opsentr.yunwei";
const MANIFEST_VERSION: u16 = 1;
const MAX_MANIFEST_BYTES: u64 = 4096;
const MAX_HELPER_BYTES: u64 = 64 * 1024 * 1024;

/// 只保留通过校验的字节快照。禁止按原路径重新打开，也不派生 Debug 或 Serialize。
pub(super) struct HelperInstallCandidate {
    image: Box<[u8]>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelperInstallManifest {
    manifest_version: u16,
    product_identifier: String,
    product_version: String,
    protocol_version: String,
    os: String,
    architecture: String,
    executable_relative_path: String,
    executable_sha256: String,
}

/// 唯一宿主入口。发布构建须独立提供该目标的最终镜像摘要，运行时不读取环境变量或开发目录。
pub(super) fn verify_bundled_helper(app: &tauri::AppHandle) -> io::Result<HelperInstallCandidate> {
    if cfg!(dev)
        || app.config().identifier != PRODUCT_IDENTIFIER
        || app.package_info().version.to_string() != env!("CARGO_PKG_VERSION")
    {
        return Err(invalid("helper unavailable for this build"));
    }
    let pin = option_env!("OPSPUB_DB_AGENT_HELPER_SHA256")
        .ok_or_else(|| invalid("missing trusted helper digest"))?;
    let root = app
        .path()
        .resource_dir()
        .map_err(|_| invalid("bundle root unavailable"))?;
    inspect_bundled_helper_candidate(&root, pin)
}

// 仅模块内部和合成夹具可提供根目录和独立摘要，清单的每个字段都必须与宿主期望值一致。
fn inspect_bundled_helper_candidate(
    resource_root: &Path,
    trusted_sha256: &str,
) -> io::Result<HelperInstallCandidate> {
    if !is_lowercase_sha256(trusted_sha256) {
        return Err(invalid("trusted helper SHA-256 pin is invalid"));
    }
    let resources = Resources::open(resource_root)?;
    let manifest_bytes = read_bounded(resources.manifest()?, MAX_MANIFEST_BYTES)?;
    // serde 对结构体也接受按位置排列的数组，安装清单必须是具名字段的 JSON 对象。
    if manifest_bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid("expected helper manifest object"));
    }
    let manifest: HelperInstallManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| invalid("helper manifest is invalid"))?;

    validate_manifest_identity(&manifest)?;
    let expected_relative_path = expected_helper_relative_path();
    if manifest.executable_relative_path != expected_relative_path {
        return Err(invalid(
            "helper path does not match the platform bundle path",
        ));
    }
    if !is_lowercase_sha256(&manifest.executable_sha256) {
        return Err(invalid("helper SHA-256 is invalid"));
    }
    if manifest.executable_sha256 != trusted_sha256 {
        return Err(invalid(
            "helper SHA-256 does not match the independent trusted pin",
        ));
    }

    let image = read_bounded(resources.image()?, MAX_HELPER_BYTES)?;
    if format!("{:x}", Sha256::digest(&image)) != trusted_sha256 {
        return Err(invalid("helper SHA-256 mismatch"));
    }
    Ok(HelperInstallCandidate { image })
}

fn read_bounded(file: File, limit: u64) -> io::Result<Box<[u8]>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(invalid("invalid bundle resource length"));
    }
    Ok(bytes.into_boxed_slice())
}

fn validate_manifest_identity(manifest: &HelperInstallManifest) -> io::Result<()> {
    let (os, architecture) = current_platform()
        .ok_or_else(|| invalid("helper platform or architecture is unsupported"))?;
    if manifest.manifest_version != MANIFEST_VERSION
        || manifest.product_identifier != PRODUCT_IDENTIFIER
        || manifest.product_version != env!("CARGO_PKG_VERSION")
        || manifest.protocol_version != PROTOCOL_VERSION
        || manifest.os != os
        || manifest.architecture != architecture
    {
        return Err(invalid("helper manifest identity does not match this host"));
    }
    Ok(())
}

fn is_lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn current_platform() -> Option<(&'static str, &'static str)> {
    supported_platform(std::env::consts::OS, std::env::consts::ARCH)
}

fn supported_platform(
    os: &'static str,
    architecture: &'static str,
) -> Option<(&'static str, &'static str)> {
    match (os, architecture) {
        ("windows" | "macos" | "linux", "x86_64" | "aarch64") => Some((os, architecture)),
        _ => None,
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use sha2::Digest;
    #[cfg(unix)]
    use std::path::Path;
    use std::{fs, io};

    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::PROTOCOL_VERSION;
    use super::{
        current_platform, expected_helper_relative_path, inspect_bundled_helper_candidate,
        supported_platform,
    };

    const HELPER_BYTES: &[u8] = b"synthetic helper fixture";

    struct BundleFixture {
        _root: TempDir,
        resource_root: std::path::PathBuf,
        manifest: Value,
        trusted_sha256: String,
    }

    impl BundleFixture {
        fn new() -> io::Result<Self> {
            let root = tempfile::tempdir()?;
            let resource_root = root.path().join("resources");
            let helper_path = resource_root.join(expected_helper_relative_path());
            let manifest_path = resource_root.join("db-agent/helper-install-manifest.json");
            fs::create_dir_all(resource_root.join("db-agent"))?;
            fs::write(&helper_path, HELPER_BYTES)?;
            let (os, architecture) = current_platform().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "unsupported test platform")
            })?;
            let trusted_sha256 = format!("{:x}", sha2::Sha256::digest(HELPER_BYTES));
            let manifest = json!({
                "manifest_version": 1,
                "product_identifier": "com.opsentr.yunwei",
                "product_version": env!("CARGO_PKG_VERSION"),
                "protocol_version": PROTOCOL_VERSION,
                "os": os,
                "architecture": architecture,
                "executable_relative_path": expected_helper_relative_path(),
                "executable_sha256": trusted_sha256,
            });
            fs::write(manifest_path, serde_json::to_vec(&manifest)?)?;
            Ok(Self {
                _root: root,
                resource_root,
                manifest,
                trusted_sha256,
            })
        }

        fn write_manifest(&self, manifest: &Value) -> io::Result<()> {
            fs::write(
                self.resource_root
                    .join("db-agent/helper-install-manifest.json"),
                serde_json::to_vec(manifest)?,
            )
        }

        fn trusted_digest(&self) -> &str {
            &self.trusted_sha256
        }
    }

    #[test]
    fn verifies_matching_bundle_helper_and_digest() -> io::Result<()> {
        let fixture = BundleFixture::new()?;
        let candidate =
            inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())?;
        assert_eq!(&*candidate.image, HELPER_BYTES);
        Ok(())
    }

    #[test]
    fn rejects_wrong_product_protocol_platform_and_version() -> io::Result<()> {
        for field in [
            "manifest_version",
            "product_identifier",
            "product_version",
            "protocol_version",
            "os",
            "architecture",
        ] {
            let fixture = BundleFixture::new()?;
            let mut manifest = fixture.manifest.clone();
            manifest[field] = match field {
                "manifest_version" => json!(2),
                "protocol_version" => json!("1.0"),
                _ => json!("mismatch"),
            };
            fixture.write_manifest(&manifest)?;
            assert!(
                inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                    .is_err(),
                "{field}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_manifest_path_escape_and_unexpected_helper_path() -> io::Result<()> {
        for path in ["../outside", "db-agent/../../outside", "C:/outside"] {
            let fixture = BundleFixture::new()?;
            let mut manifest = fixture.manifest.clone();
            manifest["executable_relative_path"] = json!(path);
            fixture.write_manifest(&manifest)?;
            assert!(
                inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                    .is_err(),
                "{path}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_helper_digest_mismatch_and_noncanonical_digest() -> io::Result<()> {
        let fixture = BundleFixture::new()?;
        fs::write(
            fixture.resource_root.join(expected_helper_relative_path()),
            b"changed helper bytes",
        )?;
        assert!(
            inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                .is_err()
        );

        let fixture = BundleFixture::new()?;
        let mut manifest = fixture.manifest.clone();
        manifest["executable_sha256"] = json!("A".repeat(64));
        fixture.write_manifest(&manifest)?;
        assert!(
            inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                .is_err()
        );

        // 更换 helper 并同步清单摘要，也不能绕过独立发布摘要 pin。
        let fixture = BundleFixture::new()?;
        let replacement = b"replacement helper bytes";
        fs::write(
            fixture.resource_root.join(expected_helper_relative_path()),
            replacement,
        )?;
        let mut manifest = fixture.manifest.clone();
        manifest["executable_sha256"] = json!(format!("{:x}", sha2::Sha256::digest(replacement)));
        fixture.write_manifest(&manifest)?;
        assert!(
            inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                .is_err()
        );

        let fixture = BundleFixture::new()?;
        assert!(inspect_bundled_helper_candidate(&fixture.resource_root, &"0".repeat(64)).is_err());
        assert!(inspect_bundled_helper_candidate(&fixture.resource_root, "missing-pin").is_err());
        Ok(())
    }

    #[test]
    fn unsupported_platform_is_not_admitted() {
        assert!(supported_platform("unsupported", "unsupported").is_none());
        assert!(supported_platform("windows", "unsupported").is_none());
        assert!(supported_platform("freebsd", "x86_64").is_none());
        assert!(supported_platform("linux", "mips").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_resource_root() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = BundleFixture::new()?;
        let root_alias = fixture
            .resource_root
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing root parent"))?
            .join("resource-root-link");
        symlink(&fixture.resource_root, &root_alias)?;
        assert!(inspect_bundled_helper_candidate(&root_alias, fixture.trusted_digest()).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn rejects_junction_resource_root() -> io::Result<()> {
        use std::process::Command;

        let fixture = BundleFixture::new()?;
        let root_alias = fixture
            .resource_root
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing root parent"))?
            .join("resource-root-junction");
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&root_alias)
            .arg(&fixture.resource_root)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "failed to create temporary junction test fixture",
            ));
        }
        assert!(inspect_bundled_helper_candidate(&root_alias, fixture.trusted_digest()).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_helper_resource() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let fixture = BundleFixture::new()?;
        let outside = fixture
            .resource_root
            .parent()
            .unwrap_or(Path::new("."))
            .join("outside-helper");
        fs::write(&outside, HELPER_BYTES)?;
        let helper = fixture.resource_root.join(expected_helper_relative_path());
        fs::remove_file(&helper)?;
        symlink(outside, helper)?;
        assert!(
            inspect_bundled_helper_candidate(&fixture.resource_root, fixture.trusted_digest())
                .is_err()
        );
        Ok(())
    }
}
