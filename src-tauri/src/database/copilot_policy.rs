use rusqlite::{params, OptionalExtension};

use super::Database;
use crate::error::AppError;
use crate::models::{AiApproval, AiLockState, McpApprovalBinding};

// P4a-1 只提供存储事务，尚无生产身份来源和调用入口。
#[allow(dead_code)]
mod tickets;

const LOCK_KEY: &str = "ai_unlock_until";
const AI_APPROVAL_TIMEOUT_SECONDS: i64 = 300;

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn lock_state(value: Option<String>, current: i64) -> AiLockState {
    let until = value.and_then(|text| text.parse::<i64>().ok());
    let unlocked = matches!(until, Some(-1)) || until.is_some_and(|value| value > current);
    AiLockState {
        locked: !unlocked,
        unlock_until: if unlocked && until != Some(-1) {
            until
        } else {
            None
        },
    }
}

fn approval_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AiApproval> {
    Ok(AiApproval {
        id: row.get(0)?,
        server_id: row.get(1)?,
        server_alias: row.get(2)?,
        action: row.get(3)?,
        command: row.get(4)?,
        status: row.get(5)?,
        requested_at: row.get(6)?,
        expires_at: row.get(7)?,
        decided_at: row.get(8)?,
        finished_at: row.get(9)?,
        result: row.get(10)?,
    })
}

impl Database {
    pub fn get_ai_lock(&self) -> Result<AiLockState, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let value = conn
            .query_row(
                "SELECT value FROM app_config WHERE key=?1 AND deleted_at IS NULL",
                [LOCK_KEY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(lock_state(value, now()))
    }

    pub fn set_ai_lock_until(&self, until: Option<i64>) -> Result<AiLockState, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        // 后端持久化总开关，不能以 WebView 内存状态作为授权凭据。
        let value = until.unwrap_or(0).to_string();
        conn.execute("INSERT INTO app_config(key,value,deleted_at) VALUES(?1,?2,NULL) ON CONFLICT(key) DO UPDATE SET value=excluded.value,deleted_at=NULL,updated_at=datetime('now','localtime')", params![LOCK_KEY, value])?;
        Ok(lock_state(Some(value), now()))
    }

