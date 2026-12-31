use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::server_identity::{is_asset_instance_id, new_asset_instance_id};
use crate::error::AppError;

/// 当前 Schema 版本
pub const SCHEMA_VERSION: i32 = 33;

const MCP_ASSET_SCOPE_SCHEMA: &str = "
    CREATE TABLE mcp_asset_identities (
        server_id INTEGER PRIMARY KEY REFERENCES servers(id) ON DELETE CASCADE,
        generation INTEGER NOT NULL CHECK (typeof(generation) = 'integer' AND generation > 0)
    );
    CREATE TABLE mcp_token_asset_scopes (
        token_id INTEGER PRIMARY KEY REFERENCES mcp_tokens(id) ON DELETE CASCADE,
        source TEXT NOT NULL CHECK (source IN ('legacy_v17_snapshot', 'confirmed')),
        restore_disabled INTEGER NOT NULL DEFAULT 0 CHECK (restore_disabled IN (0, 1))
    );
    CREATE TABLE mcp_token_asset_grants (
        token_id INTEGER NOT NULL REFERENCES mcp_token_asset_scopes(token_id) ON DELETE CASCADE,
        server_id INTEGER NOT NULL REFERENCES mcp_asset_identities(server_id) ON DELETE CASCADE,
        asset_generation INTEGER NOT NULL
            CHECK (typeof(asset_generation) = 'integer' AND asset_generation > 0),
        PRIMARY KEY (token_id, server_id)
    );
    CREATE INDEX idx_mcp_token_asset_grants_server
        ON mcp_token_asset_grants(server_id);
";

const MCP_ASSET_SCOPE_TABLES: [&str; 3] = [
    "mcp_asset_identities",
    "mcp_token_asset_scopes",
    "mcp_token_asset_grants",
];

const V17_LEGACY_SCOPE_TEXT: &str = "
    UPDATE mcp_tokens
    SET server_scope = COALESCE(
        (SELECT group_concat(alias, ',') FROM servers WHERE protocol != 'rdp'),
        '__no_servers_at_migration__'
    )
    WHERE server_scope = '*';
    UPDATE mcp_tokens
    SET tool_scope = 'disk_usage,list_servers,port_check,service_status,system_info,tail_log'
    WHERE tool_scope IN ('*', 'readonly');
";

/// 获取数据库版本
pub fn get_version(conn: &Connection) -> Result<i32, AppError> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version)
}

/// 设置数据库版本
pub fn set_version(conn: &Connection, version: i32) -> Result<(), AppError> {
    conn.pragma_update(None, "user_version", version)?;
    Ok(())
}

pub(super) fn compatible_version(conn: &Connection) -> Result<i32, AppError> {
    let version = get_version(conn)?;

    if version > SCHEMA_VERSION {
        return Err(AppError::DatabaseTooNew {
            actual: version,
            supported: SCHEMA_VERSION,
        });
    }

    Ok(version)
}

/// 执行数据库迁移（备份恢复也会直接调用，必须独立检查版本）。
pub fn migrate(conn: &Connection) -> Result<(), AppError> {
    let mut version = compatible_version(conn)?;
    while version < SCHEMA_VERSION {
        match version {
            0 => migrate_v0_to_v1(conn)?,
            1 => migrate_v1_to_v2(conn)?,
            2 => migrate_v2_to_v3(conn)?,
            3 => migrate_v3_to_v4(conn)?,
            4 => migrate_v4_to_v5(conn)?,
            5 => migrate_v5_to_v6(conn)?,
            6 => migrate_v6_to_v7(conn)?,
            7 => migrate_v7_to_v8(conn)?,
            8 => migrate_v8_to_v9(conn)?,
            9 => migrate_v9_to_v10(conn)?,
            10 => migrate_v10_to_v11(conn)?,
            11 => migrate_v11_to_v12(conn)?,
            12 => migrate_v12_to_v13(conn)?,
            13 => migrate_v13_to_v14(conn)?,
            14 => migrate_v14_to_v15(conn)?,
            15 => migrate_v15_to_v16(conn)?,
            16 => migrate_v16_to_v17(conn)?,
            17 => migrate_v17_to_v18(conn)?,
            18 => migrate_v18_to_v19(conn)?,
            19 => migrate_v19_to_v20(conn)?,
            20 => migrate_v20_to_v21(conn)?,
            21 => migrate_v21_to_v22(conn)?,
            22 => migrate_v22_to_v23(conn)?,
            23 => migrate_v23_to_v24(conn)?,
            24 => migrate_v24_to_v25(conn)?,
            25 => migrate_v25_to_v26(conn)?,
            26 => migrate_v26_to_v27(conn)?,
            27 => migrate_v27_to_v28(conn)?,
            28 => migrate_v28_to_v29(conn)?,
            29 => migrate_v29_to_v30(conn)?,
            30 => migrate_v30_to_v31(conn)?,
            31 => migrate_v31_to_v32(conn)?,
            32 => migrate_v32_to_v33(conn)?,
            _ => {
                return Err(AppError::Custom(format!("未知的数据库版本: {}", version)));
            }
        }
        version = get_version(conn)?;
    }

    log::info!("数据库迁移完成, 当前版本: {}", version);
    Ok(())
}

/// v32 -> v33：为审批票保存后端确认的来源类型。v32 没有来源字段，申请方字段明确代表人员，
/// 因此旧票只能保守回填为人工申请，不能凭空授予后端服务身份。
fn migrate_v32_to_v33(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 32 {
        return Ok(());
    }
    tx.execute_batch(
        "ALTER TABLE ai_approval_tickets
             ADD COLUMN source_type TEXT NOT NULL DEFAULT 'human'
             CHECK(source_type IN ('human','backend_ai'));
         DROP TRIGGER IF EXISTS ai_ticket_immutable;
         CREATE TRIGGER ai_ticket_immutable
         BEFORE UPDATE OF ticket_id,request_id,requester,source_type,action_sha256,server_id,
             asset_instance_id,target_sha256,policy_revision,required_votes,requested_at,expires_at
         ON ai_approval_tickets BEGIN SELECT RAISE(ABORT,'immutable approval ticket'); END;",
    )?;
    set_version(&tx, 33)?;
    tx.commit()?;
    Ok(())
}

// 新票不写入 ai_approvals，旧的整数 ID 领取路径始终不可见。
fn migrate_v31_to_v32(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 31 {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_approval_tickets (
            ticket_id TEXT PRIMARY KEY NOT NULL,
            request_id TEXT NOT NULL UNIQUE,
            requester TEXT NOT NULL,
            action_sha256 BLOB NOT NULL CHECK(length(action_sha256)=32),
            server_id INTEGER NOT NULL,
            asset_instance_id TEXT NOT NULL,
            target_sha256 BLOB NOT NULL CHECK(length(target_sha256)=32),
            policy_revision TEXT NOT NULL,
            required_votes INTEGER NOT NULL CHECK(required_votes IN (1,2)),
            requested_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL CHECK(expires_at=requested_at+300),
            status TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending','approved','rejected','expired','claimed','invalidated')),
            claimed_at INTEGER,
            CHECK((status='claimed')=(claimed_at IS NOT NULL))
         ) STRICT;
         CREATE TABLE IF NOT EXISTS ai_approval_votes (
            ticket_id TEXT NOT NULL REFERENCES ai_approval_tickets(ticket_id),
            subject TEXT NOT NULL,
            decision TEXT NOT NULL CHECK(decision IN ('approve','reject')),
            decided_at INTEGER NOT NULL,
            PRIMARY KEY(ticket_id,subject)
         ) STRICT;
         CREATE TRIGGER IF NOT EXISTS ai_ticket_immutable
         BEFORE UPDATE OF ticket_id,request_id,requester,action_sha256,server_id,
             asset_instance_id,target_sha256,policy_revision,required_votes,requested_at,expires_at
         ON ai_approval_tickets BEGIN SELECT RAISE(ABORT,'immutable approval ticket'); END;
         CREATE TRIGGER IF NOT EXISTS ai_vote_immutable BEFORE UPDATE ON ai_approval_votes
         BEGIN SELECT RAISE(ABORT,'immutable approval vote'); END;",
    )?;
    set_version(&tx, 32)?;
    tx.commit()?;
    Ok(())
}

/// v30 -> v31：即使未启用观测功能，也要记录每次已保存 MQTT 连接的变更。
fn migrate_v30_to_v31(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 30 {
        return Ok(());
    }
    // 删除连接时保留两个计数器，只有与当前连接联查才能取到有效版本。
    // 同 ID 再建必须同时推进两者；溢出会令 SQLite 转为 REAL，由类型约束拒绝整次写入。
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS mqtt_connection_generations (
             connection_id INTEGER PRIMARY KEY,
             config_generation INTEGER NOT NULL
                 CHECK (typeof(config_generation) = 'integer' AND config_generation > 0),
             credential_generation INTEGER NOT NULL
                 CHECK (typeof(credential_generation) = 'integer' AND credential_generation > 0)
         );
         INSERT INTO mqtt_connection_generations
             (connection_id, config_generation, credential_generation)
         SELECT id, 1, 1 FROM database_connections WHERE lower(trim(engine)) = 'mqtt'
         ON CONFLICT(connection_id) DO NOTHING;
         CREATE TRIGGER IF NOT EXISTS mqtt_connection_insert AFTER INSERT ON database_connections
         WHEN lower(trim(NEW.engine)) = 'mqtt'
         BEGIN
             INSERT INTO mqtt_connection_generations VALUES (NEW.id, 1, 1)
             ON CONFLICT(connection_id) DO UPDATE SET
                 config_generation = config_generation + 1,
                 credential_generation = credential_generation + 1;
         END;
         CREATE TRIGGER IF NOT EXISTS mqtt_connection_update AFTER UPDATE ON database_connections
         WHEN lower(trim(NEW.engine)) = 'mqtt'
         BEGIN
             SELECT RAISE(ABORT, 'missing MQTT generations')
             WHERE OLD.id = NEW.id AND lower(trim(OLD.engine)) = 'mqtt'
               AND NOT EXISTS (SELECT 1 FROM mqtt_connection_generations WHERE connection_id = OLD.id);
             INSERT INTO mqtt_connection_generations VALUES (NEW.id, 1, 1)
             ON CONFLICT(connection_id) DO UPDATE SET
                 config_generation = config_generation + 1,
                 credential_generation = credential_generation +
                     (OLD.id != NEW.id OR lower(trim(OLD.engine)) != 'mqtt'
                      OR OLD.credentials_ref IS NOT NEW.credentials_ref);
         END;",
    )?;
    set_version(&tx, 31)?;
    tx.commit()?;
    Ok(())
}

