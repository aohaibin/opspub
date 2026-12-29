use std::num::NonZeroU64;

#[cfg(feature = "mqtt-observation")]
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};
#[cfg(feature = "mqtt-observation")]
use tokio::sync::watch;

use super::{
    map_database_connection_row, AppError, Database, DatabaseConnection, OptionalExtension,
    DATABASE_CONNECTION_COLUMNS,
};

/// 只供宿主在请求前预置，不能随通用连接模型返回 IPC。
pub(crate) struct MqttSnapshot {
    pub(crate) connection: DatabaseConnection,
    pub(crate) config_generation: NonZeroU64,
    pub(crate) credential_generation: NonZeroU64,
    #[cfg(feature = "mqtt-observation")]
    pub(crate) epoch: MqttEpoch,
}

// 同一实例同一连接共用唯一发送端。撤销只销毁它，再次绑定创建全新通道，
// 因此旧接收端即使错过了变更瞬间，也没有重新变为有效的路径。
#[cfg(feature = "mqtt-observation")]
#[derive(Clone)]
pub(crate) struct MqttEpoch(watch::Receiver<()>);

#[cfg(feature = "mqtt-observation")]
impl MqttEpoch {
    pub(crate) fn current(&self) -> bool {
        matches!(self.0.has_changed(), Ok(false))
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0) && self.current()
    }

    pub(crate) async fn revoked(&self) {
        let _ = self.0.clone().changed().await;
    }
}

#[cfg(feature = "mqtt-observation")]
#[derive(Default)]
pub(super) struct MqttEpochs(Mutex<EpochState>);

#[cfg(feature = "mqtt-observation")]
#[derive(Default)]
struct EpochState {
    active: HashMap<i64, watch::Sender<()>>,
    restoring: bool,
}

#[cfg(feature = "mqtt-observation")]
impl MqttEpochs {
    fn state(&self) -> Result<MutexGuard<'_, EpochState>, AppError> {
        self.0.lock().map_err(|e| AppError::Custom(e.to_string()))
    }

    fn available(&self) -> Result<MutexGuard<'_, EpochState>, AppError> {
        let state = self.state()?;
        if state.restoring {
            return Err(AppError::ResourceAuthRequired("工作区正在恢复".into()));
        }
        Ok(state)
    }

    pub(super) fn revoke(&self, id: i64) -> Result<(), AppError> {
        self.state()?.active.remove(&id);
        Ok(())
    }

    pub(super) fn begin_restore(&self) -> Result<RestoreGuard<'_>, AppError> {
        // 不跨恢复过程持有此锁，避免与写入路径的 SQLite 连接锁形成反向锁序。
        let mut state = self.available()?;
        state.restoring = true;
        state.active.clear();
        Ok(RestoreGuard(self))
    }
}

#[cfg(feature = "mqtt-observation")]
pub(super) struct RestoreGuard<'a>(&'a MqttEpochs);

#[cfg(feature = "mqtt-observation")]
impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state() {
            state.restoring = false;
        }
    }
}

impl Database {
    pub(crate) fn mqtt_snapshot(&self, id: i64) -> Result<Option<MqttSnapshot>, AppError> {
        #[cfg(feature = "mqtt-observation")]
        drop(self.mqtt_epochs.available()?);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        // 等待连接期间恢复可能开始。读取和绑定共用临界区，禁止旧行配上恢复后的新通道。
        #[cfg(feature = "mqtt-observation")]
        let mut epochs = self.mqtt_epochs.available()?;
        // 单条查询保证即使另一个数据库句柄正在轮换凭据，连接与代次仍属于同一次提交。
        // LEFT JOIN 使缺失代次的存量行解码失败，不能把它当成新连接重新编号。
        Ok(conn
            .query_row(
                &format!(
                    "SELECT {DATABASE_CONNECTION_COLUMNS}, config_generation, credential_generation
                     FROM database_connections LEFT JOIN mqtt_connection_generations
                       ON connection_id = id
                     WHERE id = ?1 AND id > 0 AND lower(trim(engine)) = 'mqtt'"
                ),
                [id],
                |row| {
                    let generation = |name: &str| {
                        let index = row.as_ref().column_index(name)?;
                        NonZeroU64::new(row.get(index)?)
                            .ok_or(rusqlite::Error::IntegralValueOutOfRange(index, 0))
                    };
                    Ok(MqttSnapshot {
                        connection: map_database_connection_row(row)?,
                        config_generation: generation("config_generation")?,
                        credential_generation: generation("credential_generation")?,
                        #[cfg(feature = "mqtt-observation")]
                        epoch: MqttEpoch(
                            epochs
                                .active
                                .entry(id)
                                .or_insert_with(|| watch::channel(()).0)
                                .subscribe(),
                        ),
                    })
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests;
