use serde::Serialize;
use sha2::{Digest, Sha256};

use super::server_transport::{resolve_root_proxy, validate_host};
use crate::{
    database::{
        server_identity::{SshBindingStatus, SshIdentityHop},
        Database,
    },
    error::AppError,
    models::server_form::ServerConnectionOptions,
};

pub(super) const IDENTITY_VERSION: u32 = 1;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SshBindingIdentity {
    pub(crate) asset_instance_id: Option<String>,
    pub(crate) identity_version: u32,
    pub(crate) identity_digest: Option<String>,
    pub(crate) route_digest: Option<String>,
    pub(crate) binding_status: SshBindingStatus,
}

#[derive(Serialize)]
struct CanonicalHop<'a> {
    protocol: &'a str,
    asset_instance_id: &'a str,
    hostname: &'a str,
    port: u16,
    username: &'a str,
    auth_type: &'a str,
    host_key_fingerprint: &'a str,
}

impl<'a> CanonicalHop<'a> {
    fn from_snapshot(hop: &'a SshIdentityHop) -> Result<Self, SshBindingStatus> {
        if !is_confirmed_fingerprint(&hop.fingerprint) {
            return Err(SshBindingStatus::UnconfirmedHostKey);
        }
        let port = u16::try_from(hop.port)
            .ok()
            .filter(|&port| port != 0)
            .ok_or(SshBindingStatus::InvalidConnection)?;
        let username = hop.username.trim();
        if username.is_empty()
            || username.chars().any(char::is_control)
            || validate_host(&hop.hostname).is_err()
            || !matches!(hop.auth_type.as_str(), "password" | "key" | "agent")
        {
            return Err(SshBindingStatus::InvalidConnection);
        }
        Ok(Self {
            protocol: &hop.protocol,
            asset_instance_id: &hop.asset_instance_id,
            // 跳板和代理会直接使用配置中的主机字符串，保留原样以免合并不同路由。
            hostname: &hop.hostname,
            port,
            // libssh2 认证实际使用去除首尾空白后的登录账号。
            username,
            auth_type: &hop.auth_type,
            host_key_fingerprint: &hop.fingerprint,
        })
    }
}

#[derive(Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum RootTransport<'a> {
    Direct,
    Proxy {
        source: &'static str,
        scheme: &'a str,
        hostname: &'a str,
        port: u16,
    },
}

/// 只接受 SSH 探测写入的 SHA256 小写十六进制指纹格式。
fn is_confirmed_fingerprint(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("SHA256:") else {
        return false;
    };
    hex.len() == 95
        && hex.bytes().enumerate().all(|(index, byte)| {
            if index % 3 == 2 {
                byte == b':'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

pub(super) fn ssh_route_digest(
    route: &[SshIdentityHop],
    local_proxy: Option<&str>,
) -> Result<String, SshBindingStatus> {
    let mut hops = Vec::with_capacity(route.len());
    let mut root_proxy = None;
    for (index, hop) in route.iter().rev().enumerate() {
        hops.push(CanonicalHop::from_snapshot(hop)?);
        let options: ServerConnectionOptions = serde_json::from_str(&hop.connection_options)
            .map_err(|_| SshBindingStatus::InvalidRoute)?;
        if index == 0 {
            root_proxy = resolve_root_proxy(hop.use_local_proxy, &options.connection_proxy, || {
                Ok(local_proxy.map(str::to_owned))
            })
            .map_err(|_| SshBindingStatus::InvalidRoute)?;
        } else if hop.use_local_proxy || !options.connection_proxy.is_empty() {
            return Err(SshBindingStatus::InvalidRoute);
        }
    }

    let root_transport = match (route.last(), root_proxy.as_ref()) {
        (Some(root), Some(proxy)) => RootTransport::Proxy {
            source: if root.use_local_proxy {
                "local"
            } else {
                "explicit"
            },
            scheme: proxy.scheme(),
            hostname: proxy.host_str().ok_or(SshBindingStatus::InvalidRoute)?,
            port: proxy
                .port_or_known_default()
                .ok_or(SshBindingStatus::InvalidRoute)?,
        },
        (Some(_), None) => RootTransport::Direct,
        (None, _) => return Err(SshBindingStatus::InvalidRoute),
    };

    // v1：紧凑 UTF-8 JSON 数组 [域, 版本, 根传输, 跳列表]，对象字段按声明顺序。
    // 跳列表从最外层跳板到目标，直连时仅含目标。摘要为小写十六进制 SHA-256。
    digest(&("opspub.ssh.route", IDENTITY_VERSION, root_transport, hops))
        .map_err(|_| SshBindingStatus::InvalidRoute)
}

fn digest(value: &impl Serialize) -> Result<String, AppError> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

pub(super) fn ssh_identity_digest(
    asset_instance_id: &str,
    route_digest: &str,
) -> Result<String, AppError> {
    digest(&(
        "opspub.ssh.identity",
        IDENTITY_VERSION,
        asset_instance_id,
        route_digest,
    ))
}

/// 按数据库当前视图计算 SSH 绑定候选。Ready 表示身份数据完整，可供后续门禁比较。
pub(crate) fn read_ssh_binding_identity(
    db: &Database,
    server_id: i64,
) -> Result<SshBindingIdentity, AppError> {
    let snapshot = db.read_ssh_route(server_id)?;
    let mut identity = SshBindingIdentity {
        asset_instance_id: snapshot.asset_instance_id,
        identity_version: IDENTITY_VERSION,
        identity_digest: None,
        route_digest: None,
        binding_status: SshBindingStatus::Ready,
    };
    match snapshot
        .route
        .and_then(|route| ssh_route_digest(&route.hops, route.local_proxy.as_deref()))
    {
        Ok(route_digest) => {
            // v1 身份数组包含域、版本、目标实例和完整路线摘要。
            let instance = identity
                .asset_instance_id
                .as_deref()
                .ok_or_else(|| AppError::Custom("SSH 资产实例缺失".into()))?;
            identity.identity_digest = Some(ssh_identity_digest(instance, &route_digest)?);
            identity.route_digest = Some(route_digest);
        }
        Err(status) => identity.binding_status = status,
    }
    Ok(identity)
}