/// v28 -> v29：执行终态与待写审计同事务保存，重试只补写审计。
fn migrate_v28_to_v29(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 28 {
        return Ok(());
    }
    migrate_k27_audit_schema(&tx)?;
    set_version(&tx, 29)?;
    tx.commit()?;
    Ok(())
}

/// 两套 v29 结构在此汇合。保留已写入的审计与凭据代次，仅补齐缺失结构。
fn migrate_v29_to_v30(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 29 {
        return Ok(());
    }

    let generation_type: Option<String> = tx
        .query_row(
            "SELECT type FROM pragma_table_info('servers') WHERE name='ssh_credential_generation'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if generation_type
        .as_ref()
        .is_some_and(|kind| !kind.eq_ignore_ascii_case("TEXT"))
    {
        return Err(AppError::Custom(
            "v30 数据库兼容性错误：servers.ssh_credential_generation 类型不兼容".into(),
        ));
    }

    // 部分 v29 快照可能有 outbox，却缺任务列或待写记录。
    migrate_k27_audit_schema(&tx)?;
    if generation_type.is_none() {
        // 旧资产没有绑定代次。保留原 SSH 迁移的可空 TEXT 定义。
        tx.execute_batch("ALTER TABLE servers ADD COLUMN ssh_credential_generation TEXT;")?;
    }
    set_version(&tx, 30)?;
    tx.commit()?;
    Ok(())
}

fn migrate_k27_audit_schema(tx: &Transaction<'_>) -> Result<(), AppError> {
    use sha2::{Digest, Sha256};

    const OUTBOX_DDL: &str = "CREATE TABLE mcp_execution_audits (
        approval_id INTEGER NOT NULL,
        event_type TEXT NOT NULL CHECK (event_type='execution_finished'),
        task_id TEXT NOT NULL,
        server_id INTEGER NOT NULL,
        command_sha256 TEXT NOT NULL,
        result TEXT NOT NULL CHECK (result IN ('success','failed','cancelled')),
        executed_at INTEGER NOT NULL,
        status TEXT NOT NULL CHECK (status IN ('pending','failed','persisted')),
        PRIMARY KEY (approval_id, event_type)
    )";
    let outbox_ddl: Option<String> = tx
        .query_row(
            "SELECT sql FROM main.sqlite_schema
             WHERE type IN ('table', 'view') AND name='mcp_execution_audits' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match outbox_ddl {
        None => tx.execute_batch(OUTBOX_DDL)?,
        Some(sql) if sql.split_whitespace().eq(OUTBOX_DDL.split_whitespace()) => {}
        // 缺失字段的已有行不能安全重建。保留原表和版本供修复后重试。
        Some(_) => return Err(AppError::Custom(
            "K27 数据库兼容性错误：mcp_execution_audits 定义不兼容，请备份数据库并联系支持修复".into(),
        )),
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS audit_logs (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             server_alias TEXT NOT NULL,
             command TEXT NOT NULL,
             user TEXT NOT NULL DEFAULT 'system',
             result TEXT NOT NULL DEFAULT 'success',
             created_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
         );",
    )?;
    for column in ["id", "server_alias", "command", "user", "result", "created_at"] {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('audit_logs') WHERE name=?1)",
            [column], |row| row.get(0),
        )?;
        if !present {
            return Err(AppError::Custom(format!(
                "v29 数据库兼容性错误：audit_logs 缺少 {column}，请备份数据库并联系支持修复"
            )));
        }
    }
    for (table, column, definition) in [
        ("audit_logs", "task_id", "TEXT"),
        ("audit_logs", "approval_id", "INTEGER"),
        ("audit_logs", "event_type", "TEXT"),
        ("mcp_operation_tasks", "audit_status", "TEXT"),
        ("mcp_operation_tasks", "execution_audit", "TEXT"),
    ] {
        let existing: Option<String> = tx.query_row(
            "SELECT type FROM pragma_table_info(?1) WHERE name=?2",
            rusqlite::params![table, column], |row| row.get(0),
        ).optional()?;
        match existing {
            Some(kind) if kind.eq_ignore_ascii_case(definition) => {}
            Some(_) => return Err(AppError::Custom(format!(
                "v29 数据库兼容性错误：{table}.{column} 类型不兼容，请备份数据库并联系支持修复"
            ))),
            None => { tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"))?; }
        }
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_audit_logs_server ON audit_logs(server_alias);
         CREATE INDEX IF NOT EXISTS idx_audit_logs_time ON audit_logs(created_at);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_audit_logs_approval_event
         ON audit_logs(approval_id,event_type)",
    )?;
    // 同名索引会让 IF NOT EXISTS 跳过创建，仍须保证补写可以按关联键去重。
    let approval_index_compatible: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_index_list('audit_logs', 'main')
             WHERE name='idx_audit_logs_approval_event' COLLATE NOCASE
               AND \"unique\"=1 AND partial=0
         ) AND (
             SELECT count(*)=2 AND count(CASE WHEN
                 (seqno=0 AND name='approval_id' COLLATE NOCASE
                  OR seqno=1 AND name='event_type' COLLATE NOCASE)
                 AND coll='BINARY' COLLATE NOCASE THEN 1 END)=2
             FROM pragma_index_xinfo('idx_audit_logs_approval_event', 'main')
             WHERE \"key\"=1
         )",
        [],
        |row| row.get(0),
    )?;
    if !approval_index_compatible {
        return Err(AppError::Custom(
            "K27 数据库兼容性错误：idx_audit_logs_approval_event 定义不兼容，请备份数据库并联系支持修复".into(),
        ));
    }
    // 旧终态也可补齐关联审计。旧 audit_logs 没有关联键，保留原记录供追溯。
    let has_approvals: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ai_approvals')",
        [],
        |row| row.get(0),
    )?;
    let legacy = if has_approvals {
        for column in ["id", "server_id", "command", "status"] {
            let present: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ai_approvals') WHERE name=?1)",
                [column], |row| row.get(0),
            )?;
            if !present {
                return Err(AppError::Custom(format!(
                    "v29 数据库兼容性错误：ai_approvals 缺少 {column}，请备份数据库并联系支持修复"
                )));
            }
        }
        let finished_at_present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ai_approvals') WHERE name='finished_at')",
            [], |row| row.get(0),
        )?;
        if !finished_at_present {
            tx.execute_batch("ALTER TABLE ai_approvals ADD COLUMN finished_at INTEGER")?;
            tx.execute_batch(
                "UPDATE ai_approvals SET finished_at=(
                     SELECT t.updated_at FROM mcp_operation_tasks t
                     JOIN mcp_approval_bindings b ON b.task_id=t.id
                     WHERE b.approval_id=ai_approvals.id
                       AND t.status IN ('succeeded','failed','cancelled'))
                 WHERE status IN ('completed','failed')",
            )?;
        }
        // 已有 outbox 保存执行时的摘要与时间戳。任务列缺失时使用这些原值。
        tx.execute_batch(
            "UPDATE mcp_operation_tasks AS t
             SET audit_status=COALESCE(t.audit_status,a.status),
                 execution_audit=COALESCE(t.execution_audit,json_object(
                    'approvalId',a.approval_id,'eventType',a.event_type,'taskId',a.task_id,
                    'serverId',a.server_id,'commandSha256',a.command_sha256,
                    'result',a.result,'executedAt',a.executed_at))
             FROM mcp_approval_bindings b JOIN mcp_execution_audits a ON a.approval_id=b.approval_id
             WHERE b.task_id=t.id AND b.token_id=t.token_id AND a.task_id=t.id
               AND t.status IN ('succeeded','failed','cancelled')
               AND (t.audit_status IS NULL OR t.execution_audit IS NULL);",
        )?;
        let mut stmt = tx.prepare(
            "SELECT a.id,t.id,a.server_id,a.command,t.status,a.finished_at
             FROM mcp_operation_tasks t
             JOIN mcp_approval_bindings b ON b.task_id=t.id AND b.token_id=t.token_id
             JOIN ai_approvals a ON a.id=b.approval_id
             WHERE t.status IN ('succeeded','failed','cancelled')
               AND a.status IN ('completed','failed') AND a.finished_at IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM mcp_execution_audits o
                               WHERE o.approval_id=a.id AND o.event_type='execution_finished')
               AND t.execution_audit IS NULL
               AND (t.status='succeeded' OR EXISTS (
                   SELECT 1 FROM mcp_operation_task_steps s
                   WHERE s.task_id=t.id AND s.started_at IS NOT NULL))",
        )?;
        let rows = stmt.query_map([], |row| Ok((
            row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, i64>(5)?,
        )))?.collect::<Result<Vec<_>, _>>()?;
        rows
    } else {
        // 早期按模块迁移的数据库可能只有任务表，尚未创建审批及审计表。
        Vec::new()
    };
    for (approval_id, task_id, server_id, command, status, executed_at) in legacy {
        let result = match status.as_str() {
            "succeeded" => "success",
            "cancelled" => "cancelled",
            _ => "failed",
        };
        let command_hash = format!("{:x}", Sha256::digest(command.as_bytes()));
        let payload = serde_json::json!({
            "approvalId": approval_id, "eventType": "execution_finished", "taskId": task_id,
            "serverId": server_id, "commandSha256": command_hash,
            "result": result, "executedAt": executed_at,
        }).to_string();
        tx.execute(
            "UPDATE mcp_operation_tasks SET audit_status=COALESCE(audit_status,'pending'),
                    execution_audit=?2 WHERE id=?1",
            rusqlite::params![task_id, payload],
        )?;
        tx.execute(
            "INSERT INTO mcp_execution_audits
             (approval_id,event_type,task_id,server_id,command_sha256,result,executed_at,status)
             VALUES (?1,'execution_finished',?2,?3,?4,?5,?6,'pending')",
            rusqlite::params![approval_id, task_id, server_id,
                command_hash, result, executed_at],
        )?;
    }
    Ok(())
}

