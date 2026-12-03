//! 读取与 42E2 资产身份绑定的 SSH 凭据。生产连接调用点在后续批次接入。

use keyring::{Entry, Error as KeyringError};
use serde::Deserialize;

use super::server_identity::{ssh_identity_digest, ssh_route_digest, IDENTITY_VERSION};
use crate::database::{
    server_identity::{SshBindingStatus, SshIdentityHop},
    Database,
};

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

trait CredentialProvider {
    fn read(&self, account: &str) -> Result<Option<String>, ProviderReadError>;
}

struct SystemCredentialProvider;

impl CredentialProvider for SystemCredentialProvider {
    fn read(&self, account: &str) -> Result<Option<String>, ProviderReadError> {
        let entry = Entry::new(SERVICE, account).map_err(|_| ProviderReadError::Unavailable)?;
        classify_entry_read(entry.get_password())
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
            .read(&format!(
                "{account}-payload-{}-{index}",
                manifest.opspub_chunk_id
            ))?
            .filter(|chunk| !chunk.is_empty() && chunk.encode_utf16().count() <= MAX_CHUNK_UNITS)
            .ok_or(RebindRequired(RebindReason::InvalidEnvelope))?;
        result.push_str(&chunk);
    }
    Ok(result)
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
        let payload = read_payload(provider, &account_for(&hop.asset_instance_id))?;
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