    pub fn create_ai_approval(
        &self,
        server_id: i64,
        action: &str,
        command: &str,
    ) -> Result<AiApproval, AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction()?;
        let approval = Self::insert_ai_approval(&tx, server_id, action, command)?;
        tx.commit()?;
        Ok(approval)
    }

    pub(super) fn insert_ai_approval(
        tx: &rusqlite::Connection,
        server_id: i64,
        action: &str,
        command: &str,
    ) -> Result<AiApproval, AppError> {
        let value: Option<String> = tx
            .query_row(
                "SELECT value FROM app_config WHERE key=?1 AND deleted_at IS NULL",
                [LOCK_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if lock_state(value, now()).locked {
            return Err(AppError::Custom(
                "AI 操作已锁定，请先在 AI 桥接中心打开总开关".into(),
            ));
        }
        let server: Option<(String, String, String)> = tx
            .query_row(
                "SELECT alias,ai_policy,os_type FROM servers WHERE id=?1",
                [server_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (alias, policy, os_type) =
            server.ok_or_else(|| AppError::NotFound("目标服务器不存在".into()))?;
        if os_type != "linux" {
            return Err(AppError::Custom("当前改动工具只支持 Linux 主机".into()));
        }
        if matches!(policy.as_str(), "denied" | "disabled") {
            return Err(AppError::Custom("该服务器对 AI 禁用".into()));
        }
        if !matches!(
            policy.as_str(),
            "trusted" | "autonomous" | "allowlist" | "approval" | "strict"
        ) {
            return Err(AppError::Custom("仅允许 AI 只读操作".into()));
        }
        let current = now();
        tx.execute("INSERT INTO ai_approvals(server_id,server_alias,action,command,requested_at,expires_at) VALUES(?1,?2,?3,?4,?5,?6)", params![server_id,alias,action,command,current,current+AI_APPROVAL_TIMEOUT_SECONDS])?;
        let id = tx.last_insert_rowid();
        tx.query_row("SELECT id,server_id,server_alias,action,command,status,requested_at,expires_at,decided_at,finished_at,result FROM ai_approvals WHERE id=?1", [id], approval_row)
            .map_err(AppError::from)
    }

    pub fn get_ai_approval(&self, id: i64) -> Result<Option<AiApproval>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let result = conn.query_row("SELECT id,server_id,server_alias,action,command,status,requested_at,expires_at,decided_at,finished_at,result FROM ai_approvals WHERE id=?1", [id], approval_row).optional()?;
        Ok(result)
    }

    pub fn list_ai_approvals(&self) -> Result<Vec<AiApproval>, AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute(
            "UPDATE ai_approvals SET status='expired' WHERE status='pending' AND expires_at<=?1",
            [now()],
        )?;
        conn.execute(
            "UPDATE mcp_operation_tasks SET status='expired', updated_at=?1, error_code='approval_expired'
             WHERE status='pending_approval' AND id IN (
                 SELECT task_id FROM mcp_approval_bindings b
                 JOIN ai_approvals a ON a.id=b.approval_id
                 WHERE a.status='expired'
             )",
            [now()],
        )?;
        // 进程崩溃后无法断言远端命令是否已经生效，标记未知且禁止重放。
        conn.execute(
            "UPDATE ai_approvals SET status='unknown',result='执行状态未知，请人工核查服务器；不可重复批准此申请' WHERE status='executing' AND decided_at<?1",
            [now() - 600],
        )?;
        let mut stmt = conn.prepare("SELECT id,server_id,server_alias,action,command,status,requested_at,expires_at,decided_at,finished_at,result FROM ai_approvals ORDER BY id DESC LIMIT 100")?;
        let approvals = stmt
            .query_map([], approval_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(approvals)
    }

    pub fn reject_ai_approval(&self, id: i64, reason: &str) -> Result<(), AppError> {
        let reason = reason.trim();
        if reason.len() > 500 {
            return Err(AppError::InvalidInput(
                "审批驳回原因不能超过 500 个字符".into(),
            ));
        }
        let reason = if reason.is_empty() {
            "人工审批驳回"
        } else {
            reason
        };
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let changed = conn.execute("UPDATE ai_approvals SET status='rejected',decided_at=?2,result=?3 WHERE id=?1 AND status='pending' AND expires_at>?2", params![id,now(),reason])?;
        if changed == 0 {
            return Err(AppError::Custom("审批已处理或已过期".into()));
        }
        Ok(())
    }

    /// 原子占用审批。占用后即使 SSH 失败也不可复用，避免重复下发改动命令。
    pub fn take_ai_approval(
        &self,
        id: i64,
    ) -> Result<(AiApproval, Option<McpApprovalBinding>), AppError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let approval = tx.query_row("SELECT id,server_id,server_alias,action,command,status,requested_at,expires_at,decided_at,finished_at,result FROM ai_approvals WHERE id=?1", [id], approval_row).optional()?.ok_or_else(|| AppError::NotFound("审批记录不存在".into()))?;
        if approval.status != "pending" {
            return Err(AppError::Custom("审批已处理或已过期".into()));
        }
        let current_now = now();
        if approval.expires_at <= current_now {
            tx.execute(
                "UPDATE ai_approvals SET status='expired', finished_at=?2,
                 result='审批已超时，命令未执行，后续步骤已暂停'
                 WHERE id=?1 AND status='pending'",
                params![id, current_now],
            )?;
            tx.execute(
                "UPDATE action_plans SET status='expired', updated_at=?2
                 WHERE status='pending_approval' AND id IN (
                   SELECT plan_id FROM ai_approval_plans WHERE approval_id=?1
                 )",
                params![id, current_now],
            )?;
            tx.execute(
                "UPDATE approval_batches SET status='expired', finished_at=?2
                 WHERE status='pending' AND plan_id IN (
                   SELECT plan_id FROM ai_approval_plans WHERE approval_id=?1
                 )",
                params![id, current_now],
            )?;
            tx.commit()?;
            return Err(AppError::Custom("审批已处理或已过期".into()));
        }
        let value: Option<String> = tx
            .query_row(
                "SELECT value FROM app_config WHERE key=?1 AND deleted_at IS NULL",
                [LOCK_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if lock_state(value, now()).locked {
            return Err(AppError::Custom(
                "AI 操作已锁定，请先在 AI 桥接中心打开总开关".into(),
            ));
        }
        let server: Option<(String, String, String)> = tx
            .query_row(
                "SELECT alias,ai_policy,os_type FROM servers WHERE id=?1",
                [approval.server_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (alias, policy, os_type) =
            server.ok_or_else(|| AppError::NotFound("目标服务器不存在".into()))?;
        if alias != approval.server_alias {
            return Err(AppError::Custom("目标服务器已变更，请重新申请审批".into()));
        }
        if os_type != "linux" {
            return Err(AppError::Custom("目标服务器不再是 Linux 主机".into()));
        }
        if matches!(policy.as_str(), "denied" | "disabled") {
            return Err(AppError::Custom("该服务器对 AI 禁用".into()));
        }
        if !matches!(
            policy.as_str(),
            "trusted" | "autonomous" | "allowlist" | "approval" | "strict"
        ) && !(policy == "readonly" && approval.action == "mcp_readonly")
        {
            return Err(AppError::Custom("仅允许 AI 只读操作".into()));
        }
        let binding = tx
            .query_row(
                "SELECT task_id, token_id, source_client, created_at FROM mcp_approval_bindings WHERE approval_id=?1",
                [id],
                |row| Ok(McpApprovalBinding {
                    task_id: row.get(0)?,
                    token_id: row.get(1)?,
                    source_client: row.get(2)?,
                    created_at: row.get(3)?,
                }),
            )
            .optional()?;
        if binding.is_none()
            && (approval.action.starts_with("mcp_")
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM ai_approval_plans l
             JOIN action_plans p ON p.id=l.plan_id
             WHERE l.approval_id=?1 AND p.conversation_id LIKE 'mcp:%')",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?)
        {
            Self::fail_mcp_approval_rows(&tx, id, current_now, Self::MCP_NEW_REQUEST_ID)?;
            tx.execute(
                "UPDATE mcp_operation_tasks
                 SET status='failed', updated_at=?2, error_code=?3, result=?4
                 WHERE plan_id=(SELECT plan_id FROM ai_approval_plans WHERE approval_id=?1)
                   AND status IN ('draft','pending_approval')",
                params![
                    id,
                    current_now,
                    Database::MCP_POLICY_INPUT_INVALIDATED,
                    Self::MCP_NEW_REQUEST_ID
                ],
            )?;
            tx.commit()?;
            return Err(AppError::InvalidInput(Self::MCP_NEW_REQUEST_ID.into()));
        }
        if let Some(McpApprovalBinding {
            task_id,
            token_id,
            source_client,
            ..
        }) = &binding
        {
            let bound: Option<(String, Option<String>, String, i64)> = tx
                .query_row(
                    "SELECT status, plan_id, source_client, expires_at
                     FROM mcp_operation_tasks WHERE id=?1 AND token_id=?2",
                    params![task_id, token_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((task_status, plan_id, task_client, task_expiry)) = bound else {
                return Err(AppError::Custom(
                    "MCP 任务或 Token 不存在，已停止执行".into(),
                ));
            };
            let plan_matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM ai_approval_plans WHERE approval_id=?1 AND plan_id=?2)",
                params![id, plan_id],
                |row| row.get(0),
            )?;
            if task_status != "pending_approval"
                || task_expiry <= current_now
                || !plan_matches
                || task_client != *source_client
                || !Self::mcp_approval_token_allows_target_in_transaction(
                    &tx, *token_id, approval.server_id,
                )?
            {
                Self::fail_mcp_approval_rows(
                    &tx,
                    id,
                    current_now,
                    "MCP Token 已撤销、过期或授权/任务状态已变化，未执行命令",
                )?;
                tx.execute(
                    "UPDATE mcp_operation_tasks SET status='failed', updated_at=?2,
                     error_code='authorization_changed'
                     WHERE id=?1 AND status='pending_approval'",
                    params![task_id, now()],
                )?;
                tx.commit()?;
                return Err(AppError::Custom(
                    "MCP Token 已撤销、过期或授权/任务状态已变化，已停止执行".into(),
                ));
            }
        }
        tx.execute(
            "UPDATE ai_approvals SET status='executing',decided_at=?2 WHERE id=?1",
            params![id, now()],
        )?;
        tx.commit()?;
        Ok((approval, binding))
    }

    pub fn finish_ai_approval(&self, id: i64, success: bool, result: &str) -> Result<(), AppError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Custom(e.to_string()))?;
        conn.execute("UPDATE ai_approvals SET status=?2,finished_at=?3,result=?4 WHERE id=?1 AND status='executing'", params![id,if success {"completed"} else {"failed"},now(),result])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{lock_state, now, Database, AI_APPROVAL_TIMEOUT_SECONDS};
    use crate::database::schema;
    use rusqlite::{params, Connection};
    use std::sync::Mutex;

    fn test_db() -> Database {
        let conn = Connection::open_in_memory().expect("in-memory db");
        schema::migrate(&conn).expect("schema");
        conn.execute(
            "INSERT INTO servers(alias,hostname,ai_policy,os_type,asset_instance_id)
             VALUES('test','localhost','approval','linux',?1)",
            [crate::database::server_identity::new_asset_instance_id()],
        )
        .expect("server");
        Database {
            #[cfg(feature = "mqtt-observation")]
            mqtt_epochs: Default::default(),
            conn: Mutex::new(conn),
            path: std::path::PathBuf::new(),
        }
    }

    fn mcp_approval_db() -> (Database, i64) {
        let db = test_db();
        db.set_ai_lock_until(Some(-1)).expect("unlock");
        let token_id = db.add_confirmed_mcp_token(
            crate::database::mcp_asset_scope::McpTokenMetadata {
                name: "test",
                client: "custom",
                server_scope: "display only",
                tool_scope: "request_approval",
                expires_at: None,
                token_hint: "masked",
            },
            crate::database::mcp_asset_scope::McpAssetSelection::ServerIds(&[1]),
        ).expect("token");
        let conn = db.conn.lock().expect("db lock");
        let current = now();
        conn.execute(
            "INSERT INTO action_plans
             (id,action,summary,original_request,original_command,normalized_command,command_sha256,
              rule_version,risk_level,risk_reason,requires_approval,status,expires_at,created_at,updated_at)
             VALUES('mcp-plan','mcp_readonly','read status','MCP request','df -h','df -h','hash',
              'policy-v1','low_readonly','read-only',1,'pending_approval',?1,?2,?2)",
            params![current + 900, current],
        )
        .expect("plan");
        conn.execute(
            "INSERT INTO mcp_operation_tasks
             (id,token_id,source_client,idempotency_key,request_sha256,plan_id,summary,status,
              created_at,updated_at,expires_at,skill_ids)
             VALUES('mcp-task',?1,'custom','request-1','hash','mcp-plan','read status',
              'pending_approval',?2,?2,?3,'[]')",
            params![token_id, current, current + 900],
        )
        .expect("task");
        conn.execute(
            "INSERT INTO ai_approvals(server_id,server_alias,action,command,requested_at,expires_at)
             VALUES(1,'test','mcp_readonly','df -h',?1,?2)",
            params![current, current + 900],
        )
        .expect("approval");
        let approval_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO ai_approval_plans(approval_id,plan_id,created_at) VALUES(?1,'mcp-plan',?2)",
            params![approval_id, current],
        )
        .expect("approval plan link");
        conn.execute(
            "INSERT INTO approval_batches(id,plan_id,status,expires_at,created_at)
             VALUES('batch-mcp-plan','mcp-plan','pending',?1,?2)",
            params![current + 900, current],
        )
        .expect("batch");
        conn.execute(
            "INSERT INTO mcp_approval_bindings(approval_id,task_id,token_id,source_client,created_at)
             VALUES(?1,'mcp-task',?2,'custom',?3)",
            params![approval_id, token_id, current],
        )
        .expect("MCP binding");
        drop(conn);
        (db, approval_id)
    }

    #[test]
    fn lock_defaults_closed_and_expires() {
        assert!(lock_state(None, 100).locked);
        assert!(lock_state(Some("100".into()), 100).locked);
        assert!(!lock_state(Some("101".into()), 100).locked);
        assert!(!lock_state(Some("-1".into()), 100).locked);
    }

    #[test]
    fn approval_requires_global_unlock_and_server_policy() {
        let db = test_db();
        assert!(db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .unwrap_err()
            .to_string()
            .contains("AI 操作已锁定"));
        db.set_ai_lock_until(Some(-1)).expect("unlock");
        {
            let conn = db.conn.lock().expect("db lock");
            conn.execute("UPDATE servers SET ai_policy='denied' WHERE id=1", [])
                .expect("policy");
        }
        assert!(db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .unwrap_err()
            .to_string()
            .contains("该服务器对 AI 禁用"));
        {
            let conn = db.conn.lock().expect("db lock");
            conn.execute("UPDATE servers SET ai_policy='readonly' WHERE id=1", [])
                .expect("policy");
        }
        assert!(db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .unwrap_err()
            .to_string()
            .contains("仅允许 AI 只读操作"));
    }

    #[test]
    fn approval_is_one_time_and_rechecks_lock() {
        let db = test_db();
        db.set_ai_lock_until(Some(-1)).expect("unlock");
        let first = db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .expect("approval");
        assert!(first.expires_at - first.requested_at <= AI_APPROVAL_TIMEOUT_SECONDS);
        assert!(first.expires_at - first.requested_at > 0);
        db.set_ai_lock_until(None).expect("lock");
        assert!(db
            .take_ai_approval(first.id)
            .unwrap_err()
            .to_string()
            .contains("AI 操作已锁定"));
        db.set_ai_lock_until(Some(-1)).expect("unlock");
        db.take_ai_approval(first.id).expect("take");
        assert!(db.take_ai_approval(first.id).is_err());
        db.finish_ai_approval(first.id, false, "network error")
            .expect("finish");
        assert_eq!(
            db.get_ai_approval(first.id)
                .expect("get")
                .expect("row")
                .status,
            "failed"
        );
        let rejected = db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .expect("approval");
        db.reject_ai_approval(rejected.id, "测试驳回")
            .expect("reject");
        assert!(db.take_ai_approval(rejected.id).is_err());
        let expired = db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .expect("approval");
        {
            let conn = db.conn.lock().expect("db lock");
            conn.execute(
                "UPDATE ai_approvals SET expires_at=0 WHERE id=?1",
                params![expired.id],
            )
            .expect("expire");
        }
        assert!(db.take_ai_approval(expired.id).is_err());
        assert_eq!(
            db.get_ai_approval(expired.id)
                .expect("get expired")
                .expect("expired row")
                .status,
            "expired"
        );
        assert_eq!(
            db.list_ai_approvals()
                .expect("list")
                .into_iter()
                .find(|item| item.id == expired.id)
                .expect("row")
                .status,
            "expired"
        );
        let changed = db
            .create_ai_approval(1, "restart_nginx", "systemctl restart nginx")
            .expect("approval");
        {
            let conn = db.conn.lock().expect("db lock");
            conn.execute("UPDATE servers SET ai_policy='disabled' WHERE id=1", [])
                .expect("disable");
        }
        assert!(db
            .take_ai_approval(changed.id)
            .unwrap_err()
            .to_string()
            .contains("该服务器对 AI 禁用"));
    }

    #[test]
    fn mcp_approval_rechecks_token_and_task_inside_atomic_claim() {
        let (db, approval_id) = mcp_approval_db();
        db.revoke_mcp_token(1).expect("revoke token");
        assert!(db
            .take_ai_approval(approval_id)
            .expect_err("revoked token cannot be claimed")
            .to_string()
            .contains("MCP Token"));
        assert_eq!(
            db.get_ai_approval(approval_id)
                .expect("read approval")
                .expect("approval")
                .status,
            "failed"
        );
        assert_eq!(
            db.get_mcp_operation_task(1, "mcp-task")
                .expect("read task")
                .expect("task")
                .status,
            crate::models::McpTaskStatus::Failed
        );
    }

    #[test]
    fn mcp_readonly_approval_can_be_claimed_only_for_bound_readonly_server() {
        let (db, approval_id) = mcp_approval_db();
        db.take_ai_approval(approval_id)
            .expect("valid MCP read-only approval");
        assert_eq!(
            db.get_ai_approval(approval_id)
                .expect("read approval")
                .expect("approval")
                .status,
            "executing"
        );
    }

    #[test]
    fn mcp_concurrent_publication_and_claim_keep_binding_atomic() {
        use std::sync::{Arc, Barrier};

        let (db, old_id) = mcp_approval_db();
        let mut plan = db
            .get_action_plan("mcp-plan")
            .expect("plan query")
            .expect("plan");
        plan.id = "fresh-plan".into();
        plan.conversation_id = Some("mcp:1:mcp-task".into());
        {
            let conn = db.conn.lock().expect("database");
            conn.execute(
                "DELETE FROM mcp_approval_bindings WHERE approval_id=?1",
                [old_id],
            )
            .expect("binding");
            conn.execute(
                "DELETE FROM ai_approval_plans WHERE approval_id=?1",
                [old_id],
            )
            .expect("link");
            conn.execute("DELETE FROM ai_approvals WHERE id=?1", [old_id])
                .expect("approval");
            conn.execute(
                "UPDATE mcp_operation_tasks SET status='draft', plan_id=NULL",
                [],
            )
            .expect("draft");
        }
        let task = db
            .get_mcp_operation_task(1, "mcp-task")
            .expect("task query")
            .expect("draft");
        let db = Arc::new(db);
        let gate = Arc::new(Barrier::new(3));
        let publishers = (0..2)
            .map(|index| {
                let (db, gate, task, mut plan) =
                    (db.clone(), gate.clone(), task.clone(), plan.clone());
                plan.id.push_str(&index.to_string());
                std::thread::spawn(move || {
                    gate.wait();
                    db.publish_mcp_approval(&task, &plan, 1)
                })
            })
            .collect::<Vec<_>>();
        gate.wait();
        let published = publishers
            .into_iter()
            .filter_map(|thread| thread.join().expect("publisher").ok())
            .collect::<Vec<_>>();
        assert_eq!(published.len(), 1);
        assert_eq!(db.list_ai_approvals().expect("approvals").len(), 1);
        let id = published[0].id;

        let gate = Arc::new(Barrier::new(3));
        let claimers = (0..2)
            .map(|_| {
                let (db, gate) = (db.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    db.take_ai_approval(id)
                })
            })
            .collect::<Vec<_>>();
        gate.wait();
        let claimed = claimers
            .into_iter()
            .filter_map(|thread| thread.join().expect("claimer").ok())
            .collect::<Vec<_>>();
        assert_eq!(claimed.len(), 1);
        assert_eq!(
            claimed[0].1.as_ref().expect("atomic binding").task_id,
            task.id
        );
        let plan = db
            .get_action_plan_for_approval(id)
            .expect("plan query")
            .expect("plan");
        assert!(db.queue_mcp_approval(id, &plan.id).expect("queued"));
    }

    #[test]
    fn mcp_publication_rolls_back_if_the_audit_event_cannot_be_written() {
        let (db, _) = mcp_approval_db();
        let mut plan = db
            .get_action_plan("mcp-plan")
            .expect("plan query")
            .expect("plan");
        plan.id = "rollback-plan".into();
        plan.conversation_id = Some("mcp:1:mcp-task".into());
        let snapshot = || {
            let conn = db.conn.lock().expect("database");
            let counts = [
                "SELECT COUNT(*) FROM ai_approvals",
                "SELECT COUNT(*) FROM action_plans",
                "SELECT COUNT(*) FROM approval_batches",
                "SELECT COUNT(*) FROM ai_approval_plans",
                "SELECT COUNT(*) FROM mcp_approval_bindings",
                "SELECT COUNT(*) FROM approval_events",
            ]
            .map(|sql| {
                conn.query_row(sql, [], |row| row.get::<_, i64>(0))
                    .expect("row count")
            });
            let task: (String, Option<String>, i64) = conn
                .query_row(
                    "SELECT status,plan_id,updated_at FROM mcp_operation_tasks WHERE id='mcp-task'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .expect("task state");
            (counts, task)
        };
        {
            let conn = db.conn.lock().expect("database");
            conn.execute_batch(
                "DELETE FROM mcp_approval_bindings;
                 UPDATE mcp_operation_tasks SET status='draft', plan_id=NULL WHERE id='mcp-task';
                 CREATE TEMP TRIGGER fixture_fail_approval_event BEFORE INSERT ON approval_events
                 BEGIN SELECT RAISE(ABORT, 'fixture audit failure'); END;",
            )
            .expect("fixture");
        }
        let task = db
            .get_mcp_operation_task(1, "mcp-task")
            .expect("task query")
            .expect("draft");
        let before = snapshot();
        let error = db
            .publish_mcp_approval(&task, &plan, 1)
            .expect_err("audit insert aborts publication");
        assert!(error.to_string().contains("fixture audit failure"));
        assert_eq!(snapshot(), before);
        {
            let conn = db.conn.lock().expect("database");
            conn.execute_batch("DROP TRIGGER fixture_fail_approval_event;")
                .expect("remove fixture trigger");
        }
        let approval = db.publish_mcp_approval(&task, &plan, 1).expect("retry");
        let (_, binding) = db.take_ai_approval(approval.id).expect("claim retry");
        assert_eq!(binding.expect("binding").task_id, task.id);
    }

    fn start_mcp_approval_fixture(db: &Database, id: i64) {
        db.take_ai_approval(id).expect("claim approval");
        assert!(db.queue_mcp_approval(id, "mcp-plan").expect("queue"));
        assert!(db.start_queued_mcp_approval(id, "mcp-task", now()).expect("start"));
        assert!(!db.start_queued_mcp_approval(id, "mcp-task", now()).expect("repeat start"));
    }

    fn mcp_run_statuses(db: &Database, id: i64) -> [(String, Option<i64>); 4] {
        let conn = db.conn.lock().expect("database");
        [
            ("SELECT status,updated_at FROM mcp_operation_tasks WHERE id='mcp-task' AND token_id=?1", 1),
            ("SELECT status,finished_at FROM ai_approvals WHERE id=?1", id),
            ("SELECT p.status,p.updated_at FROM action_plans p JOIN ai_approval_plans l
              ON l.plan_id=p.id WHERE l.approval_id=?1", id),
            ("SELECT b.status,b.finished_at FROM approval_batches b JOIN ai_approval_plans l
              ON l.plan_id=b.plan_id WHERE l.approval_id=?1", id),
        ].map(|(sql, key)| {
            conn.query_row(sql, [key], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("run status")
        })
    }

    #[test]
    fn mcp_running_approval_finishes_all_rows_once_with_one_timestamp() {
        for (success, cancelled, expected_task, expected_approval) in [
            (true, false, "succeeded", "completed"),
            (false, false, "failed", "failed"),
            (true, true, "cancelled", "failed"),
        ] {
            let (db, id) = mcp_approval_db();
            start_mcp_approval_fixture(&db, id);
            assert!(mcp_run_statuses(&db, id).iter().all(|row| row.0 == "executing"));
            if cancelled {
                db.request_mcp_operation_task_cancellation(1, "custom", "mcp-task", now())
                    .expect("cancel");
            }
            assert_eq!(
                db.finish_running_mcp_approval(id, success, "fixture complete").expect("finish"),
                (success && !cancelled, cancelled)
            );
            let after = mcp_run_statuses(&db, id);
            let finished_at = after[1].1.expect("approval finished at");
            assert!(finished_at > 0);
            assert_eq!(after[0], (expected_task.into(), Some(finished_at)));
            assert!(after[1..].iter().all(|row| {
                row.0 == expected_approval && row.1 == Some(finished_at)
            }));
            assert!(db.finish_running_mcp_approval(id, true, "repeat").is_err());
            assert_eq!(mcp_run_statuses(&db, id), after);
        }
    }

    #[test]
    fn mcp_running_approval_rolls_back_if_batch_cannot_finish() {
        for batch_rejected in [false, true] {
            let (db, id) = mcp_approval_db();
            start_mcp_approval_fixture(&db, id);
            {
                let conn = db.conn.lock().expect("database");
                if batch_rejected {
                    conn.execute("UPDATE approval_batches SET status='rejected'", [])
                        .expect("batch state");
                } else {
                    conn.execute_batch(
                        "CREATE TEMP TRIGGER fixture_fail_batch_finish BEFORE UPDATE ON approval_batches
                         WHEN NEW.finished_at IS NOT NULL
                         BEGIN SELECT RAISE(ABORT, 'fixture batch failure'); END;",
                    )
                    .expect("batch failure fixture");
                }
            }
            let before = mcp_run_statuses(&db, id);
            assert!(db.finish_running_mcp_approval(id, false, "fixture failed").is_err());
            assert_eq!(mcp_run_statuses(&db, id), before);
            assert!(!db.retry_mcp_execution_audit(id).expect("no orphan audit"));
        }
    }

    #[test]
    fn mcp_execution_audit_is_durable_pending_and_concurrent_repair_is_idempotent() {
        let (db, id) = mcp_approval_db();
        start_mcp_approval_fixture(&db, id);
        db.finish_running_mcp_approval(id, true, "password=fixture-sensitive-output")
            .expect("finish with pending audit");
        let before = mcp_run_statuses(&db, id);
        assert_eq!(
            db.get_mcp_operation_task(1, "mcp-task").expect("task").expect("exists")
                .audit_status.as_deref(),
            Some("pending")
        );
        let db = std::sync::Arc::new(db);
        let workers = (0..8).map(|_| {
            let db = std::sync::Arc::clone(&db);
            std::thread::spawn(move || db.retry_mcp_execution_audit(id).expect("audit repair"))
        }).collect::<Vec<_>>();
        assert!(workers.into_iter().all(|worker| worker.join().expect("worker")));
        assert_eq!(mcp_run_statuses(&db, id), before);
        let conn = db.conn.lock().expect("db");
        let (count, command, result, task, event): (i64, String, String, String, String) = conn.query_row(
            "SELECT count(*),command,result,task_id,event_type FROM audit_logs WHERE approval_id=?1",
            [id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).expect("correlated audit");
        assert_eq!(count, 1);
        assert!(command.starts_with("sha256:"));
        assert_eq!(result, "success");
        assert_eq!(task, "mcp-task");
        assert_eq!(event, "execution_finished");
        assert!(!command.contains("fixture-sensitive-output"));
    }

    #[test]
    fn mcp_terminal_result_survives_outbox_insert_failure_and_repairs() {
        let (db, id) = mcp_approval_db();
        start_mcp_approval_fixture(&db, id);
        db.conn.lock().expect("db").execute_batch(
            "CREATE TEMP TRIGGER fail_pending_audit BEFORE INSERT ON mcp_execution_audits
             BEGIN SELECT RAISE(ABORT,'fixture pending audit failure'); END;",
        ).expect("failure fixture");
        db.finish_running_mcp_approval(id, true, "completed").expect("terminal saved");
        let terminal = mcp_run_statuses(&db, id);
        assert_eq!(terminal[0].0, "succeeded");
        assert!(db.retry_mcp_execution_audit(id).is_err());
        let task = db.get_mcp_operation_task(1, "mcp-task").expect("task").expect("exists");
        assert_eq!(task.audit_status.as_deref(), Some("failed"));
        assert_eq!(task.result.as_deref(), Some("completed"));
        db.conn.lock().expect("db").execute_batch("DROP TRIGGER fail_pending_audit")
            .expect("storage recovers");
        assert!(db.retry_mcp_execution_audit(id).expect("audit only repair"));
        assert_eq!(mcp_run_statuses(&db, id), terminal);
    }

    #[test]
    fn mcp_audit_ignore_and_conflicting_duplicates_stay_failed_until_exact_match() {
        for fault in ["ignore", "wrong-task", "wrong-time", "wrong-target", "wrong-result", "exact"] {
            let (db, id) = mcp_approval_db();
            start_mcp_approval_fixture(&db, id);
            db.finish_running_mcp_approval(id, true, "completed").expect("finish");
            {
                let conn = db.conn.lock().expect("db");
                if fault == "ignore" {
                    conn.execute_batch(
                        "CREATE TEMP TRIGGER ignore_execution_audit BEFORE INSERT ON audit_logs
                         WHEN NEW.user='copilot' BEGIN SELECT RAISE(IGNORE); END;",
                    ).expect("ignore fixture");
                } else {
                    conn.execute(
                        "INSERT INTO audit_logs
                         (server_alias,command,user,result,created_at,task_id,approval_id,event_type)
                         SELECT 'server_id=' || json_extract(execution_audit,'$.serverId'),
                                'sha256:' || json_extract(execution_audit,'$.commandSha256'),'copilot',
                                json_extract(execution_audit,'$.result'),
                                datetime(json_extract(execution_audit,'$.executedAt'),'unixepoch','localtime'),
                                id,?1,'execution_finished' FROM mcp_operation_tasks WHERE id='mcp-task'",
                        [id],
                    ).expect("existing duplicate");
                    let update = match fault {
                        "wrong-task" => Some("UPDATE audit_logs SET task_id='other-task'"),
                        "wrong-time" => Some("UPDATE audit_logs SET created_at='2000-01-01 00:00:00'"),
                        "wrong-target" => Some("UPDATE audit_logs SET server_alias='server_id=999'"),
                        "wrong-result" => Some("UPDATE audit_logs SET result='failed'"),
                        _ => None,
                    };
                    if let Some(sql) = update { conn.execute_batch(sql).expect("mismatch"); }
                }
            }
            let repaired = db.retry_mcp_execution_audit(id);
            assert_eq!(repaired.is_ok(), fault == "exact", "{fault}");
            let status = db.get_mcp_operation_task(1, "mcp-task").expect("task").expect("exists");
            assert_eq!(status.audit_status.as_deref(),
                Some(if fault == "exact" { "persisted" } else { "failed" }), "{fault}");
            if fault != "exact" {
                let conn = db.conn.lock().expect("db");
                if fault == "ignore" {
                    let count: i64 = conn.query_row("SELECT count(*) FROM audit_logs WHERE approval_id=?1",
                        [id], |row| row.get(0)).expect("audit count");
                    assert_eq!(count, 0);
                    conn.execute_batch("DROP TRIGGER ignore_execution_audit").expect("restore storage");
                } else {
                    conn.execute("DELETE FROM audit_logs WHERE approval_id=?1", [id]).expect("remove fixture conflict");
                }
            }
            assert!(db.retry_mcp_execution_audit(id).expect("recover"));
            assert!(db.retry_mcp_execution_audit(id).expect("repeat"));
            let count: i64 = db.conn.lock().expect("db").query_row(
                "SELECT count(*) FROM audit_logs WHERE approval_id=?1 AND task_id='mcp-task'",
                [id], |row| row.get(0),
            ).expect("one correlated row");
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn mcp_legacy_terminal_audit_can_be_repaired_after_v28_upgrade() {
        let (db, id) = mcp_approval_db();
        start_mcp_approval_fixture(&db, id);
        db.finish_running_mcp_approval(id, true, "legacy completed").expect("finish");
        let before = mcp_run_statuses(&db, id);
        {
            let conn = db.conn.lock().expect("db");
            conn.execute_batch(
                "DROP TABLE mcp_execution_audits;
                 DROP INDEX idx_audit_logs_approval_event;
                 ALTER TABLE audit_logs DROP COLUMN task_id;
                 ALTER TABLE audit_logs DROP COLUMN approval_id;
                 ALTER TABLE audit_logs DROP COLUMN event_type;
                 ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
                 ALTER TABLE mcp_operation_tasks DROP COLUMN execution_audit;
                 DROP TABLE ai_approval_votes;
                 DROP TABLE ai_approval_tickets;
                 PRAGMA user_version=28;",
            ).expect("synthetic legacy schema");
            crate::database::schema::migrate(&conn).expect("upgrade legacy schema");
            crate::database::schema::migrate(&conn).expect("repeat migration");
        }
        assert_eq!(db.get_mcp_operation_task(1, "mcp-task").expect("task").expect("exists")
            .audit_status.as_deref(), Some("pending"));
        assert!(db.retry_mcp_execution_audit(id).expect("legacy audit repair"));
        assert!(db.retry_mcp_execution_audit(id).expect("repeat legacy repair"));
        assert_eq!(mcp_run_statuses(&db, id), before);
        let conn = db.conn.lock().expect("db");
        let count: i64 = conn.query_row("SELECT count(*) FROM audit_logs WHERE approval_id=?1",
            [id], |row| row.get(0)).expect("one correlated audit");
        assert_eq!(count, 1);
    }

    #[test]
    fn mcp_v29_upgrades_partial_audit_and_approval_columns_transactionally() {
        for missing_finished_at in [false, true] {
            let (db, id) = mcp_approval_db();
            start_mcp_approval_fixture(&db, id);
            db.finish_running_mcp_approval(id, true, "completed").expect("finish");
            let before = mcp_run_statuses(&db, id);
            {
                let conn = db.conn.lock().expect("db");
                conn.execute_batch(
                    "DROP TABLE mcp_execution_audits;
                     DROP INDEX idx_audit_logs_approval_event;
                     ALTER TABLE audit_logs DROP COLUMN approval_id;
                     ALTER TABLE audit_logs DROP COLUMN event_type;
                     ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
                     ALTER TABLE mcp_operation_tasks DROP COLUMN execution_audit;
                     INSERT INTO audit_logs (server_alias,command,task_id)
                     VALUES ('old','old-command','old-task');
                     DROP TABLE ai_approval_votes;
                     DROP TABLE ai_approval_tickets;
                     PRAGMA user_version=28;",
                ).expect("partial historical audit schema");
                if missing_finished_at {
                    conn.execute_batch("ALTER TABLE ai_approvals DROP COLUMN finished_at")
                        .expect("partial historical approval schema");
                }
                crate::database::schema::migrate(&conn).expect("partial schema upgrade");
                crate::database::schema::migrate(&conn).expect("repeat upgrade");
                let old: String = conn.query_row("SELECT task_id FROM audit_logs WHERE command='old-command'",
                    [], |row| row.get(0)).expect("preserved audit");
                assert_eq!(old, "old-task");
            }
            assert_eq!(mcp_run_statuses(&db, id), before);
            assert!(db.retry_mcp_execution_audit(id).expect("backfilled audit repair"));
        }
    }

    #[test]
    fn mcp_v29_incompatible_column_reports_actionable_error_and_rolls_back() {
        let (db, id) = mcp_approval_db();
        start_mcp_approval_fixture(&db, id);
        db.finish_running_mcp_approval(id, true, "completed").expect("finish");
        let conn = db.conn.lock().expect("db");
        conn.execute_batch(
            "DROP TABLE mcp_execution_audits;
             DROP INDEX idx_audit_logs_approval_event;
             ALTER TABLE audit_logs DROP COLUMN task_id;
             ALTER TABLE audit_logs ADD COLUMN task_id INTEGER;
             ALTER TABLE mcp_operation_tasks DROP COLUMN audit_status;
             ALTER TABLE mcp_operation_tasks DROP COLUMN execution_audit;
             DROP TABLE ai_approval_votes;
             DROP TABLE ai_approval_tickets;
             PRAGMA user_version=28;",
        ).expect("incompatible historical column");
        let error = crate::database::schema::migrate(&conn).expect_err("incompatible schema");
        assert!(matches!(error, crate::error::AppError::Custom(_)));
        assert_eq!(crate::database::schema::get_version(&conn).expect("version"), 28);
        let created: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='mcp_execution_audits'", [],
            |row| row.get(0),
        ).expect("rollback");
        assert_eq!(created, 0);
        let status: String = conn.query_row("SELECT status FROM mcp_operation_tasks WHERE id='mcp-task'",
            [], |row| row.get(0)).expect("terminal preserved");
        assert_eq!(status, "succeeded");
    }

    #[test]
    fn mcp_unbound_service_action_cannot_fall_through_to_chat() {
        let (db, id) = mcp_approval_db();
        {
            let conn = db.conn.lock().expect("database");
            conn.execute(
                "DELETE FROM mcp_approval_bindings WHERE approval_id=?1",
                [id],
            )
            .expect("binding");
            conn.execute(
                "UPDATE action_plans SET conversation_id='mcp:1:mcp-task' WHERE id='mcp-plan'",
                [],
            )
            .expect("source");
            conn.execute(
                "UPDATE ai_approvals SET action='restart_nginx' WHERE id=?1",
                [id],
            )
            .expect("action");
        }
        assert!(db
            .take_ai_approval(id)
            .expect_err("unbound")
            .to_string()
            .contains("新的 requestId"));
        assert_eq!(
            db.get_ai_approval(id)
                .expect("query")
                .expect("approval")
                .status,
            "failed"
        );
        let task = db
            .get_mcp_operation_task(1, "mcp-task")
            .expect("task query")
            .expect("task");
        assert_eq!(task.status, crate::models::McpTaskStatus::Failed);
        assert_eq!(
            task.error_code.as_deref(),
            Some(Database::MCP_POLICY_INPUT_INVALIDATED)
        );
        assert_eq!(task.result.as_deref(), Some(Database::MCP_NEW_REQUEST_ID));
        let conn = db.conn.lock().expect("database");
        let statuses: (String, String) = conn
            .query_row(
                "SELECT p.status,b.status FROM action_plans p
                 JOIN approval_batches b ON b.plan_id=p.id WHERE p.id='mcp-plan'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("statuses");
        assert_eq!(statuses, ("failed".into(), "failed".into()));
    }

    #[test]
    fn mcp_old_pending_approval_is_terminal_with_explicit_retry() {
        let (db, id) = mcp_approval_db();
        let (_, binding) = db.take_ai_approval(id).expect("claim");
        let binding = binding.expect("MCP binding");
        let task = db
            .get_mcp_operation_task(binding.token_id, &binding.task_id)
            .expect("query")
            .expect("task");
        let denial = crate::services::copilot::require_current_mcp_policy_inputs(&db, &task)
            .expect_err("legacy snapshot")
            .to_string();
        assert!(denial.contains("新的 requestId"));
        let task = db
            .get_mcp_operation_task(binding.token_id, &binding.task_id)
            .expect("query")
            .expect("task");
        assert_eq!(task.status, crate::models::McpTaskStatus::Failed);
        assert_eq!(
            task.error_code.as_deref(),
            Some(Database::MCP_POLICY_INPUT_INVALIDATED)
        );
        let approval = db.get_ai_approval(id).expect("query").expect("approval");
        assert_eq!(approval.status, "failed");
        assert!(approval.result.contains("新的 requestId"));
        let conn = db.conn.lock().expect("database");
        let statuses: (String, String) = conn.query_row(
            "SELECT p.status,b.status FROM action_plans p JOIN approval_batches b ON b.plan_id=p.id
             WHERE p.id='mcp-plan'",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).expect("statuses");
        assert_eq!(statuses, ("failed".into(), "failed".into()));
    }
}