/// v27 -> v28：保存统一连接请求的结果标识，删除连接时仍保留已使用的请求 ID。
fn migrate_v27_to_v28(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 27 {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE resource_connection_save_requests (
            request_id TEXT NOT NULL PRIMARY KEY,
            connection_id INTEGER UNIQUE REFERENCES database_connections(id) ON DELETE SET NULL
        );",
    )?;
    set_version(&tx, 28)?;
    tx.commit()?;
    Ok(())
}

/// v26 -> v27：为现有服务器分配独立于数字行 ID 的资产实例标识。
fn migrate_v26_to_v27(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 26 {
        return Ok(());
    }

    let has_column: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('servers') WHERE name = 'asset_instance_id')",
        [],
        |row| row.get(0),
    )?;
    if !has_column {
        // 追加列保持快照整表复制的列顺序，安装约束前在事务内补齐旧行。
        tx.execute_batch("ALTER TABLE servers ADD COLUMN asset_instance_id TEXT NOT NULL DEFAULT '';")?;
    }

    let rows = {
        let mut stmt = tx.prepare(
            "SELECT id, CASE WHEN typeof(asset_instance_id) = 'text'
                         AND COUNT(*) OVER (PARTITION BY asset_instance_id COLLATE BINARY) = 1
                         THEN asset_instance_id END FROM servers",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    // 重复组中任何一行的旧归属都无法确定，整组重新分配。
    let mut update = tx.prepare("UPDATE servers SET asset_instance_id = ?1 WHERE id = ?2")?;
    for (id, instance) in rows {
        if !instance.as_deref().is_some_and(is_asset_instance_id) {
            update.execute(rusqlite::params![new_asset_instance_id(), id])?;
        }
    }
    drop(update);

    tx.execute_batch(
        "CREATE UNIQUE INDEX idx_servers_asset_instance_id ON servers(asset_instance_id COLLATE BINARY);
         CREATE TRIGGER servers_asset_instance_id_required BEFORE INSERT ON servers
         WHEN typeof(NEW.asset_instance_id) != 'text'
           OR length(CAST(NEW.asset_instance_id AS BLOB)) != 36
           OR substr(NEW.asset_instance_id, 9, 1) != '-'
           OR substr(NEW.asset_instance_id, 14, 1) != '-'
           OR substr(NEW.asset_instance_id, 19, 1) != '-'
           OR substr(NEW.asset_instance_id, 24, 1) != '-'
           OR length(replace(NEW.asset_instance_id, '-', '')) != 32
           OR replace(NEW.asset_instance_id, '-', '') GLOB '*[^0-9a-f]*'
           OR substr(NEW.asset_instance_id, 15, 1) != '4'
           OR substr(NEW.asset_instance_id, 20, 1) NOT GLOB '[89ab]'
         BEGIN
             SELECT RAISE(ABORT, 'invalid asset_instance_id');
         END;
         CREATE TRIGGER servers_asset_instance_id_immutable BEFORE UPDATE OF asset_instance_id ON servers
         WHEN NEW.asset_instance_id IS NOT OLD.asset_instance_id COLLATE BINARY
         BEGIN
             SELECT RAISE(ABORT, 'asset_instance_id is immutable');
         END;",
    )?;
    set_version(&tx, 27)?;
    tx.commit()?;
    Ok(())
}

/// v17 -> v18：将旧 MCP 通配范围固化为迁移时已有的服务器与只读工具。
fn migrate_v17_to_v18(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v17 -> v18（固定 MCP Token 授权快照）");
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 17 {
        return Ok(());
    }
    tx.execute_batch(MCP_ASSET_SCOPE_SCHEMA)?;
    // 先保存来源行，即使当时没有 SSH 资产也能识别已证空快照。
    tx.execute_batch(
        "INSERT INTO mcp_token_asset_scopes (token_id, source)
         SELECT id, 'legacy_v17_snapshot' FROM mcp_tokens WHERE server_scope = '*';
         INSERT INTO mcp_asset_identities (server_id, generation)
         SELECT id, 1 FROM servers
         WHERE protocol = 'ssh' AND EXISTS (SELECT 1 FROM mcp_token_asset_scopes);
         INSERT INTO mcp_token_asset_grants (token_id, server_id, asset_generation)
         SELECT scope.token_id, asset.server_id, asset.generation
         FROM mcp_token_asset_scopes AS scope CROSS JOIN mcp_asset_identities AS asset
         WHERE scope.source = 'legacy_v17_snapshot';",
    )?;
    tx.execute_batch(V17_LEGACY_SCOPE_TEXT)?;
    set_version(&tx, 18)?;
    tx.commit()?;
    Ok(())
}

/// v25 -> v26：承接结构化快照，只有旧文本的记录保持未证状态。
fn migrate_v25_to_v26(conn: &Connection) -> Result<(), AppError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if get_version(&tx)? != 25 {
        return Ok(());
    }
    let existing = mcp_asset_scope_schema(&tx)?;
    if existing.is_empty() {
        // 没有来源行表示待重签。
        tx.execute_batch(MCP_ASSET_SCOPE_SCHEMA)?;
    } else {
        // 让 SQLite 用同一份 DDL 生成基准，比较列、约束和索引的持久化定义。
        let reference = Connection::open_in_memory()?;
        reference.execute_batch(MCP_ASSET_SCOPE_SCHEMA)?;
        if existing != mcp_asset_scope_schema(&reference)? {
            return Err(AppError::Custom("MCP 资产授权快照结构与迁移定义不符".into()));
        }
        for table in MCP_ASSET_SCOPE_TABLES {
            let has_violation: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_foreign_key_check(?1, 'main'))",
                [table],
                |row| row.get(0),
            )?;
            if has_violation {
                return Err(AppError::Custom(format!(
                    "MCP 资产授权快照外键校验失败（{table}）"
                )));
            }
        }
    }
    set_version(&tx, 26)?;
    tx.commit()?;
    Ok(())
}

type SchemaObject = (String, String, Option<String>);

fn mcp_asset_scope_schema(conn: &Connection) -> Result<Vec<SchemaObject>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT type, name, sql FROM main.sqlite_schema
         WHERE tbl_name IN (?1, ?2, ?3)
         ORDER BY type, name",
    )?;
    let objects = stmt
        .query_map(MCP_ASSET_SCOPE_TABLES, |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(objects)
}

/// v18 -> v19：持久化外部 MCP 操作任务与有序步骤。
fn migrate_v18_to_v19(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v18 -> v19（MCP 操作任务）");
    conn.execute_batch(
        "BEGIN;
        CREATE TABLE mcp_operation_tasks (
            id TEXT PRIMARY KEY,
            token_id INTEGER NOT NULL REFERENCES mcp_tokens(id) ON DELETE RESTRICT,
            source_client TEXT NOT NULL,
            idempotency_key TEXT NOT NULL,
            request_sha256 TEXT NOT NULL,
            plan_id TEXT REFERENCES action_plans(id) ON DELETE SET NULL,
            summary TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN (
                'draft','pending_approval','queued','executing','verifying','succeeded',
                'failed','rejected','expired','cancelled','unknown'
            )),
            error_code TEXT,
            result TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            UNIQUE(token_id, idempotency_key)
        );
        CREATE INDEX idx_mcp_operation_tasks_status ON mcp_operation_tasks(status, expires_at);
        CREATE INDEX idx_mcp_operation_tasks_token ON mcp_operation_tasks(token_id, created_at DESC);
        CREATE TABLE mcp_operation_task_steps (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES mcp_operation_tasks(id) ON DELETE CASCADE,
            sequence INTEGER NOT NULL,
            kind TEXT NOT NULL,
            target_server_id INTEGER,
            status TEXT NOT NULL CHECK (status IN ('pending','running','succeeded','failed','skipped','unknown')),
            input_sha256 TEXT NOT NULL,
            result TEXT,
            exit_code INTEGER,
            started_at INTEGER,
            finished_at INTEGER,
            UNIQUE(task_id, sequence)
        );
        CREATE INDEX idx_mcp_operation_task_steps_task ON mcp_operation_task_steps(task_id, sequence);
        PRAGMA user_version=19;
        COMMIT;",
    )?;
    Ok(())
}

