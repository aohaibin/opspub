use std::num::NonZeroU64;

use super::{
    map_database_connection_row, AppError, Database, DatabaseConnection, OptionalExtension,
    DATABASE_CONNECTION_COLUMNS,
};

/// 只供宿主在请求前预置，不能随通用连接模型返回 IPC。
pub(crate) struct MqttSnapshot {
    pub(crate) connection: DatabaseConnection,
    pub(crate) config_generation: NonZeroU64,
    pub(crate) credential_generation: NonZeroU64,
}

impl Database {
    pub(crate) fn mqtt_snapshot(&self, id: i64) -> Result<Option<MqttSnapshot>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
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
                    })
                },
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests;
