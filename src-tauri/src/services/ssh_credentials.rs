//! 读取与 42E2 资产身份绑定的 SSH 凭据。生产连接调用点在后续批次接入。

use keyring::{Entry, Error as KeyringError};
use serde::Deserialize;
use uuid::Uuid;

use super::credential_payload::{chunk_account, generation_account};
use super::server_identity::{ssh_identity_digest, ssh_route_digest, IDENTITY_VERSION};
use crate::database::{
    server_identity::{
        CommitSshBinding, SshBindingStatus, SshIdentityHop, SshRouteRead,
        SSH_CREDENTIAL_REBIND_REQUIRED,
    },
    Database,
};
use crate::error::AppError;
use crate::models::StoredSshCredential;

const SERVICE: &str = "com.opsentr.yunwei.ssh.bound";
const FORMAT: &str = "opspub.ssh.credential";
const ENVELOPE_VERSION: u32 = 1;
// 与现有长凭据的分块上限一致，缺块与凭据主槽缺失必须分开处理。
const MAX_CHUNKS: usize = 128;
const MAX_CHUNK_UNITS: usize = 1_000;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SshCredentialError {
    #[error("无法读取当前 SSH 资产身份")]
    IdentityUnavailable,
    #[error("SSH 资产或路由未通过身份校验")]
    UnverifiedRoute(SshBindingStatus),
    #[error("SSH 凭据需重新绑定")]
    RebindRequired(RebindReason),
    #[error("SSH 凭据库不可读取")]
    StoreUnavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RebindReason {
    Missing,
    InvalidEnvelope,
    UnsupportedVersion,
    BindingMismatch,
}

// 认证材料只在 Rust 中交给后续认证流程。此类型及所有承载它的类型均不实现 Debug 或 Serialize。
#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SshCredentialMaterial {
    Password {
        password: String,
    },
    KeyPath {
        private_key_path: String,
        passphrase: Option<String>,
    },
    KeyText {
        private_key_text: String,
        passphrase: Option<String>,
    },
}

#[derive(Deserialize)]
struct EnvelopeHeader<'a> {
    format: &'a str,
    version: u32,
    identity_version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: String,
    version: u32,
    asset_instance_id: String,
    identity_version: u32,
    identity_digest: String,
    route_digest: String,
    material: SshCredentialMaterial,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkManifest {
    opspub_chunk_id: uuid::Uuid,
    count: usize,
}

#[derive(Clone, Copy)]
enum ProviderReadError {
    InvalidEncoding,
    Unavailable,
}

struct ProviderWriteError;

trait CredentialProvider {
    fn read(&self, account: &str) -> Result<Option<String>, ProviderReadError>;
}

trait CredentialWriter: CredentialProvider {
    fn write_and_commit<F>(
        &self,
        account: &str,
        previous_account: Option<&str>,
        payload: &str,
        commit: F,
    ) -> Result<(), ProviderWriteError>
    where
        F: FnOnce(Uuid) -> Result<(), AppError>;
}

struct SystemCredentialProvider;

impl CredentialProvider for SystemCredentialProvider {
    fn read(&self, account: &str) -> Result<Option<String>, ProviderReadError> {
        let entry = Entry::new(SERVICE, account).map_err(|_| ProviderReadError::Unavailable)?;
        classify_entry_read(entry.get_password())
    }
}

impl CredentialWriter for SystemCredentialProvider {
    fn write_and_commit<F>(
        &self,
        account: &str,
        previous_account: Option<&str>,
        payload: &str,
        commit: F,
    ) -> Result<(), ProviderWriteError>
    where
        F: FnOnce(Uuid) -> Result<(), AppError>,
    {
        super::credential_payload::write_account_and_commit(
            SERVICE,
            account,
            previous_account,
            payload,
            |generation| commit(generation).map_err(|_| KeyringError::NoEntry),
        )
        .map_err(|_| ProviderWriteError)
    }
}

fn classify_entry_read(
    result: Result<String, KeyringError>,
) -> Result<Option<String>, ProviderReadError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(KeyringError::BadEncoding(_)) => Err(ProviderReadError::InvalidEncoding),
        Err(_) => Err(ProviderReadError::Unavailable),
    }
}

impl From<ProviderReadError> for SshCredentialError {
    fn from(error: ProviderReadError) -> Self {
        match error {
            ProviderReadError::InvalidEncoding => {
                Self::RebindRequired(RebindReason::InvalidEnvelope)
            }
            ProviderReadError::Unavailable => Self::StoreUnavailable,
        }
    }
}

fn account_for(asset_instance_id: &str) -> String {
    format!("ssh-{asset_instance_id}")
}