/// v19 -> v20：支持只生成计划、不执行的 MCP 草稿状态。
fn migrate_v19_to_v20(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v19 -> v20（MCP 计划草稿）");
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
        BEGIN;
        ALTER TABLE mcp_operation_task_steps RENAME TO mcp_operation_task_steps_v19;
        ALTER TABLE mcp_operation_tasks RENAME TO mcp_operation_tasks_v19;
        CREATE TABLE mcp_operation_tasks (
            id TEXT PRIMARY KEY,
            token_id INTEGER NOT NULL REFERENCES mcp_tokens(id) ON DELETE RESTRICT,
            source_client TEXT NOT NULL,
            idempotency_key TEXT NOT NULL,
            request_sha256 TEXT NOT NULL,
            plan_id TEXT REFERENCES action_plans(id) ON DELETE SET NULL,
            summary TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN (
                'draft','pending_approval','queued','executing','verifying','succeeded',
                'failed','rejected','expired','cancelled','unknown'
            )),
            error_code TEXT,
            result TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            UNIQUE(token_id, idempotency_key)
        );
        INSERT INTO mcp_operation_tasks SELECT * FROM mcp_operation_tasks_v19;
        CREATE TABLE mcp_operation_task_steps (
            id TEXT PRIMARY KEY,
            task_id TEXT NOT NULL REFERENCES mcp_operation_tasks(id) ON DELETE CASCADE,
            sequence INTEGER NOT NULL,
            kind TEXT NOT NULL,
            target_server_id INTEGER,
            status TEXT NOT NULL CHECK (status IN ('pending','running','succeeded','failed','skipped','unknown')),
            input_sha256 TEXT NOT NULL,
            result TEXT,
            exit_code INTEGER,
            started_at INTEGER,
            finished_at INTEGER,
            UNIQUE(task_id, sequence)
        );
        INSERT INTO mcp_operation_task_steps SELECT * FROM mcp_operation_task_steps_v19;
        DROP TABLE mcp_operation_task_steps_v19;
        DROP TABLE mcp_operation_tasks_v19;
        CREATE INDEX idx_mcp_operation_tasks_status ON mcp_operation_tasks(status, expires_at);
        CREATE INDEX idx_mcp_operation_tasks_token ON mcp_operation_tasks(token_id, created_at DESC);
        CREATE INDEX idx_mcp_operation_task_steps_task ON mcp_operation_task_steps(task_id, sequence);
        PRAGMA user_version=20;
        COMMIT;
        PRAGMA foreign_keys=ON;",
    )?;
    Ok(())
}

/// v20 -> v21：将技能索引快照关联到 MCP 计划草稿。
fn migrate_v20_to_v21(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v20 -> v21（MCP 计划技能关联）");
    conn.execute_batch(
        "BEGIN;
        ALTER TABLE mcp_operation_tasks ADD COLUMN skill_ids TEXT NOT NULL DEFAULT '[]';
        PRAGMA user_version=21;
        COMMIT;",
    )?;
    Ok(())
}

/// v21 -> v22：将 MCP 来源与 Token 绑定到桌面审批记录。
fn migrate_v21_to_v22(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "BEGIN;
        CREATE TABLE mcp_approval_bindings (
            approval_id INTEGER PRIMARY KEY REFERENCES ai_approvals(id) ON DELETE CASCADE,
            task_id TEXT NOT NULL UNIQUE REFERENCES mcp_operation_tasks(id) ON DELETE RESTRICT,
            token_id INTEGER NOT NULL REFERENCES mcp_tokens(id) ON DELETE RESTRICT,
            source_client TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX idx_mcp_approval_bindings_token ON mcp_approval_bindings(token_id);
        PRAGMA user_version=22;
        COMMIT;",
    )?;
    Ok(())
}

/// v22 -> v23：持久化审批计划中的有序命令及逐步验证快照。
fn migrate_v22_to_v23(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "BEGIN;
        CREATE TABLE action_plan_execution_steps (
            id TEXT PRIMARY KEY,
            plan_id TEXT NOT NULL REFERENCES action_plans(id) ON DELETE CASCADE,
            sequence_no INTEGER NOT NULL,
            label TEXT NOT NULL,
            action TEXT NOT NULL,
            command TEXT NOT NULL,
            command_sha256 TEXT NOT NULL,
            verification_command TEXT,
            verification_sha256 TEXT,
            UNIQUE(plan_id, sequence_no)
        );
        CREATE INDEX idx_action_plan_execution_steps_plan
            ON action_plan_execution_steps(plan_id, sequence_no);
        PRAGMA user_version=23;
        COMMIT;",
    )?;
    Ok(())
}

/// v23 -> v24：记录来源是否在写入前经过安全投影，旧记录默认待遮蔽。
fn migrate_v23_to_v24(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "BEGIN;
        ALTER TABLE sensitive_entries ADD COLUMN source_projected INTEGER NOT NULL DEFAULT 0
            CHECK (source_projected IN (0, 1));
        PRAGMA user_version=24;
        COMMIT;",
    )?;
    Ok(())
}

/// v24 -> v25：增加资源元数据并保留旧连接字段。
fn migrate_v24_to_v25(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "BEGIN;
        ALTER TABLE database_connections ADD COLUMN category TEXT NOT NULL DEFAULT 'sql';
        ALTER TABLE database_connections ADD COLUMN connection_mode TEXT NOT NULL DEFAULT 'native';
        ALTER TABLE database_connections ADD COLUMN capabilities_json TEXT NOT NULL DEFAULT '{}';
        ALTER TABLE database_connections ADD COLUMN driver TEXT NOT NULL DEFAULT '';
        ALTER TABLE database_connections ADD COLUMN namespace TEXT NOT NULL DEFAULT '';
        ALTER TABLE database_connections ADD COLUMN credentials_ref TEXT NOT NULL DEFAULT '';
        ALTER TABLE database_connections ADD COLUMN tls_config TEXT NOT NULL DEFAULT '{}';
        UPDATE database_connections
        SET category = CASE lower(engine)
                WHEN 'redis' THEN 'key-value'
                WHEN 'mongo' THEN 'document'
                WHEN 'mongodb' THEN 'document'
                WHEN 'couchdb' THEN 'document'
                WHEN 'elasticsearch' THEN 'search'
                WHEN 'opensearch' THEN 'search'
                WHEN 'kafka' THEN 'message-queue'
                WHEN 'rabbitmq' THEN 'message-queue'
                WHEN 'mqtt' THEN 'message-queue'
                WHEN 'nats' THEN 'message-queue'
                WHEN 'minio' THEN 'object-storage'
                ELSE 'sql'
            END,
            connection_mode = CASE lower(engine)
                WHEN 'postgres' THEN 'remote-cli'
                WHEN 'postgresql' THEN 'remote-cli'
                WHEN 'clickhouse' THEN 'remote-cli'
                WHEN 'redis' THEN 'remote-cli'
                WHEN 'mongo' THEN 'remote-cli'
                WHEN 'mongodb' THEN 'remote-cli'
                ELSE 'native'
            END,
            driver = CASE lower(engine)
                WHEN 'postgres' THEN 'psql'
                WHEN 'postgresql' THEN 'psql'
                WHEN 'redis' THEN 'redis-cli'
                WHEN 'mongo' THEN 'mongosh'
                WHEN 'mongodb' THEN 'mongosh'
                WHEN 'clickhouse' THEN 'clickhouse-client'
                WHEN 'sqlite' THEN 'sqlite-native'
                WHEN 'mysql' THEN 'mysql-native'
                WHEN 'mariadb' THEN 'mariadb-native'
                WHEN 'oracle' THEN 'oracle-native'
                WHEN 'sqlserver' THEN 'sqlserver-native'
                ELSE 'unavailable'
            END,
            namespace = database_name,
            credentials_ref = 'database-' || id,
            tls_config = '{}';
        PRAGMA user_version=25;
        COMMIT;",
    )?;
    Ok(())
}

fn migrate_v16_to_v17(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch("BEGIN; ALTER TABLE servers ADD COLUMN connection_options TEXT NOT NULL DEFAULT '{}'; PRAGMA user_version=17; COMMIT;")?;
    Ok(())
}

fn migrate_v15_to_v16(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch("BEGIN; ALTER TABLE servers ADD COLUMN protocol TEXT NOT NULL DEFAULT 'ssh' CHECK (protocol IN ('ssh','rdp')); PRAGMA user_version=16; COMMIT;")?;
    Ok(())
}

/// v0 -> v1: 初始化表结构
fn migrate_v0_to_v1(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v0 -> v1");

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS app_config (
            key         TEXT PRIMARY KEY,
            value       TEXT NOT NULL,
            created_at  TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            updated_at  TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );

        INSERT OR IGNORE INTO app_config (key, value) VALUES ('theme', 'dark');
        INSERT OR IGNORE INTO app_config (key, value) VALUES ('language', 'zh-CN');
        INSERT OR IGNORE INTO app_config (key, value) VALUES ('sidebar_collapsed', 'false');
        ",
    )?;

    set_version(conn, 1)?;
    Ok(())
}

/// v1 -> v2: 添加软删除支持
fn migrate_v1_to_v2(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v1 -> v2（软删除支持）");

    conn.execute_batch(
        "
        ALTER TABLE app_config ADD COLUMN deleted_at TEXT DEFAULT NULL;
        ",
    )?;

    set_version(conn, 2)?;
    Ok(())
}

