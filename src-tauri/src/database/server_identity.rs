use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use uuid::{Uuid, Variant, Version};

use super::Database;
use crate::error::AppError;

pub(crate) const LOCAL_PROXY_CONFIG_KEY: &str = "network.proxy_address";
// NULL 仅用于从旧版直接升级时的兼容读取。恢复没有可证实的代次时要显式禁用。
pub(crate) const SSH_CREDENTIAL_REBIND_REQUIRED: &str = "rebind-required";
const MAX_BASTION_HOPS: usize = 5;

pub(super) fn new_asset_instance_id() -> String {
    Uuid::new_v4().to_string()
}

pub(super) fn is_asset_instance_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version() == Some(Version::Random)
            && id.get_variant() == Variant::RFC4122
            && id.hyphenated().to_string() == value
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SshBindingStatus {
    Ready,
    MissingAsset,
    MissingBastion,
    NonSsh,
    BastionCycle,
    BastionDepthExceeded,
    UnconfirmedHostKey,
    InvalidAssetInstance,
    InvalidConnection,
    InvalidRoute,
}

// chain 包含目标本身。第六条跳板边会被终端和身份读取同时拒绝。
pub(crate) fn validate_bastion_hop(chain: &[i64], next: i64) -> Result<(), SshBindingStatus> {
    if chain.len() > MAX_BASTION_HOPS {
        return Err(SshBindingStatus::BastionDepthExceeded);
    }
    if chain.contains(&next) {
        return Err(SshBindingStatus::BastionCycle);
    }
    Ok(())
}

pub(crate) struct SshIdentityHop {
    pub(crate) server_id: i64,
    pub(crate) asset_instance_id: String,
    pub(crate) credential_generation: Option<String>,
    pub(crate) protocol: String,
    pub(crate) hostname: String,
    pub(crate) port: i32,
    pub(crate) username: String,
    pub(crate) auth_type: String,
    pub(crate) fingerprint: String,
    pub(crate) use_local_proxy: bool,
    pub(crate) connection_options: String,
}

pub(crate) struct SshRouteSnapshot {
    /// 读取顺序为目标到根跳板。
    pub(crate) hops: Vec<SshIdentityHop>,
    pub(crate) local_proxy: Option<String>,
}

pub(crate) struct SshRouteRead {
    pub(crate) asset_instance_id: Option<String>,
    pub(crate) route: Result<SshRouteSnapshot, SshBindingStatus>,
}

pub(crate) type CommitSshBinding<'a> = Box<dyn FnOnce(Option<Uuid>) -> Result<(), AppError> + 'a>;

pub(super) fn commit_ssh_binding(
    tx: Transaction<'_>,
    server_id: i64,
    generation: Option<Uuid>,
) -> Result<(), AppError> {
    if let Some(generation) = generation {
        let changed = tx.execute(
            "UPDATE servers SET ssh_credential_generation = ?1 WHERE id = ?2",
            rusqlite::params![generation.to_string(), server_id],
        )?;
        if changed != 1 {
            return Err(AppError::NotFound("服务器不存在".into()));
        }
    }
    tx.commit()?;
    Ok(())
}

impl Database {
    pub(crate) fn read_ssh_route(&self, target: i64) -> Result<SshRouteRead, AppError> {
        self.read_ssh_route_with_target_fingerprint(target, None)
    }

    pub(crate) fn read_ssh_route_with_target_fingerprint(
        &self,
        target: i64,
        target_fingerprint: Option<&str>,
    ) -> Result<SshRouteRead, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| AppError::Custom("服务器数据库忙，请重试".into()))?;
        // 读事务也固定其他连接提交所能见到的快照，避免拼接不同时间的跳板和代理配置。
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let route = read_ssh_route_in_transaction(&tx, target, target_fingerprint)?;
        tx.commit()?;
        Ok(route)
    }
}

pub(crate) fn read_ssh_route_in_transaction(
    tx: &Transaction<'_>,
    target: i64,
    target_fingerprint: Option<&str>,
) -> Result<SshRouteRead, AppError> {
    let mut stmt = tx.prepare_cached(
        "SELECT asset_instance_id, protocol, hostname, port, username, auth_type,
                    host_key_fingerprint, use_local_proxy, connection_options, bastion_id,
                    ssh_credential_generation
             FROM servers WHERE id = ?1",
    )?;

    let mut asset_instance_id = None;
    let mut chain = vec![target];
    let mut hops = Vec::new();
    let mut current = target;
    let route = loop {
        let row = stmt
            .query_row([current], |row| {
                let hop = SshIdentityHop {
                    server_id: current,
                    asset_instance_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    credential_generation: row.get(10)?,
                    protocol: row.get(1)?,
                    hostname: row.get(2)?,
                    port: row.get(3)?,
                    username: row.get(4)?,
                    auth_type: row.get(5)?,
                    fingerprint: if current == target {
                        target_fingerprint.map(str::to_owned).unwrap_or(row.get(6)?)
                    } else {
                        row.get(6)?
                    },
                    use_local_proxy: row.get::<_, i32>(7)? != 0,
                    connection_options: row.get(8)?,
                };
                Ok((hop, row.get::<_, Option<i64>>(9)?))
            })
            .optional()?;
        let Some((hop, next)) = row else {
            break Err(if current == target {
                SshBindingStatus::MissingAsset
            } else {
                SshBindingStatus::MissingBastion
            });
        };
        if !is_asset_instance_id(&hop.asset_instance_id) {
            break Err(SshBindingStatus::InvalidAssetInstance);
        }
        if current == target {
            asset_instance_id = Some(hop.asset_instance_id.clone());
        }
        if hop.protocol != "ssh" {
            break Err(SshBindingStatus::NonSsh);
        }

        let use_local_proxy = hop.use_local_proxy;
        hops.push(hop);
        let Some(next) = next else {
            let local_proxy = if use_local_proxy {
                tx.query_row(
                    "SELECT value FROM app_config WHERE key = ?1 AND deleted_at IS NULL",
                    [LOCAL_PROXY_CONFIG_KEY],
                    |row| row.get(0),
                )
                .optional()?
            } else {
                None
            };
            break Ok(SshRouteSnapshot { hops, local_proxy });
        };
        if let Err(status) = validate_bastion_hop(&chain, next) {
            break Err(status);
        }
        chain.push(next);
        current = next;
    };
    drop(stmt);
    Ok(SshRouteRead {
        asset_instance_id,
        route,
    })
}

#[cfg(test)]
mod tests;