fn committed_account(hop: &SshIdentityHop) -> Result<String, SshCredentialError> {
    let account = account_for(&hop.asset_instance_id);
    let Some(generation) = hop.credential_generation.as_deref() else {
        return Ok(account);
    };
    if generation == SSH_CREDENTIAL_REBIND_REQUIRED {
        return Err(SshCredentialError::RebindRequired(RebindReason::Missing));
    }
    let generation = Uuid::parse_str(generation)
        .ok()
        .filter(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version() == Some(uuid::Version::Random)
                && id.hyphenated().to_string() == generation
        })
        .ok_or(SshCredentialError::RebindRequired(
            RebindReason::InvalidEnvelope,
        ))?;
    Ok(generation_account(&account, generation))
}

fn read_payload(
    provider: &impl CredentialProvider,
    account: &str,
) -> Result<String, SshCredentialError> {
    use SshCredentialError::RebindRequired;

    // 只读当前用途及实例的主槽。损坏、缺失和存储异常都不会触发兼容槽读取。
    let payload = provider
        .read(account)?
        .ok_or(RebindRequired(RebindReason::Missing))?;
    let Ok(manifest) = serde_json::from_str::<ChunkManifest>(&payload) else {
        return Ok(payload);
    };
    if !(1..=MAX_CHUNKS).contains(&manifest.count) {
        return Err(RebindRequired(RebindReason::InvalidEnvelope));
    }
    let mut result = String::new();
    for index in 0..manifest.count {
        let chunk = provider
            .read(&chunk_account(account, manifest.opspub_chunk_id, index))?
            .filter(|chunk| !chunk.is_empty() && chunk.encode_utf16().count() <= MAX_CHUNK_UNITS)
            .ok_or(RebindRequired(RebindReason::InvalidEnvelope))?;
        result.push_str(&chunk);
    }
    Ok(result)
}

pub(crate) fn write_bound_ssh_credential_for_route(
    route: SshRouteRead,
    auth_type: &str,
    credential: &StoredSshCredential,
    publish_database_result: CommitSshBinding<'_>,
) -> Result<(), AppError> {
    write_bound_ssh_credential_for_route_with_provider(
        route,
        auth_type,
        credential,
        &SystemCredentialProvider,
        publish_database_result,
    )
}

fn write_bound_ssh_credential_for_route_with_provider(
    route: SshRouteRead,
    auth_type: &str,
    credential: &StoredSshCredential,
    provider: &impl CredentialWriter,
    publish_database_result: impl FnOnce(Option<Uuid>) -> Result<(), AppError>,
) -> Result<(), AppError> {
    if auth_type == "agent" {
        return publish_database_result(None);
    }
    let material = match auth_type {
        "password" => serde_json::json!({
            "method": "password",
            "password": credential.password.as_deref().filter(|value| !value.is_empty()),
        }),
        "key" => {
            if let Some(value) = credential
                .private_key_text
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                serde_json::json!({
                    "method": "key_text",
                    "private_key_text": value,
                    "passphrase": credential.passphrase,
                })
            } else if let Some(value) = credential
                .private_key_path
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                serde_json::json!({
                    "method": "key_path",
                    "private_key_path": value,
                    "passphrase": credential.passphrase,
                })
            } else {
                return Err(AppError::InvalidInput("SSH 私钥不能为空".into()));
            }
        }
        _ => return Err(AppError::InvalidInput("不支持的 SSH 认证方式".into())),
    };
    if material
        .get("password")
        .is_some_and(|value| value.is_null())
    {
        return Err(AppError::InvalidInput("SSH 密码不能为空".into()));
    }

    let snapshot = route
        .route
        .map_err(|_| AppError::InvalidInput("SSH 资产或完整路由尚未验证".into()))?;
    let route_digest =
        super::server_identity::ssh_route_digest(&snapshot.hops, snapshot.local_proxy.as_deref())
            .map_err(|_| AppError::InvalidInput("SSH 路由身份尚未验证".into()))?;
    let target = snapshot
        .hops
        .first()
        .ok_or_else(|| AppError::InvalidInput("SSH 路由为空".into()))?;
    if target.auth_type != auth_type {
        return Err(AppError::InvalidInput(
            "SSH 认证方式与当前资产不匹配".into(),
        ));
    }
    let identity_digest =
        super::server_identity::ssh_identity_digest(&target.asset_instance_id, &route_digest)?;
    let payload = serde_json::json!({
        "format": FORMAT,
        "version": ENVELOPE_VERSION,
        "asset_instance_id": target.asset_instance_id,
        "identity_version": IDENTITY_VERSION,
        "identity_digest": identity_digest,
        "route_digest": route_digest,
        "material": material,
    });
    let payload = serde_json::to_string(&payload)?;
    let account = account_for(&target.asset_instance_id);
    let previous_account = committed_account(target).ok();
    provider
        .write_and_commit(
            &account,
            previous_account.as_deref(),
            &payload,
            |generation| publish_database_result(Some(generation)),
        )
        .map_err(|_| AppError::Custom("保存绑定 SSH 凭据失败".into()))
}