/// v2 -> v3: 添加服务器资产表
fn migrate_v2_to_v3(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v2 -> v3（服务器资产）");

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS servers (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            alias        TEXT NOT NULL UNIQUE,
            hostname     TEXT NOT NULL,
            port         INTEGER NOT NULL DEFAULT 22,
            username     TEXT NOT NULL DEFAULT 'root',
            auth_type    TEXT NOT NULL DEFAULT 'password',
            tags         TEXT NOT NULL DEFAULT '[]',
            `group`      TEXT NOT NULL DEFAULT '默认',
            ai_policy    TEXT NOT NULL DEFAULT 'trusted',
            os_type      TEXT NOT NULL DEFAULT 'linux',
            created_at   TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            updated_at   TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );

        CREATE INDEX IF NOT EXISTS idx_servers_alias ON servers(alias);
        CREATE INDEX IF NOT EXISTS idx_servers_group ON servers(`group`);
        CREATE INDEX IF NOT EXISTS idx_servers_policy ON servers(ai_policy);
        ",
    )?;

    set_version(conn, 3)?;
    Ok(())
}

/// v3 -> v4: 添加审核日志表和告警规则表
fn migrate_v3_to_v4(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v3 -> v4（审核日志 + 告警规则）");

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS audit_logs (
            id             INTEGER PRIMARY KEY AUTOINCREMENT,
            server_alias   TEXT NOT NULL,
            command        TEXT NOT NULL,
            user           TEXT NOT NULL DEFAULT 'system',
            result         TEXT NOT NULL DEFAULT 'success',
            created_at     TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );

        CREATE INDEX IF NOT EXISTS idx_audit_logs_server ON audit_logs(server_alias);
        CREATE INDEX IF NOT EXISTS idx_audit_logs_time ON audit_logs(created_at);

        CREATE TABLE IF NOT EXISTS alert_rules (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            name        TEXT NOT NULL,
            metric      TEXT NOT NULL,
            threshold   TEXT NOT NULL,
            severity    TEXT NOT NULL DEFAULT 'warning',
            enabled     INTEGER NOT NULL DEFAULT 1,
            created_at  TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );
        ",
    )?;

    set_version(conn, 4)?;
    Ok(())
}

/// v4 -> v5: 服务器资产增强（收藏 / 系统架构 / 最近探活时间）
///
/// 字段语义（避免前端误判，特此注明）：
/// - `favorite`：左侧分组树「我的收藏」的数据来源，SQLite 无布尔类型，用 0/1 存储。
/// - `arch`：目标机 CPU 架构，由首次成功连通后写回。默认空串表示「尚未探测」，
///   前端应显示占位符，而不能把空串当成 linux/amd64。
/// - `last_used_at`：每次成功探活后刷新，供「最近用过」排序。NULL 表示从未使用过，
///   刻意不与 created_at 混用，否则新纳管但没连过的机器会错误地排在「最近用过」顶部。
fn migrate_v4_to_v5(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v4 -> v5（服务器资产增强）");

    conn.execute_batch(
        "
        ALTER TABLE servers ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE servers ADD COLUMN arch TEXT NOT NULL DEFAULT '';
        ALTER TABLE servers ADD COLUMN last_used_at TEXT DEFAULT NULL;

        CREATE INDEX IF NOT EXISTS idx_servers_favorite ON servers(favorite);
        ",
    )?;

    set_version(conn, 5)?;
    Ok(())
}

/// v5 -> v6: 持久化 SSH 主机身份与最近认证状态。
///
/// 这里只保存公开的主机指纹和非敏感结果摘要；密码、私钥内容及口令绝不落库。
fn migrate_v5_to_v6(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v5 -> v6（SSH 验证状态）");

    conn.execute_batch(
        "
        ALTER TABLE servers ADD COLUMN host_key_fingerprint TEXT NOT NULL DEFAULT '';
        ALTER TABLE servers ADD COLUMN last_connection_status TEXT NOT NULL DEFAULT 'unknown';
        ALTER TABLE servers ADD COLUMN last_connection_message TEXT NOT NULL DEFAULT '';
        ALTER TABLE servers ADD COLUMN last_connected_at TEXT DEFAULT NULL;

        CREATE INDEX IF NOT EXISTS idx_servers_connection_status
            ON servers(last_connection_status);
        ",
    )?;

    set_version(conn, 6)?;
    Ok(())
}

/// v6 -> v7: 添加 sudo 权限、本地代理、跳板机与 AI 专用账号支持
fn migrate_v6_to_v7(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移: v6 -> v7（服务器扩展属性：sudo/代理/跳板机/AI专用账号）");

    conn.execute_batch(
        "
        ALTER TABLE servers ADD COLUMN allow_sudo INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE servers ADD COLUMN use_local_proxy INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE servers ADD COLUMN bastion_id INTEGER DEFAULT NULL;
        ALTER TABLE servers ADD COLUMN ai_username TEXT NOT NULL DEFAULT '';
        ",
    )?;

    set_version(conn, 7)?;
    Ok(())
}

/// v7 -> v8：数据库连接元数据。密码由系统凭据管理器托管，不落 SQLite。
fn migrate_v7_to_v8(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v7 -> v8（数据库连接）");

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS database_connections (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            name            TEXT NOT NULL,
            server_id       INTEGER NOT NULL,
            engine          TEXT NOT NULL,
            host            TEXT NOT NULL,
            port            INTEGER NOT NULL,
            username        TEXT NOT NULL DEFAULT '',
            database_name   TEXT NOT NULL DEFAULT '',
            db_index        INTEGER NOT NULL DEFAULT 0,
            is_prod_protect INTEGER NOT NULL DEFAULT 0,
            prod_databases  TEXT NOT NULL DEFAULT '',
            prod_db_list    TEXT NOT NULL DEFAULT '',
            ssh_tunnel      INTEGER NOT NULL DEFAULT 0,
            ai_tier         TEXT NOT NULL DEFAULT 'default',
            created_at      TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            updated_at      TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );

        CREATE INDEX IF NOT EXISTS idx_database_connections_server
            ON database_connections(server_id);
        CREATE INDEX IF NOT EXISTS idx_database_connections_engine
            ON database_connections(engine);
        ",
    )?;

    set_version(conn, 8)?;
    Ok(())
}

/// v8 -> v9：AI 审批记录持久化；默认锁定由缺失的配置项表示。
fn migrate_v8_to_v9(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_approvals (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            server_id INTEGER NOT NULL,
            server_alias TEXT NOT NULL,
            action TEXT NOT NULL,
            command TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            requested_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            decided_at INTEGER,
            finished_at INTEGER,
            result TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_ai_approvals_status ON ai_approvals(status, expires_at);",
    )?;
    set_version(conn, 9)?;
    Ok(())
}

/// v9 -> v10：MCP Scoped Token 元数据。令牌密文存入系统凭据管理器，不落 SQLite。
fn migrate_v9_to_v10(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v9 -> v10（MCP 令牌）");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS mcp_tokens (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            client TEXT NOT NULL,
            server_scope TEXT NOT NULL DEFAULT '*',
            tool_scope TEXT NOT NULL DEFAULT 'readonly',
            expires_at TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            token_hint TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            revoked_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_mcp_tokens_status ON mcp_tokens(status, expires_at);",
    )?;
    set_version(conn, 10)?;
    Ok(())
}

/// v10 -> v11：敏感库只保存脱敏元数据，原始命中内容不落库。
fn migrate_v10_to_v11(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v10 -> v11（敏感库）");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sensitive_entries (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            server_id     INTEGER,
            server_alias  TEXT NOT NULL DEFAULT '',
            detected_at   TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            secret_type   TEXT NOT NULL,
            label         TEXT NOT NULL,
            masked_value  TEXT NOT NULL,
            source        TEXT NOT NULL,
            status        TEXT NOT NULL DEFAULT 'pending',
            value_hash    TEXT NOT NULL,
            match_count   INTEGER NOT NULL DEFAULT 1,
            created_at    TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
            updated_at    TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
        );
        CREATE INDEX IF NOT EXISTS idx_sensitive_entries_status
            ON sensitive_entries(status, detected_at);
        CREATE INDEX IF NOT EXISTS idx_sensitive_entries_type
            ON sensitive_entries(secret_type);
        CREATE INDEX IF NOT EXISTS idx_sensitive_entries_server
            ON sensitive_entries(server_id);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_sensitive_entries_dedup
            ON sensitive_entries(server_id, source, value_hash, status);",
    )?;
    set_version(conn, 11)?;
    Ok(())
}

/// v11 -> v12：结构化 AI 操作计划、批次、目标、验证步骤和审批事件。
fn migrate_v11_to_v12(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v11 -> v12（AI 操作计划与审批批次）");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS action_plans (
            id TEXT PRIMARY KEY,
            conversation_id TEXT,
            action TEXT NOT NULL,
            summary TEXT NOT NULL,
            original_request TEXT NOT NULL,
            original_command TEXT NOT NULL,
            normalized_command TEXT NOT NULL,
            command_sha256 TEXT NOT NULL,
            rule_version TEXT NOT NULL,
            risk_level TEXT NOT NULL,
            risk_reason TEXT NOT NULL,
            matched_rules TEXT NOT NULL DEFAULT '[]',
            requires_approval INTEGER NOT NULL DEFAULT 1,
            status TEXT NOT NULL DEFAULT 'draft',
            expires_at INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_action_plans_status_expiry
            ON action_plans(status, expires_at);
        CREATE INDEX IF NOT EXISTS idx_action_plans_conversation
            ON action_plans(conversation_id, created_at);

        CREATE TABLE IF NOT EXISTS action_plan_targets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            plan_id TEXT NOT NULL REFERENCES action_plans(id) ON DELETE CASCADE,
            server_id INTEGER NOT NULL,
            server_alias TEXT NOT NULL,
            sequence_no INTEGER NOT NULL,
            role TEXT NOT NULL DEFAULT 'target',
            status TEXT NOT NULL DEFAULT 'pending',
            result TEXT NOT NULL DEFAULT '',
            started_at INTEGER,
            finished_at INTEGER,
            UNIQUE(plan_id, server_id)
        );
        CREATE INDEX IF NOT EXISTS idx_action_plan_targets_status
            ON action_plan_targets(plan_id, status, sequence_no);

        CREATE TABLE IF NOT EXISTS approval_batches (
            id TEXT PRIMARY KEY,
            plan_id TEXT NOT NULL REFERENCES action_plans(id) ON DELETE CASCADE,
            mode TEXT NOT NULL DEFAULT 'single',
            canary_server_id INTEGER,
            status TEXT NOT NULL DEFAULT 'pending',
            expires_at INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            decided_at INTEGER,
            finished_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_approval_batches_status_expiry
            ON approval_batches(status, expires_at);

        CREATE TABLE IF NOT EXISTS plan_verifications (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            plan_id TEXT NOT NULL REFERENCES action_plans(id) ON DELETE CASCADE,
            target_id INTEGER REFERENCES action_plan_targets(id) ON DELETE CASCADE,
            step_id TEXT NOT NULL,
            label TEXT NOT NULL,
            command TEXT NOT NULL,
            expected_result TEXT NOT NULL DEFAULT '',
            required INTEGER NOT NULL DEFAULT 1,
            status TEXT NOT NULL DEFAULT 'pending',
            exit_code INTEGER,
            result_summary TEXT NOT NULL DEFAULT '',
            started_at INTEGER,
            finished_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_plan_verifications_status
            ON plan_verifications(plan_id, status);

        CREATE TABLE IF NOT EXISTS approval_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            plan_id TEXT NOT NULL REFERENCES action_plans(id) ON DELETE CASCADE,
            batch_id TEXT REFERENCES approval_batches(id) ON DELETE CASCADE,
            event_type TEXT NOT NULL,
            actor TEXT NOT NULL,
            details TEXT NOT NULL DEFAULT '',
            previous_hash TEXT NOT NULL DEFAULT '',
            event_hash TEXT NOT NULL DEFAULT '',
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_approval_events_plan
            ON approval_events(plan_id, id);",
    )?;
    set_version(conn, 12)?;
    Ok(())
}