fn checked_material(
    payload: &str,
    hop: &SshIdentityHop,
    expected_identity: &str,
    expected_route: &str,
) -> Result<SshCredentialMaterial, SshCredentialError> {
    use SshCredentialError::RebindRequired;

    let invalid = || RebindRequired(RebindReason::InvalidEnvelope);
    // 先识别版本，未来版本可以改变内部材料的字段布局。
    let header: EnvelopeHeader<'_> = serde_json::from_str(payload).map_err(|_| invalid())?;
    if header.format != FORMAT {
        return Err(invalid());
    }
    if header.version != ENVELOPE_VERSION || header.identity_version != IDENTITY_VERSION {
        return Err(RebindRequired(RebindReason::UnsupportedVersion));
    }
    let envelope: Envelope = serde_json::from_str(payload).map_err(|_| invalid())?;
    if envelope.format != FORMAT
        || envelope.version != ENVELOPE_VERSION
        || envelope.identity_version != IDENTITY_VERSION
    {
        return Err(invalid());
    }
    if envelope.asset_instance_id != hop.asset_instance_id
        || envelope.identity_digest != expected_identity
        || envelope.route_digest != expected_route
    {
        return Err(RebindRequired(RebindReason::BindingMismatch));
    }

    let valid_secret = |value: &str| !value.is_empty() && !value.contains('\0');
    let valid_key = |value: &str, passphrase: Option<&str>| {
        valid_secret(value.trim()) && passphrase.is_none_or(valid_secret)
    };
    let valid = match (hop.auth_type.as_str(), &envelope.material) {
        ("password", SshCredentialMaterial::Password { password }) => valid_secret(password),
        (
            "key",
            SshCredentialMaterial::KeyPath {
                private_key_path,
                passphrase,
            },
        ) => valid_key(private_key_path, passphrase.as_deref()),
        (
            "key",
            SshCredentialMaterial::KeyText {
                private_key_text,
                passphrase,
            },
        ) => valid_key(private_key_text, passphrase.as_deref()),
        _ => false,
    };
    if !valid {
        return Err(invalid());
    }
    Ok(envelope.material)
}

pub(crate) struct ValidatedSshHop {
    pub(crate) identity: SshIdentityHop,
    /// Agent 认证仅验证路由身份，免读凭据槽。
    pub(crate) material: Option<SshCredentialMaterial>,
}

pub(crate) struct ValidatedSshRoute {
    /// 按根到目标的认证顺序排列。每跳信封绑定从根到该跳的完整路由。
    pub(crate) hops: Vec<ValidatedSshHop>,
    pub(crate) local_proxy: Option<String>,
}

/// 从同一数据库快照预检所有跳点，再从专用凭据槽读取。仅全部通过才交付认证材料。
pub(crate) fn read_validated_ssh_route(
    db: &Database,
    server_id: i64,
) -> Result<ValidatedSshRoute, SshCredentialError> {
    read_route_with_provider(db, server_id, &SystemCredentialProvider)
}

fn read_route_with_provider(
    db: &Database,
    server_id: i64,
    provider: &impl CredentialProvider,
) -> Result<ValidatedSshRoute, SshCredentialError> {
    let snapshot = db
        .read_ssh_route(server_id)
        .map_err(|_| SshCredentialError::IdentityUnavailable)?
        .route
        .map_err(SshCredentialError::UnverifiedRoute)?;
    let local_proxy = snapshot.local_proxy.as_deref();
    // 在查询任一凭据槽前验证完整路由，避免部分通过的跳板先被连接。
    let target_route = ssh_route_digest(&snapshot.hops, local_proxy)
        .map_err(SshCredentialError::UnverifiedRoute)?;
    let mut materials = Vec::with_capacity(snapshot.hops.len());
    for (index, hop) in snapshot.hops.iter().enumerate() {
        if hop.auth_type == "agent" {
            materials.push(None);
            continue;
        }
        let route = if index == 0 {
            target_route.clone()
        } else {
            ssh_route_digest(&snapshot.hops[index..], local_proxy)
                .map_err(SshCredentialError::UnverifiedRoute)?
        };
        let identity = ssh_identity_digest(&hop.asset_instance_id, &route)
            .map_err(|_| SshCredentialError::IdentityUnavailable)?;
        let payload = read_payload(provider, &committed_account(hop)?)?;
        materials.push(Some(checked_material(&payload, hop, &identity, &route)?));
    }
    let hops = snapshot
        .hops
        .into_iter()
        .zip(materials)
        .rev()
        .map(|(identity, material)| ValidatedSshHop { identity, material })
        .collect();
    Ok(ValidatedSshRoute {
        hops,
        local_proxy: snapshot.local_proxy,
    })
}

#[cfg(test)]
mod tests;