/// v12 -> v13：后端统一策略规则库。前端安全页只管理规则，不作为最终执行依据。
fn migrate_v12_to_v13(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v12 -> v13（策略规则库）");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS policy_rules (
            id TEXT PRIMARY KEY,
            label TEXT NOT NULL,
            pattern TEXT NOT NULL,
            risk_level TEXT NOT NULL,
            action TEXT NOT NULL DEFAULT 'review',
            enabled INTEGER NOT NULL DEFAULT 1,
            builtin INTEGER NOT NULL DEFAULT 0,
            rule_version TEXT NOT NULL DEFAULT 'policy-v1',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_policy_rules_enabled
            ON policy_rules(enabled, risk_level);
        CREATE INDEX IF NOT EXISTS idx_policy_rules_builtin
            ON policy_rules(builtin, id);

        INSERT OR IGNORE INTO policy_rules
            (id, label, pattern, risk_level, action, builtin, rule_version, created_at, updated_at)
        VALUES
            ('builtin:rm-root', '根目录强制删除', '^rm\\s+-(rf|fr)\\s+/(.*)?$', 'extreme', 'block', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now')),
            ('builtin:mkfs-device', '格式化块设备', '^mkfs(\\.[a-z0-9]+)?\\s+/dev/.*$', 'extreme', 'block', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now')),
            ('builtin:dd-device', '底层裸盘复写', '^dd\\s+if=.*\\s+of=/dev/[a-z]+$', 'extreme', 'block', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now')),
            ('builtin:drop-database', '直接删除主数据库', '(?i)drop\\s+database\\s+.*', 'extreme', 'block', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now')),
            ('builtin:iptables-flush', '清空所有防护链', '^iptables\\s+-(F|X|Z)$', 'high', 'review', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now')),
            ('builtin:curl-shell', '下载后直接交给解释器', '(?i)(curl|wget)[^|]*\\|\\s*(bash|sh|python|perl)', 'high', 'review', 1, 'policy-v1', strftime('%s','now'), strftime('%s','now'));",
    )?;
    set_version(conn, 13)?;
    Ok(())
}

/// v13 -> v14：将现有审批记录与结构化操作计划建立关联。
fn migrate_v13_to_v14(conn: &Connection) -> Result<(), AppError> {
    log::info!("数据库迁移 v13 -> v14（审批与操作计划关联）");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_approval_plans (
            approval_id INTEGER PRIMARY KEY REFERENCES ai_approvals(id) ON DELETE CASCADE,
            plan_id TEXT NOT NULL UNIQUE REFERENCES action_plans(id) ON DELETE CASCADE,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_ai_approval_plans_plan
            ON ai_approval_plans(plan_id);",
    )?;
    set_version(conn, 14)?;
    Ok(())
}

// 设备凭据只保存 SHA-256 摘要，备份和数据库读取都不能还原手机令牌。
fn migrate_v14_to_v15(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS paired_devices (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            created_at INTEGER NOT NULL,
            last_seen_at INTEGER
        );",
    )?;
    set_version(conn, 15)
}

#[cfg(test)]
mod mcp_asset_scope_tests;

#[cfg(test)]
fn migrate_original_v17_to_v18_fixture(conn: &Connection) -> Result<(), AppError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(V17_LEGACY_SCOPE_TEXT)?;
    set_version(&tx, 18)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
fn build_v17_fixture(conn: &Connection) -> Result<(), AppError> {
    let migrations: [fn(&Connection) -> Result<(), AppError>; 17] = [
        migrate_v0_to_v1,
        migrate_v1_to_v2,
        migrate_v2_to_v3,
        migrate_v3_to_v4,
        migrate_v4_to_v5,
        migrate_v5_to_v6,
        migrate_v6_to_v7,
        migrate_v7_to_v8,
        migrate_v8_to_v9,
        migrate_v9_to_v10,
        migrate_v10_to_v11,
        migrate_v11_to_v12,
        migrate_v12_to_v13,
        migrate_v13_to_v14,
        migrate_v14_to_v15,
        migrate_v15_to_v16,
        migrate_v16_to_v17,
    ];
    for migrate in migrations {
        migrate(conn)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn build_v23_fixture(conn: &Connection) -> Result<(), AppError> {
    // 保留旧版 v23 建库路径，使来源投影测试继续使用真实旧结构。
    build_v17_fixture(conn)?;
    let migrations: [fn(&Connection) -> Result<(), AppError>; 6] = [
        migrate_original_v17_to_v18_fixture,
        migrate_v18_to_v19,
        migrate_v19_to_v20,
        migrate_v20_to_v21,
        migrate_v21_to_v22,
        migrate_v22_to_v23,
    ];
    for migrate in migrations {
        migrate(conn)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn build_v26_fixture(conn: &Connection) -> Result<(), AppError> {
    build_v23_fixture(conn)?;
    migrate_v23_to_v24(conn)?;
    migrate_v24_to_v25(conn)?;
    migrate_v25_to_v26(conn)
}

#[cfg(test)]
mod tests {
    use super::{
        get_version, migrate, migrate_v10_to_v11, migrate_v24_to_v25, migrate_v7_to_v8,
        SCHEMA_VERSION,
    };
    use rusqlite::Connection;

    fn prepare_v28_server(conn: &Connection) {
        super::build_v26_fixture(conn).expect("create historical schema");
        conn.execute(
            "INSERT INTO servers (id, alias, hostname, port, username)
             VALUES (1, 'fixture', 'fixture.invalid', 22, 'fixture-user')",
            [],
        )
        .expect("insert a synthetic server");
        super::migrate_v26_to_v27(conn).expect("add asset identity");
        super::migrate_v27_to_v28(conn).expect("create v28 schema");
    }

    fn prepare_ssh_only_v29(conn: &Connection) {
        // Reproduce the independent SSH migration and an already-bound server.
        conn.execute_batch(
            "BEGIN IMMEDIATE;
             ALTER TABLE servers ADD COLUMN ssh_credential_generation TEXT;
             UPDATE servers SET ssh_credential_generation='fixture-generation' WHERE id=1;
             PRAGMA user_version=29;
             COMMIT;",
        )
        .expect("prepare SSH-only v29");
    }

    fn assert_converged_schema(conn: &Connection, generation: Option<&str>, expected_audits: i64) {
        assert_eq!(get_version(conn).expect("read version"), SCHEMA_VERSION);
        let stored_generation: Option<String> = conn
            .query_row("SELECT ssh_credential_generation FROM servers WHERE id=1", [], |row| row.get(0))
            .expect("read migrated generation");
        assert_eq!(stored_generation.as_deref(), generation);
        let audits: i64 = conn
            .query_row("SELECT count(*) FROM mcp_execution_audits", [], |row| row.get(0))
            .expect("inspect migrated audit table");
        assert_eq!(audits, expected_audits);
    }

    #[test]
    fn migration_v28_and_ssh_only_v29_converge_and_can_repeat() {
        for ssh_first in [false, true] {
            let conn = Connection::open_in_memory().expect("open fixture database");
            prepare_v28_server(&conn);
            conn.execute(
                "INSERT INTO audit_logs (server_alias, command) VALUES ('fixture', 'legacy-audit')",
                [],
            )
            .expect("write historical audit");
            if ssh_first {
                prepare_ssh_only_v29(&conn);
            }
            for _ in 0..2 {
                migrate(&conn).expect("converge to v30");
                assert_converged_schema(&conn, ssh_first.then_some("fixture-generation"), 0);
                let historical: (String, Option<i64>) = conn
                    .query_row("SELECT command, approval_id FROM audit_logs", [], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .expect("read preserved historical audit");
                assert_eq!(historical, ("legacy-audit".into(), None));
            }
        }
    }

    #[test]
    fn migration_k27_only_v29_preserves_existing_audit_state() {
        let conn = Connection::open_in_memory().expect("open fixture database");
        prepare_v28_server(&conn);
        super::migrate_v28_to_v29(&conn).expect("prepare K27-only v29");
        conn.execute(
            "INSERT INTO mcp_execution_audits VALUES
             (1,'execution_finished','fixture-task',1,'fixture-digest','success',1234,'persisted')",
            [],
        )
        .expect("write existing K27 audit");

        for _ in 0..2 {
            migrate(&conn).expect("converge to v30");
            assert_converged_schema(&conn, None, 1);
            let audit: (i64, String) = conn
                .query_row("SELECT executed_at, status FROM mcp_execution_audits", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .expect("read preserved K27 audit");
            assert_eq!(audit, (1234, "persisted".into()));
        }
    }

    #[test]
    fn migration_ssh_only_v29_rolls_back_incompatible_audit_schema_and_can_retry() {
        let conn = Connection::open_in_memory().expect("open fixture database");
        prepare_v28_server(&conn);
        prepare_ssh_only_v29(&conn);
        conn.execute_batch("ALTER TABLE audit_logs ADD COLUMN approval_id TEXT;")
            .expect("introduce incompatible column");

        assert!(migrate(&conn).is_err());
        assert_eq!(get_version(&conn).expect("read rolled back version"), 29);
        let residue: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sqlite_master WHERE name='mcp_execution_audits') +
                        (SELECT count(*) FROM pragma_table_info('audit_logs') WHERE name='task_id')",
                [],
                |row| row.get(0),
            )
            .expect("inspect rolled back schema");
        assert_eq!(residue, 0);

        conn.execute_batch("ALTER TABLE audit_logs DROP COLUMN approval_id;")
            .expect("remove incompatible fixture column");
        migrate(&conn).expect("retry v29 upgrade");
        assert_converged_schema(&conn, Some("fixture-generation"), 0);
    }

    #[test]
    fn migration_rejects_partial_v29_outbox_without_advancing_version() {
        for ssh_first in [false, true] {
            let conn = Connection::open_in_memory().expect("open fixture database");
            prepare_v28_server(&conn);
            if ssh_first {
                prepare_ssh_only_v29(&conn);
            } else {
                super::set_version(&conn, 29).expect("mark partial v29");
            }
            conn.execute_batch(
                "CREATE TABLE mcp_execution_audits (
                    approval_id INTEGER NOT NULL, event_type TEXT NOT NULL,
                    PRIMARY KEY (approval_id,event_type)
                 );
                 INSERT INTO mcp_execution_audits VALUES (1,'execution_finished');",
            )
            .expect("prepare partial outbox");
            for _ in 0..2 {
                let error = migrate(&conn).expect_err("reject incomplete outbox");
                assert!(error.to_string().contains("mcp_execution_audits"));
                assert_eq!(get_version(&conn).expect("read unchanged version"), 29);
                let approval: i64 = conn
                    .query_row("SELECT approval_id FROM mcp_execution_audits", [], |row| row.get(0))
                    .expect("preserve the original outbox row");
                assert_eq!(approval, 1);
            }
        }
    }

    #[test]
    fn migration_rejects_incompatible_v29_approval_indexes_and_can_retry() {
        for (case, definition) in [
            ("non-unique", "CREATE INDEX idx_audit_logs_approval_event ON audit_logs(approval_id,event_type)"),
            ("wrong columns", "CREATE UNIQUE INDEX idx_audit_logs_approval_event ON audit_logs(task_id,event_type)"),
            ("partial unique", "CREATE UNIQUE INDEX idx_audit_logs_approval_event ON audit_logs(approval_id,event_type) WHERE approval_id IS NOT NULL"),
        ] {
            let conn = Connection::open_in_memory().expect("open fixture database");
            prepare_v28_server(&conn);
            super::migrate_v28_to_v29(&conn).expect("prepare K27-only v29");
            conn.execute_batch(
                "DROP INDEX idx_audit_logs_approval_event;
                 ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
                 INSERT INTO audit_logs (server_alias, command, task_id, approval_id, event_type)
                 VALUES ('fixture','original audit','original-task',1,'execution_finished');",
            )
            .expect("prepare existing audit and partial task schema");
            conn.execute_batch(definition).expect("install incompatible index");

            for _ in 0..2 {
                let error = migrate(&conn).expect_err(case);
                assert!(error.to_string().contains("idx_audit_logs_approval_event"), "{case}: {error}");
                assert_eq!(get_version(&conn).expect("unchanged version"), 29, "{case}");
                let original: (String, String, bool) = conn.query_row(
                    "SELECT command,
                            (SELECT sql FROM sqlite_schema WHERE name='idx_audit_logs_approval_event'),
                            EXISTS(SELECT 1 FROM pragma_table_info('mcp_operation_tasks') WHERE name='audit_status')
                     FROM audit_logs WHERE approval_id=1 AND event_type='execution_finished'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                ).expect("read original audit and rolled-back schema");
                assert_eq!(original, ("original audit".into(), definition.into(), false), "{case}");
            }

            conn.execute_batch("DROP INDEX idx_audit_logs_approval_event")
                .expect("remove incompatible fixture index");
            migrate(&conn).expect("recreate the correct index on retry");
            migrate(&conn).expect("repeat completed upgrade");
            assert_converged_schema(&conn, None, 0);
            let inserted = conn.execute(
                "INSERT INTO audit_logs (server_alias, command, task_id, approval_id, event_type)
                 VALUES ('fixture','duplicate','another-task',1,'execution_finished')
                 ON CONFLICT(approval_id,event_type) DO NOTHING",
                [],
            ).expect("deduplicate with the production conflict target");
            assert_eq!(inserted, 0, "{case}");
            let original: String = conn.query_row(
                "SELECT command FROM audit_logs WHERE approval_id=1 AND event_type='execution_finished'",
                [],
                |row| row.get(0),
            ).expect("read preserved audit");
            assert_eq!(original, "original audit", "{case}");
        }
    }

    fn prepare_legacy_connection(conn: &Connection) {
        // v11、v17 和 v19 都继承了 v8 的连接表及索引。
        migrate_v7_to_v8(conn).expect("create the existing database connections table and indexes");
        // 历史连接表没有服务器外键，无服务器夹具也可以保留旧连接。
        conn.execute(
            "INSERT INTO database_connections
                (id, name, server_id, engine, host, port, username, database_name)
             VALUES (42, 'legacy-postgres', 1, 'postgresql', 'fixture.invalid', 5432, 'fixture-user', 'legacy-db')",
            [],
        )
        .expect("insert a synthetic legacy connection");
    }

    fn assert_legacy_connection_preserved(conn: &Connection) {
        let connection: (String, i64, String, String, i64, String, String, String) = conn
            .query_row(
                "SELECT name, server_id, engine, host, port, username, database_name, credentials_ref
                 FROM database_connections WHERE id = 42",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .expect("read the migrated legacy connection");
        assert_eq!(
            connection,
            (
                "legacy-postgres".into(),
                1,
                "postgresql".into(),
                "fixture.invalid".into(),
                5432,
                "fixture-user".into(),
                "legacy-db".into(),
                "database-42".into(),
            )
        );
    }

    #[test]
    fn migration_v24_preserves_existing_database_connections_and_adds_resource_metadata() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE database_connections (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                server_id INTEGER NOT NULL,
                engine TEXT NOT NULL,
                host TEXT NOT NULL,
                port INTEGER NOT NULL,
                username TEXT NOT NULL,
                database_name TEXT NOT NULL,
                db_index INTEGER NOT NULL,
                is_prod_protect INTEGER NOT NULL,
                prod_databases TEXT NOT NULL,
                prod_db_list TEXT NOT NULL,
                ssh_tunnel INTEGER NOT NULL,
                ai_tier TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO database_connections VALUES
                (17, 'legacy-redis', 4, 'redis', '127.0.0.1', 6379, 'default', '', 2, 1, '', '', 1, 'readonly', 'created', 'updated');
            PRAGMA user_version=24;",
        )
        .expect("prepare legacy database schema");

        migrate_v24_to_v25(&conn).expect("migrate legacy database connection metadata");

        let legacy: (String, i64, String, String, String, String) = conn
            .query_row(
                "SELECT name, server_id, engine, database_name, category, connection_mode
                 FROM database_connections WHERE id=17",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .expect("read migrated connection");
        assert_eq!(
            legacy,
            (
                "legacy-redis".into(),
                4,
                "redis".into(),
                "".into(),
                "key-value".into(),
                "remote-cli".into()
            )
        );
        assert_eq!(get_version(&conn).expect("read schema version"), 25);
        let capability_snapshot: String = conn
            .query_row(
                "SELECT capabilities_json FROM database_connections WHERE id=17",
                [],
                |row| row.get(0),
            )
            .expect("read default capability snapshot");
        assert_eq!(capability_snapshot, "{}");
        let credentials_ref: String = conn
            .query_row(
                "SELECT credentials_ref FROM database_connections WHERE id=17",
                [],
                |row| row.get(0),
            )
            .expect("read empty legacy credential reference");
        assert_eq!(credentials_ref, "database-17");
        let execution_metadata: (String, String, String) = conn
            .query_row(
                "SELECT driver, namespace, tls_config
                 FROM database_connections WHERE id=17",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read migrated execution metadata");
        assert_eq!(execution_metadata, ("redis-cli".into(), "".into(), "{}".into()));
    }

    #[test]
    fn migration_v14_creates_plan_and_policy_tables() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        prepare_legacy_connection(&conn);
        migrate_v10_to_v11(&conn).expect("create the existing sensitive entries table");
        // v11 数据库已经有 servers 表；后续迁移会为该表添加连接选项。
        conn.execute_batch(
            "CREATE TABLE servers (id INTEGER PRIMARY KEY, alias TEXT);
             CREATE TABLE mcp_tokens (
                id INTEGER PRIMARY KEY, server_scope TEXT NOT NULL DEFAULT '*',
                tool_scope TEXT NOT NULL DEFAULT 'readonly'
             );",
        )
        .expect("v11 server and MCP token tables");
        migrate(&conn).expect("migrate schema");

        let version: i32 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read schema version");
        assert_eq!(version, SCHEMA_VERSION);

        for table in [
            "action_plans",
            "action_plan_targets",
            "approval_batches",
            "plan_verifications",
            "approval_events",
            "policy_rules",
            "ai_approval_plans",
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get(0),
                )
                .expect("check table exists");
            assert!(exists, "missing table {table}");
        }

        let columns = conn
            .prepare("PRAGMA table_info(action_plans)")
            .expect("prepare schema introspection")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query schema columns")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect schema columns");
        for column in [
            "original_command",
            "normalized_command",
            "command_sha256",
            "rule_version",
            "risk_level",
        ] {
            assert!(
                columns.iter().any(|name| name == column),
                "missing column {column}"
            );
        }

        let builtin_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM policy_rules WHERE builtin = 1 AND action = 'block'",
                [],
                |row| row.get(0),
            )
            .expect("count builtin hard-block rules");
        assert!(builtin_count >= 4, "expected seeded hard-block rules");
        assert_legacy_connection_preserved(&conn);
    }

    #[test]
    fn migration_v17_freezes_legacy_mcp_wildcards() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        prepare_legacy_connection(&conn);
        migrate_v10_to_v11(&conn).expect("create the existing sensitive entries table");
        conn.execute_batch(
            "CREATE TABLE servers (id INTEGER PRIMARY KEY, alias TEXT NOT NULL, protocol TEXT NOT NULL);
             INSERT INTO servers (id, alias, protocol) VALUES
                (1, 'prod-a', 'ssh'), (2, 'rdp-only', 'rdp'), (3, 'stage-b', 'ssh');
             CREATE TABLE mcp_tokens (
                id INTEGER PRIMARY KEY, server_scope TEXT NOT NULL, tool_scope TEXT NOT NULL
             );
             INSERT INTO mcp_tokens VALUES (1, '*', 'readonly');
             INSERT INTO mcp_tokens VALUES (2, '*', '*');
             INSERT INTO mcp_tokens VALUES (3, 'prod-a', 'system_info');",
        )
        .expect("prepare v17 schema");
        conn.pragma_update(None, "user_version", 17)
            .expect("set starting schema version");

        migrate(&conn).expect("migrate schema");

        let scopes = conn
            .prepare("SELECT server_scope, tool_scope FROM mcp_tokens ORDER BY id")
            .expect("prepare token query")
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("query token scopes")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect token scopes");
        assert_eq!(scopes[0].0, "prod-a,stage-b");
        assert_eq!(
            scopes[0].1,
            "disk_usage,list_servers,port_check,service_status,system_info,tail_log"
        );
        assert_eq!(scopes[1], ("prod-a,stage-b".into(), scopes[0].1.clone()));
        assert_eq!(scopes[2], ("prod-a".into(), "system_info".into()));
        assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
        assert_legacy_connection_preserved(&conn);
    }

    #[test]
    fn migration_v17_wildcard_without_servers_fails_closed() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        prepare_legacy_connection(&conn);
        migrate_v10_to_v11(&conn).expect("create the existing sensitive entries table");
        conn.execute_batch(
            "CREATE TABLE servers (id INTEGER PRIMARY KEY, alias TEXT NOT NULL, protocol TEXT NOT NULL);
             CREATE TABLE mcp_tokens (id INTEGER PRIMARY KEY, server_scope TEXT NOT NULL, tool_scope TEXT NOT NULL);
             INSERT INTO mcp_tokens VALUES (1, '*', 'readonly');",
        )
        .expect("prepare empty v17 schema");
        conn.pragma_update(None, "user_version", 17)
            .expect("set starting schema version");

        migrate(&conn).expect("migrate schema");

        let scope: String = conn
            .query_row(
                "SELECT server_scope FROM mcp_tokens WHERE id=1",
                [],
                |row| row.get(0),
            )
            .expect("read migrated scope");
        assert_eq!(scope, "__no_servers_at_migration__");
        assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
        assert_legacy_connection_preserved(&conn);
    }

    #[test]
    fn migration_v19_preserves_tasks_and_accepts_plan_drafts() {
        let conn = Connection::open_in_memory().expect("open database");
        super::migrate_v2_to_v3(&conn).expect("create the existing servers table");
        prepare_legacy_connection(&conn);
        migrate_v10_to_v11(&conn).expect("create the existing sensitive entries table");
        conn.execute_batch(
            "CREATE TABLE mcp_tokens (id INTEGER PRIMARY KEY);
             CREATE TABLE action_plans (id TEXT PRIMARY KEY);
             CREATE TABLE mcp_operation_tasks (
                id TEXT PRIMARY KEY, token_id INTEGER NOT NULL, source_client TEXT NOT NULL,
                idempotency_key TEXT NOT NULL, request_sha256 TEXT NOT NULL, plan_id TEXT,
                summary TEXT NOT NULL, status TEXT NOT NULL, error_code TEXT, result TEXT,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
                UNIQUE(token_id, idempotency_key)
             );
             CREATE TABLE mcp_operation_task_steps (
                id TEXT PRIMARY KEY, task_id TEXT NOT NULL, sequence INTEGER NOT NULL,
                kind TEXT NOT NULL, target_server_id INTEGER, status TEXT NOT NULL,
                input_sha256 TEXT NOT NULL, result TEXT, exit_code INTEGER,
                started_at INTEGER, finished_at INTEGER, UNIQUE(task_id, sequence)
             );
             INSERT INTO mcp_tokens VALUES (1);
             INSERT INTO mcp_operation_tasks VALUES
                ('old-task', 1, 'custom', 'old-request', 'hash', NULL, 'old', 'queued', NULL, NULL, 1, 1, 999);
             INSERT INTO mcp_operation_task_steps VALUES
                ('old-step', 'old-task', 0, 'command', 7, 'pending', 'step-hash', NULL, NULL, NULL, NULL);
             PRAGMA user_version=19;",
        )
        .expect("prepare v19 schema");

        let audits_before: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='audit_logs'",
            [], |row| row.get(0),
        ).expect("legacy audit table absent");
        assert_eq!(audits_before, 0);
        migrate(&conn).expect("migrate schema from v19");
        migrate(&conn).expect("repeat v19 upgrade");
        conn.execute(
            "INSERT INTO audit_logs (server_alias,command,task_id,approval_id,event_type)
             VALUES ('fixture','sha256:fixture','old-task',1,'execution_finished')",
            [],
        ).expect("upgraded audit table accepts correlation");
        let pending: i64 = conn.query_row("SELECT count(*) FROM mcp_execution_audits", [],
            |row| row.get(0)).expect("pending audit table");
        assert_eq!(pending, 0);
        assert_eq!(super::get_version(&conn).expect("version"), SCHEMA_VERSION);
        let old_status: String = conn
            .query_row(
                "SELECT status FROM mcp_operation_tasks WHERE id='old-task'",
                [],
                |row| row.get(0),
            )
            .expect("preserved task");
        assert_eq!(old_status, "queued");
        let old_skill_ids: String = conn
            .query_row(
                "SELECT skill_ids FROM mcp_operation_tasks WHERE id='old-task'",
                [],
                |row| row.get(0),
            )
            .expect("existing task gets empty skill snapshot");
        assert_eq!(old_skill_ids, "[]");
        conn.execute(
            "INSERT INTO mcp_operation_tasks
             (id, token_id, source_client, idempotency_key, request_sha256, summary, status, created_at, updated_at, expires_at)
             VALUES ('draft-task', 1, 'custom', 'draft-request', 'draft-hash', 'preview', 'draft', 2, 2, 999)",
            [],
        )
        .expect("draft status is accepted");
        let step_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_operation_task_steps WHERE task_id='old-task'",
                [],
                |row| row.get(0),
            )
            .expect("preserved steps");
        assert_eq!(step_count, 1);
        assert_legacy_connection_preserved(&conn);
    }

    #[test]
    fn current_schema_contains_mcp_approval_and_execution_step_tables() {
        let conn = Connection::open_in_memory().expect("open database");
        migrate(&conn).expect("migrate");
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='mcp_approval_bindings'",
                [],
                |row| row.get(0),
            )
            .expect("binding table");
        assert_eq!(exists, 1);
        let execution_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='action_plan_execution_steps'",
                [],
                |row| row.get(0),
            )
            .expect("execution steps table");
        assert_eq!(execution_exists, 1);
        assert_eq!(get_version(&conn).expect("version"), SCHEMA_VERSION);
    }
}
